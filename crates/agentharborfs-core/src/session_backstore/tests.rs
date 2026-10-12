// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Lifecycle tests for leased session backstores.
//!
//! The liveness decisions under test are made by the operating system
//! (a lock held by a process that is alive, or released because it died),
//! so the tests that matter use a **real second process**: this test
//! binary re-executed as [`lease_child_process_entry_point`], which creates
//! or attaches to a lease and then waits to be killed with
//! `TerminateProcess` / `SIGKILL` — the same death an `ah` process suffers
//! under a nextest timeout or a harness kill, where no destructor runs.
//!
//! Every test writes its own log under the system temp directory and
//! prints the path only on failure.

use super::*;
use std::process::{Child, Command, Stdio};

const CHILD_MODE_ENV: &str = "AGENTHARBORFS_TEST_LEASE_CHILD_MODE";
const CHILD_PARENT_ENV: &str = "AGENTHARBORFS_TEST_LEASE_CHILD_PARENT";
const CHILD_LEASE_ENV: &str = "AGENTHARBORFS_TEST_LEASE_CHILD_LEASE";
const CHILD_ROOT_ENV: &str = "AGENTHARBORFS_TEST_LEASE_CHILD_ROOT";
const CHILD_READY_ENV: &str = "AGENTHARBORFS_TEST_LEASE_CHILD_READY";

/// Per-test log file; its path is reported by every assertion message.
struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("agentharborfs-core-test-logs");
        std::fs::create_dir_all(&dir).expect("create test log dir");
        let path = dir.join(format!(
            "{test}-{}-{}.log",
            std::process::id(),
            unique_token()
        ));
        let file = File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn line(&mut self, message: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", message.as_ref());
    }
}

impl std::fmt::Display for TestLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        write!(f, "log={} ({size} bytes)", self.path.display())
    }
}

/// A child process that owns or attaches to a lease; killed (not asked to
/// exit) by the test so no destructor of it ever runs.
struct LeaseChild {
    child: Child,
}

