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
        let session = SessionBackstore::create_in(parent.path(), INTERPOSE_SESSION_PREFIX).unwrap();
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
    let session = SessionBackstore::create_in(parent.path(), INTERPOSE_SESSION_PREFIX).unwrap();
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
    // A name the creator could have generated: a sweep acts on no other.
    std::fs::write(
        parent.path().join(format!(
            "{INTERPOSE_SESSION_PREFIX}0123456789abcdef{LEASE_SUFFIX}"
        )),
        b"",
    )
    .unwrap();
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

// ─────────────────────────────────────────────────────────────────────
// audit-mgr SEC-639: a sweep derives the directory it deletes from a lease
// file's name, in a directory other code can write to. These pin the name
// rule, the containment check and the no-follow removal.
//
// The block between the two `SEC-639 base-compilable` markers uses only API
// that existed before the fix, so it can be appended to the base tests to
// show it red there (see the mutation notes of the fix).
// ─────────────────────────────────────────────────────────────────────

// SEC-639 base-compilable: begin

/// The fixture for the `.` / `..` stems: `<scratch>/outer/parent`, a
/// sentinel in `outer` and in `parent`, and a live session (held by this
/// process through `create_in`) in `parent`.
struct DotFixture {
    // Dropped first (field order), while its directory still exists.
    live: SessionBackstore,
    outer: PathBuf,
    parent: PathBuf,
    _scratch: tempfile::TempDir,
}

impl DotFixture {
    fn new() -> Self {
        let scratch = tempfile::tempdir().unwrap();
        let outer = scratch.path().join("outer");
        let parent = outer.join("parent");
        std::fs::create_dir_all(&parent).unwrap();
        std::fs::write(outer.join("sentinel"), b"outer").unwrap();
        std::fs::write(parent.join("sentinel"), b"parent").unwrap();
        let live = SessionBackstore::create_in(&parent, INTERPOSE_SESSION_PREFIX).unwrap();
        std::fs::write(live.root().join("payload.bin"), vec![7u8; 4096]).unwrap();
        Self {
            live,
            outer,
            parent,
            _scratch: scratch,
        }
    }

    /// Nothing outside `parent`, nothing of the live session, and no
    /// planted lease was touched.
    fn assert_untouched(&self, planted: &[&str], log: &TestLog) {
        assert_eq!(
            std::fs::read(self.outer.join("sentinel")).ok().as_deref(),
            Some(&b"outer"[..]),
            "the sweep deleted inside the parent's PARENT; outer={:?} parent={:?}; {log}",
            entries(&self.outer),
            entries(&self.parent)
        );
        assert_eq!(
            std::fs::read(self.parent.join("sentinel")).ok().as_deref(),
            Some(&b"parent"[..]),
            "the sweep deleted inside the parent itself; parent={:?}; {log}",
            entries(&self.parent)
        );
        assert_eq!(
            std::fs::read(self.live.root().join("payload.bin")).ok(),
            Some(vec![7u8; 4096]),
            "a live session's contents were touched; {log}"
        );
        assert!(
            self.live.lease_path().is_file(),
            "a live session's lease was removed; {log}"
        );
        for lease in planted {
            assert!(
                self.parent.join(lease).is_file(),
                "the sweep acted on the lease {lease:?} it must refuse; {log}"
            );
        }
    }
}

/// SEC-639: `..lease` has the stem `.` (the swept directory itself) and
/// `...lease` the stem `..` (its parent). Before the fix the sweep removed
/// both trees, the live session with them.
#[test]
fn sweep_never_deletes_through_dot_and_dot_dot_leases() {
    let mut log = TestLog::new("sweep_never_deletes_through_dot_and_dot_dot_leases");
    let fixture = DotFixture::new();
    let planted = ["..lease", "...lease", ".lease"];
    for lease in planted {
        std::fs::write(fixture.parent.join(lease), b"").unwrap();
    }
    let report = sweep_stale_sessions(&fixture.parent);
    log.line(format!(
        "sweep={report:?} outer={:?} parent={:?}",
        entries(&fixture.outer),
        entries(&fixture.parent)
    ));
    fixture.assert_untouched(&planted, &log);
    assert!(report.reclaimed.is_empty(), "{report:?}; {log}");
    assert_eq!(
        report.live,
        vec![fixture.live.root().to_path_buf()],
        "{report:?}; {log}"
    );
}

