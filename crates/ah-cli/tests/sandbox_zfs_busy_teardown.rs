// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah sandbox --fs-snapshots zfs` waits out a clone that is still busy when
//! the sandboxed command ends, instead of failing its teardown and leaking the
//! clone and its origin snapshot (`specs/Task-Resource-Management.md`
//! § "Processes a session leaves behind": the post-session destroy and
//! unmount of the clone's dataset are retried while ZFS reports it busy, for
//! 6.3 s in all).
//!
//! No test doubles: the real `ah` binary allocates a real ZFS clone on the
//! delegated test dataset through this checkout's own snapshot daemon, runs a
//! real sandbox in it, and tears it down through the same daemon. What a real
//! session leaves behind — its mount namespace, released asynchronously after
//! its last process exits — is reproduced by the one thing the test can time
//! exactly: a process outside the sandbox whose working directory is inside
//! the clone's mount point. It keeps the clone busy (`zfs unmount` reports
//! "pool or dataset is busy") until `ah`'s own log shows that the teardown met
//! the busy clone and is retrying; then the test ends it, well inside the
//! 6.3 s the teardown waits. Releasing on that evidence rather than after a
//! fixed delay keeps the test independent of how long the teardown takes to
//! reach its first attempt. A teardown that does not wait fails that attempt,
//! logs no retry, and `ah` exits non-zero.
//!
//! Isolation (`common/host_zfs_isolation.rs`): the fixture is on the test
//! dataset, `ah` reaches only this checkout's snapshot daemon, the objects
//! carry a unique `AH_DEPLOYMENT_ID` (a guard destroys whatever is left of
//! them), and the test ends by checking that no branch snapshot appeared
//! outside the test dataset. It needs the test dataset and the daemon, and
//! fails, never skips, without them.
//!
//! The full trail goes to a unique log under
//! `target/test-logs/sandbox_zfs_busy_teardown/`; a failure prints its path.

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;
#[path = "common/host_zfs_isolation.rs"]
mod host_zfs_isolation;

use ah_fs_snapshots::leak_gc::{
    DaemonZfsDestroyer, ObjectKind, SystemZfsQuery, ZfsDestroyer as _, ZfsObject, read_inventory,
};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const AH: &str = env!("CARGO_BIN_EXE_ah");

/// What `ah_fs_snapshots` logs (at debug) when a post-session teardown finds
/// its target busy and will retry it.
const BUSY_RETRY_LOG: &str = "ZFS cleanup target is busy; retrying";

/// The sandboxed script: announce itself, wait until the test has made the
/// clone busy, then finish. Every wait is bounded so a broken run ends.
const SCRIPT: &str = "touch .sandbox-started; i=0; \
    while [ ! -e .holder-started ]; do i=$((i+1)); [ \"$i\" -lt 600 ] || exit 3; sleep 0.1; done; \
    touch .command-done";

struct Log {
    path: PathBuf,
    file: std::fs::File,
}

impl Log {
    fn new(test: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/sandbox_zfs_busy_teardown");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn note(&mut self, message: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", message.as_ref());
    }

    fn hint(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        format!("full log: {} ({size} bytes)", self.path.display())
    }

    fn fail(&mut self, message: impl AsRef<str>) -> ! {
        self.note(format!("FAILED: {}", message.as_ref()));
        panic!("{}\n{}", message.as_ref(), self.hint());
    }
}

/// Ends the holder and destroys whatever this test's deployment left on the
/// test dataset, whatever the assertions found.
struct Guard {
    socket: String,
    dataset: String,
    deployment: String,
    holder: Option<Child>,
}

impl Guard {
    fn release_holder(&mut self) {
        if let Some(mut holder) = self.holder.take() {
            let _ = holder.kill();
            let _ = holder.wait();
        }
    }

    fn leftovers(&self) -> Vec<ZfsObject> {
        let mut left: Vec<ZfsObject> =
            read_inventory(&SystemZfsQuery, std::slice::from_ref(&self.dataset))
                .unwrap_or_default()
                .into_iter()
                .filter(|object| object.owner_tag == self.deployment)
                .collect();
        left.sort_by_key(|object| object.kind != ObjectKind::Clone);
        left
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.release_holder();
        let destroyer = DaemonZfsDestroyer::with_socket_path(&self.socket);
        for object in self.leftovers() {
            let _ = destroyer.destroy(&object);
        }
    }
}

fn git(repo: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["-c", "user.name=T", "-c", "user.email=t@example.invalid"])
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?}");
}