impl LeaseChild {
    fn spawn(mode: &str, envs: &[(&str, &Path)], ready: &Path) -> Self {
        let exe = std::env::current_exe().expect("current_exe");
        let mut cmd = Command::new(exe);
        cmd.args([
            "--exact",
            "session_backstore::tests::lease_child_process_entry_point",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD_MODE_ENV, mode)
        .env(CHILD_READY_ENV, ready)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        for (key, value) in envs {
            cmd.env(key, value);
        }
        let child = cmd.spawn().expect("spawn lease child");
        let this = Self { child };
        let deadline = Instant::now() + Duration::from_secs(60);
        while !ready.exists() {
            assert!(
                Instant::now() < deadline,
                "lease child never became ready ({})",
                ready.display()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        this
    }

    /// `TerminateProcess` on Windows, `SIGKILL` on Unix: no unwinding, no
    /// `Drop`, exactly like a harness timeout.
    fn kill(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for LeaseChild {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Not a test of its own: the body of the re-executed child. Inert unless
/// the parent test set [`CHILD_MODE_ENV`].
#[test]
fn lease_child_process_entry_point() {
    let Ok(mode) = std::env::var(CHILD_MODE_ENV) else {
        return;
    };
    let ready = PathBuf::from(std::env::var_os(CHILD_READY_ENV).expect("ready path"));
    let _held: Box<dyn std::any::Any> = match mode.as_str() {
        "create" => {
            let parent = PathBuf::from(std::env::var_os(CHILD_PARENT_ENV).expect("parent"));
            let session = SessionBackstore::create_in(&parent, INTERPOSE_SESSION_PREFIX)
                .expect("child: create session");
            std::fs::write(session.root().join("payload.bin"), vec![7u8; 4096])
                .expect("child: write payload");
            // Report where the session lives, then signal readiness.
            std::fs::write(
                ready.with_extension("root"),
                session.root().to_string_lossy().as_bytes(),
            )
            .expect("child: report root");
            Box::new(session)
        }
        "attach" => {
            let lease = PathBuf::from(std::env::var_os(CHILD_LEASE_ENV).expect("lease"));
            let root = PathBuf::from(std::env::var_os(CHILD_ROOT_ENV).expect("root"));
            Box::new(attach(&lease, &root).expect("child: attach"))
        }
        other => panic!("unknown lease child mode {other}"),
    };
    std::fs::write(&ready, b"ready").expect("child: write ready");
    // Wait to be killed. Bounded so an orphan can never outlive a test run.
    std::thread::sleep(Duration::from_secs(300));
}

fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| rd.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect())
        .unwrap_or_default();
    names.sort();
    names
}

fn child_root(ready: &Path) -> PathBuf {
    PathBuf::from(std::fs::read_to_string(ready.with_extension("root")).expect("child root"))
}

#[test]
fn closing_a_session_removes_its_directory_and_lease() {
    let mut log = TestLog::new("closing_a_session_removes_its_directory_and_lease");
    let parent = tempfile::tempdir().unwrap();
    let session = SessionBackstore::create_in(parent.path(), INTERPOSE_SESSION_PREFIX).unwrap();
    let root = session.root().to_path_buf();
    let nested = root.join("a").join("b");
    std::fs::create_dir_all(&nested).unwrap();
    let readonly = nested.join("pack.idx");
    std::fs::write(&readonly, b"x").unwrap();
    let mut perms = std::fs::metadata(&readonly).unwrap().permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&readonly, perms).unwrap();
    log.line(format!(
        "root={} entries={:?}",
        root.display(),
        entries(parent.path())
    ));
    assert!(
        session.lease_path().is_file(),
        "lease must exist while open; {log}"
    );

    let outcome = session.close();
    log.line(format!(
        "outcome={outcome:?} entries={:?}",
        entries(parent.path())
    ));
    assert!(
        matches!(outcome, TeardownOutcome::Removed),
        "{outcome:?}; {log}"
    );
    assert!(
        entries(parent.path()).is_empty(),
        "a closed session must leave nothing behind, found {:?}; {log}",
        entries(parent.path())
    );
}

#[test]
fn dropping_a_session_removes_it() {
    let log = TestLog::new("dropping_a_session_removes_it");
    let parent = tempfile::tempdir().unwrap();
    {
        let session = SessionBackstore::create_in(parent.path(), "drop-").unwrap();
        std::fs::write(session.root().join("f"), b"x").unwrap();
    }
    assert!(
        entries(parent.path()).is_empty(),
        "{:?}; {log}",
        entries(parent.path())
    );
}

/// The owner-side race behind the leaked interpose backstores: a process
/// of the just-terminated sandbox tree still holds a file open without
/// `FILE_SHARE_DELETE` when teardown runs. A single `remove_dir_all` (the
/// old `TempDir` drop) fails and the failure was swallowed; teardown must
/// instead outlast the straggler.
#[cfg(windows)]
#[test]
fn teardown_outlasts_a_straggler_holding_a_file_without_share_delete() {
    use std::os::windows::fs::OpenOptionsExt as _;
    let mut log = TestLog::new("teardown_outlasts_a_straggler");
    let parent = tempfile::tempdir().unwrap();
    let session = SessionBackstore::create_in(parent.path(), INTERPOSE_SESSION_PREFIX).unwrap();
    let blob = session.root().join("0000000000000001");
    std::fs::write(&blob, b"straggler").unwrap();
    // FILE_SHARE_READ only: what MSVCRT `fopen` asks for.
    let held = OpenOptions::new().read(true).share_mode(1).open(&blob).unwrap();
    assert!(
        std::fs::remove_dir_all(session.root()).is_err(),
        "precondition: a single remove_dir_all must fail while the file is held; {log}"
    );
    let releaser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(400));
        drop(held);
    });
    let outcome = session.close();
    releaser.join().unwrap();
    log.line(format!("outcome={outcome:?}"));
    assert!(
        matches!(outcome, TeardownOutcome::Removed),
        "{outcome:?}; {log}"
    );
    assert!(
        entries(parent.path()).is_empty(),
        "{:?}; {log}",
        entries(parent.path())
    );
}