/// The same, through `sweep_backstore_base`, which also sweeps
/// `<base>/interpose-sessions`: there `...lease` names the base itself.
#[test]
fn sweep_backstore_base_never_deletes_through_dot_dot_leases() {
    let mut log = TestLog::new("sweep_backstore_base_never_deletes_through_dot_dot_leases");
    let fixture = DotFixture::new();
    let sessions = fixture.parent.join(INTERPOSE_SESSIONS_DIR);
    std::fs::create_dir_all(&sessions).unwrap();
    std::fs::write(sessions.join("sentinel"), b"sessions").unwrap();
    std::fs::write(sessions.join("...lease"), b"").unwrap();
    std::fs::write(sessions.join("..lease"), b"").unwrap();
    std::fs::write(fixture.parent.join("...lease"), b"").unwrap();
    let report = sweep_backstore_base(&fixture.parent);
    log.line(format!(
        "sweep={report:?} outer={:?} parent={:?} sessions={:?}",
        entries(&fixture.outer),
        entries(&fixture.parent),
        entries(&sessions)
    ));
    fixture.assert_untouched(&["...lease"], &log);
    assert!(
        sessions.join("sentinel").is_file(),
        "the interpose sessions directory was emptied; {log}"
    );
    assert!(report.reclaimed.is_empty(), "{report:?}; {log}");
}

/// The control: a stale session with a valid name (its lease unlocked, its
/// owner gone) is still reclaimed, contents and lease included.
#[test]
fn sweep_still_reclaims_a_valid_stale_session() {
    let mut log = TestLog::new("sweep_still_reclaims_a_valid_stale_session");
    let fixture = DotFixture::new();
    let name = format!("{INTERPOSE_SESSION_PREFIX}00112233445566ff");
    let stale = fixture.parent.join(&name);
    std::fs::create_dir_all(stale.join("upper").join("deep")).unwrap();
    std::fs::write(stale.join("upper").join("deep").join("f"), b"x").unwrap();
    let lease = fixture.parent.join(format!("{name}{LEASE_SUFFIX}"));
    std::fs::write(&lease, b"").unwrap();
    let report = sweep_stale_sessions(&fixture.parent);
    log.line(format!(
        "sweep={report:?} parent={:?}",
        entries(&fixture.parent)
    ));
    assert_eq!(report.reclaimed, vec![stale.clone()], "{report:?}; {log}");
    assert!(!stale.exists() && !lease.exists(), "{log}");
    fixture.assert_untouched(&[], &log);
}

/// A session root replaced by a link to a directory outside the parent is
/// refused: not followed, and not removed either — the link and its lease
/// stay for a human to look at. (Before the fix the link itself was
/// removed, the lease with it.)
#[cfg(unix)]
#[test]
fn sweep_never_follows_a_symlinked_session_root() {
    let mut log = TestLog::new("sweep_never_follows_a_symlinked_session_root");
    let fixture = DotFixture::new();
    let elsewhere = fixture.outer.join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("sentinel"), b"elsewhere").unwrap();
    let name = format!("{INTERPOSE_SESSION_PREFIX}0123456789abcdef");
    let link = fixture.parent.join(&name);
    std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
    let lease = format!("{name}{LEASE_SUFFIX}");
    std::fs::write(fixture.parent.join(&lease), b"").unwrap();

    let report = sweep_stale_sessions(&fixture.parent);
    log.line(format!(
        "sweep={report:?} parent={:?}",
        entries(&fixture.parent)
    ));
    assert!(
        elsewhere.join("sentinel").is_file(),
        "the sweep followed a symlinked session root out of the parent; {log}"
    );
    assert!(
        std::fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink()),
        "a refused root must be left as it is; {log}"
    );
    assert!(report.reclaimed.is_empty(), "{report:?}; {log}");
    fixture.assert_untouched(&[lease.as_str()], &log);
}

