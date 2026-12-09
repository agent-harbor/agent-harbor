// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **A launcher in a branch view reads and writes the host's Agent Harbor
//! state, never the clone's copy of it.**
//!
//! A ZFS `cow-overlay` branch of a repository in the user's home dataset is
//! presented by binding the clone over the *whole* dataset, so everything under
//! `$HOME` that the view does not carry back is the clone's — a snapshot of the
//! past. On 2026-10-16 every `ah claude --branch <zfs branch>` failed with
//! "no branch on this host": the launch re-ran itself inside the view, resolved
//! `--branch` again from `~/.local/share/agent-harbor/daemon.sqlite`, and found
//! the clone's copy of that database, snapshotted before the branch row was
//! written. The view carried `~/.local/state/agent-harbor` (the CLI's
//! `state.db`) but not the daemon database directory beside it, and the same
//! hole sent the launch's logs, recordings, session reports and detached-run
//! logs into the clone, and `ah branch exec` commands to the stale database.
//!
//! The suites that cover branch views give `ah` an `AH_HOME` outside the
//! cloned dataset, which is exactly why they could not see this: with `AH_HOME`
//! every store moves to one directory the view never covers. This cell keeps
//! the **default layout** — no `AH_HOME`, no XDG overrides, a `$HOME` inside
//! the dataset being cloned — which is the layout of every real user whose home
//! is a ZFS dataset.
//!
//! Decided by effect: each Agent Harbor state directory and the daemon database
//! are compared by `(st_dev, st_ino)` inside and outside the view (a clone has
//! its own device number; a carried bind keeps the host's), a marker the agent
//! writes into the daemon data directory must land on the host, and the clone's
//! copy of the database must be left exactly as it was.

#![cfg(target_os = "linux")]
#![allow(clippy::disallowed_methods)] // tests print diagnostics (repo convention)

use ah_process_output::ReliableOutput;
use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use anyhow::Context as _;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

#[path = "common/host_zfs_isolation.rs"]
mod host_zfs_isolation;

const SUITE: &str = "branch-view-live-ah-state";

/// The Agent Harbor state directories of the default Linux layout, relative to
/// `$HOME`.
const STATE_DIRS: &[&str] = &[
    ".local/share/agent-harbor",
    ".local/state/agent-harbor",
    ".config/agent-harbor",
    ".cache/agent-harbor",
    ".agent-harbor",
];

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

/// The fs-snapshots daemon socket this test process resolves (or was told).
fn daemon_socket() -> PathBuf {
    std::env::var_os("AH_FS_SNAPSHOTS_DAEMON_SOCKET")
        .map(PathBuf::from)
        .unwrap_or_else(ah_domain_types::get_default_socket_path)
}

/// Everything a child `ah` needs to use the default layout under `home`, and
/// nothing of the developer's own Agent Harbor.
struct Layout {
    home: PathBuf,
    runtime: tempfile::TempDir,
    socket: PathBuf,
}

impl Layout {
    fn ah(&self) -> Command {
        ah_in_layout(&self.home, self.runtime.path(), &self.socket)
    }
}

/// [`Layout::ah`] from the layout's parts, for a caller that must own them
/// (the branch deleter outlives any borrow of the [`Layout`]).
fn ah_in_layout(home: &Path, runtime: &Path, socket: &Path) -> Command {
    let mut command = Command::new(ah_bin());
    for variable in [
        "AH_HOME",
        "_AH_TEST_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "AH_CACHE_HOME",
        "AH_DAEMON_DB_PATH",
        "AH_DAEMON_PID_FILE",
        "AH_RECORDINGS_DIR",
        "AH_DETACHED_RUNS_DIR",
        "AH_SESSION_ARTIFACTS_DIR",
        "AH_REMOTE_SERVER",
        "AH_REST_BASE_URL",
        "AH_API_BASE_URL",
        "AH_BRANCH_ID",
        "AH_BRANCH_PATH",
        "AH_BRANCH_EXEC_PATH",
        "AH_BRANCH_EXEC_INODE",
        "AH_BRANCH_PROVIDER",
        "AH_BRANCH_TASK_ID",
        "AH_SNAPSHOT_PROVIDER",
        "AH_SNAPSHOT_CLEANUP_TOKEN",
        "IN_AGENT_SHELL",
        // The release layout, which is the one that failed: no per-worktree
        // suffix (that one depends on the child's working directory, too).
        "AH_DEV_MODE",
    ] {
        command.env_remove(variable);
    }
    command
        .env("HOME", home)
        // Not the developer's runtime directory: no daemon of theirs is
        // discovered, so nothing here reaches their database.
        .env("XDG_RUNTIME_DIR", runtime)
        .env("AH_FS_SNAPSHOTS_DAEMON_SOCKET", socket)
        .current_dir(home);
    command
}