/// When removal cannot finish inside the budget, the lease must survive
/// (unlocked) so a later sweep completes the job — never an orphaned
/// directory without a lease.
#[cfg(windows)]
#[test]
fn failed_teardown_leaves_a_lease_the_next_sweep_reclaims() {
    use std::os::windows::fs::OpenOptionsExt as _;
    let mut log = TestLog::new("failed_teardown_leaves_a_lease");
    let parent = tempfile::tempdir().unwrap();
    let session = SessionBackstore::create_in(parent.path(), INTERPOSE_SESSION_PREFIX)
        .unwrap()
        .with_teardown_budget(Duration::ZERO);
    let root = session.root().to_path_buf();
    let lease = session.lease_path().to_path_buf();
    let blob = root.join("blob");
    std::fs::write(&blob, b"x").unwrap();
    let held = OpenOptions::new().read(true).share_mode(1).open(&blob).unwrap();

    let outcome = session.close();
    log.line(format!(
        "outcome={outcome:?} entries={:?}",
        entries(parent.path())
    ));
    assert!(
        matches!(outcome, TeardownOutcome::Retained(_)),
        "{outcome:?}; {log}"
    );
    assert!(
        lease.is_file(),
        "the lease must be kept for the sweep; {log}"
    );
    assert!(root.is_dir(), "precondition: removal was blocked; {log}");

    drop(held);
    let report = sweep_stale_sessions(parent.path());
    log.line(format!("sweep={report:?}"));
    assert_eq!(report.reclaimed, vec![root.clone()], "{log}");
    assert!(
        entries(parent.path()).is_empty(),
        "{:?}; {log}",
        entries(parent.path())
    );
}

/// (b) A session whose owner was killed — no destructor ran — is reclaimed
/// by the next sweep. Before leases there was nothing to sweep by: the
/// directory stayed forever, which is how 17.5 GB accumulated.
#[test]
fn sweep_reclaims_the_backstore_of_a_killed_owner() {
    let mut log = TestLog::new("sweep_reclaims_the_backstore_of_a_killed_owner");
    let parent = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let ready = scratch.path().join("owner.ready");
    let owner = LeaseChild::spawn("create", &[(CHILD_PARENT_ENV, parent.path())], &ready);
    let root = child_root(&ready);
    log.line(format!(
        "owner root={} entries={:?}",
        root.display(),
        entries(parent.path())
    ));
    assert!(root.join("payload.bin").is_file(), "precondition; {log}");

    owner.kill();
    assert!(
        root.is_dir(),
        "precondition: a killed owner cannot clean up after itself; {log}"
    );

    // The kernel releases a dead process's file locks asynchronously
    // (LockFileEx docs); a sweep that runs in that instant correctly
    // reports the lease live. Poll a bounded number of sweeps.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut report = sweep_stale_sessions(parent.path());
    while report.reclaimed.is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
        report = sweep_stale_sessions(parent.path());
    }
    log.line(format!(
        "sweep={report:?} entries={:?}",
        entries(parent.path())
    ));
    assert_eq!(report.reclaimed, vec![root.clone()], "{log}");
    assert!(
        entries(parent.path()).is_empty(),
        "{:?}; {log}",
        entries(parent.path())
    );
}

/// (c) A sweep must never touch a backstore whose owner is alive — not its
/// directory, not its contents, not its lease.
#[test]
fn sweep_never_touches_a_live_session() {
    let mut log = TestLog::new("sweep_never_touches_a_live_session");
    let parent = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let ready = scratch.path().join("owner.ready");
    let owner = LeaseChild::spawn("create", &[(CHILD_PARENT_ENV, parent.path())], &ready);
    let root = child_root(&ready);
    let before = entries(parent.path());

    for _ in 0..3 {
        let report = sweep_backstore_base(parent.path());
        log.line(format!("sweep={report:?}"));
        assert!(
            report.reclaimed.is_empty(),
            "a live session was reclaimed: {report:?}; {log}"
        );
        assert_eq!(report.live, vec![root.clone()], "{log}");
    }
    assert_eq!(entries(parent.path()), before, "{log}");
    assert_eq!(
        std::fs::read(root.join("payload.bin")).unwrap(),
        vec![7u8; 4096],
        "a live session's contents must be untouched; {log}"
    );
    owner.kill();
}