/// Links inside a stale session are removed as links; what they point at
/// is never touched.
#[cfg(unix)]
#[test]
fn sweep_does_not_follow_links_inside_a_stale_session() {
    let mut log = TestLog::new("sweep_does_not_follow_links_inside_a_stale_session");
    let fixture = DotFixture::new();
    let elsewhere = fixture.outer.join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("sentinel"), b"elsewhere").unwrap();
    let name = format!("{INTERPOSE_SESSION_PREFIX}fedcba9876543210");
    let stale = fixture.parent.join(&name);
    std::fs::create_dir_all(stale.join("upper")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, stale.join("upper").join("dir-link")).unwrap();
    std::os::unix::fs::symlink(elsewhere.join("sentinel"), stale.join("file-link")).unwrap();
    std::os::unix::fs::symlink(&fixture.outer, stale.join("outer-link")).unwrap();
    std::fs::write(fixture.parent.join(format!("{name}{LEASE_SUFFIX}")), b"").unwrap();

    let report = sweep_stale_sessions(&fixture.parent);
    log.line(format!(
        "sweep={report:?} parent={:?}",
        entries(&fixture.parent)
    ));
    assert_eq!(report.reclaimed, vec![stale.clone()], "{report:?}; {log}");
    assert!(!stale.exists(), "{log}");
    assert!(elsewhere.join("sentinel").is_file(), "{log}");
    fixture.assert_untouched(&[], &log);
}

/// The owner's teardown applies the same refusal: a root swapped for a
/// link to a directory outside is neither followed nor removed, and the
/// lease is kept.
#[cfg(unix)]
#[test]
fn teardown_refuses_a_root_swapped_for_a_symlink() {
    let mut log = TestLog::new("teardown_refuses_a_root_swapped_for_a_symlink");
    let scratch = tempfile::tempdir().unwrap();
    let parent = scratch.path().join("parent");
    let elsewhere = scratch.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("sentinel"), b"elsewhere").unwrap();
    let session = SessionBackstore::create_in(&parent, INTERPOSE_SESSION_PREFIX)
        .unwrap()
        .with_teardown_budget(Duration::from_millis(100));
    let root = session.root().to_path_buf();
    let lease = session.lease_path().to_path_buf();
    std::fs::remove_dir(&root).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &root).unwrap();

    let outcome = session.close();
    log.line(format!("outcome={outcome:?} parent={:?}", entries(&parent)));
    assert!(
        matches!(outcome, TeardownOutcome::Retained(_)),
        "{outcome:?}; {log}"
    );
    assert!(elsewhere.join("sentinel").is_file(), "{log}");
    assert!(
        std::fs::symlink_metadata(&root).is_ok_and(|m| m.file_type().is_symlink()),
        "{log}"
    );
    assert!(lease.is_file(), "the lease must be kept; {log}");
}

/// `interpose-sessions.lease` in a base has the stem `interpose-sessions`:
/// before the fix the base sweep removed the whole directory of interpose
/// sessions, live ones included.
#[test]
fn sweep_backstore_base_never_deletes_the_interpose_sessions_directory() {
    let mut log =
        TestLog::new("sweep_backstore_base_never_deletes_the_interpose_sessions_directory");
    let fixture = DotFixture::new();
    let sessions = fixture.parent.join(INTERPOSE_SESSIONS_DIR);
    let live = SessionBackstore::create_in(&sessions, INTERPOSE_SESSION_PREFIX).unwrap();
    std::fs::write(live.root().join("payload.bin"), b"live").unwrap();
    std::fs::write(sessions.join("sentinel"), b"sessions").unwrap();
    let planted = format!("{INTERPOSE_SESSIONS_DIR}{LEASE_SUFFIX}");
    std::fs::write(fixture.parent.join(&planted), b"").unwrap();

    let report = sweep_backstore_base(&fixture.parent);
    log.line(format!(
        "sweep={report:?} parent={:?} sessions={:?}",
        entries(&fixture.parent),
        entries(&sessions)
    ));
    assert!(
        sessions.join("sentinel").is_file(),
        "the interpose sessions directory was removed; {log}"
    );
    assert_eq!(
        std::fs::read(live.root().join("payload.bin")).ok().as_deref(),
        Some(&b"live"[..]),
        "a live interpose session was removed; {log}"
    );
    assert!(live.lease_path().is_file(), "{log}");
    assert!(report.reclaimed.is_empty(), "{report:?}; {log}");
    fixture.assert_untouched(&[planted.as_str()], &log);
}

