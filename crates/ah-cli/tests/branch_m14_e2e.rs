// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
#![allow(clippy::disallowed_methods)] // test file: prints diagnostics + spawns processes

//! M14 — Strong `ah branch` isolation + cleanup integration gate.
//!
//! This is the adversarial end-to-end capstone that composes the pieces landed
//! by M13 (record-before-allocate obligation), M16 (owner-stamped branch
//! resources + sound obligation), and M17 (`ah branch` unification + `--exec` +
//! `[branch]` hooks). It proves the user-specified scenario, HOST-NATIVE (no
//! containers/Incus — that substrate belongs to the HA-cell milestones): create
//! N branches from one workspace, drive side effects inside a branch, prove they
//! are visible through branch-state inspection yet INVISIBLE on the HOST
//! FILESYSTEM and across sibling branches, interleave in-branch tmux/RPC and
//! `ah branch --exec` side effects, then clean up and verify the M13 obligation
//! was live BEFORE cleanup and fully discharged AFTER, with the M5/M6 leak-scan
//! reporting zero residue.
//!
//! ## What runs where (honesty boundary)
//!
//! The isolation + stacking rungs run against the REAL AgentHarborFS provider: on
//! macOS the production FSKit backend (`AgentHarborFS`), on Linux the AgentHarborFS
//! FUSE backend. A write made by a program running inside the branch view
//! (`<mount>/branches/<id>`) lands in the AgentHarborFS FsCore and is genuinely ABSENT
//! from the source workspace path on the HOST — real copy-on-write invisibility,
//! not a git-worktree *workspace-view* stand-in. The SAME test body detects the
//! live AgentHarborFS mount per-OS and skips-with-reason where no provider is present
//! (a default CI `cargo test` on a host without a mounted AgentHarborFS never fails —
//! it logs the skip). The macOS lane runs + passes on the FSKit workstation.
//!
//! The obligation ledger (M13/M16), the confirm-before-terminal delete, and the
//! M5/M6 cleanup-candidate collector run against a real SQLite ledger + the real
//! `AgentHarborFsBranchProvider` + `Reconciler`.
//!
//! Run with the resource guard so provider allocations are permitted:
//!   `AH_TEST_RESOURCE_GUARD=1 cargo test -p ah-cli --test branch_m14_e2e`

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use ah_fs_snapshots::cleanup::{CleanupConfig, collect_cleanup_candidates};
use ah_fs_snapshots::reconciler::{ReconcileConfig, Reconciler};
use ah_fs_snapshots::resource_provider::{
    AgentHarborFsBranchProvider, BranchControl, BranchListEntry, ResourceProvider,
};
use ah_local_db::resource_intents::ResourceProvider as LedgerProvider;
use ah_local_db::{Database, ResourceIntentPlan, ResourceIntentState, ResourceIntentStore};
use tempfile::TempDir;

#[path = "common/failure_log.rs"]
mod failure_log;
#[path = "common/private_tmux.rs"]
mod private_tmux;
#[path = "common/user_profile.rs"]
mod user_profile;
use failure_log::FailureLog;

// ===========================================================================
// CLI harness helpers (spawn the real `ah` binary)
// ===========================================================================

/// Serializes the rungs that mutate the SHARED global FSKit mount
/// (`create`/`list`/`delete` over the one AgentHarborFS control plane). cargo runs the
/// sync `#[test]`s on separate threads, and concurrent create/list/delete against
/// the shared mount races the control-plane `list` snapshot (and can leave the
/// Drop reaper unable to reconcile a just-created branch → a leak). Each rung
/// that touches the real mount holds this lock across its whole AgentHarborFS body.
static MOUNT_LOCK: Mutex<()> = Mutex::new(());

fn ah() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ah"));
    // Isolate config discovery from the developer's real environment so a stray
    // user/system config can't introduce `[branch]` hooks under our feet, and so
    // the provider-guarded allocations are permitted.
    cmd.env_remove("AH_REMOTE_SERVER");
    cmd.env_remove("AH_REST_BASE_URL");
    cmd.env_remove("AH_BRANCH_PRE_CREATE");
    cmd.env_remove("AH_BRANCH_POST_CREATE");
    cmd.env_remove("AH_BRANCH_TRUST_REPO_HOOKS");
    cmd.env("AH_TEST_RESOURCE_GUARD", "1");
    cmd
}

fn create_temp_git_repo_in(parent: Option<&Path>) -> TempDir {
    let temp_dir = match parent {
        Some(parent) => TempDir::new_in(parent).expect("temp dir inside AgentHarborFS mount"),
        None => TempDir::new().expect("temp dir"),
    };
    if parent.is_some() {
        wait_for_working_directory(temp_dir.path());
    }
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(temp_dir.path())
            .reliable_output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init"]);
    run(&["config", "user.email", "test@example.com"]);
    run(&["config", "user.name", "Test User"]);
    run(&["config", "commit.gpgsign", "false"]);
    std::fs::write(temp_dir.path().join("README.md"), "# Test\n").expect("write readme");
    run(&["add", "."]);
    run(&["commit", "-m", "init"]);
    temp_dir
}

/// A freshly created FUSE directory can be visible to `stat` before the
/// kernel can reconstruct it through `getcwd`. Git calls `getcwd` during
/// startup, so wait on that exact contract before initializing the fixture.
fn wait_for_working_directory(path: &Path) {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let ready = Command::new("sh")
            .args(["-c", "pwd -P >/dev/null"])
            .current_dir(path)
            .status()
            .map(|status| status.success())
            .unwrap_or(false);
        if ready {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "AgentHarborFS fixture directory never became a usable working directory: {}",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn parse_json(output: &Output) -> serde_json::Value {
    let stdout = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str(stdout.trim())
        .unwrap_or_else(|e| panic!("expected JSON, got:\n{stdout}\nerror: {e}"))
}

// ===========================================================================
// Real AgentHarborFS branch fixture (FSKit on macOS / FUSE on Linux)
// ===========================================================================

/// Discover a live AgentHarborFS mount on this host, or `None` when no AgentHarborFS
/// filesystem is mounted (the detect-and-skip signal for CI hosts without the
/// provider). The mount root serves a `.agentharborfs/control` pseudo-file and hosts
/// per-branch views under `<mount>/branches/<id>`.
fn detect_agentharborfs_mount() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        use ah_process_output::ReliableOutput;
        // Parse `mount` for the native AgentHarborFS filesystem. Prefer the
        // canonical `fskit_mount` (not the `fskit_bump_mount` variant) but accept
        // any AgentHarborFS mount as the control target.
        let out = Command::new("mount").reliable_output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let mut fallback: Option<PathBuf> = None;
        for line in text.lines() {
            if !line.contains("AgentHarborFS") {
                continue;
            }
            // Format: "/dev/diskN on /some/path (AgentHarborFS, local, ...)"
            let Some(on_idx) = line.find(" on ") else {
                continue;
            };
            let rest = &line[on_idx + 4..];
            let Some(paren) = rest.find(" (") else {
                continue;
            };
            let mp = PathBuf::from(rest[..paren].trim());
            if !mp.join(".agentharborfs").join("control").exists() {
                continue;
            }
            if mp.file_name().and_then(|s| s.to_str()) == Some("fskit_mount") {
                return Some(mp);
            }
            fallback.get_or_insert(mp);
        }
        fallback
    }
    #[cfg(target_os = "linux")]
    {
        // The AgentHarborFS FUSE mount exposes `<mount>/.agentharborfs/control`; find the
        // first mount whose root carries that control file.
        let text = std::fs::read_to_string("/proc/mounts").ok()?;
        for line in text.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() < 2 {
                continue;
            }
            let mp = PathBuf::from(parts[1].replace("\\040", " "));
            if mp.join(".agentharborfs").join("control").exists() {
                return Some(mp);
            }
        }
        None
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        None
    }
}