/// A second process attached to the lease (the `agentharborfs-daemon` an
/// `ah` session spawns) keeps the backstore alive even after its owner is
/// gone, and the owner's own teardown refuses to delete it underneath.
#[test]
fn an_attached_process_keeps_the_backstore_alive_after_the_owner_exits() {
    let mut log = TestLog::new("an_attached_process_keeps_the_backstore_alive");
    let parent = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let session = SessionBackstore::create_in(parent.path(), INTERPOSE_SESSION_PREFIX)
        .unwrap()
        .with_teardown_budget(Duration::from_millis(200));
    let root = session.root().to_path_buf();
    let lease = session.lease_path().to_path_buf();
    let ready = scratch.path().join("attacher.ready");
    let attacher = LeaseChild::spawn(
        "attach",
        &[
            (CHILD_LEASE_ENV, lease.as_path()),
            (CHILD_ROOT_ENV, root.as_path()),
        ],
        &ready,
    );

    let outcome = session.close();
    log.line(format!("owner close={outcome:?}"));
    assert!(
        matches!(outcome, TeardownOutcome::StillInUse),
        "{outcome:?}; {log}"
    );
    assert!(root.is_dir() && lease.is_file(), "{log}");
    let report = sweep_stale_sessions(parent.path());
    assert_eq!(report.live, vec![root.clone()], "{report:?}; {log}");

    attacher.kill();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut report = sweep_stale_sessions(parent.path());
    while report.reclaimed.is_empty() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
        report = sweep_stale_sessions(parent.path());
    }
    log.line(format!("sweep after attacher death={report:?}"));
    assert_eq!(report.reclaimed, vec![root], "{log}");
    assert!(
        entries(parent.path()).is_empty(),
        "{:?}; {log}",
        entries(parent.path())
    );
}

#[test]
fn attach_refuses_a_reclaimed_backstore() {
    let log = TestLog::new("attach_refuses_a_reclaimed_backstore");
    let parent = tempfile::tempdir().unwrap();
    let session = SessionBackstore::create_in(parent.path(), "gone-").unwrap();
    let (root, lease) = (
        session.root().to_path_buf(),
        session.lease_path().to_path_buf(),
    );
    assert!(matches!(session.close(), TeardownOutcome::Removed), "{log}");
    assert!(attach(&lease, &root).is_err(), "{log}");

    // Lease present but directory gone (a sweep got as far as the
    // directory): attaching must still refuse rather than recreate it.
    std::fs::write(&lease, b"").unwrap();
    let error = attach(&lease, &root).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound, "{error}; {log}");
}

#[test]
fn sweep_leaves_unleased_directories_alone() {
    let log = TestLog::new("sweep_leaves_unleased_directories_alone");
    let parent = tempfile::tempdir().unwrap();
    // The pre-lease layout: may belong to an older build that is running.
    let legacy = parent.path().join("agentharborfs-interpose-backstore-legacy");
    std::fs::create_dir(&legacy).unwrap();
    std::fs::write(legacy.join("blob"), b"x").unwrap();
    let report = sweep_backstore_base(parent.path());
    assert!(
        report.reclaimed.is_empty() && report.failed.is_empty(),
        "{report:?}; {log}"
    );
    assert!(legacy.join("blob").is_file(), "{log}");
}