/// Teardown deletes only in the directory `create_in` used: if a directory
/// above the root is renamed away and a link put in its place, the root's
/// path now leads into another directory holding a same-named session,
/// which must not be touched.
#[cfg(unix)]
#[test]
fn teardown_refuses_a_parent_path_that_now_leads_elsewhere() {
    let mut log = TestLog::new("teardown_refuses_a_parent_path_that_now_leads_elsewhere");
    let scratch = tempfile::tempdir().unwrap();
    let a = scratch.path().join("a");
    let b = scratch.path().join("b");
    let session = SessionBackstore::create_in(&a.join("parent"), INTERPOSE_SESSION_PREFIX)
        .unwrap()
        .with_teardown_budget(Duration::from_millis(100));
    let name = session.root().file_name().unwrap().to_owned();
    // The victim: a same-named session in another parent.
    let victim = b.join("parent").join(&name);
    std::fs::create_dir_all(&victim).unwrap();
    std::fs::write(victim.join("sentinel"), b"victim").unwrap();
    std::fs::rename(&a, scratch.path().join("a-moved")).unwrap();
    std::os::unix::fs::symlink(&b, &a).unwrap();

    let outcome = session.close();
    log.line(format!(
        "outcome={outcome:?} b/parent={:?}",
        entries(&b.join("parent"))
    ));
    assert!(
        victim.join("sentinel").is_file(),
        "teardown deleted a session in another directory; {log}"
    );
    assert!(
        matches!(outcome, TeardownOutcome::Retained(_)),
        "{outcome:?}; {log}"
    );
}

// SEC-639 base-compilable: end

#[test]
fn session_name_rule_accepts_exactly_what_the_creators_generate() {
    let host = |leaf: &str| format!("{leaf}-0123456789abcdef{HOST_SESSION_INFIX}fedcba9876543210");
    let leaf48 = "a".repeat(48);
    for name in [
        format!("{INTERPOSE_SESSION_PREFIX}0123456789abcdef"),
        host("ws"),
        host("my.repo_v2-x"),
        host("workspace"),
        host(&leaf48),
        // A leading dot, as for a workspace named `.dotfiles`: still one
        // path component, never `.` or `..`.
        host(".hidden"),
        host("..."),
        // A leaf may itself contain the infix; the token is the last one.
        host("a.host-0123456789abcdef"),
    ] {
        assert!(is_valid_session_name(&name), "must accept {name:?}");
    }
    let refused = [
        String::new(),
        ".".to_string(),
        "..".to_string(),
        "...".to_string(),
        "/".to_string(),
        "a/b".to_string(),
        "a\\b".to_string(),
        "\0".to_string(),
        "orphan".to_string(),
        "0123456789abcdef".to_string(),
        INTERPOSE_SESSION_PREFIX.to_string(),
        format!("{INTERPOSE_SESSION_PREFIX}0123456789ABCDEF"),
        format!("{INTERPOSE_SESSION_PREFIX}0123456789abcde"),
        format!("{INTERPOSE_SESSION_PREFIX}0123456789abcdef0"),
        format!("{INTERPOSE_SESSION_PREFIX}0123456789abcdeg"),
        format!("{INTERPOSE_SESSION_PREFIX}0123456789abcdef/.."),
        format!("../{INTERPOSE_SESSION_PREFIX}0123456789abcdef"),
        format!("{INTERPOSE_SESSION_PREFIX}0123456789abcde\0"),
        host(""),
        host("."),
        host(".."),
        host("a/b"),
        host("a\\b"),
        host("a b"),
        host("a\0b"),
        host("caf\u{e9}"),
        host(&format!("{leaf48}a")),
        format!("ws{HOST_SESSION_INFIX}fedcba9876543210"),
        format!("ws-0123456789abcdef{HOST_SESSION_INFIX}"),
        "ws-0123456789abcdef.HOST-fedcba9876543210".to_string(),
    ];
    for name in &refused {
        assert!(!is_valid_session_name(name), "must refuse {name:?}");
    }
}