fn tmux_available() -> bool {
    Command::new("tmux")
        .arg("-V")
        .reliable_output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Snapshot the set of AgentHarborFS filesystem mounts currently present (macOS:
/// AgentHarborFS entries in `mount`; Linux: mounts carrying `.agentharborfs/control`).
/// Used to prove the test leaks NO new AgentHarborFS *mounts* — the failure mode that
/// motivated this whole campaign.
fn agentharborfs_mount_set() -> Vec<String> {
    #[cfg(target_os = "macos")]
    {
        use ah_process_output::ReliableOutput;
        let Ok(out) = Command::new("mount").reliable_output() else {
            return Vec::new();
        };
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|l| l.contains("AgentHarborFS"))
            .filter_map(|l| l.find(" on ").map(|i| l[i + 4..].to_string()))
            .filter_map(|rest| rest.find(" (").map(|i| rest[..i].trim().to_string()))
            .collect()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let Ok(text) = std::fs::read_to_string("/proc/mounts") else {
            return Vec::new();
        };
        text.lines()
            .filter_map(|l| l.split_whitespace().nth(1))
            .map(|p| p.replace("\\040", " "))
            .filter(|p| Path::new(p).join(".agentharborfs").join("control").exists())
            .collect()
    }
}

/// A created AgentHarborFS logical branch: its isolated view (`exec_path`), the AgentHarborFS
/// internal branch id (the last path component — used for control-plane
/// list/delete), and the minted logical owner id (`branch-<uuid>`).
struct AgentHarborFsBranch {
    exec_path: PathBuf,
    internal_id: String,
    #[allow(dead_code)]
    branch_id: String,
}

/// Guards every AgentHarborFS branch the test allocates: deletes each over the control
/// transport on Drop (success AND panic) and defensively unmounts any NEW AgentHarborFS
/// mount that appeared, so a failing test can never leak a branch or a mount.
struct BranchReaper {
    mount: PathBuf,
    home: PathBuf,
    ids: Mutex<Vec<String>>,
    baseline_mounts: Vec<String>,
}

impl BranchReaper {
    fn new(mount: PathBuf, home: PathBuf) -> Self {
        Self {
            mount,
            home,
            ids: Mutex::new(Vec::new()),
            baseline_mounts: agentharborfs_mount_set(),
        }
    }

    fn track(&self, internal_id: &str) {
        self.ids.lock().unwrap().push(internal_id.to_string());
    }

    /// Delete a single branch over the control transport, returning whether the
    /// list-back confirms it gone.
    fn delete(&self, internal_id: &str) -> bool {
        let _ = ah()
            .args(["agent", "branch", "delete", "--mount"])
            .arg(&self.mount)
            .arg(internal_id)
            .args(["--yes", "--force"])
            .env("HOME", &self.home)
            .env("AH_HOME", &self.home)
            .reliable_output();
        !list_branch_ids(&self.mount).contains(&internal_id.to_string())
    }

    /// Assert every tracked branch is gone from the control-plane inventory and
    /// no NEW AgentHarborFS mount leaked versus the baseline captured at construction.
    fn assert_clean(&self) {
        let live = list_branch_ids(&self.mount);
        for id in self.ids.lock().unwrap().iter() {
            assert!(
                !live.contains(id),
                "branch {id} must be gone from `ah agent branch list` after cleanup, still present"
            );
        }
        let now = agentharborfs_mount_set();
        let new: Vec<&String> = now.iter().filter(|m| !self.baseline_mounts.contains(m)).collect();
        assert!(
            new.is_empty(),
            "test leaked NEW AgentHarborFS mount(s): {new:?} (baseline: {:?})",
            self.baseline_mounts
        );
    }
}

impl Drop for BranchReaper {
    fn drop(&mut self) {
        use ah_process_output::ReliableOutput;
        // Retry-until-gone: a single delete can miss under load, and this Drop is
        // the last line of defence against the leak that started this campaign.
        for id in self.ids.lock().unwrap().iter() {
            for _ in 0..3 {
                if self.delete(id) {
                    break;
                }
            }
        }
        // Defensive: unmount any AgentHarborFS mount that appeared during the test.
        for m in agentharborfs_mount_set() {
            if !self.baseline_mounts.contains(&m) {
                eprintln!("[m14] WARNING: unmounting leaked AgentHarborFS mount {m}");
                #[cfg(target_os = "macos")]
                {
                    let _ = Command::new("umount").arg(&m).reliable_output();
                    let _ = Command::new("diskutil")
                        .args(["unmount", "force"])
                        .arg(&m)
                        .reliable_output();
                }
                #[cfg(not(target_os = "macos"))]
                {
                    let _ = Command::new("umount").arg(&m).reliable_output();
                }
            }
        }
    }
}

/// `ah agent branch list --mount <m> --json` → the AgentHarborFS internal branch ids
/// present in the control-plane inventory (branch-state inspection).
fn list_branch_ids(mount: &Path) -> Vec<String> {
    let out = ah()
        .args(["agent", "branch", "list", "--mount"])
        .arg(mount)
        .arg("--json")
        .reliable_output()
        .expect("ah agent branch list");
    if !out.status.success() {
        return Vec::new();
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let Ok(v) = serde_json::from_str::<serde_json::Value>(stdout.trim()) else {
        return Vec::new();
    };
    v.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|b| b.get("id").and_then(|i| i.as_str()).map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Create a real AgentHarborFS branch via the M17 unified command
/// `ah branch create --json --fs-snapshots agentharborfs --working-copy cow-overlay`.
/// `AGENTHARBORFS_FSKIT_MOUNT_POINT` pins the provider to the already-mounted AgentHarborFS
/// filesystem so it REUSES it (creating no new mount to leak), independent of the
/// isolated `HOME`.
fn create_agentharborfs_branch(repo: &Path, home: &Path, mount: &Path) -> AgentHarborFsBranch {
    let out = ah()
        .args([
            "branch",
            "create",
            "--json",
            "--fs-snapshots",
            "agentharborfs",
            "--working-copy",
            "cow-overlay",
        ])
        .arg("--cwd")
        .arg(repo)
        .env("HOME", home)
        .env("AH_HOME", home)
        .env("AGENTHARBORFS_FSKIT_MOUNT_POINT", mount)
        .current_dir(repo)
        .reliable_output()
        .expect("run branch create --fs-snapshots agentharborfs");
    assert!(
        out.status.success(),
        "AgentHarborFS branch create failed (mount {}):\nstdout:{}\nstderr:{}",
        mount.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let json = parse_json(&out);
    agentharborfs_branch_from_json(&json, mount)
}

/// Recover the exact provider branch allocated by `ah branch create` from its
/// response. The AgentHarborFS mount inventory is shared by every process using the
/// mount, so inferring ownership by diffing inventory snapshots can select a
/// concurrent test's branch instead of the one returned by this command.
fn agentharborfs_branch_from_json(json: &serde_json::Value, mount: &Path) -> AgentHarborFsBranch {
    let exec_path = PathBuf::from(json["exec_path"].as_str().expect("exec_path"));
    let branch_id = json["branch_id"].as_str().expect("branch_id").to_string();
    agentharborfs_branch_from_identity(exec_path, branch_id, mount)
}

/// Validate an identity reported by the branch command itself and recover the
/// provider's internal branch id from its exact execution path.
fn agentharborfs_branch_from_identity(
    exec_path: PathBuf,
    branch_id: String,
    mount: &Path,
) -> AgentHarborFsBranch {
    assert!(
        exec_path.starts_with(mount),
        "the AgentHarborFS branch view {} must live inside the mount {}",
        exec_path.display(),
        mount.display()
    );
    let relative = exec_path.strip_prefix(mount).expect("branch path under mount");
    let mut components = relative.components();
    assert_eq!(
        components.next().and_then(|part| part.as_os_str().to_str()),
        Some("branches"),
        "AgentHarborFS branch path must start with branches/: {}",
        exec_path.display()
    );
    let internal_id = components
        .next()
        .and_then(|part| part.as_os_str().to_str())
        .expect("branch id path component")
        .to_string();
    AgentHarborFsBranch {
        exec_path,
        internal_id,
        branch_id,
    }
}

/// Drive REAL tmux over a private control socket to make an in-branch side
/// effect: start an interactive shell pane whose cwd IS the branch view, then
/// `send-keys` a command that writes `rel` relative to that cwd. This proves the
/// effect is produced by a program *running inside the branch* driven over its
/// RPC/control socket — the M14 in-branch RPC deliverable.
fn tmux_write_in_branch(branch_view: &Path, sock: &Path, rel: &str, contents: &str) {
    let sess = "m14";
    let start = Command::new("tmux")
        .env_remove("TMUX")
        .arg("-S")
        .arg(sock)
        .args(["new-session", "-d", "-s", sess, "-c"])
        .arg(branch_view)
        // User startup files are outside this fixture's control and may `cd`
        // (the managed workstation profile does), which would invalidate the
        // assertion that the RPC-driven process stays rooted in the branch.
        .args(["bash", "--noprofile", "--norc"])
        // The server daemonizes, so a test killed before the `kill-server`
        // below would leave it running; its own job kills it then.
        .args(private_tmux::owner_watchdog_args())
        .reliable_output()
        .expect("tmux new-session");
    assert!(
        start.status.success(),
        "tmux new-session failed: {}",
        String::from_utf8_lossy(&start.stderr)
    );
    // Give the shell a moment to initialise before sending the write command.
    std::thread::sleep(Duration::from_millis(400));
    let shell_quote = |value: &str| format!("'{}'", value.replace('\'', "'\"'\"'"));
    // tmux may silently fall back to $HOME when its initial `-c` chdir races a
    // fresh FUSE branch path. Repeat the chdir inside the live pane so command
    // success itself proves the shell entered the branch before writing.
    let cmd = format!(
        "cd -- {} && printf '%s' {} > {}",
        shell_quote(&branch_view.to_string_lossy()),
        shell_quote(contents),
        shell_quote(rel)
    );
    let keys = Command::new("tmux")
        .env_remove("TMUX")
        .arg("-S")
        .arg(sock)
        .args(["send-keys", "-t", sess])
        .arg(&cmd)
        .arg("Enter")
        .reliable_output()
        .expect("tmux send-keys");
    assert!(
        keys.status.success(),
        "tmux send-keys failed: {}",
        String::from_utf8_lossy(&keys.stderr)
    );
    // Poll for the RPC-driven write to land (the send-keys is asynchronous).
    let target = branch_view.join(rel);
    for _ in 0..40 {
        if target.exists() {
            break;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    // The pane really is rooted in the branch view (not the host cwd).
    let pane_cwd = Command::new("tmux")
        .env_remove("TMUX")
        .arg("-S")
        .arg(sock)
        .args(["display-message", "-p", "-t", sess, "#{pane_current_path}"])
        .reliable_output()
        .expect("tmux display-message");
    let pane_cwd = String::from_utf8_lossy(&pane_cwd.stdout);
    let pane_cwd = pane_cwd.trim();
    let _ = Command::new("tmux")
        .env_remove("TMUX")
        .arg("-S")
        .arg(sock)
        .arg("kill-server")
        .reliable_output();
    let _ = std::fs::remove_file(sock);

    assert!(
        target.exists(),
        "tmux RPC command did not create {}",
        target.display()
    );
    if !pane_cwd.is_empty() {
        let got = std::fs::canonicalize(pane_cwd).unwrap_or_else(|_| PathBuf::from(pane_cwd));
        let want = std::fs::canonicalize(branch_view).unwrap_or_else(|_| branch_view.to_path_buf());
        assert_eq!(got, want, "tmux pane cwd must be the branch view");
    }
}

// ===========================================================================
// Rung 1: side effects visible in branch, invisible on host + sibling (AgentHarborFS)
// ===========================================================================

/// The core isolation claim, on the REAL AgentHarborFS substrate: a REAL tmux program
/// driven over its control socket inside branch A, plus an `ah branch create
/// --exec` side effect in a separate branch C, produce files that are observable
/// via branch-state inspection (the AgentHarborFS branch view + `ah agent branch list`)
/// yet GENUINELY ABSENT from the HOST FILESYSTEM (the source workspace) and from
/// a sibling branch B — real copy-on-write invisibility, not a git-worktree
/// *workspace-view* stand-in.
///
/// Detect-and-skips (logged) where no AgentHarborFS filesystem is mounted, so a default
/// CI `cargo test` on a host without the provider never fails.
#[test]
fn e2e_branch_side_effects_visible_in_branch_invisible_on_host() {
    let Some(mount) = detect_agentharborfs_mount() else {
        eprintln!(
            "[m14] SKIP e2e_branch_side_effects_visible_in_branch_invisible_on_host: no AgentHarborFS \
             filesystem mounted on this host (macOS FSKit / Linux FUSE). The isolation proof needs \
             a live AgentHarborFS provider."
        );
        return;
    };
    if !tmux_available() {
        eprintln!(
            "[m14] SKIP: tmux not available on PATH — the in-branch RPC driver requires real tmux."
        );
        return;
    }

    // Explicit FUSE mode locates `.agentharborfs/control` by walking ancestors of
    // the source repository, so the fixture itself must live inside the mount.
    let repo = create_temp_git_repo_in(Some(&mount));
    let repo_path = repo.path().to_path_buf();
    let home = TempDir::new().expect("home");
    // Serialize shared-mount rungs so create/list/delete is atomic w.r.t. the
    // sibling rung. Declared before `reaper` so the reaper's Drop cleanup runs
    // while this lock is still held. Recover from poison so one rung's panic
    // doesn't spuriously fail the other.
    let _mount_guard = MOUNT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let reaper = BranchReaper::new(mount.clone(), home.path().to_path_buf());

    // --- Multi-branch fixture: N=2 AgentHarborFS branches from ONE workspace. ---
    let branch_a = create_agentharborfs_branch(&repo_path, home.path(), &mount);
    reaper.track(&branch_a.internal_id);
    let branch_b = create_agentharborfs_branch(&repo_path, home.path(), &mount);
    reaper.track(&branch_b.internal_id);
    assert_ne!(
        branch_a.exec_path, branch_b.exec_path,
        "each branch must get its own isolated AgentHarborFS view (distinct exec_path)"
    );
    assert_ne!(
        branch_a.internal_id, branch_b.internal_id,
        "each branch gets its own AgentHarborFS branch id"
    );

    // Both branches are present in the control-plane inventory (branch-state
    // inspection at the control-transport level).
    let listed = list_branch_ids(&mount);
    assert!(
        listed.contains(&branch_a.internal_id) && listed.contains(&branch_b.internal_id),
        "both branches must appear in `ah agent branch list`, got: {listed:?}"
    );

    // --- (1) REAL tmux side effect inside branch A, driven over its control
    //         socket (pane cwd == branch view). ---
    let sock = std::env::temp_dir().join(format!(
        "{}.sock",
        private_tmux::test_socket_name(&format!("m14-{}", branch_a.internal_id))
    ));
    tmux_write_in_branch(
        &branch_a.exec_path,
        &sock,
        "tmux_rpc_marker.txt",
        "from-tmux-in-A",
    );

    // --- (2) `ah branch create --exec` side effect: create a FRESH branch C and
    //         run a command INSIDE its view (interleaved with the tmux effect).
    //         The command exports C's exact logical id and exec path. Capture
    //         those values outside the branch because the mount inventory is
    //         shared with concurrent processes and cannot establish ownership. ---
    let branch_c_identity = home.path().join("branch-c-identity.txt");
    let exec_out = ah()
        .args([
            "branch",
            "create",
            "--fs-snapshots",
            "agentharborfs",
            "--working-copy",
            "cow-overlay",
        ])
        .arg("--cwd")
        .arg(&repo_path)
        .arg("--exec")
        .args([
            "bash",
            "-c",
            "printf exec-in-C > exec_marker.txt && printf '%s\\n%s\\n' \"$AH_BRANCH_ID\" \"$AH_BRANCH_EXEC_PATH\" > \"$1\"",
            "branch-c",
        ])
        .arg(&branch_c_identity)
        .env("HOME", home.path())
        .env("AH_HOME", home.path())
        .env("AGENTHARBORFS_FSKIT_MOUNT_POINT", &mount)
        .current_dir(&repo_path)
        .reliable_output()
        .expect("branch create --exec (agentharborfs)");
    assert!(
        exec_out.status.success(),
        "ah branch create --exec (agentharborfs) failed:\nstderr:{}",
        String::from_utf8_lossy(&exec_out.stderr)
    );
    let identity = std::fs::read_to_string(&branch_c_identity)
        .expect("branch C command must report its exported identity");
    let mut identity_lines = identity.lines();
    let branch_c_owner = identity_lines.next().expect("branch C logical owner id").to_string();
    let branch_c_exec_path = PathBuf::from(identity_lines.next().expect("branch C exec path"));
    assert!(
        identity_lines.next().is_none(),
        "branch C identity must contain exactly its logical id and exec path"
    );
    let branch_c = agentharborfs_branch_from_identity(branch_c_exec_path, branch_c_owner, &mount);
    reaper.track(&branch_c.internal_id);

    // --- Visibility asymmetry assertions (the adversarial core). ---
    // (a) Both effects are visible in THEIR branch views (branch-state inspection).
    assert!(
        branch_a.exec_path.join("tmux_rpc_marker.txt").exists(),
        "tmux RPC side effect must be visible in branch A's AgentHarborFS view"
    );
    assert_eq!(
        std::fs::read_to_string(branch_a.exec_path.join("tmux_rpc_marker.txt")).unwrap(),
        "from-tmux-in-A"
    );
    assert!(
        branch_c.exec_path.join("exec_marker.txt").exists(),
        "ah branch --exec side effect must be visible in branch C's AgentHarborFS view"
    );

    // (b) NEITHER effect is on the HOST (the source workspace we branched from).
    //     This is the REAL AgentHarborFS CoW invisibility — a host-path existence check.
    assert!(
        !repo_path.join("tmux_rpc_marker.txt").exists(),
        "tmux side effect must be ABSENT from the HOST filesystem (source workspace)"
    );
    assert!(
        !repo_path.join("exec_marker.txt").exists(),
        "exec side effect must be ABSENT from the HOST filesystem (source workspace)"
    );

    // (c) Cross-branch isolation: neither effect leaks into a sibling branch's view.
    assert!(
        !branch_b.exec_path.join("tmux_rpc_marker.txt").exists(),
        "tmux side effect must be ABSENT from sibling branch B (cross-branch CoW isolation)"
    );
    assert!(
        !branch_a.exec_path.join("exec_marker.txt").exists(),
        "exec side effect (branch C) must be ABSENT from branch A"
    );
    assert!(
        !branch_b.exec_path.join("exec_marker.txt").exists(),
        "exec side effect (branch C) must be ABSENT from branch B"
    );

    eprintln!(
        "[m14] rung 1 OK (REAL AgentHarborFS @ {}): 2+1 isolated branches; REAL tmux (over its control \
         socket) + `ah branch --exec` side effects visible in-branch, genuinely ABSENT on the host \
         filesystem + sibling branches (copy-on-write invisibility on the host).",
        mount.display()
    );

    // --- Cleanup + leak proof: delete every branch, confirm gone, no new mount. ---
    for id in [
        &branch_a.internal_id,
        &branch_b.internal_id,
        &branch_c.internal_id,
    ] {
        assert!(
            reaper.delete(id),
            "branch {id} must be confirmed gone by the control-plane list-back after delete"
        );
    }
    reaper.assert_clean();
}

// ===========================================================================
// Rung 2: obligation present (live, pre-terminal) BEFORE cleanup
// ===========================================================================

/// The dedicated logical-branch ledger bucket (M16) — NOT the FSKit/FUSE
/// substrate bucket. Mirrors `ah-cli`'s `branch_ledger_provider()`, replicated
/// here because that helper is `pub(crate)`.
fn branch_ledger_provider() -> LedgerProvider {
    LedgerProvider::AgentHarborFsBranch
}

fn intent_plan(owner: &str) -> ResourceIntentPlan {
    ResourceIntentPlan {
        branch_id: owner.to_string(),
        provider: branch_ledger_provider(),
        resource_kind: "branch".to_string(),
        planned_name: format!("agentharborfs-branch-{owner}"),
        idempotency_token: format!("agentharborfs-branch:{owner}"),
    }
}

/// An in-memory `BranchControl` standing in for the AgentHarborFS control transport in
/// the LEDGER rungs. A branch listed here is "present on the substrate"; a delete
/// removes it, and `is_present` is the list-back that makes `confirm_absent`
/// meaningful. Delete calls are recorded so we can prove the reaper actually
/// issued the transport delete (not a spurious salvage discharge).
#[derive(Clone, Default)]
struct FakeBranchControl {
    branches: Arc<Mutex<Vec<BranchListEntry>>>,
    deletes: Arc<Mutex<Vec<String>>>,
}

impl FakeBranchControl {
    fn new(branches: Vec<BranchListEntry>) -> Self {
        Self {
            branches: Arc::new(Mutex::new(branches)),
            deletes: Arc::new(Mutex::new(Vec::new())),
        }
    }
    fn present_ids(&self) -> Vec<String> {
        self.branches.lock().unwrap().iter().map(|b| b.id.clone()).collect()
    }
    fn deletes(&self) -> Vec<String> {
        self.deletes.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl BranchControl for FakeBranchControl {
    async fn list(&self) -> ah_fs_snapshots::Result<Vec<BranchListEntry>> {
        Ok(self.branches.lock().unwrap().clone())
    }
    async fn delete(&self, id: &str) -> ah_fs_snapshots::Result<()> {
        self.deletes.lock().unwrap().push(id.to_string());
        self.branches.lock().unwrap().retain(|b| b.id != id);
        Ok(())
    }
}

fn branch_entry(id: &str, owner: &str) -> BranchListEntry {
    BranchListEntry {
        id: id.to_string(),
        owner: Some(owner.to_string()),
    }
}

/// Provision a running, intent-backed branch exactly the way `ah branch create`
/// does (R1 commit-before-allocate, then R2 identity write-back) against a real
/// ledger. Returns the intent id.
async fn provision_running_branch(
    store: &ResourceIntentStore,
    owner: &str,
    real_branch_id: &str,
) -> String {
    // R1: commit the ownership root + the intent BEFORE the identity is known.
    store.ensure_branch(owner).await.expect("ensure branch");
    let plan = intent_plan(owner);
    let intent = store.commit_intent(&plan).await.expect("commit intent");
    assert_eq!(
        intent.state,
        ResourceIntentState::Creating,
        "R1: the intent must be durably `creating` before an identity exists"
    );
    assert!(
        intent.resource_identity.is_none(),
        "R1: no identity is recorded at commit time"
    );
    // R2: the substrate allocation succeeded — write back the concrete handle.
    let running = store
        .record_identity(&intent.id, real_branch_id)
        .await
        .expect("record identity");
    assert_eq!(running.state, ResourceIntentState::Running);
    intent.id
}

/// While a branch exists its cleanup intent is live and pre-terminal, and the
/// obligation is provably recorded BEFORE the branch's side effects are
/// observable (record-before-allocate, R1). Runs against a real ledger.
#[tokio::test]
async fn e2e_branch_obligation_present_before_cleanup() {
    let db = Database::open_in_memory().await.expect("open db");
    let store = ResourceIntentStore::new(db.pool());
    let provider = branch_ledger_provider();

    // N=3 branches from one workspace, each with its OWN intent row.
    let owners = ["branch-o1", "branch-o2", "branch-o3"];
    let mut intent_ids = Vec::new();
    for (i, owner) in owners.iter().enumerate() {
        // R1 ordering, made explicit: the intent is durably `creating` the moment
        // it is committed — BEFORE any identity (i.e. before the substrate is
        // allocated and therefore before any side effect could be observable).
        store.ensure_branch(owner).await.expect("ensure branch");
        let committed = store.commit_intent(&intent_plan(owner)).await.expect("commit");
        assert_eq!(committed.state, ResourceIntentState::Creating);
        // The obligation is queryable in the ledger's active working set with no
        // identity yet — proof it precedes the branch's observable existence.
        let active_before = store.list_active(provider).await.expect("list_active");
        assert!(
            active_before
                .iter()
                .any(|x| x.id == committed.id && x.resource_identity.is_none()),
            "obligation must be recorded (identity-less) BEFORE the branch is observable"
        );
        // R2: now the allocation completes and the identity is written back.
        let running = store
            .record_identity(&committed.id, &format!("br-real-{i}"))
            .await
            .expect("record identity");
        assert_eq!(running.state, ResourceIntentState::Running);
        intent_ids.push(committed.id);
    }

    // Each branch gets its OWN intent row (multi-branch fixture, ledger side).
    let active = store.list_active(provider).await.expect("list_active");
    assert_eq!(active.len(), owners.len(), "one live intent row per branch");
    for owner in owners {
        let rows = store.list_for_branch(owner).await.expect("list_for_branch");
        assert_eq!(rows.len(), 1, "branch {owner} owns exactly one intent");
        // Live AND pre-terminal WHILE the branch exists.
        assert!(
            matches!(
                rows[0].state,
                ResourceIntentState::Creating | ResourceIntentState::Running
            ),
            "branch {owner}'s obligation must be live + pre-terminal while it exists, got {:?}",
            rows[0].state
        );
        assert!(
            !matches!(
                rows[0].state,
                ResourceIntentState::Terminating | ResourceIntentState::Terminated
            ),
            "the obligation must NOT be terminal while the branch is alive"
        );
    }

    eprintln!(
        "[m14] rung 2 OK: every branch carries a live, pre-terminal, record-before-allocate obligation."
    );
}

// ===========================================================================
// Rung 3: cleanup discharges every obligation; zero residue
// ===========================================================================

/// After deleting all branches every M13 intent reaches `confirmed_gone`, the
/// substrate (control-transport inventory) shows no leftover branches, and the
/// M5/M6 cleanup-candidate collector reports zero residue.
///
/// Exercises BOTH discharge paths:
///   - a clean `ah branch delete` (mark_terminating → transport delete →
///     list-back confirms gone → `terminated`), and
///   - a crashed-delete orphan (terminating, still listed, no identity) that the
///     SHARED reconciler/reaper discharges by owning-branch id (M16) — proving
///     no branch survives a crash between delete and confirm.
#[tokio::test]
async fn e2e_branch_cleanup_discharges_obligation_no_residue() {
    let db = Database::open_in_memory().await.expect("open db");
    let store = ResourceIntentStore::new(db.pool());
    let provider = branch_ledger_provider();
    let dep = "dep-m14-cleanup";

    // --- Provision N=3 running, intent-backed branches. ---
    let owners = [
        ("branch-c1", "br-c1-real"),
        ("branch-c2", "br-c2-real"),
        ("branch-c3", "br-c3-real"),
    ];
    let mut intents = Vec::new();
    for (owner, bid) in owners {
        intents.push((
            owner,
            bid,
            provision_running_branch(&store, owner, bid).await,
        ));
    }

    // The substrate lists all three live branches.
    let control = FakeBranchControl::new(vec![
        branch_entry("br-c1-real", "branch-c1"),
        branch_entry("br-c2-real", "branch-c2"),
        branch_entry("br-c3-real", "branch-c3"),
    ]);
    let providers: Vec<Box<dyn ResourceProvider>> = vec![Box::new(
        AgentHarborFsBranchProvider::new(Arc::new(control.clone())),
    )];

    // --- Obligation-before-cleanup snapshot: while everything is live + running,
    //     the cleanup collector surfaces NOTHING to reap (branches are fresh,
    //     matched, and pre-terminal). ---
    let cfg = CleanupConfig::new(dep);
    let candidates_live =
        collect_cleanup_candidates(db.pool(), &providers, &cfg, SystemTime::now())
            .await
            .expect("collect (live)");
    assert!(
        candidates_live.is_empty(),
        "no cleanup candidates while the branches are live + intent-backed, got: {candidates_live:?}"
    );

    // Now inject a fourth branch that simulates a delete which CRASHED after
    // mark_terminating but before the transport delete completed (still listed,
    // intent terminating, no recorded identity). This is a genuine reclaimable
    // leak — the shared reaper must discharge it below.
    let crashed_owner = "branch-c4";
    let crashed_bid = "br-c4-real";
    store.ensure_branch(crashed_owner).await.expect("ensure");
    let crashed = store.commit_intent(&intent_plan(crashed_owner)).await.expect("commit");
    store.mark_terminating(&crashed.id).await.expect("mark terminating");
    control.branches.lock().unwrap().push(branch_entry(crashed_bid, crashed_owner));

    // --- Clean deletes: mirror `ah branch delete`'s confirm-before-terminal. ---
    for (_owner, bid, intent_id) in &intents {
        store.mark_terminating(intent_id).await.expect("mark terminating");
        control.delete(bid).await.expect("transport delete");
        // List-back: only an inventory that no longer shows the branch confirms
        // it gone (the delete call returning is not evidence).
        let gone = !control.is_present(bid).await.expect("is_present");
        assert!(gone, "branch {bid} must be confirmed gone by the list-back");
        store.mark_terminated(intent_id, true).await.expect("mark terminated");
    }

    // --- Crashed-delete orphan: the SHARED reaper discharges it by owning-branch
    //     id over the transport (no branch-specific path). ---
    let reconciler = Reconciler::new(ReconcileConfig::new(dep));
    let report = reconciler
        .reconcile_once(db.pool(), &providers, SystemTime::now())
        .await
        .expect("reconcile");
    let pr = &report.providers[0];
    assert_eq!(
        pr.reaped.len(),
        1,
        "the crashed-delete orphan is reaped by the shared loop"
    );
    assert!(
        pr.reaped[0].confirmed_gone,
        "reaped via a real confirm-gone list-back"
    );
    assert!(
        control.deletes().contains(&crashed_bid.to_string()),
        "the reaper issued the transport delete for the crashed orphan"
    );

    // --- Zero residue on the substrate. ---
    assert!(
        control.present_ids().is_empty(),
        "no branch may survive on the substrate after cleanup, got: {:?}",
        control.present_ids()
    );

    // --- Every obligation reached `confirmed_gone` (terminated). ---
    for (owner, _bid, intent_id) in &intents {
        let done = store.get(intent_id).await.expect("get").expect("present");
        assert_eq!(
            done.state,
            ResourceIntentState::Terminated,
            "branch {owner}'s obligation must be discharged (terminated)"
        );
    }
    let crashed_done = store.get(&crashed.id).await.expect("get").expect("present");
    assert_eq!(
        crashed_done.state,
        ResourceIntentState::Terminated,
        "the crashed-delete orphan's obligation must be discharged too"
    );
    assert!(
        store.list_active(provider).await.expect("list_active").is_empty(),
        "no active (non-terminal) obligations may remain after cleanup"
    );

    // --- M5/M6 leak-scan: zero residue reported afterward. ---
    let residue = collect_cleanup_candidates(db.pool(), &providers, &cfg, SystemTime::now())
        .await
        .expect("collect (post-cleanup)");
    assert!(
        residue.is_empty(),
        "the M5/M6 cleanup-candidate collector must report ZERO residue, got: {residue:?}"
    );

    eprintln!(
        "[m14] rung 3 OK: {} branches deleted (incl. 1 crashed-delete orphan reaped by owning-branch id); \
         substrate empty; all obligations confirmed_gone; leak-scan clean.",
        owners.len() + 1
    );
}

// ===========================================================================
// Rung 4: branch stacks with sandbox + agent (real AgentHarborFS)
// ===========================================================================

/// A real AgentHarborFS branch composes with `ah sandbox`: the sandbox is
/// launched inside the branch view (it auto-detects `AH_BRANCH_ID` and
/// `AH_BRANCH_EXEC_PATH` with NO explicit `--branch`), runs the agent GENUINELY
/// inside the branch (its cwd is the branch view), and the agent's write lands in
/// the branch view — ABSENT on the host filesystem.
///
/// Detect-and-skips (logged) where no AgentHarborFS filesystem is mounted.
#[test]
fn e2e_branch_stacks_with_sandbox_and_agent() {
    let Some(mount) = detect_agentharborfs_mount() else {
        eprintln!(
            "[m14] SKIP e2e_branch_stacks_with_sandbox_and_agent: no AgentHarborFS filesystem mounted \
             on this host — the branch+sandbox stacking proof needs a live AgentHarborFS provider."
        );
        return;
    };

    // Keep the AgentHarborFS source view under the selected mount so FUSE control
    // discovery and the branch view operate on the same filesystem instance.
    let repo = create_temp_git_repo_in(Some(&mount));
    let repo_path = repo.path().to_path_buf();
    let home = TempDir::new().expect("home");
    // Serialize shared-mount rungs so create/list/delete is atomic w.r.t. the
    // sibling rung. Declared before `reaper` so the reaper's Drop cleanup runs
    // while this lock is still held. Recover from poison so one rung's panic
    // doesn't spuriously fail the other.
    let _mount_guard = MOUNT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let reaper = BranchReaper::new(mount.clone(), home.path().to_path_buf());

    // A real AgentHarborFS branch (the isolated view a prior `ah branch create` / `ah
    // agent branch enter` would have prepared).
    let branch = create_agentharborfs_branch(&repo_path, home.path(), &mount);
    reaper.track(&branch.internal_id);

    // Launch `ah sandbox` inside the branch: the branch env a real `ah
    // branch create --exec` exports (AH_BRANCH_ID + AH_BRANCH_EXEC_PATH, and
    // the working copy's AH_BRANCH_EXEC_INODE fingerprint, without which a
    // branch at its provider path cannot be confirmed and is refused) is
    // auto-detected by the sandbox (NO explicit --branch flag), which then runs
    // the agent DIRECTLY in the branch view.
    #[cfg(unix)]
    let exec_inode = {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(&branch.exec_path).expect("stat the branch view");
        format!("{}:{}", meta.dev(), meta.ino())
    };
    #[cfg(not(unix))]
    let exec_inode = String::new();
    let sandbox = ah()
        .args(["sandbox"])
        .arg("--")
        .arg("bash")
        .arg("-c")
        .arg("printf sandbox-agent > sandbox_agent_output.txt; echo PWD=$PWD; echo BRANCH=$AH_BRANCH_ID")
        .env("HOME", home.path())
        .env("AH_HOME", home.path())
        .env("AGENTHARBORFS_FSKIT_MOUNT_POINT", &mount)
        .env("AH_BRANCH_ID", &branch.branch_id)
        .env("AH_BRANCH_EXEC_PATH", &branch.exec_path)
        .env("AH_BRANCH_EXEC_INODE", &exec_inode)
        .current_dir(&branch.exec_path)
        .reliable_output()
        .expect("spawn ah sandbox");
    assert!(
        sandbox.status.success(),
        "ah sandbox (in-branch) failed:\nstdout:{}\nstderr:{}",
        String::from_utf8_lossy(&sandbox.stdout),
        String::from_utf8_lossy(&sandbox.stderr)
    );
    let so = String::from_utf8_lossy(&sandbox.stdout);

    // The sandbox reused the injected AH_BRANCH_ID (no explicit --branch).
    assert!(
        so.contains(&format!("BRANCH={}", branch.branch_id)),
        "the sandbox must reuse the injected AH_BRANCH_ID (no explicit --branch), got: {so}"
    );
    // The agent genuinely ran INSIDE the branch view (its cwd is the branch view).
    let want_pwd = std::fs::canonicalize(&branch.exec_path).unwrap();
    let ran_in_branch = so.lines().any(|l| {
        l.strip_prefix("PWD=")
            .and_then(|p| std::fs::canonicalize(p).ok())
            .map(|p| p == want_pwd)
            .unwrap_or(false)
    });
    assert!(
        ran_in_branch,
        "the sandboxed agent must run INSIDE the branch view {}, got: {so}",
        branch.exec_path.display()
    );
    // The agent's write landed in the branch view and is ABSENT on the host.
    assert!(
        branch.exec_path.join("sandbox_agent_output.txt").exists(),
        "the sandboxed agent's write must land in the branch view"
    );
    assert!(
        !repo_path.join("sandbox_agent_output.txt").exists(),
        "the sandboxed agent's write must NOT leak to the host workspace"
    );

    eprintln!(
        "[m14] rung 4 OK (REAL AgentHarborFS @ {}): branch + `ah sandbox` + agent stacked — the \
         sandbox auto-detected AH_BRANCH_ID, ran the agent INSIDE the branch view, write \
         host-isolated.",
        mount.display()
    );

    assert!(
        reaper.delete(&branch.internal_id),
        "the branch must be confirmed gone after cleanup"
    );
    reaper.assert_clean();
}

// ===========================================================================
// Rung 5: [branch] pre/post-create hooks run + consent gate
// ===========================================================================

/// A git-worktree branch: the JSON contract plus the parsed `exec_path` — used by
/// the provider-agnostic `[branch]`-hook rung, which does not need the AgentHarborFS
/// substrate (it exercises the host-side hook + consent machinery).
struct CreatedBranch {
    json: serde_json::Value,
    exec_path: PathBuf,
}

impl CreatedBranch {
    fn cleanup_token(&self) -> Option<String> {
        self.json.get("cleanup_token").and_then(|v| v.as_str()).map(str::to_string)
    }
}

/// Tear a git-worktree branch down via the retained `ah agent workspace cleanup`
/// counterpart.
fn cleanup_git_branch(branch: &CreatedBranch, home: &Path) {
    let (Some(token), Some(exec_path)) = (
        branch.cleanup_token(),
        branch.exec_path.to_str().map(str::to_string),
    ) else {
        return;
    };
    let _ = ah()
        .args([
            "agent",
            "workspace",
            "cleanup",
            "--cleanup-token",
            &token,
            "--exec-path",
            &exec_path,
        ])
        .env("HOME", home)
        .env("AH_HOME", home)
        .envs(user_profile::user_profile_env(&home.join("profile")))
        .reliable_output();
}

/// With a repo `[branch]` config, pre-create runs on the host BEFORE allocation
/// (a failing pre-create aborts with NO resource/intent) and post-create runs
/// INSIDE the branch AFTER allocation (effect visible only in the branch view);
/// a repo-scope hook is consent-gated (fails closed without consent).
#[test]
fn e2e_branch_pre_post_create_hooks_run_and_gate() {
    let mut log = FailureLog::new("branch-m14", "branch-pre-post-create-hooks-run-and-gate");
    let repo = create_temp_git_repo_in(None);
    let repo_path = repo.path().to_path_buf();
    let home = TempDir::new().expect("home");

    // (a) pre-create runs in the SOURCE workspace (host, before allocation);
    //     post-create runs INSIDE the branch (after allocation).
    let out = ah()
        .args([
            "branch",
            "create",
            "--json",
            "--working-copy",
            "worktree",
            "--fs-snapshots",
            "git",
        ])
        .arg("--cwd")
        .arg(&repo_path)
        .env("HOME", home.path())
        .env("AH_HOME", home.path())
        .envs(user_profile::user_profile_env(&home.path().join("profile")))
        .env("AH_BRANCH_PRE_CREATE", touch_hook("pre_marker.txt"))
        .env("AH_BRANCH_POST_CREATE", touch_hook("post_marker.txt"))
        .current_dir(&repo_path)
        .reliable_output()
        .expect("hooked create");
    log.output("trusted-hooks-create", &out);
    assert!(
        out.status.success(),
        "hooked create failed:\nstderr:{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json = parse_json(&out);
    let exec_path = PathBuf::from(json["exec_path"].as_str().expect("exec_path"));
    assert!(
        repo_path.join("pre_marker.txt").exists(),
        "pre-create must run on the host (source workspace)"
    );
    assert!(
        exec_path.join("post_marker.txt").exists(),
        "post-create must run INSIDE the branch (exec_path)"
    );
    assert!(
        !repo_path.join("post_marker.txt").exists(),
        "post-create effect must be visible ONLY in the branch view, not the host"
    );
    let created = CreatedBranch { json, exec_path };
    cleanup_git_branch(&created, home.path());

    // (b) a failing pre-create aborts with NO worktree/resource allocated.
    let before = git_worktree_count(&repo_path);
    let fail = ah()
        .args([
            "branch",
            "create",
            "--json",
            "--working-copy",
            "worktree",
            "--fs-snapshots",
            "git",
        ])
        .arg("--cwd")
        .arg(&repo_path)
        .env("HOME", home.path())
        .env("AH_HOME", home.path())
        .envs(user_profile::user_profile_env(&home.path().join("profile")))
        .env("AH_BRANCH_PRE_CREATE", "exit 7")
        .current_dir(&repo_path)
        .reliable_output()
        .expect("failing pre-create");
    log.output("failing-pre-create", &fail);
    assert!(
        !fail.status.success(),
        "a failing pre-create must abort create"
    );
    assert!(
        String::from_utf8_lossy(&fail.stdout).trim().is_empty(),
        "no JSON contract on abort"
    );
    assert_eq!(
        git_worktree_count(&repo_path),
        before,
        "a failing pre-create must allocate NO worktree/resource"
    );

    // (c) a repo-scope hook is consent-gated: fails closed without consent.
    let agents_dir = repo_path.join(".agents");
    std::fs::create_dir_all(&agents_dir).expect("mk .agents");
    std::fs::write(
        agents_dir.join("config.toml"),
        format!(
            "[branch]\npost-create = \"{}\"\n",
            touch_hook("repo_hook_marker.txt")
        ),
    )
    .expect("write repo config");

    let denied = ah()
        .args(["--repo"])
        .arg(&repo_path)
        .args([
            "branch",
            "create",
            "--json",
            "--working-copy",
            "worktree",
            "--fs-snapshots",
            "git",
        ])
        .arg("--cwd")
        .arg(&repo_path)
        .env("HOME", home.path())
        .env("AH_HOME", home.path())
        .envs(user_profile::user_profile_env(&home.path().join("profile")))
        .env("AH_DAEMON_DB_PATH", home.path().join("daemon.sqlite"))
        .current_dir(&repo_path)
        .reliable_output()
        .expect("repo hook without consent");
    log.output("repo-hook-denied", &denied);
    assert!(
        !denied.status.success(),
        "an untrusted repo-scope hook must fail closed without consent"
    );
    let denied_err = String::from_utf8_lossy(&denied.stderr);
    assert!(
        denied_err.contains("untrusted") || denied_err.contains("AH_BRANCH_TRUST_REPO_HOOKS"),
        "refusal should explain consent is required, got: {denied_err}"
    );
    assert!(
        !repo_path.join("repo_hook_marker.txt").exists(),
        "a consent-gated repo hook must NOT run without consent"
    );

    // ... and runs once consent is granted.
    let allowed = ah()
        .args(["--repo"])
        .arg(&repo_path)
        .args([
            "branch",
            "create",
            "--json",
            "--working-copy",
            "worktree",
            "--fs-snapshots",
            "git",
        ])
        .arg("--cwd")
        .arg(&repo_path)
        .env("HOME", home.path())
        .env("AH_HOME", home.path())
        .envs(user_profile::user_profile_env(&home.path().join("profile")))
        .env("AH_DAEMON_DB_PATH", home.path().join("daemon.sqlite"))
        .env("AH_BRANCH_TRUST_REPO_HOOKS", "1")
        .current_dir(&repo_path)
        .reliable_output()
        .expect("repo hook with consent");
    log.output("repo-hook-allowed", &allowed);
    assert!(
        allowed.status.success(),
        "consented repo hook create should succeed:\nstderr:{}",
        String::from_utf8_lossy(&allowed.stderr)
    );
    let ajson = parse_json(&allowed);
    let aexec = PathBuf::from(ajson["exec_path"].as_str().expect("exec_path"));
    assert!(
        aexec.join("repo_hook_marker.txt").exists(),
        "the consented repo hook should run inside the branch"
    );
    assert!(
        !repo_path.join("repo_hook_marker.txt").exists(),
        "even a consented hook's effect stays in the branch view, not the host"
    );
    let allowed_branch = CreatedBranch {
        json: ajson,
        exec_path: aexec,
    };
    cleanup_git_branch(&allowed_branch, home.path());
}

fn git_worktree_count(repo: &Path) -> usize {
    let out = Command::new("git")
        .args(["worktree", "list"])
        .current_dir(repo)
        .reliable_output()
        .expect("git worktree list");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.trim().is_empty())
        .count()
}

/// Cross-platform equivalent of `touch <marker>` for use inside a `[branch]`
/// lifecycle hook. On Unix the hook is executed via `sh -c`, on Windows via
/// `cmd /C` — and `touch` isn't a Windows built-in, so Windows takes the
/// `type nul > <marker>` idiom that creates a zero-byte file the same way
/// `touch` does. The marker path is relative to the hook's cwd.
fn touch_hook(marker: &str) -> String {
    if cfg!(windows) {
        format!("type nul > {marker}")
    } else {
        format!("touch {marker}")
    }
}