/// A lease whose directory was never created (the owner died between the
/// two steps) is itself stale and must not accumulate.
#[test]
fn sweep_removes_a_lease_whose_directory_never_appeared() {
    let log = TestLog::new("sweep_removes_a_lease_whose_directory_never_appeared");
    let parent = tempfile::tempdir().unwrap();
    std::fs::write(parent.path().join(format!("orphan{LEASE_SUFFIX}")), b"").unwrap();
    let report = sweep_stale_sessions(parent.path());
    assert_eq!(report.reclaimed.len(), 1, "{report:?}; {log}");
    assert!(
        entries(parent.path()).is_empty(),
        "{:?}; {log}",
        entries(parent.path())
    );
}

#[test]
fn sweep_backstore_base_covers_host_and_interpose_sessions() {
    let log = TestLog::new("sweep_backstore_base_covers_host_and_interpose_sessions");
    let base = tempfile::tempdir().unwrap();
    let host_leaf = format!("ws-0123456789abcdef{HOST_SESSION_INFIX}");
    let host = SessionBackstore::create_in(base.path(), &host_leaf).unwrap();
    let interpose = SessionBackstore::create_in(
        &base.path().join(INTERPOSE_SESSIONS_DIR),
        INTERPOSE_SESSION_PREFIX,
    )
    .unwrap();
    let mut expected = vec![host.root().to_path_buf(), interpose.root().to_path_buf()];
    expected.sort();
    // Both owners (this process) are alive: the sweep must find both, in
    // both places, and leave both alone.
    let report = sweep_backstore_base(base.path());
    let mut live = report.live.clone();
    live.sort();
    assert_eq!(live, expected, "{report:?}; {log}");
    assert!(matches!(host.close(), TeardownOutcome::Removed), "{log}");
    assert!(
        matches!(interpose.close(), TeardownOutcome::Removed),
        "{log}"
    );
}

/// A host started without `--backstore-root` gets a leased backstore of its
/// own under the base, named after its workspace, and its start reclaims
/// the backstore of a host that was killed before it could clean up.
#[test]
fn allocate_host_session_sweeps_then_creates_a_leased_host_backstore() {
    let mut log = TestLog::new("allocate_host_session_sweeps_then_creates_a_leased_host_backstore");
    let base = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let leaf = crate::config::backstore_leaf_for_workspace(workspace.path());

    // A previous host, killed: its lease is unlocked but still on disk.
    let ready = scratch.path().join("owner.ready");
    let owner = LeaseChild::spawn("create", &[(CHILD_PARENT_ENV, base.path())], &ready);
    let killed_root = child_root(&ready);
    owner.kill();
    log.line(format!(
        "killed root={} entries={:?}",
        killed_root.display(),
        entries(base.path())
    ));

    // The kernel releases a dead process's locks asynchronously; retry the
    // allocation's sweep until it has seen the owner gone.
    let deadline = Instant::now() + Duration::from_secs(10);
    let (first, report) = loop {
        let (session, report) = allocate_host_session_in(base.path(), workspace.path()).unwrap();
        if killed_root.exists() && Instant::now() < deadline {
            drop(session);
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }
        break (session, report);
    };
    log.line(format!("first={} sweep={report:?}", first.root().display()));
    assert!(
        !killed_root.exists(),
        "the killed host's backstore was not reclaimed; {log}"
    );

    let name = first.root().file_name().unwrap().to_str().unwrap().to_string();
    assert!(
        name.starts_with(&format!("{leaf}{HOST_SESSION_INFIX}")),
        "unexpected name {name}; {log}"
    );
    assert!(
        first.root().is_dir() && first.lease_path().is_file(),
        "{log}"
    );

    // A second, concurrent host never shares or sweeps the first one's.
    let (second, report) = allocate_host_session_in(base.path(), workspace.path()).unwrap();
    assert_ne!(first.root(), second.root(), "{log}");
    assert!(
        report.live.contains(&first.root().to_path_buf()),
        "sweep={report:?}; {log}"
    );
    assert!(first.root().is_dir(), "{log}");

    drop(first);
    drop(second);
    assert!(
        entries(base.path()).is_empty(),
        "{:?}; {log}",
        entries(base.path())
    );
}