#[test]
fn create_in_refuses_a_prefix_whose_names_a_sweep_would_reject() {
    let log = TestLog::new("create_in_refuses_a_prefix_whose_names_a_sweep_would_reject");
    let scratch = tempfile::tempdir().unwrap();
    let parent = scratch.path().join("parent");
    for prefix in [
        "",
        "drop-",
        "..",
        "../",
        ".hidden-",
        "a/b-",
        "a\\b-",
        "agentharborfs-interpose-backstore-x",
    ] {
        let error = SessionBackstore::create_in(&parent, prefix)
            .map(|s| s.root().to_path_buf())
            .unwrap_err();
        assert_eq!(
            error.kind(),
            io::ErrorKind::InvalidInput,
            "{prefix:?}: {error}; {log}"
        );
    }
    assert!(
        entries(scratch.path()).is_empty(),
        "a refused prefix must create nothing, found {:?}; {log}",
        entries(scratch.path())
    );

    // And every name the creators make passes the rule, so a sweep can
    // reclaim it — a leading-dot workspace and a leaf the creator truncates
    // included. The host prefix is built as agentharborfs-winfsp-host does.
    let host_prefix = |workspace: &str| {
        format!(
            "{}{HOST_SESSION_INFIX}",
            crate::config::backstore_leaf_for_workspace(Path::new(workspace))
        )
    };
    for prefix in [
        INTERPOSE_SESSION_PREFIX.to_string(),
        host_prefix("/w/project"),
        host_prefix("/w/.dotfiles"),
        host_prefix(&format!("/w/{}", "x".repeat(200))),
        host_prefix("/w/caf\u{e9} space"),
    ] {
        let session = SessionBackstore::create_in(&parent, &prefix).unwrap();
        let name = session.root().file_name().unwrap().to_str().unwrap().to_owned();
        assert!(is_valid_session_name(&name), "{name:?}; {log}");
        assert!(matches!(session.close(), TeardownOutcome::Removed), "{log}");
    }
}

/// Every lease the sweep refuses is listed in `SweepReport::rejected`, and
/// the `.` / `..` stems are refused by the name rule itself (the
/// containment check is the second line, not the only one).
#[test]
fn sweep_reports_every_refused_lease() {
    let mut log = TestLog::new("sweep_reports_every_refused_lease");
    let fixture = DotFixture::new();
    // A stem with a backslash is one Unix file name; on Windows it would
    // name a subdirectory and cannot be a file name at all.
    let planted: Vec<&str> = ["..lease", "...lease", ".lease", "orphan.lease"]
        .into_iter()
        .chain(cfg!(unix).then_some("a\\b.lease"))
        .collect();
    #[cfg(unix)]
    {
        std::fs::create_dir(fixture.parent.join("a")).unwrap();
        std::fs::write(fixture.parent.join("a").join("sentinel"), b"a").unwrap();
    }
    for lease in &planted {
        std::fs::write(fixture.parent.join(lease), b"").unwrap();
    }
    let mut expected: Vec<PathBuf> = planted.iter().map(|l| fixture.parent.join(l)).collect();
    #[cfg(unix)]
    {
        let elsewhere = fixture.outer.join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("sentinel"), b"elsewhere").unwrap();
        let name = format!("{INTERPOSE_SESSION_PREFIX}0123456789abcdef");
        std::os::unix::fs::symlink(&elsewhere, fixture.parent.join(&name)).unwrap();
        let lease = fixture.parent.join(format!("{name}{LEASE_SUFFIX}"));
        std::fs::write(&lease, b"").unwrap();
        expected.push(lease);
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let lease = fixture.parent.join(std::ffi::OsStr::from_bytes(b"\xff.lease"));
        std::fs::write(&lease, b"").unwrap();
        expected.push(lease);
    }
    expected.sort();

    let report = sweep_stale_sessions(&fixture.parent);
    log.line(format!(
        "sweep={report:?} parent={:?}",
        entries(&fixture.parent)
    ));
    let mut rejected: Vec<PathBuf> = report.rejected.iter().map(|(p, _)| p.clone()).collect();
    rejected.sort();
    assert_eq!(rejected, expected, "{report:?}; {log}");
    for (lease, reason) in &report.rejected {
        let stem = lease.file_name().unwrap().to_string_lossy().into_owned();
        if stem == "..lease" || stem == "...lease" {
            assert!(
                reason.contains("is not a session name"),
                "{stem:?} must be refused by the name rule, got {reason:?}; {log}"
            );
        }
    }
    assert!(report.reclaimed.is_empty(), "{report:?}; {log}");
    fixture.assert_untouched(&planted, &log);
    #[cfg(unix)]
    {
        assert!(fixture.parent.join("a").join("sentinel").is_file(), "{log}");
        assert!(
            fixture.outer.join("elsewhere").join("sentinel").is_file(),
            "{log}"
        );
    }
}