/// The branch's teardown: deleted with the same layout it was created with
/// when the test ends, however it ends. A delete that fails, or a dataset of
/// the branch's that survives it, fails the test instead of being left on the
/// shared test dataset, where nothing would ever reclaim it
/// (issues/2026-12-06-zfs-test-suites-leave-their-branch-clones-and-snapshots-on-the-shared-test-dataset.org).
///
/// It must be dropped (or finished) before the [`Layout`] and the home: the
/// delete reads the branch from the daemon database under the home and finds
/// its daemon through the layout's runtime directory.
fn branch_teardown(layout: &Layout, log: &FailureLog) -> host_zfs_isolation::ZfsTestBranches {
    let teardown = host_zfs_isolation::ZfsTestBranches::capture(
        "a_launcher_in_a_branch_view_uses_the_live_ah_state_not_the_clones_copy",
    );
    teardown.set_hint(format!("see {}", log.path().display()));
    let (home, runtime, socket) = (
        layout.home.clone(),
        layout.runtime.path().to_path_buf(),
        layout.socket.clone(),
    );
    teardown.set_deleter(move |id: &str| {
        let deleted = ah_in_layout(&home, &runtime, &socket)
            .args(["branch", "delete", id])
            .reliable_output()
            .map_err(|error| format!("cannot run `ah branch delete {id}`: {error}"))?;
        if deleted.status.success() {
            return Ok(());
        }
        Err(format!(
            "`ah branch delete {id}` failed ({})\n--- stdout ---\n{}\n--- stderr ---\n{}",
            deleted.status,
            String::from_utf8_lossy(&deleted.stdout),
            stderr_of(&deleted)
        ))
    });
    teardown
}

struct RemoveOnDrop(PathBuf);

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn identity(path: &Path) -> String {
    match std::fs::metadata(path) {
        Ok(meta) => format!("{}:{}", meta.dev(), meta.ino()),
        Err(error) => format!("missing ({error})"),
    }
}

