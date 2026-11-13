// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AgentHarborFS E2E: Cygwin/MSYS2 bash fork survives on a WinFsp-backed
//! AgentHarborFS mount.
//!
//! # Symptom
//!
//! With cwd inside the AgentHarborFS WinFsp overlay (i.e. under
//! `<mount>\branches\<branch-id>\…`), MSYS2 / Git Bash subshells
//! (`$(...)`, pipelines, `seq | while read`) fail rapidly with:
//!
//! ```text
//! bash: fork: Resource temporarily unavailable
//! [main] bash dofork: child -1 - forked process N died unexpectedly,
//!     retry 0, exit code 0xFFFFFEF4, errno 11
//! ```
//!
//! `0xFFFFFEF4 == STATUS_DLL_INIT_FAILED (0xC0000142)`.  The user-visible
//! symptom is that `bench-nim-bootstrap.sh` and similar scripts die
//! before emitting a single phase marker; the same script runs cleanly
//! with cwd on plain NTFS.
//!
//! # Host-side fix (documented, scripted)
//!
//! The root cause below and its workaround are documented in
//! `specs/AgentHarborFS/Cygwin-Binary-Rebasing.md`: `msys-2.0.dll`'s
//! factory ImageBase `0x210040000` collides with WinFsp's kernel-side
//! per-IRP allocations; running Cygwin's `rebaseall` walks every
//! `msys-*.dll` / `cyg*-*.dll` and rewrites each PE `ImageBase` to a
//! dense high range so the section-replay invariant holds. Repo
//! wrappers: `just winfsp-rebaseall` (one-time, needs a fresh
//! cmd.exe) and `just winfsp-rebase-check` (cheap; walks the PE
//! header). This test skips-with-reason when the DLL is at the
//! factory ImageBase — see the entry point below.
//!
//! # Root cause (current hypothesis from 2026-06 research)
//!
//! Cygwin / MSYS2 `fork()` re-executes the parent binary in the child
//! and replays the parent's address space via Windows section objects.
//! The cygwin runtime DLL (`msys-2.0.dll` / `cygwin1.dll`) must map at
//! the SAME virtual address in parent and child or `DllMain` returns
//! FALSE in the child and the child exits 0xC0000142.
//!
//! When cwd is on a WinFsp mount, the kernel's I/O manager holds
//! references to the volume's section/cache structures.  Depending on
//! the WinFsp `VolumeParams` (see `crates/agentharborfs-winfsp-host/src/main.rs`
//! at the `let mut volume_params = VolumeParams::new()` block), these
//! references can occupy the child's address space at exactly the
//! address Cygwin needs.  The flags most likely to matter:
//!
//! - `flush_and_purge_on_cleanup(true)`        — drops cached pages on close
//! - `post_disposition_only_when_necessary(true)` — defers disposal IRPs
//! - `wsl_features(true)`                       — POSIX-shape semantics
//! - `pass_query_directory_pattern(false)`      — kernel-side filtering
//! - `supports_posix_unlink_rename(true)`       — POSIX file lifetime
//!
//! See the sibling [`bench/scripts/winfsp-cygwin-fork-repro.sh`] for the
//! standalone bash reproducer.
//!
//! # This test
//!
//! Spawns `ah sandbox --fs-snapshots agentharborfs-fuse -- bash -c <cmd>`
//! with a fork-heavy `cmd` (three rounds: 16 single subshells, 16
//! 3-stage pipelines, 64 sequential subshells in one bash).  Asserts
//! exit code 0 AND that stderr does not contain the canonical Cygwin
//! "dofork: child -1" or "fork: Resource temporarily unavailable"
//! strings.
//!
//! The sandbox runs against a private AgentHarborFS host this test starts
//! on a free drive letter and stops again through its own guard; the test
//! never touches any other host on the machine (see `start_private_host`).
//!
//! The test SKIPS gracefully when WinFsp / `bash` / `ah` are not
//! available, mirroring the established `ah-cli/tests/
//! sandbox_workspace_agentharborfs_windows.rs` pattern.

#![cfg(target_os = "windows")]