/// The containment check on its own (module docs, check 2): a root that
/// does not resolve to a direct child of the parent is refused even if a
/// name got past the name rule.
#[test]
fn containment_check_refuses_a_root_outside_the_parent() {
    let log = TestLog::new("containment_check_refuses_a_root_outside_the_parent");
    let fixture = DotFixture::new();
    let held = HeldParent::open(&fixture.parent).unwrap();
    for name in [".", ".."] {
        let vetted = vet_session_root(&held, name).unwrap();
        assert!(
            matches!(vetted, Vetted::Refused(_)),
            "{name:?}: {vetted:?}; {log}"
        );
    }
    let name = fixture.live.root().file_name().unwrap().to_str().unwrap().to_owned();
    let vetted = vet_session_root(&held, &name).unwrap();
    assert!(matches!(vetted, Vetted::Directory(_)), "{vetted:?}; {log}");
    #[cfg(unix)]
    {
        let link = format!("{INTERPOSE_SESSION_PREFIX}0123456789abcdef");
        std::os::unix::fs::symlink(&fixture.outer, fixture.parent.join(&link)).unwrap();
        let vetted = vet_session_root(&held, &link).unwrap();
        assert!(matches!(vetted, Vetted::Refused(_)), "{vetted:?}; {log}");
    }
    fixture.assert_untouched(&[], &log);
}

/// The sweep works in the directory it opened: if a directory above the
/// swept one is renamed away and replaced by a link between the lock and
/// the delete, the sweep still removes the stale session it locked — not a
/// same-named session the swept path now leads to.
#[cfg(unix)]
#[test]
fn sweep_deletes_in_the_directory_it_holds_when_the_path_is_swapped() {
    let mut log = TestLog::new("sweep_deletes_in_the_directory_it_holds_when_the_path_is_swapped");
    let scratch = tempfile::tempdir().unwrap();
    let a = scratch.path().join("a");
    let a_moved = scratch.path().join("a-moved");
    let b = scratch.path().join("b");
    let name = format!("{INTERPOSE_SESSION_PREFIX}0123456789abcdef");
    let stale = a.join("parent").join(&name);
    std::fs::create_dir_all(stale.join("upper")).unwrap();
    std::fs::write(stale.join("upper").join("f"), b"x").unwrap();
    std::fs::write(a.join("parent").join(format!("{name}{LEASE_SUFFIX}")), b"").unwrap();
    let victim = b.join("parent").join(&name);
    std::fs::create_dir_all(&victim).unwrap();
    std::fs::write(victim.join("sentinel"), b"victim").unwrap();

    let (a_hook, a_moved_hook, b_hook) = (a.clone(), a_moved.clone(), b.clone());
    BEFORE_REMOVE_HOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |_root: &Path| {
            std::fs::rename(&a_hook, &a_moved_hook).unwrap();
            std::os::unix::fs::symlink(&b_hook, &a_hook).unwrap();
        }));
    });
    let report = sweep_stale_sessions(&a.join("parent"));
    BEFORE_REMOVE_HOOK.with(|hook| *hook.borrow_mut() = None);
    log.line(format!(
        "sweep={report:?} a-moved/parent={:?} b/parent={:?}",
        entries(&a_moved.join("parent")),
        entries(&b.join("parent"))
    ));
    assert!(
        victim.join("sentinel").is_file(),
        "the sweep deleted through the swapped path; {log}"
    );
    assert!(
        !a_moved.join("parent").join(&name).exists(),
        "the locked stale session was not removed; {log}"
    );
    assert!(
        !a_moved.join("parent").join(format!("{name}{LEASE_SUFFIX}")).exists(),
        "its lease was not removed; {log}"
    );
    assert_eq!(report.reclaimed.len(), 1, "{report:?}; {log}");
}