fn zfs_value(property: &str, name: &str) -> Option<String> {
    let output = Command::new("zfs")
        .args(["get", "-H", "-o", "value", property, name])
        .reliable_output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Poll `ready` every 50 ms until it holds or `timeout` passes.
fn wait_for(timeout: Duration, mut ready: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if ready() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_sandbox_waits_out_a_clone_still_busy_after_its_command() {
    let mut log = Log::new("a_sandbox_waits_out_a_clone_still_busy_after_its_command");
    let host_snapshots = host_zfs_isolation::HostBranchSnapshots::capture();
    let socket = host_zfs_isolation::isolated_snapshots_socket();
    let dataset = host_zfs_isolation::zfs_test_dataset();
    let mount = host_zfs_isolation::zfs_fixture_root();
    let deployment = format!(
        "ah-busy-teardown-test-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    );

    let fixture = tempfile::Builder::new()
        .prefix("busy-teardown-")
        .tempdir_in(&mount)
        .expect("fixture on the test dataset");
    let repo = fixture.path().join("repo");
    std::fs::create_dir(&repo).expect("repo dir");
    git(&repo, &["init", "-q"]);
    git(&repo, &["commit", "-q", "--allow-empty", "-m", "host"]);
    let relative = repo.strip_prefix(&mount).expect("repo under the dataset mount").to_path_buf();
    let state = tempfile::tempdir().expect("ah state");
    let ah_log = log.path.with_extension("ah.log");
    // `ah`'s output goes to files, not pipes nobody reads while it runs.
    let ah_stdout = log.path.with_extension("ah.stdout");
    let ah_stderr = log.path.with_extension("ah.stderr");

    let mut guard = Guard {
        socket: socket.clone(),
        dataset: dataset.clone(),
        deployment: deployment.clone(),
        holder: None,
    };
    let mut sandbox = Command::new(AH)
        .args([
            "sandbox",
            "--fs-snapshots",
            "zfs",
            "--",
            "sh",
            "-ec",
            SCRIPT,
        ])
        .current_dir(&repo)
        .env("AH_HOME", state.path())
        .env("AH_FS_SNAPSHOTS_DAEMON_SOCKET", &socket)
        .env("AH_DEPLOYMENT_ID", &deployment)
        .env("AH_LEAK_GC_ENABLED", "0")
        .env("AH_FS_RECONCILE_ENABLED", "0")
        .env("AH_LOG_FILE", &ah_log)
        .env("RUST_LOG", "info,ah_fs_snapshots=debug")
        .stdin(Stdio::null())
        .stdout(std::fs::File::create(&ah_stdout).expect("stdout file"))
        .stderr(std::fs::File::create(&ah_stderr).expect("stderr file"))
        .spawn()
        .expect("spawn ah sandbox");

    // The sandbox's clone, and the repository inside its mount point.
    let mut clone = None;
    let found = wait_for(Duration::from_secs(120), || {
        clone = guard
            .leftovers()
            .into_iter()
            .find(|object| object.kind == ObjectKind::Clone)
            .and_then(|object| {
                let mountpoint = zfs_value("mountpoint", &object.name)?;
                let started = Path::new(&mountpoint).join(&relative).join(".sandbox-started");
                started
                    .exists()
                    .then(|| (object.name, PathBuf::from(mountpoint).join(&relative)))
            });
        clone.is_some() || sandbox.try_wait().ok().flatten().is_some()
    });
    let Some((clone_name, clone_repo)) = clone.filter(|_| found) else {
        let status = sandbox.wait().expect("sandbox status");
        log.note(format!(
            "sandbox ended early: {status}\nstderr:\n{}",
            std::fs::read_to_string(&ah_stderr).unwrap_or_default()
        ));
        log.fail("the sandbox's clone never appeared with the command running in it");
    };
    log.note(format!("clone {clone_name} at {}", clone_repo.display()));

    // Make the clone busy from outside the sandbox, then let the command end.
    guard.holder = Some(
        Command::new("sleep")
            .arg("60")
            .current_dir(&clone_repo)
            .spawn()
            .expect("spawn the holder"),
    );
    std::fs::write(clone_repo.join(".holder-started"), "").expect("signal the command");
    if !wait_for(Duration::from_secs(60), || {
        clone_repo.join(".command-done").exists()
    }) {
        log.fail("the sandboxed command did not finish");
    }
    // Hold until the teardown has met the busy clone and said it will retry,
    // or until `ah` gave up on it and exited.
    let met_busy = wait_for(Duration::from_secs(60), || {
        std::fs::read_to_string(&ah_log).is_ok_and(|trail| trail.contains(BUSY_RETRY_LOG))
            || sandbox.try_wait().ok().flatten().is_some()
    });
    guard.release_holder();
    log.note(format!("holder released (teardown observed: {met_busy})"));

    let status = sandbox.wait().expect("sandbox status");
    log.note(format!(
        "ah sandbox: {status}\nstdout:\n{}\nstderr:\n{}",
        std::fs::read_to_string(&ah_stdout).unwrap_or_default(),
        std::fs::read_to_string(&ah_stderr).unwrap_or_default()
    ));
    let ah_trail = std::fs::read_to_string(&ah_log).unwrap_or_default();
    log.note(format!("ah log {}:\n{ah_trail}", ah_log.display()));
    host_snapshots.assert_none_new(&log.hint());
    if !status.success() {
        log.fail("`ah sandbox` failed: its teardown did not wait out the busy clone");
    }
    if !ah_trail.contains(BUSY_RETRY_LOG) {
        log.fail("the teardown never retried the busy clone");
    }
    let left = guard.leftovers();
    if !left.is_empty() {
        log.fail(format!("the sandbox left its workspace behind: {left:?}"));
    }
    log.note("PASSED");
}