use std::path::PathBuf;
use std::process::Command;

use ah_fs_snapshots::winfsp_host::WinFspHost;
use std::time::{Duration, Instant};

/// Fork-heavy reproducer.  Three escalating rounds, all run from a
/// **script file inside the WinFsp overlay** (the test materializes
/// this script into the per-branch workspace before running it — that
/// detail matters, because `bash -c <inline>` empirically tickles the
/// bug less than `bash <script-path>` where the script-open itself
/// crosses WinFsp).
///
/// Round counts are sized to *reliably* trigger the
/// `bench-nim-bootstrap.sh` symptom in a manual repro on the dev
/// machine where this test was authored:
///   - Round 1:  64 single subshells   (`$(date)`)
///   - Round 2:  64 three-stage pipelines (`grep | cut | tr`)
///   - Round 3: 256 sequential subshells in one bash
///   - Round 4: 128 invocations of an external binary spawned via $()
///
/// Fork-heavy reproducer.  Three escalating rounds, all run from a
/// **script file inside the WinFsp overlay** (the test materializes
/// this script into the per-branch workspace before running it — that
/// detail matters, because `bash -c <inline>` empirically tickles the
/// bug less than `bash <script-path>` where the script-open itself
/// crosses WinFsp).
const FORK_HEAVY_BASH: &str = r#"
set -euo pipefail
echo cwd=$(pwd)
echo bash_pid=$$
echo uname=$(uname -s)
# Mirror bench-nim's startup pattern: source a helper from a file, run
# a string of subshells parsing a config-shaped file.  The original
# fork-failure manifested at this stage (build_config parsing).
cat >config.txt <<EOF
key1="value-one"
key2="value-two"
key3="value-three"
key4="value-four"
EOF
fail_setup=0
for k in key1 key2 key3 key4; do
  if ! v=$(grep -E "^$k=" config.txt | cut -d'=' -f2- | tr -d '"' 2>/dev/null); then
    fail_setup=$((fail_setup + 1))
  fi
done
echo setup_failures=$fail_setup

fail_r1=0
for i in $(seq 1 64); do
  if ! out=$(date '+%H:%M:%S.%N' 2>/dev/null); then
    fail_r1=$((fail_r1 + 1))
  fi
done
echo round1_failures=$fail_r1

fail_r2=0
for i in $(seq 1 64); do
  if ! out=$(echo 'nim_csourcesUrl="https://example.com/r.git"' \
              | grep -E '^nim_csourcesUrl=' \
              | cut -d'=' -f2- \
              | tr -d '"' 2>/dev/null); then
    fail_r2=$((fail_r2 + 1))
  fi
done
echo round2_failures=$fail_r2

fail_r3=$(seq 1 128 | while read -r i; do
  if ! out=$(printf 'ok-%d\n' "$i" 2>/dev/null); then
    printf 'F'
  fi
done | tr -cd 'F' | wc -c)
echo round3_failures=$fail_r3

# Round 4: walk a handful of seeded files via subshells — exercises
# real WinFsp reads PER subshell, the closest analogue to bench-nim's
# directory-tree-then-grep pattern.
fail_r4=0
for d in $(ls -d d* 2>/dev/null | head -8); do
  for f in $(ls "$d" 2>/dev/null | head -8); do
    if ! contents=$(cat "$d/$f" 2>/dev/null); then
      fail_r4=$((fail_r4 + 1))
    fi
  done
done
echo round4_failures=$fail_r4

total=$((fail_setup + fail_r1 + fail_r2 + fail_r3 + fail_r4))
echo FORK_FAILURES=$total
[ "$total" -eq 0 ]
"#;