/// Runs `cmd /c mklink /J <link> <target>` (no privilege needed).
#[cfg(windows)]
fn junction(link: &Path, target: &Path) {
    use ah_process_output::ReliableOutput as _;
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
    let output = Command::new(Path::new(&system_root).join(r"System32\cmd.exe"))
        .args(["/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .reliable_output()
        .expect("run mklink");
    assert!(output.status.success(), "mklink /J failed: {output:?}");
}

/// A session root that is a junction to a directory outside is refused
/// (Windows): not followed, not removed, its lease kept and reported.
#[cfg(windows)]
#[test]
fn sweep_never_follows_a_junction_session_root() {
    let mut log = TestLog::new("sweep_never_follows_a_junction_session_root");
    let fixture = DotFixture::new();
    let elsewhere = fixture.outer.join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("sentinel"), b"elsewhere").unwrap();
    let name = format!("{INTERPOSE_SESSION_PREFIX}0123456789abcdef");
    let link = fixture.parent.join(&name);
    junction(&link, &elsewhere);
    let lease = format!("{name}{LEASE_SUFFIX}");
    std::fs::write(fixture.parent.join(&lease), b"").unwrap();

    let report = sweep_stale_sessions(&fixture.parent);
    log.line(format!(
        "sweep={report:?} parent={:?}",
        entries(&fixture.parent)
    ));
    assert!(
        elsewhere.join("sentinel").is_file(),
        "the sweep followed a junction out of the parent; {log}"
    );
    assert!(
        std::fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink()),
        "a refused root must be left as it is; {log}"
    );
    let rejected: Vec<&PathBuf> = report.rejected.iter().map(|(p, _)| p).collect();
    assert_eq!(
        rejected,
        vec![&fixture.parent.join(&lease)],
        "{report:?}; {log}"
    );
    assert!(report.reclaimed.is_empty(), "{report:?}; {log}");
    fixture.assert_untouched(&[lease.as_str()], &log);
}

/// The owner's teardown refuses a root swapped for a junction (Windows).
#[cfg(windows)]
#[test]
fn teardown_refuses_a_root_swapped_for_a_junction() {
    let mut log = TestLog::new("teardown_refuses_a_root_swapped_for_a_junction");
    let scratch = tempfile::tempdir().unwrap();
    let parent = scratch.path().join("parent");
    let elsewhere = scratch.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("sentinel"), b"elsewhere").unwrap();
    let session = SessionBackstore::create_in(&parent, INTERPOSE_SESSION_PREFIX)
        .unwrap()
        .with_teardown_budget(Duration::from_millis(100));
    let root = session.root().to_path_buf();
    let lease = session.lease_path().to_path_buf();
    std::fs::remove_dir(&root).unwrap();
    junction(&root, &elsewhere);

    let outcome = session.close();
    log.line(format!("outcome={outcome:?} parent={:?}", entries(&parent)));
    assert!(
        matches!(outcome, TeardownOutcome::Retained(_)),
        "{outcome:?}; {log}"
    );
    assert!(elsewhere.join("sentinel").is_file(), "{log}");
    assert!(
        std::fs::symlink_metadata(&root).is_ok_and(|m| m.file_type().is_symlink()),
        "{log}"
    );
    assert!(lease.is_file(), "the lease must be kept; {log}");
}

/// A lease replaced by a FIFO is refused: by the sweep's examination, and
/// by `open_lease` itself should the swap come after that examination (it
/// opens `O_NONBLOCK` and checks that it opened a regular file).
#[cfg(unix)]
#[test]
fn a_lease_that_is_a_fifo_is_refused() {
    use std::os::unix::ffi::OsStrExt as _;
    let mut log = TestLog::new("a_lease_that_is_a_fifo_is_refused");
    let fixture = DotFixture::new();
    let lease = format!("{INTERPOSE_SESSION_PREFIX}0123456789abcdef{LEASE_SUFFIX}");
    let path = std::ffi::CString::new(fixture.parent.join(&lease).as_os_str().as_bytes()).unwrap();
    // SAFETY: `path` is a valid NUL-terminated string.
    assert_eq!(
        unsafe { libc::mkfifo(path.as_ptr(), 0o600) },
        0,
        "mkfifo; {log}"
    );

    let held = HeldParent::open(&fixture.parent).unwrap();
    let error = held.open_lease(std::ffi::OsStr::new(&lease)).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{error}; {log}");
    drop(held);

    let report = sweep_stale_sessions(&fixture.parent);
    log.line(format!("sweep={report:?}"));
    let rejected: Vec<&PathBuf> = report.rejected.iter().map(|(p, _)| p).collect();
    assert_eq!(
        rejected,
        vec![&fixture.parent.join(&lease)],
        "{report:?}; {log}"
    );
    fixture.assert_untouched(&[], &log);
}