/// `name -> (len, mtime)` for every file directly in `dir`: what "left exactly
/// as it was" is checked against.
fn fingerprint(dir: &Path) -> BTreeMap<String, (u64, i64, i64)> {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter_map(|entry| {
                    let meta = entry.metadata().ok()?;
                    meta.is_file().then(|| {
                        (
                            entry.file_name().to_string_lossy().into_owned(),
                            (meta.len(), meta.mtime(), meta.mtime_nsec()),
                        )
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The daemon database under `data_dir`, wherever a dev-mode worktree suffix
/// put it.
fn find_daemon_db(data_dir: &Path) -> Option<PathBuf> {
    let direct = data_dir.join("daemon.sqlite");
    if direct.is_file() {
        return Some(direct);
    }
    std::fs::read_dir(data_dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path().join("daemon.sqlite"))
        .find(|path| path.is_file())
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn observations(path: &Path) -> BTreeMap<String, String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

/// The shell lines that report every state directory's identity and the
/// database's as `key=dev:ino`, then write `marker` into the data directory.
fn probe_script(home: &Path, db: &Path, marker: &str) -> String {
    let mut script = String::new();
    for (index, dir) in STATE_DIRS.iter().enumerate() {
        script.push_str(&format!(
            "echo \"dir{index}=$(stat -c %d:%i '{}' 2>&1)\"\n",
            home.join(dir).display()
        ));
    }
    script.push_str(&format!(
        "echo \"db=$(stat -c %d:%i '{}' 2>&1)\"\n\
         echo {marker} > '{}'\n",
        db.display(),
        home.join(STATE_DIRS[0]).join(marker).display()
    ));
    script
}

fn host_identities(home: &Path, db: &Path) -> BTreeMap<String, String> {
    let mut expected: BTreeMap<String, String> = STATE_DIRS
        .iter()
        .enumerate()
        .map(|(index, dir)| (format!("dir{index}"), identity(&home.join(dir))))
        .collect();
    expected.insert("db".to_string(), identity(db));
    expected
}

/// **`ah claude --branch` and `ah branch exec` in a ZFS branch of the home
/// dataset see the host's Agent Harbor state.**
///
/// @tag ah-cli
/// @tag integration
/// @tag zfs
#[test]
#[serial_test::file_serial(zfs_snapshot_lifecycle)]
fn a_launcher_in_a_branch_view_uses_the_live_ah_state_not_the_clones_copy() -> anyhow::Result<()> {
    if which::which("zfs").is_err() {
        ci_skip_tracker::skip!(
            "no ZFS userland on this host (`zfs` is not on PATH), so the ZFS test dataset \
             cannot be provisioned. Runs with OpenZFS, the test dataset provisioned \
             (`just create-test-filesystems`) and the ah-fs-snapshots-daemon running."
        );
    }
    let mut log = FailureLog::new(SUITE, "launcher-live-ah-state");
    let mount = ah_cli::test_config::get_zfs_test_mount_point()
        .context("this cell needs a mounted ZFS test dataset")?;
    let dataset = ah_cli::test_config::zfs::dataset_path();
    ah_cli::test_config::require_zfs_test_delegation(&dataset)?;

    // The repository and the home are siblings in the dataset that is cloned:
    // the home is covered by the view's bind exactly as a real user's is.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let base = mount.join(format!("live_ah_state_{}_{nanos}", std::process::id()));
    let _base_guard = RemoveOnDrop(base.clone());
    let repo = base.join("repo");
    let home = base.join("home");
    std::fs::create_dir_all(&repo)?;
    std::fs::create_dir_all(&home)?;
    for args in [
        &["init", "-q"][..],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "i",
        ],
    ] {
        let status = Command::new("git").args(args).current_dir(&repo).status()?;
        anyhow::ensure!(status.success(), "git {args:?} failed");
    }

    let layout = Layout {
        home: home.clone(),
        runtime: tempfile::Builder::new().prefix("ah-rt-").tempdir()?,
        socket: daemon_socket(),
    };
    // After the layout and the home's guard, so it is dropped before them.
    let teardown = branch_teardown(&layout, &log);

    let created = layout
        .ah()
        .args(["branch", "create", "--json", "--fs-snapshots", "zfs"])
        .args([
            "--working-copy",
            "cow-overlay",
            "--name",
            "live-ah-state",
            "--cwd",
        ])
        .arg(&repo)
        .reliable_output()?;
    log.output("branch create zfs", &created);
    anyhow::ensure!(
        created.status.success(),
        "`ah branch create --fs-snapshots zfs` failed; the ah-fs-snapshots-daemon for the test \
         dataset must be reachable at {} (`just start-ah-fs-snapshots-daemon`, or set \
         AH_FS_SNAPSHOTS_DAEMON_SOCKET):\n{}",
        layout.socket.display(),
        stderr_of(&created)
    );
    let json: serde_json::Value = serde_json::from_slice(&created.stdout)?;
    let branch_id = json["branch_id"].as_str().context("branch_id")?.to_string();
    teardown.register_branch(&branch_id);
    let exec_path = PathBuf::from(json["exec_path"].as_str().context("exec_path")?);
    anyhow::ensure!(
        exec_path.starts_with("/tmp/ah-zfs-clones/"),
        "a cow-overlay ZFS branch is a clone under /tmp/ah-zfs-clones, got {}",
        exec_path.display()
    );
    // The clone's copy of the home: the repository's sibling in the clone.
    let clone_home = exec_path
        .components()
        .collect::<PathBuf>()
        .parent()
        .context("clone repo parent")?
        .join("home");

    let db = find_daemon_db(&home.join(STATE_DIRS[0])).with_context(|| {
        format!(
            "`ah branch create` did not record the branch in a daemon database under {}",
            home.join(STATE_DIRS[0]).display()
        )
    })?;
    let clone_db = clone_home.join(db.strip_prefix(&home)?);
    anyhow::ensure!(
        clone_db.is_file() && identity(&clone_db) != identity(&db),
        "the fixture is meaningless unless the clone holds its own copy of the daemon \
         database: {} ({}) vs host {} ({})",
        clone_db.display(),
        identity(&clone_db),
        db.display(),
        identity(&db)
    );
    let clone_db_dir = clone_db.parent().context("clone db dir")?.to_path_buf();
    let clone_before = fingerprint(&clone_db_dir);

    // 1. The agent launcher: the path that failed.
    let bin = tempfile::TempDir::new()?;
    let observed = bin.path().join("observed.txt");
    let agent = bin.path().join("fake-claude");
    ah_test_process_tree::write_executable(
        &agent,
        format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"--version\" ]; then echo '1.2.3 (Claude Code)'; exit 0; fi\n\
             {{\n{}}} > '{}' 2>&1\n",
            probe_script(&home, &db, "agent-marker"),
            observed.display()
        ),
    )?;
    let launched = layout
        .ah()
        .args([
            "claude",
            "--branch",
            &branch_id,
            "--no-record",
            "--no-sandbox",
        ])
        .args(["--non-interactive", "observe the state you see"])
        .current_dir(&repo)
        .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
        .env("AH_CLAUDE_BINARY", &agent)
        .reliable_output()?;
    // (`current_dir(&repo)` above overrides the layout's: the launch starts in
    // the repository, as a user's does.)
    log.output("ah claude --branch zfs", &launched);
    let seen = observations(&observed);
    anyhow::ensure!(
        launched.status.success(),
        "`ah claude --branch` in a ZFS branch of the home dataset failed (observed {seen:?}). \
         Its re-run inside the view resolves --branch from the daemon database, which must be \
         the host's:\n{}",
        stderr_of(&launched)
    );
    let expected = host_identities(&home, &db);
    assert_eq!(
        seen, expected,
        "inside `ah claude --branch`'s view every Agent Harbor state directory ({STATE_DIRS:?}) \
         and the daemon database must be the host's (by st_dev:st_ino), not the clone's"
    );
    assert!(
        home.join(STATE_DIRS[0]).join("agent-marker").is_file(),
        "a write into the daemon data directory inside the view must land on the host"
    );
    assert!(
        !clone_home.join(STATE_DIRS[0]).join("agent-marker").exists(),
        "a write into the daemon data directory inside the view must not land in the clone"
    );

    // 2. `ah branch exec`: the same view, for a plain command.
    let execed = layout
        .ah()
        .args(["branch", "exec", &branch_id, "--", "sh", "-c"])
        .arg(probe_script(&home, &db, "exec-marker"))
        .reliable_output()?;
    log.output("ah branch exec zfs", &execed);
    anyhow::ensure!(
        execed.status.success(),
        "`ah branch exec` failed:\n{}",
        stderr_of(&execed)
    );
    let seen_exec: BTreeMap<String, String> = String::from_utf8_lossy(&execed.stdout)
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect();
    assert_eq!(
        seen_exec,
        host_identities(&home, &db),
        "inside `ah branch exec`'s view the Agent Harbor state must be the host's"
    );
    assert!(home.join(STATE_DIRS[0]).join("exec-marker").is_file());

    // 3. Nothing touched the clone's copy of the state.
    assert_eq!(
        fingerprint(&clone_db_dir),
        clone_before,
        "the clone's copy of the daemon database directory {} must be left as it was: no \
         launcher may open (or migrate) it",
        clone_db_dir.display()
    );
    log.note(&format!(
        "host db {} = {}, clone db {} = {}",
        db.display(),
        identity(&db),
        clone_db.display(),
        identity(&clone_db)
    ));
    teardown.finish();
    Ok(())
}