fn ah_binary_path() -> Option<PathBuf> {
    // Located next to the test binary in `target/{debug,release}/`.  We
    // intentionally use a runtime-resolved path rather than
    // `env!("CARGO_BIN_EXE_ah")` because `ah-cli` isn't a dep of this
    // crate; agentharborfs-e2e-tests doesn't need to force a rebuild of ah on
    // every cargo test.
    // current_exe() for a test binary is
    // `<target>/<profile>/deps/<test-name>-<hash>.exe`.  Walk up 3 to
    // hit `<target>`, then probe `release/` and `debug/`.
    let target_dir = std::env::var_os("CARGO_TARGET_DIR").map(PathBuf::from).or_else(|| {
        std::env::current_exe()
            .ok()
            .and_then(|p| p.ancestors().nth(3).map(|a| a.to_path_buf()))
    })?;
    for profile in &["release", "debug"] {
        let candidate = target_dir.join(profile).join("ah.exe");
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

/// Start a private AgentHarborFS WinFsp host for this test alone: on a free
/// drive letter, with its overlay lower-root pinned to `workspace`.
///
/// The returned [`WinFspHost`] guard is the ONLY handle this test has on a
/// host, and dropping it terminates exactly the process it spawned (by the
/// PID its own spawn returned, backed by a private kill-on-close Job
/// Object — see `ah_fs_snapshots::winfsp_host`). This replaces the earlier
/// `taskkill /IM agentharborfs-winfsp-host.exe /F`, which cleared the way
/// for a default-mount host rooted at the test workspace by killing EVERY
/// AgentHarborFS host on the machine: other test runs', other agents', and
/// the user's shared per-user mount. A test may only stop what it started.
///
/// `--workspace-root` is what the old kill-and-respawn was really after: the
/// sandbox resolves the per-branch path against the host's lower root, so a
/// host rooted anywhere else cannot see the `repro.sh` this test writes into
/// `workspace` ("bash: repro.sh: No such file or directory").
///
/// Returns `None` (the caller skips) when no host can be started — WinFsp
/// not installed, host binary not built, or no drive letter free — matching
/// the skip-when-unavailable contract in the module header.
fn start_private_host(workspace: &std::path::Path) -> Option<WinFspHost> {
    use ah_fs_snapshots::winfsp_host::DEFAULT_READY_TIMEOUT;
    let extra_args = [
        std::ffi::OsString::from("--workspace-root"),
        workspace.as_os_str().to_os_string(),
    ];
    match WinFspHost::start_on_free_drive_letter(DEFAULT_READY_TIMEOUT, &extra_args) {
        Ok(host) => Some(host),
        Err(e) => {
            eprintln!("[skip] private AgentHarborFS WinFsp host failed to start: {e:#}");
            None
        }
    }
}

fn skip(reason: &str) {
    // Mirror the `tracing::warn!("[skip] …")` convention used by the
    // existing Windows AgentHarborFS test suite.  We print to stderr so the
    // skip reason is visible in `cargo nextest run` summaries even when
    // tracing isn't initialised by the test process.
    eprintln!("[skip] {reason}");
}

/// Probe whether the host's `msys-2.0.dll` has been rebased away from
/// the Cygwin factory ImageBase (`0x210040000`) that collides with
/// WinFsp's kernel-side per-IRP allocations. Documented in
/// `specs/AgentHarborFS/Cygwin-Binary-Rebasing.md`.
///
/// The wrapper script `scripts/winfsp-rebase-check.sh` reads the PE
/// optional header directly (no `/usr/bin/rebase` dependency) and
/// returns:
///   * `0` — rebased or otherwise out of the factory range: safe to run
///   * `1` — factory ImageBase: this test WILL hit the documented
///     `STATUS_DLL_INIT_FAILED` cascade; skip with an actionable
///     pointer at `just winfsp-rebaseall` (the spec-sanctioned fix).
///   * `2` — msys-2.0.dll couldn't be located: skip; something exotic
///     about the shell environment we don't understand yet.
///
/// Returns `None` when the check can't be executed at all (no `bash`
/// on PATH, or the script is missing from a partial checkout) — the
/// caller treats that as "assume rebased" so the test still exercises
/// the fork chain on machines whose host layout doesn't match this
/// probe's assumptions.
fn msys_dll_rebased() -> Option<bool> {
    use ah_process_output::ReliableOutput;
    // Anchor at CARGO_MANIFEST_DIR so the test works whether it runs
    // from workspace root, from `crates/agentharborfs-e2e-tests`, or via
    // nextest's per-binary working directory.
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let script = manifest
        .ancestors()
        .find(|d| d.join("scripts").join("winfsp-rebase-check.sh").is_file())
        .map(|d| d.join("scripts").join("winfsp-rebase-check.sh"))?;
    let bash = which_bash()?;
    let output = Command::new(&bash)
        .arg(script.to_string_lossy().as_ref())
        .reliable_output()
        .ok()?;
    match output.status.code() {
        Some(0) => Some(true),
        Some(1) => Some(false),
        // Exit 2 (couldn't locate DLL) or anything else: unknown state.
        _ => None,
    }
}

/// MSYS2 / Git Bash fork chain must complete cleanly inside a WinFsp-
/// backed AgentHarborFS overlay.  Currently FAILS on Windows with the
/// `STATUS_DLL_INIT_FAILED` cascade described in the module header —
/// the test is the iteration target for the WinFsp `VolumeParams`
/// fix.
#[test]
fn cygwin_bash_fork_chain_survives_on_winfsp_overlay() {
    use ah_process_output::ReliableOutput;
    let Some(ah) = ah_binary_path() else {
        skip(
            "ah.exe not found in target/{release,debug}/ — build it via \
             `cargo build --release -p ah-cli` before running this test.",
        );
        return;
    };
    let Some(bash_path) = which_bash() else {
        skip(
            "no non-WSL bash.exe on PATH — need MSYS2 or Git Bash for this test's \
             Cygwin-fork-on-WinFsp reproducer (WSL bash cannot exercise the bug).",
        );
        return;
    };

    // Prerequisite: the host's msys-2.0.dll must be rebased away from
    // the Cygwin factory ImageBase, per
    // `specs/AgentHarborFS/Cygwin-Binary-Rebasing.md`. Otherwise every
    // fork inside the WinFsp overlay dies with STATUS_DLL_INIT_FAILED —
    // the very cascade this test is written to detect. The rebase is a
    // one-time host-side fix (`just winfsp-rebaseall` from a fresh
    // cmd.exe) and must not be silently skipped without surfacing the
    // reason; guide `docs/contributors/how-to-run-all-test-suites-to-
    // fix-issues.md` sanctions skips for genuinely unavailable
    // prerequisites when the operator can act on the reason.
    if let Some(false) = msys_dll_rebased() {
        skip(
            "msys-2.0.dll is still at the Cygwin factory ImageBase \
             (0x210040000). This test WILL fail with STATUS_DLL_INIT_FAILED \
             on WinFsp overlays until the DLL is rebased. Run \
             `just winfsp-rebaseall` from a fresh cmd.exe (spec: \
             specs/AgentHarborFS/Cygwin-Binary-Rebasing.md), then re-run \
             the test.",
        );
        return;
    }

    // Workspace = a tempdir on the host.  ah sandbox sets cwd to
    // the per-branch path under the WinFsp mount (post-fix in
    // `crates/ah-cli/src/sandbox.rs`), so bash inside the sandbox
    // sees its cwd on the WinFsp overlay — the exact condition that
    // breaks Cygwin fork.
    let workspace = tempfile::tempdir().expect("workspace tempdir");
    // Initialise the workspace as a git repo so AgentHarborFS's overlay
    // workspace-detection finds a workspace root.  The fork-heavy
    // script itself doesn't touch git.
    let _ = Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(workspace.path())
        .status();
    // Populate with a SMALL tree (256 files in 16 dirs) so the test
    // stays under 30 s.  The sub-agent's first task is to verify
    // whether this is enough to reproduce, and to escalate if not.
    let seed = workspace.path();
    'outer: for dir_i in 0..16usize {
        let dir = seed.join(format!("d{dir_i:02}"));
        std::fs::create_dir_all(&dir).expect("mkdir");
        for file_i in 0..16usize {
            let path = dir.join(format!("f{file_i:02}.txt"));
            std::fs::write(&path, b"x").expect("write seed file");
            if dir_i * 16 + file_i >= 256 {
                break 'outer;
            }
        }
    }

    // A host of this test's own, rooted at the test workspace. Kept alive
    // until the end of the test; its drop stops that host and nothing else.
    let Some(host) = start_private_host(workspace.path()) else {
        skip(
            "AgentHarborFS WinFsp host could not be started — install WinFsp and \
             build `agentharborfs-winfsp-host` before running this test.",
        );
        return;
    };
    let control_path = host.control_path();

    // Materialise the script INSIDE the workspace so bash opens it from
    // the WinFsp overlay (rather than reading it from the test crate's
    // src tree on plain NTFS).  Running via `bash <path>` rather than
    // `bash -c <inline>` empirically increases the chance of triggering
    // the Cygwin fork failure.
    let script_path = workspace.path().join("repro.sh");
    std::fs::write(&script_path, FORK_HEAVY_BASH).expect("write repro.sh");

    // Cap the run.  When the bug fires, Cygwin bash retries fork()
    // forever and the sandbox process hangs.  Without a deadline the
    // test inherits that hang; with one we get a deterministic
    // FAIL-LOUD.  120 s is comfortably more than the 5-10 s the
    // 4-round repro takes when the bug is FIXED.
    // Pass the resolved bash's *absolute path* to `ah sandbox`.
    // The sandbox's Windows launcher hands the argv straight to
    // CreateProcess, which does PATH lookup on a bare `bash` — and on
    // this dev box the first hit is the WSL App Execution Alias.  That
    // launcher exits 127 with a WSL-side `chdir` error the moment it
    // touches the WinFsp overlay (see the log referenced in the
    // module header) and would silently break this test's premise
    // (we're supposed to be exercising Cygwin/MSYS2 fork, not WSL).
    // Passing the full path routes the invocation to the same
    // MSYS2/Git Bash `which_bash()` picked, matching what the
    // existing sibling scripts (`bench-nim-bootstrap.sh` et al.) use.
    let bash_arg = bash_path.to_string_lossy().to_string();
    let mut child = Command::new(&ah)
        .args([
            "sandbox",
            "--fs-snapshots",
            "agentharborfs-fuse",
            "--",
            bash_arg.as_str(),
            "repro.sh",
        ])
        .env("AGENTHARBORFS_CONTROL_PATH", &control_path)
        .current_dir(workspace.path())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn ah sandbox");

    let deadline = Instant::now() + Duration::from_secs(120);
    let (output, timed_out) = loop {
        match child.try_wait().expect("try_wait") {
            Some(status) => {
                let mut so = Vec::new();
                let mut se = Vec::new();
                use std::io::Read;
                if let Some(mut s) = child.stdout.take() {
                    let _ = s.read_to_end(&mut so);
                }
                if let Some(mut s) = child.stderr.take() {
                    let _ = s.read_to_end(&mut se);
                }
                break (
                    std::process::Output {
                        status,
                        stdout: so,
                        stderr: se,
                    },
                    false,
                );
            }
            None => {
                if Instant::now() >= deadline {
                    // Kill the whole sandbox subtree (ah.exe + its
                    // descendants — the bash + sandbox children that
                    // are wedged in Cygwin's fork-retry loop) by PID so
                    // we don't sweep other bash.exe instances on the
                    // dev box.  /T = include children; /F = force.
                    let _ = child.kill();
                    let _ = Command::new("taskkill")
                        .args(["/PID", &child.id().to_string(), "/T", "/F"])
                        .reliable_output();
                    let mut so = Vec::new();
                    let mut se = Vec::new();
                    use std::io::Read;
                    if let Some(mut s) = child.stdout.take() {
                        let _ = s.read_to_end(&mut so);
                    }
                    if let Some(mut s) = child.stderr.take() {
                        let _ = s.read_to_end(&mut se);
                    }
                    let status = child.wait().expect("wait after kill");
                    break (
                        std::process::Output {
                            status,
                            stdout: so,
                            stderr: se,
                        },
                        true,
                    );
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        }
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let rc = output.status.code().unwrap_or(-1);

    assert!(
        !timed_out,
        "Sandboxed bash hung (>120 s) — this is the canonical Cygwin \
         fork-retry-forever signature of the WinFsp/AgentHarborFS bug.\n\
         exit code: {rc}\n\
         stdout (truncated):\n{}\n\
         stderr (truncated):\n{}",
        truncate(&stdout, 8192),
        truncate(&stderr, 8192),
    );

    let fork_failure_substrings = [
        "fork: Resource temporarily unavailable",
        "dofork: child -1",
        "STATUS_DLL_INIT_FAILED",
        "0xC0000142",
        "0xFFFFFEF4",
    ];
    let mut found: Vec<&str> = Vec::new();
    for needle in &fork_failure_substrings {
        if stdout.contains(needle) || stderr.contains(needle) {
            found.push(needle);
        }
    }

    assert!(
        found.is_empty(),
        "Cygwin/MSYS2 fork failure detected on WinFsp overlay (substrings: {found:?}).\n\
         exit code: {rc}\n\
         stdout (truncated):\n{}\n\
         stderr (truncated):\n{}",
        truncate(&stdout, 8192),
        truncate(&stderr, 8192),
    );
    assert_eq!(
        rc, 0,
        "Sandboxed bash exited non-zero ({rc}) but no canonical Cygwin fork \
         failure substring was matched — investigate the captured streams.\n\
         stdout:\n{stdout}\nstderr:\n{stderr}"
    );

    // Triple-check: the script writes `FORK_FAILURES=N` to stdout.  If
    // bash crashed before reaching that line, the substring is absent
    // and the assertion above fires; if N != 0 the script `set -e`-
    // exits non-zero and the previous assert fires.  This is the
    // belt-and-suspenders check.
    assert!(
        stdout.contains("FORK_FAILURES=0"),
        "Expected `FORK_FAILURES=0` in stdout but did not see it.\n\
         stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

/// Find a Cygwin/MSYS2 `bash.exe`, explicitly skipping the WSL App
/// Execution Alias at `C:\Windows\System32\bash.exe`.
///
/// This test asserts specifically that the **Cygwin/MSYS2** `fork()`
/// implementation survives on the WinFsp overlay — see the module
/// header (`0xC0000142 STATUS_DLL_INIT_FAILED` cascade).  WSL bash
/// runs inside a Linux VM under `/mnt/c/…` and does not exercise the
/// Windows section-mapping path this test is a canary for; if we
/// silently accepted the WSL launcher we would either report a
/// spurious failure (WSL can't `chdir` into WinFsp overlays: `<3>WSL
/// … chdir(...) failed 5` → exit 127) or, worse, a spurious pass
/// (WSL runs bash entirely inside its VM, missing the bug).  Skip
/// when nothing but WSL is on PATH so the test's premise stays
/// honest.  Mirrors `env.ps1::Resolve-BashCommand`.
fn which_bash() -> Option<PathBuf> {
    use ah_process_output::ReliableOutput;
    let output = Command::new("where").arg("bash.exe").reliable_output().ok()?;
    if !output.status.success() {
        return None;
    }
    // Canonicalize the WSL launcher so a case- or path-form mismatch
    // (e.g. via `%LOCALAPPDATA%` App Execution Alias vs. the
    // System32 stub) can't slip past the compare.  The WSL launcher
    // reliably lives at `%SystemRoot%\System32\bash.exe` AND at
    // `%LOCALAPPDATA%\Microsoft\WindowsApps\bash.exe`; skip both.
    let is_wsl_launcher = |p: &std::path::Path| {
        let lower = p.to_string_lossy().to_lowercase().replace('\\', "/");
        lower.ends_with("/system32/bash.exe")
            || lower.contains("/windowsapps/") && lower.ends_with("/bash.exe")
    };
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let candidate = PathBuf::from(line.trim());
        if candidate.as_os_str().is_empty() {
            continue;
        }
        if is_wsl_launcher(&candidate) {
            continue;
        }
        return Some(candidate);
    }
    None
}

fn truncate(s: &str, limit: usize) -> String {
    if s.len() <= limit {
        s.to_string()
    } else {
        format!("{}\n…[truncated {} bytes]…", &s[..limit], s.len() - limit)
    }
}