/// A root replaced by another directory between its examination and its
/// opening — here a live session renamed into the stale session's name —
/// is refused, not retried (a retry would accept the newcomer).
#[cfg(unix)]
#[test]
fn a_root_replaced_between_examination_and_opening_is_refused() {
    let mut log = TestLog::new("a_root_replaced_between_examination_and_opening_is_refused");
    let fixture = DotFixture::new();
    let name = format!("{INTERPOSE_SESSION_PREFIX}0123456789abcdef");
    let stale = fixture.parent.join(&name);
    std::fs::create_dir(&stale).unwrap();
    std::fs::write(stale.join("stale"), b"stale").unwrap();
    let lease = format!("{name}{LEASE_SUFFIX}");
    std::fs::write(fixture.parent.join(&lease), b"").unwrap();

    let live_root = fixture.live.root().to_path_buf();
    let (stale_hook, moved_hook) = (stale.clone(), fixture.parent.join("stale-moved"));
    let mut armed = true;
    AFTER_ROOT_STAT_HOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |root: &Path| {
            if armed && root == stale_hook {
                armed = false;
                std::fs::rename(&stale_hook, &moved_hook).unwrap();
                std::fs::rename(&live_root, &stale_hook).unwrap();
            }
        }));
    });
    let report = sweep_stale_sessions(&fixture.parent);
    AFTER_ROOT_STAT_HOOK.with(|hook| *hook.borrow_mut() = None);
    log.line(format!(
        "sweep={report:?} parent={:?}",
        entries(&fixture.parent)
    ));
    assert_eq!(
        std::fs::read(stale.join("payload.bin")).ok(),
        Some(vec![7u8; 4096]),
        "the live session renamed into the stale name was removed; {log}"
    );
    let rejected: Vec<&PathBuf> = report.rejected.iter().map(|(p, _)| p).collect();
    assert_eq!(
        rejected,
        vec![&fixture.parent.join(&lease)],
        "{report:?}; {log}"
    );
    assert!(report.reclaimed.is_empty(), "{report:?}; {log}");
}

/// The held parent pins the directory on Windows: while it is held, the
/// directory cannot be renamed (its handle has data access and does not
/// share delete); once it is dropped, it can.
#[cfg(windows)]
#[test]
fn a_held_parent_cannot_be_renamed() {
    let log = TestLog::new("a_held_parent_cannot_be_renamed");
    let scratch = tempfile::tempdir().unwrap();
    let parent = scratch.path().join("parent");
    let moved = scratch.path().join("parent-moved");
    std::fs::create_dir(&parent).unwrap();
    let held = HeldParent::open(&parent).unwrap();
    let renamed = std::fs::rename(&parent, &moved);
    assert!(
        renamed.is_err(),
        "a held parent was renamed ({renamed:?}); {log}"
    );
    drop(held);
    std::fs::rename(&parent, &moved).unwrap();
}

/// The same during a sweep, between the lock and the delete (Windows).
#[cfg(windows)]
#[test]
fn a_swept_parent_cannot_be_renamed_during_the_sweep() {
    let mut log = TestLog::new("a_swept_parent_cannot_be_renamed_during_the_sweep");
    let scratch = tempfile::tempdir().unwrap();
    let parent = scratch.path().join("parent");
    let moved = scratch.path().join("parent-moved");
    let name = format!("{INTERPOSE_SESSION_PREFIX}0123456789abcdef");
    std::fs::create_dir_all(parent.join(&name)).unwrap();
    std::fs::write(parent.join(format!("{name}{LEASE_SUFFIX}")), b"").unwrap();

    let result: std::rc::Rc<std::cell::RefCell<Option<io::Result<()>>>> = Default::default();
    let (parent_hook, moved_hook, result_hook) = (parent.clone(), moved.clone(), result.clone());
    BEFORE_REMOVE_HOOK.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |_root: &Path| {
            *result_hook.borrow_mut() = Some(std::fs::rename(&parent_hook, &moved_hook));
        }));
    });
    let report = sweep_stale_sessions(&parent);
    BEFORE_REMOVE_HOOK.with(|hook| *hook.borrow_mut() = None);
    log.line(format!("sweep={report:?}"));
    let renamed = result.borrow_mut().take().expect("the hook ran");
    assert!(
        renamed.is_err(),
        "the swept parent was renamed during the sweep; {log}"
    );
    assert!(parent.is_dir() && !moved.exists(), "{log}");
    assert_eq!(
        report.reclaimed,
        vec![parent.join(&name)],
        "{report:?}; {log}"
    );
}
