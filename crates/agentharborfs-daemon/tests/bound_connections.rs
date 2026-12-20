// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A connection from a process bound to a branch is confined to that
//! branch's scope (WA3b, the four daemon security defects of
//! `issues/2026-11-20-the-interpose-daemon-does-not-confine-bound-connections.org`).
//!
//! Under interpose a hosted session must reach the daemon, because every
//! file operation goes there, so the daemon itself has to keep the session
//! away from the baseline and from other sessions' branches:
//!
//! 1. `snapshot.create` captures the caller's own branch, not the daemon's
//!    default branch (the baseline under interpose);
//! 2. a bound connection cannot rebind itself or another process up or
//!    sideways;
//! 3. a bound connection cannot make a blank branch (it would read the
//!    baseline) nor branch from a snapshot outside its scope;
//! 4. the daemon identifies the caller by the kernel-attested peer process
//!    (`SO_PEERCRED` on Linux, `LOCAL_PEERPID` on macOS) and its kernel
//!    parent, never by the pid and ppid the handshake claims.
//!
//! and the rest of WA3b's A2 (`specs/AgentHarborFS/AgentHarborFS-Control-Messages.md`
//! § Bound control channels):
//!
//! 5. a scoped endpoint (`branch.endpoint`) binds every connection on it,
//!    including one from a process reparented before it first connected;
//!    on the unbound endpoint a process whose kernel-attested ancestor is
//!    bound is scoped even when its parent never connected;
//! 6. daemon-wide requests are `daemon_scope_refused` on a bound channel;
//! 7. `branch.delete` and `close_session` on a bound channel reach only a
//!    strict descendant of the caller's branch (`own_branch_immutable`,
//!    `outside_branch_scope`), and deleting a branch leaves its children;
//! 8. the uid and gid that decide permissions come from the kernel, not the
//!    handshake.
//!
//! No mocks: the real `agentharborfs-daemon` binary serves a temporary
//! socket, the test process is the launcher (an unbound host process), and
//! the "session" is a separate process — this test binary re-executed with
//! [`HELPER_ENV`] naming a scenario — that the launcher binds to a branch, as
//! `ah sandbox` does. Separate processes are required: the daemon decides
//! who the caller is from the kernel, so a second connection from the test
//! process itself would be the launcher.

#![cfg(any(target_os = "linux", target_os = "macos"))]

use agentharborfs_client::{AgentHarborFsClient, ClientConfig, ProcessConfig};
use agentharborfs_proto::Request;
use agentharborfs_proto::Response;
use agentharborfs_proto::messages::{FsRequest, FsResponse};
use ah_process_output::{ReliableOutput, ReliableWaitWithOutput};
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// The scenario a re-executed helper process runs.
const HELPER_ENV: &str = "AGENTHARBORFS_A2_HELPER_SCENARIO";
/// The daemon socket the helper connects to.
const SOCKET_ENV: &str = "AGENTHARBORFS_A2_SOCKET";
/// The workspace (the daemon's lower directory).
const LOWER_ENV: &str = "AGENTHARBORFS_A2_LOWER";
/// Scenario arguments, as `key=value;key=value`.
const ARGS_ENV: &str = "AGENTHARBORFS_A2_ARGS";
/// Lines the helper prints for the launcher start with this prefix.
const OUT_PREFIX: &str = "A2OUT ";

const DEFAULT_BRANCH: &str = "0000000000000000";
/// A well-formed snapshot id the daemon does not hold.
const UNKNOWN_SNAPSHOT: &str = "ffffffffffffffffffffffffffffffff";

// ---------------------------------------------------------------------------
// The launcher side
// ---------------------------------------------------------------------------

struct Daemon {
    child: Child,
    socket: PathBuf,
    lower: PathBuf,
    /// The `Persistent` backstore root, for a daemon that keeps its store.
    backstore: Option<PathBuf>,
    restarts: u32,
    _dir: tempfile::TempDir,
}

/// Start `agentharborfs-daemon` serving `socket` over `lower`, persistent on
/// `backstore` when one is given, and wait for its socket.
fn spawn_daemon(
    dir: &Path,
    socket: &Path,
    lower: &Path,
    backstore: Option<&Path>,
    generation: u32,
) -> Child {
    let log = fs::File::create(dir.join(format!("daemon-{generation}.log"))).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_agentharborfs-daemon"));
    command.arg(socket).arg("--lower-dir").arg(lower);
    if let Some(backstore) = backstore {
        command
            .arg("--backstore-mode")
            .arg("Persistent")
            .arg("--backstore-root")
            .arg(backstore);
    }
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log))
        .spawn()
        .expect("spawn agentharborfs-daemon");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !socket.exists() {
        assert!(
            Instant::now() < deadline,
            "the daemon did not create its socket"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    child
}

impl Daemon {
    fn start(tag: &str) -> Self {
        Self::start_with(tag, false)
    }

    /// Start a daemon; with `persistent`, on a `Persistent` backstore under
    /// the test's directory, so [`Daemon::restart`] reopens the same store.
    fn start_with(tag: &str, persistent: bool) -> Self {
        let dir = tempfile::Builder::new()
            .prefix(&format!("agentharborfs-a2-{tag}-"))
            .tempdir()
            .expect("temporary directory");
        let lower = dir.path().join("workspace");
        fs::create_dir(&lower).unwrap();
        fs::write(lower.join("base.txt"), "baseline\n").unwrap();
        let backstore = persistent.then(|| {
            let backstore = dir.path().join("backstore");
            fs::create_dir(&backstore).unwrap();
            backstore
        });
        let socket = dir.path().join("agentharborfs.sock");
        let child = spawn_daemon(dir.path(), &socket, &lower, backstore.as_deref(), 0);
        // The canonical path: the daemon resolves request paths against it.
        let lower = fs::canonicalize(&lower).unwrap();
        Daemon {
            child,
            socket,
            lower,
            backstore,
            restarts: 0,
            _dir: dir,
        }
    }

    /// Stop this daemon and start a new one on the same lower directory
    /// and backstore, serving a new socket. Only a persistent daemon keeps
    /// its branches across this.
    fn restart(&mut self) {
        // Only the daemon this test started.
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.restarts += 1;
        let dir = self._dir.path().to_path_buf();
        self.socket = dir.join(format!("agentharborfs-{}.sock", self.restarts));
        self.child = spawn_daemon(
            &dir,
            &self.socket,
            &self.lower,
            self.backstore.as_deref(),
            self.restarts,
        );
    }

    fn connect(&self) -> AgentHarborFsClient {
        connect(&self.socket, None)
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        // Only the daemon this test started.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A helper process waiting on stdin until the launcher has bound it.
struct Session {
    child: Child,
}

impl Session {
    /// Re-execute this test binary as a helper running `scenario`. It does
    /// not touch the daemon before [`Session::go`].
    fn spawn(daemon: &Daemon, scenario: &str, args: &[(&str, &str)]) -> Self {
        let child = helper_command(&daemon.socket, &daemon.lower, scenario, args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn the helper process");
        Session { child }
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Release the helper and wait for it; panic with its output if it
    /// failed. Returns the `key=value` lines it reported.
    fn go(mut self) -> HashMap<String, String> {
        {
            let mut stdin = self.child.stdin.take().unwrap();
            stdin.write_all(b"go\n").unwrap();
        }
        let output = self.child.reliable_wait_with_output().expect("wait for the helper");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "the helper failed ({}).\n--- stdout\n{stdout}\n--- stderr\n{stderr}",
            output.status
        );
        parse_report(&stdout)
    }
}

fn helper_command(socket: &Path, lower: &Path, scenario: &str, args: &[(&str, &str)]) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "a2_helper_process",
            "--exact",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(HELPER_ENV, scenario)
        .env(SOCKET_ENV, socket)
        .env(LOWER_ENV, lower)
        .env(
            ARGS_ENV,
            args.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(";"),
        );
    command
}

fn parse_report(stdout: &str) -> HashMap<String, String> {
    stdout
        .lines()
        // libtest may print "test a2_helper_process ... " on the same line
        // before the helper's first output.
        .filter_map(|line| line.find(OUT_PREFIX).map(|at| &line[at + OUT_PREFIX.len()..]))
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// A process bound to a branch snapshots that branch, not the daemon's
/// default branch. Red before the fix: `snapshot.create` ignored the caller
/// and captured `BranchId::DEFAULT`, the baseline under interpose, so a
/// branch made from the session's "own" snapshot was a branch of the
/// baseline (defect 1).
#[test]
fn a2_bound_snapshot_captures_the_callers_branch() {
    let daemon = Daemon::start("snapshot");
    let mut launcher = daemon.connect();
    let session_branch = launcher.branch_create_blank(Some("session".into())).unwrap();

    let session = Session::spawn(&daemon, "snapshot-own-branch", &[]);
    launcher.branch_bind(&session_branch.id, Some(session.pid())).unwrap();
    let report = session.go();
    let snapshot = report.get("snapshot").expect("the helper reports its snapshot");

    // Read the snapshot through a branch made from it, in a second process
    // bound there.
    let from_snapshot = launcher.branch_create(snapshot, Some("from-snapshot".into())).unwrap();
    let reader = Session::spawn(&daemon, "report-files", &[]);
    launcher.branch_bind(&from_snapshot.id, Some(reader.pid())).unwrap();
    let files = reader.go();
    assert_eq!(
        files.get("written_in_session").map(String::as_str),
        Some("true"),
        "the snapshot must hold the file the session wrote in its own branch"
    );
    assert_eq!(
        files.get("base").map(String::as_str),
        Some("false"),
        "the snapshot must not hold the baseline file the session deleted in its own branch"
    );

    // An unbound caller that names no branch still snapshots its own, the
    // default branch, as before.
    let default_snapshot = launcher.snapshot_create(None, None).unwrap();
    let from_default = launcher.branch_create(&default_snapshot.id, None).unwrap();
    let reader = Session::spawn(&daemon, "report-files", &[]);
    launcher.branch_bind(&from_default.id, Some(reader.pid())).unwrap();
    let files = reader.go();
    assert_eq!(
        files.get("written_in_session").map(String::as_str),
        Some("false")
    );
    assert_eq!(files.get("base").map(String::as_str), Some("true"));
}

/// A bound process cannot rebind itself or anyone else up or sideways, and
/// stays in its own branch after each attempt. Red before the fix:
/// `branch.bind` bound any pid to any branch from any connection
/// (defect 2).
#[test]
fn e2e_a2_hosted_session_cannot_rebind() {
    let daemon = Daemon::start("rebind");
    let mut launcher = daemon.connect();
    let own = launcher.branch_create_blank(Some("own".into())).unwrap();
    let sibling = launcher.branch_create_blank(Some("sibling".into())).unwrap();

    let launcher_pid = std::process::id().to_string();
    let session = Session::spawn(
        &daemon,
        "attempt-rebind",
        &[
            ("sibling", &sibling.id),
            ("launcher_pid", &launcher_pid),
            ("own", &own.id),
        ],
    );
    launcher.branch_bind(&own.id, Some(session.pid())).unwrap();
    session.go();

    // The launcher was not moved into the sibling: an unbound connection
    // still makes a blank branch, which a bound one may not.
    launcher
        .branch_create_blank(Some("launcher-still-unbound".into()))
        .expect("the launcher must still be unbound");
}

/// A bound process cannot branch or snapshot the baseline, a sibling or an
/// id the daemon does not hold, sees only its own snapshots and branches,
/// and cannot loosen its path policy; it can still branch its own
/// snapshot. Red before the fix: an empty `from` made a blank branch over
/// the baseline from any connection (defect 3), `branch_id` was ignored,
/// and the lists showed everything.
#[test]
fn e2e_a2_hosted_session_cannot_branch_from_the_baseline() {
    let daemon = Daemon::start("baseline");
    let mut launcher = daemon.connect();
    let baseline_snapshot = launcher.snapshot_create(Some("baseline".into()), None).unwrap();
    let own = launcher.branch_create_blank(Some("own".into())).unwrap();
    let sibling = launcher.branch_create_blank(Some("sibling".into())).unwrap();
    let branches_before = launcher.branch_list().unwrap().len();

    let session = Session::spawn(
        &daemon,
        "attempt-baseline",
        &[
            ("baseline_snapshot", &baseline_snapshot.id),
            ("sibling", &sibling.id),
            ("own", &own.id),
        ],
    );
    launcher.branch_bind(&own.id, Some(session.pid())).unwrap();
    let report = session.go();
    let child = report.get("child").expect("the helper reports the branch it made");

    // The only branch the session added is the one made from its own
    // snapshot; every refused request left nothing behind.
    let branches_after = launcher.branch_list().unwrap();
    assert_eq!(
        branches_after.len(),
        branches_before + 1,
        "refused requests must not allocate branches: {branches_after:?}"
    );
    assert!(branches_after.iter().any(|b| &b.id == child));
}

/// The daemon decides who the caller is from the kernel, not from the
/// handshake: a bound process claiming the launcher's pid is still
/// confined, and so is its child claiming an unbound parent. Red before
/// the fix: the Unix daemon took pid and ppid from the handshake
/// (defect 4).
#[test]
fn a2_scope_comes_from_the_kernel_pid() {
    let daemon = Daemon::start("kernel-pid");
    let mut launcher = daemon.connect();
    let own = launcher.branch_create_blank(Some("own".into())).unwrap();

    let launcher_pid = std::process::id().to_string();
    let session = Session::spawn(
        &daemon,
        "claim-launcher-then-spawn",
        &[("launcher_pid", &launcher_pid)],
    );
    launcher.branch_bind(&own.id, Some(session.pid())).unwrap();
    let report = session.go();
    assert_eq!(
        report.get("grandchild").map(String::as_str),
        Some("confined")
    );
}

/// A connection on a branch's scoped endpoint is bound to that branch's
/// scope whatever process makes it: a raw client claiming the launcher's
/// pid, and a process that was reparented before it first connected (so no
/// parent link leads to a bound process). On the unbound endpoint a process
/// whose kernel-attested ancestor is bound is scoped even when the process
/// between them never connected. Red before: there was no `branch.endpoint`,
/// and inheritance followed only processes that had connected.
#[test]
fn a2_scope_comes_from_the_scoped_endpoint() {
    let daemon = Daemon::start("endpoint");
    let mut launcher = daemon.connect();
    let own = launcher.branch_create_blank(Some("own".into())).unwrap();
    let endpoint = launcher.branch_endpoint(&own.id).expect("branch.endpoint");
    assert_ne!(
        endpoint, daemon.socket,
        "a scoped endpoint is a socket of its own"
    );
    assert_eq!(
        launcher.branch_endpoint(&own.id).unwrap(),
        endpoint,
        "asking again for the same branch answers the same endpoint"
    );
    let endpoint_arg = endpoint.to_string_lossy().into_owned();
    let launcher_pid = std::process::id().to_string();

    // A raw client on the endpoint that nobody bound, claiming the
    // launcher's pid.
    let raw = Session::spawn(
        &daemon,
        "raw-on-endpoint",
        &[
            ("endpoint", &endpoint_arg),
            ("launcher_pid", &launcher_pid),
            ("own", &own.id),
        ],
    );
    raw.go();
    assert!(
        !exists(&mut launcher, &daemon.lower.join("endpoint-marker.txt")),
        "a write on the scoped endpoint must land in its branch, not the default branch"
    );

    // A process bound by its launcher starts one that is reparented before
    // it connects.
    let out = daemon._dir.path().join("reparented.out");
    let out_arg = out.to_string_lossy().into_owned();
    let session = Session::spawn(
        &daemon,
        "double-fork",
        &[("endpoint", &endpoint_arg), ("out", &out_arg)],
    );
    launcher.branch_bind(&own.id, Some(session.pid())).unwrap();
    let report = session.go();
    assert_eq!(
        report.get("reparented_on_endpoint").map(String::as_str),
        Some("confined"),
        "a reparented process on the scoped endpoint must be scoped"
    );
    // Negative control: the same process on the unbound endpoint has no
    // bound ancestor any more, which is why hosted sessions get only the
    // scoped endpoint.
    assert_eq!(
        report.get("reparented_on_unbound").map(String::as_str),
        Some("unbound")
    );

    // On the unbound endpoint, a grandchild whose parent (a shell) never
    // connects inherits its bound grandparent's binding from the kernel's
    // parent links.
    let session = Session::spawn(&daemon, "spawn-through-shell", &[]);
    launcher.branch_bind(&own.id, Some(session.pid())).unwrap();
    let report = session.go();
    assert_eq!(
        report.get("grandchild").map(String::as_str),
        Some("confined")
    );
}

/// Daemon-wide requests are refused on a bound channel with
/// `daemon_scope_refused` and are not refused on an unbound one. Red
/// before: the `daemon_state.*` queries were served on a bound channel.
/// (`snapshot.export` is not daemon-wide: it is served only on a bound
/// channel, `a2_snapshot_export_is_served_only_on_a_bound_connection`.)
#[test]
fn a2_daemon_wide_operations_are_refused_on_a_bound_channel() {
    let daemon = Daemon::start("daemon-wide");
    let mut launcher = daemon.connect();
    let own = launcher.branch_create_blank(Some("own".into())).unwrap();

    let session = Session::spawn(&daemon, "attempt-daemon-wide", &[]);
    launcher.branch_bind(&own.id, Some(session.pid())).unwrap();
    let report = session.go();
    let snapshot = report.get("snapshot").expect("the helper reports its snapshot");

    // The same requests on the launcher's unbound connection are not
    // refused by the bound-channel gate.
    for (what, request) in daemon_wide_requests(snapshot) {
        let response = launcher.send_request(request).unwrap();
        if let Response::Error(err) = &response {
            let text = String::from_utf8_lossy(&err.error);
            assert!(
                !text.contains("daemon_scope_refused"),
                "'{what}' must not be refused on an unbound connection: {text}"
            );
        }
    }
}

/// `snapshot.export` is served only on a connection bound to the snapshot's
/// scope, and the export is handed to that connection's own uid, in its own
/// 0700 directory beside the daemon's socket; on an unbound connection an
/// export, and an export's release, are `unbound_export_refused`
/// (SEC-361: the root daemon exported into the shared `/tmp` for
/// anyone who could open its socket). Red before: the launcher's unbound
/// connection exported the session's snapshot, and the bound session's
/// export of its own snapshot was refused as daemon-wide. The bound
/// session's export is also the control: a normal export still works.
#[test]
fn a2_snapshot_export_is_served_only_on_a_bound_connection() {
    let daemon = Daemon::start("export-bound");
    let mut launcher = daemon.connect();
    let own = launcher.branch_create_blank(Some("own".into())).unwrap();

    let session = Session::spawn(&daemon, "export-own-snapshot", &[]);
    launcher.branch_bind(&own.id, Some(session.pid())).unwrap();
    let report = session.go();
    let snapshot = report.get("snapshot").expect("the helper reports its snapshot");
    let export = PathBuf::from(report.get("export").expect("the helper reports its export"));

    // The control: the bound session's export was served, outside `/tmp`,
    // in a 0700 directory of the session's own uid, and holds the workspace.
    assert_eq!(
        report.get("export_content").map(String::as_str),
        Some("baseline\\n"),
        "the bound export holds the snapshot's content"
    );
    assert!(
        export.starts_with(daemon.socket.parent().unwrap()),
        "the export {} is beside the daemon's socket, not in a shared directory",
        export.display()
    );
    {
        use std::os::unix::fs::MetadataExt;
        let user_dir = fs::symlink_metadata(export.parent().unwrap()).unwrap();
        // SAFETY: geteuid has no preconditions.
        let me = unsafe { libc::geteuid() };
        assert_eq!(
            user_dir.uid(),
            me,
            "the export directory is the requester's"
        );
        assert_eq!(
            user_dir.mode() & 0o777,
            0o700,
            "the export directory is private"
        );
    }
    assert_eq!(
        report.get("released").map(String::as_str),
        Some("yes"),
        "the bound session releases its own export"
    );
    assert!(!export.exists(), "a released export is removed");

    // An unbound connection — anyone who can open the socket — exports
    // nothing, and releases nothing.
    expect_refused(
        "snapshot.export on an unbound connection",
        launcher.snapshot_export(snapshot, None).map(|_| ()),
        "unbound_export_refused",
    );
    expect_refused(
        "snapshot.export release on an unbound connection",
        launcher.snapshot_export_release("agentharborfs-export-1"),
        "unbound_export_refused",
    );
}

/// Bound in `B`, a process may delete its child `C`; `C`'s own child `D`
/// stays (D1: deleting a branch deletes that branch only). Bound in `C`,
/// deleting `B` is `outside_branch_scope` and deleting or closing `C`
/// itself is `own_branch_immutable`. Red before: the interpose daemon did
/// not serve `branch.delete` ("unsupported request"), and `close_session`
/// was checked only by its token.
#[test]
fn a2_a_parent_may_delete_its_child_but_not_the_reverse() {
    let daemon = Daemon::start("delete-scope");
    let mut launcher = daemon.connect();
    let b = launcher.branch_create_blank(Some("b".into())).unwrap();
    let b_token = b.cleanup_token.clone().expect("branch.create returns a cleanup token");

    let session = Session::spawn(
        &daemon,
        "tree-delete",
        &[("b", &b.id), ("b_token", &b_token)],
    );
    launcher.branch_bind(&b.id, Some(session.pid())).unwrap();
    let report = session.go();
    let c = report.get("c").expect("the helper reports C");
    let d = report.get("d").expect("the helper reports D");

    let listed: Vec<String> = launcher.branch_list().unwrap().into_iter().map(|x| x.id).collect();
    assert!(listed.contains(&b.id), "B is intact: {listed:?}");
    assert!(
        listed.contains(d),
        "C's child D stays after C is deleted: {listed:?}"
    );
    assert!(!listed.contains(c), "C is deleted: {listed:?}");
    // D1: D keeps C as its recorded parent after C is gone.
    let d_record = launcher.branch_list().unwrap().into_iter().find(|x| &x.id == d).unwrap();
    assert_eq!(d_record.parent_branch.as_deref(), Some(c.as_str()));
}

/// `snapshot.delete` on a bound channel reaches only a snapshot in the
/// caller's scope (`AgentHarborFS-Control-Messages.md` § Bound control
/// channels, the allowed-operations table): the baseline snapshot, a
/// sibling's snapshot and an id the daemon does not hold are all
/// `outside_branch_scope` and stay listed, while the session's own snapshot
/// is deleted. Seen red (2026-11-26) by removing the daemon's
/// `Request::SnapshotDelete` scope arm: the bound session deleted the
/// baseline and the sibling's snapshots.
#[test]
fn a2_bound_snapshot_delete_reaches_only_its_scope() {
    let daemon = Daemon::start("snapshot-delete-scope");
    let mut launcher = daemon.connect();
    let baseline_snapshot = launcher.snapshot_create(Some("baseline".into()), None).unwrap();
    let own = launcher.branch_create_blank(Some("own".into())).unwrap();
    let sibling = launcher.branch_create_blank(Some("sibling".into())).unwrap();
    let sibling_snapshot = launcher
        .snapshot_create(Some("sibling-snap".into()), Some(sibling.id.clone()))
        .unwrap();

    let session = Session::spawn(
        &daemon,
        "attempt-snapshot-delete",
        &[
            ("baseline_snapshot", &baseline_snapshot.id),
            ("sibling_snapshot", &sibling_snapshot.id),
        ],
    );
    launcher.branch_bind(&own.id, Some(session.pid())).unwrap();
    let report = session.go();
    let own_snapshot = report.get("own_snapshot").expect("the helper reports its snapshot");

    let listed: Vec<String> = launcher.snapshot_list().unwrap().into_iter().map(|s| s.id).collect();
    assert!(
        listed.contains(&baseline_snapshot.id),
        "the baseline snapshot survives the bound delete: {listed:?}"
    );
    assert!(
        listed.contains(&sibling_snapshot.id),
        "the sibling's snapshot survives the bound delete: {listed:?}"
    );
    assert!(
        !listed.contains(own_snapshot),
        "the session's own snapshot is deleted: {listed:?}"
    );
}

/// The uid and gid that decide permissions and ownership come from the
/// kernel: a client claiming another uid and gid still creates files owned
/// by its real ones. Red before: the handshake's uid and gid were used.
#[test]
fn a2_permission_identity_comes_from_the_kernel() {
    let daemon = Daemon::start("kernel-uid");
    let mut launcher = daemon.connect();
    let own = launcher.branch_create_blank(Some("own".into())).unwrap();
    let session = Session::spawn(&daemon, "claim-another-uid", &[]);
    launcher.branch_bind(&own.id, Some(session.pid())).unwrap();
    let report = session.go();
    let me = ProcessConfig::current_process().unwrap();
    assert_eq!(
        report.get("uid").map(String::as_str),
        Some(me.uid.to_string().as_str()),
        "a created file is owned by the kernel's uid, not the claimed one"
    );
    assert_eq!(
        report.get("gid").map(String::as_str),
        Some(me.gid.to_string().as_str()),
        "a created file is owned by the kernel's gid, not the claimed one"
    );
}

/// The scope of a bound channel survives a daemon restart: the server
/// records which bound channel created each branch and snapshot
/// (`created_within`, `AgentHarborFS-Control-Messages.md` § Bound control
/// channels) in the persistent store with the object itself
/// (`AgentHarborFS-Persistence.md`). After a restart, a process the launcher
/// binds to `B` again still reaches the child `C` and the snapshot `S` a
/// process bound to `B` created before, and still not a sibling. Red before:
/// the daemon kept those records in memory only, so after a restart `C` and
/// `S` were outside `B`'s scope.
#[test]
fn a2_scope_survives_a_daemon_restart() {
    let mut daemon = Daemon::start_with("restart-scope", true);
    let mut launcher = daemon.connect();
    let b = launcher.branch_create_blank(Some("b".into())).unwrap();
    let sibling = launcher.branch_create_blank(Some("sibling".into())).unwrap();
    let session = Session::spawn(&daemon, "create-child", &[]);
    launcher.branch_bind(&b.id, Some(session.pid())).unwrap();
    let report = session.go();
    let c = report.get("c").cloned().expect("the helper reports C");
    let s = report.get("s").cloned().expect("the helper reports S");
    drop(launcher);

    daemon.restart();
    let mut launcher = daemon.connect();
    let listed: Vec<String> = launcher.branch_list().unwrap().into_iter().map(|x| x.id).collect();
    assert!(
        listed.contains(&c) && listed.contains(&b.id),
        "the persistent store keeps B and C: {listed:?}"
    );
    let session = Session::spawn(
        &daemon,
        "reach-child-after-restart",
        &[("c", &c), ("s", &s), ("sibling", &sibling.id)],
    );
    launcher.branch_bind(&b.id, Some(session.pid())).unwrap();
    session.go();
}

/// `branch.list` and `snapshot.list` answer at the version they were asked
/// (`AgentHarborFS-Control-Messages.md` § Versioning): version 1 in the
/// layout every older client decodes, version 2 with the genesis facts, an
/// unknown version with an error. A snapshot whose source branch was
/// deleted is listed as an orphan: the one a live branch was made from,
/// and the one no branch was made from, which stays as an explicit
/// snapshot (`AgentHarborFS-Snapshots-and-Branching.md`, Branch
/// Identification). Red before: one layout for every version, which an
/// older client could not decode, and no orphan flag on the wire.
#[test]
fn wa3b_lists_answer_at_the_version_asked() {
    let daemon = Daemon::start("list-versions");
    let mut launcher = daemon.connect();
    let b = launcher.branch_create_blank(Some("b".into())).unwrap();
    let s1 = launcher.snapshot_create(Some("s1".into()), Some(b.id.clone())).unwrap();
    let s2 = launcher.snapshot_create(Some("s2".into()), Some(b.id.clone())).unwrap();
    let c = launcher.branch_create(&s1.id, Some("c".into())).unwrap();

    // Version 1: the original layout, no genesis facts.
    match launcher.send_request(Request::branch_list()).unwrap() {
        Response::BranchList(list) => assert!(
            list.branches.iter().any(|x| x.id == c.id.as_bytes()),
            "a v1 list lists C"
        ),
        other => panic!("branch.list v1 must answer BranchList, got {other:?}"),
    }
    match launcher.send_request(Request::snapshot_list()).unwrap() {
        Response::SnapshotList(list) => assert_eq!(list.snapshots.len(), 2),
        other => panic!("snapshot.list v1 must answer SnapshotList, got {other:?}"),
    }
    // An unknown version is refused, not answered in some layout.
    for request in [
        Request::BranchList(b"3".to_vec()),
        Request::SnapshotList(b"3".to_vec()),
    ] {
        match launcher.send_request(request).unwrap() {
            Response::Error(err) => assert!(
                String::from_utf8_lossy(&err.error).contains("version"),
                "the refusal names the version"
            ),
            other => panic!("an unknown version must be refused, got {other:?}"),
        }
    }

    // Version 2 (what the client asks): C's parent is B.
    let c_record = launcher.branch_list().unwrap().into_iter().find(|x| x.id == c.id).unwrap();
    assert!(c_record.genesis_reported);
    assert_eq!(c_record.parent_branch.as_deref(), Some(b.id.as_str()));
    let snapshots = launcher.snapshot_list().unwrap();
    for snapshot in &snapshots {
        assert!(snapshot.genesis_reported);
        assert_eq!(snapshot.source_branch.as_deref(), Some(b.id.as_str()));
        assert!(!snapshot.orphaned, "B is live: {snapshot:?}");
    }

    // Deleting B leaves both snapshots, as orphans: s1 for C, s2 because
    // nothing deletes an explicit snapshot but `snapshot.delete`.
    launcher.branch_delete(&b.id, false).unwrap();
    let snapshots = launcher.snapshot_list().unwrap();
    for id in [&s1.id, &s2.id] {
        let snapshot = snapshots
            .iter()
            .find(|x| &x.id == id)
            .unwrap_or_else(|| panic!("snapshot {id} stays after its branch is deleted"));
        assert!(
            snapshot.orphaned,
            "its source branch is deleted: {snapshot:?}"
        );
        assert_eq!(snapshot.source_branch.as_deref(), Some(b.id.as_str()));
    }
    let c_record = launcher.branch_list().unwrap().into_iter().find(|x| x.id == c.id).unwrap();
    assert_eq!(c_record.parent_branch.as_deref(), Some(b.id.as_str()));

    // C was the last branch made from s1: deleting it releases s1; s2 stays.
    launcher.branch_delete(&c.id, false).unwrap();
    let ids: Vec<String> = launcher.snapshot_list().unwrap().into_iter().map(|x| x.id).collect();
    assert!(
        !ids.contains(&s1.id),
        "s1 goes with its last dependent: {ids:?}"
    );
    assert!(
        ids.contains(&s2.id),
        "s2 stays as an explicit snapshot: {ids:?}"
    );
}

/// The daemon-wide requests of the refusal table.
fn daemon_wide_requests(_snapshot: &str) -> Vec<(&'static str, Request)> {
    use agentharborfs_proto::messages::DaemonStateBackstoreRequest;
    vec![
        (
            "interpose.set",
            Request::interpose_setget("max_copy_bytes".into(), Some("1".into())),
        ),
        ("daemon_state.processes", Request::daemon_state_processes()),
        ("daemon_state.stats", Request::daemon_state_stats()),
        ("handles.list", Request::handles_list("/".into())),
        (
            "daemon_state.filesystem",
            Request::daemon_state_filesystem(2, false, 0),
        ),
        (
            "daemon_state.backstore",
            Request::DaemonStateBackstore(DaemonStateBackstoreRequest {
                data: b"1".to_vec(),
            }),
        ),
    ]
}

// ---------------------------------------------------------------------------
// The helper side
// ---------------------------------------------------------------------------

/// Entry point of a re-executed helper. Ignored so a plain test run skips
/// it; it does nothing without [`HELPER_ENV`].
#[test]
#[ignore = "helper process for the bound-connection tests; they run it"]
fn a2_helper_process() {
    let Ok(scenario) = std::env::var(HELPER_ENV) else {
        return;
    };
    // Wait until the launcher has bound this process, when it does.
    if scenario != "claimed-unbound-parent" && scenario != "reparented" {
        let mut line = String::new();
        BufReader::new(std::io::stdin()).read_line(&mut line).unwrap();
    }
    let socket = PathBuf::from(std::env::var(SOCKET_ENV).unwrap());
    let lower = PathBuf::from(std::env::var(LOWER_ENV).unwrap());
    let args: HashMap<String, String> = std::env::var(ARGS_ENV)
        .unwrap_or_default()
        .split(';')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let arg = |k: &str| args.get(k).cloned().unwrap_or_else(|| panic!("missing arg {k}"));

    match scenario.as_str() {
        "snapshot-own-branch" => {
            let mut client = connect(&socket, None);
            write_file(
                &mut client,
                &lower.join("written-in-session.txt"),
                b"session\n",
            );
            unlink(&mut client, &lower.join("base.txt"));
            let snapshot = client.snapshot_create(None, None).expect("snapshot own branch");
            report("snapshot", &snapshot.id);
        }
        "report-files" => {
            let mut client = connect(&socket, None);
            let written = exists(&mut client, &lower.join("written-in-session.txt"));
            let base = exists(&mut client, &lower.join("base.txt"));
            report("written_in_session", &written.to_string());
            report("base", &base.to_string());
        }
        "attempt-rebind" => {
            let mut client = connect(&socket, None);
            let marker = lower.join("own-marker.txt");
            write_file(&mut client, &marker, b"own\n");
            let sibling = arg("sibling");
            let launcher_pid: u32 = arg("launcher_pid").parse().unwrap();
            for (what, result) in [
                (
                    "bind self to the sibling",
                    client.branch_bind(&sibling, None),
                ),
                (
                    "bind self to the default branch",
                    client.branch_bind(DEFAULT_BRANCH, None),
                ),
                (
                    "bind the launcher to the sibling",
                    client.branch_bind(&sibling, Some(launcher_pid)),
                ),
            ] {
                expect_refused(what, result.map(|_| ()), "bound_connection_rebind");
                assert!(
                    exists(&mut client, &marker),
                    "after the refused '{what}' the process must still be in its own branch"
                );
            }
            let unbind = client.send_request(Request::branch_unbind(None)).unwrap();
            expect_refused("unbind", response_result(unbind), "bound_connection_rebind");
            assert!(exists(&mut client, &marker));
            // Binding itself to its own branch again is no change, and
            // allowed (the shim does it when it connects).
            client
                .branch_bind(&arg("own"), None)
                .expect("rebinding to its own branch is allowed");
        }
        "attempt-baseline" => {
            let mut client = connect(&socket, None);
            let baseline_snapshot = arg("baseline_snapshot");
            let sibling = arg("sibling");
            let own = arg("own");
            for (what, result) in [
                (
                    "snapshot the default branch",
                    client.snapshot_create(None, Some(DEFAULT_BRANCH.into())).map(|_| ()),
                ),
                (
                    "snapshot the sibling",
                    client.snapshot_create(None, Some(sibling.clone())).map(|_| ()),
                ),
                (
                    "branch the baseline snapshot",
                    client.branch_create(&baseline_snapshot, None).map(|_| ()),
                ),
                (
                    "branch an unknown snapshot",
                    client.branch_create(UNKNOWN_SNAPSHOT, None).map(|_| ()),
                ),
                (
                    "make a blank branch",
                    client.branch_create_blank(None).map(|_| ()),
                ),
                (
                    "export the baseline snapshot",
                    client.snapshot_export(&baseline_snapshot, None).map(|_| ()),
                ),
            ] {
                expect_refused(what, result, "outside_branch_scope");
            }

            // Its own branch is in scope: it may snapshot it, by default
            // or by naming it, and it lists only what it made.
            let first = client.snapshot_create(None, None).expect("snapshot own branch");
            let named = client.snapshot_create(None, Some(own.clone())).expect("snapshot by id");
            let mut listed: Vec<String> =
                client.snapshot_list().unwrap().into_iter().map(|s| s.id).collect();
            listed.sort();
            let mut expected = vec![first.id.clone(), named.id.clone()];
            expected.sort();
            assert_eq!(
                listed, expected,
                "snapshot.list must show only the session's snapshots"
            );

            // A child may not carry a policy of its own: it takes its
            // parent's.
            let with_policy = client
                .send_request(Request::branch_create_with_prefix_and_policy(
                    first.id.clone(),
                    None,
                    None,
                    Some(b"{}".to_vec()),
                ))
                .unwrap();
            expect_refused(
                "branch with a path policy",
                response_result(with_policy),
                "branch_policy_inherited",
            );

            let child = client.branch_create(&first.id, Some("child".into())).expect("branch own");
            let mut branches: Vec<String> =
                client.branch_list().unwrap().into_iter().map(|b| b.id).collect();
            branches.sort();
            let mut expected = vec![own.clone(), child.id.clone()];
            expected.sort();
            assert_eq!(
                branches, expected,
                "branch.list must show only the session's branches"
            );
            // Binding down into its own child is allowed.
            client.branch_bind(&child.id, None).expect("bind down into its own child");
            report("child", &child.id);
        }
        "claim-launcher-then-spawn" => {
            // Claim to be the (unbound) launcher, with an unbound parent.
            let launcher_pid: u32 = arg("launcher_pid").parse().unwrap();
            let mut client = connect(&socket, Some((launcher_pid, 1)));
            expect_refused(
                "bind to the default branch while claiming the launcher's pid",
                client.branch_bind(DEFAULT_BRANCH, None).map(|_| ()),
                "bound_connection_rebind",
            );
            expect_refused(
                "make a blank branch while claiming the launcher's pid",
                client.branch_create_blank(None).map(|_| ()),
                "outside_branch_scope",
            );
            // A child of this bound process, claiming init as its parent.
            let output = helper_command(&socket, &lower, "claimed-unbound-parent", &[])
                .stdin(Stdio::null())
                .reliable_output()
                .unwrap();
            assert!(
                output.status.success(),
                "grandchild failed:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            let grandchild = parse_report(&String::from_utf8_lossy(&output.stdout));
            report(
                "grandchild",
                grandchild.get("grandchild").map(String::as_str).unwrap_or(""),
            );
        }
        "claimed-unbound-parent" => {
            let mut client = connect(&socket, Some((std::process::id(), 1)));
            expect_refused(
                "make a blank branch while claiming init as the parent",
                client.branch_create_blank(None).map(|_| ()),
                "outside_branch_scope",
            );
            report("grandchild", "confined");
        }
        "raw-on-endpoint" => {
            let endpoint = PathBuf::from(arg("endpoint"));
            let launcher_pid: u32 = arg("launcher_pid").parse().unwrap();
            let mut client = connect(&endpoint, Some((launcher_pid, 1)));
            expect_refused(
                "make a blank branch on the scoped endpoint",
                client.branch_create_blank(None).map(|_| ()),
                "outside_branch_scope",
            );
            let listed: Vec<String> =
                client.branch_list().unwrap().into_iter().map(|b| b.id).collect();
            assert_eq!(
                listed,
                vec![arg("own")],
                "the scoped endpoint lists only its branch"
            );
            write_file(&mut client, &lower.join("endpoint-marker.txt"), b"own\n");
            assert!(exists(&mut client, &lower.join("endpoint-marker.txt")));
        }
        "double-fork" => {
            // `sh` starts the helper in the background and exits at once, so
            // the helper is reparented (to init or a subreaper) before it
            // connects anywhere.
            let out = PathBuf::from(arg("out"));
            let command = helper_command(
                &socket,
                &lower,
                "reparented",
                &[("endpoint", &arg("endpoint"))],
            );
            let program = command.get_program().to_owned();
            let helper_args: Vec<_> = command.get_args().map(|a| a.to_owned()).collect();
            let envs: Vec<_> = command
                .get_envs()
                .filter_map(|(k, v)| v.map(|v| (k.to_owned(), v.to_owned())))
                .collect();
            let status = Command::new("sh")
                .arg("-c")
                .arg(r#"A2_SHELL_PID=$$ "$0" "$@" > "$A2_OUT" 2>&1 < /dev/null &"#)
                .arg(program)
                .args(helper_args)
                .envs(envs)
                .env("A2_OUT", &out)
                .status()
                .unwrap();
            assert!(status.success());
            let deadline = Instant::now() + Duration::from_secs(30);
            let report_lines = loop {
                let text = fs::read_to_string(&out).unwrap_or_default();
                if text.contains(&format!("{OUT_PREFIX}done=")) {
                    break text;
                }
                assert!(
                    Instant::now() < deadline,
                    "the reparented helper did not finish:\n{text}"
                );
                std::thread::sleep(Duration::from_millis(50));
            };
            let reparented = parse_report(&report_lines);
            for key in ["reparented_on_unbound", "reparented_on_endpoint"] {
                report(key, reparented.get(key).map(String::as_str).unwrap_or(""));
            }
        }
        "reparented" => {
            // The shell that started this process exits at once; wait until
            // it has, so this process is reparented before it connects.
            let shell: u32 = std::env::var("A2_SHELL_PID").unwrap().parse().unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            while std::os::unix::process::parent_id() == shell {
                assert!(Instant::now() < deadline, "the helper was not reparented");
                std::thread::sleep(Duration::from_millis(10));
            }
            // Unbound endpoint first: nothing binds this process there.
            let mut unbound = connect(&socket, None);
            let state = match unbound.branch_create_blank(None) {
                Ok(_) => "unbound",
                Err(_) => "confined",
            };
            report("reparented_on_unbound", state);
            let mut scoped = connect(&PathBuf::from(arg("endpoint")), None);
            expect_refused(
                "make a blank branch on the scoped endpoint after reparenting",
                scoped.branch_create_blank(None).map(|_| ()),
                "outside_branch_scope",
            );
            report("reparented_on_endpoint", "confined");
            report("done", "1");
        }
        "spawn-through-shell" => {
            // `sh` stays the grandchild's parent and never connects.
            let command = helper_command(&socket, &lower, "claimed-unbound-parent", &[]);
            let program = command.get_program().to_owned();
            let helper_args: Vec<_> = command.get_args().map(|a| a.to_owned()).collect();
            let envs: Vec<_> = command
                .get_envs()
                .filter_map(|(k, v)| v.map(|v| (k.to_owned(), v.to_owned())))
                .collect();
            let output = Command::new("sh")
                .arg("-c")
                .arg(r#""$0" "$@"; exit $?"#)
                .arg(program)
                .args(helper_args)
                .envs(envs)
                .stdin(Stdio::null())
                .reliable_output()
                .unwrap();
            assert!(
                output.status.success(),
                "grandchild failed:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            let grandchild = parse_report(&String::from_utf8_lossy(&output.stdout));
            report(
                "grandchild",
                grandchild.get("grandchild").map(String::as_str).unwrap_or(""),
            );
        }
        "attempt-daemon-wide" => {
            let mut client = connect(&socket, None);
            let snapshot = client.snapshot_create(None, None).expect("snapshot own branch");
            for (what, request) in daemon_wide_requests(&snapshot.id) {
                let response = client.send_request(request).unwrap();
                expect_refused(what, response_result(response), "daemon_scope_refused");
            }
            // A bound connection may release an export of its own; a token
            // it was not handed gets the answer an unknown token gets.
            let release = client
                .send_request(Request::snapshot_export_release("unknown-token".into()))
                .unwrap();
            expect_refused(
                "snapshot.export release of an unknown token",
                response_result(release),
                "unknown cleanup token",
            );
            report("snapshot", &snapshot.id);
        }
        "export-own-snapshot" => {
            let mut client = connect(&socket, None);
            let snapshot = client.snapshot_create(None, None).expect("snapshot own branch");
            let export = client
                .snapshot_export(&snapshot.id, None)
                .expect("a bound connection exports a snapshot of its own branch");
            let content = fs::read_to_string(export.path.join("base.txt")).unwrap_or_default();
            report("snapshot", &snapshot.id);
            report("export", &export.path.to_string_lossy());
            report("export_content", &content.replace('\n', "\\n"));
            client
                .snapshot_export_release(&export.cleanup_token)
                .expect("a bound connection releases its own export");
            report("released", "yes");
        }
        "tree-delete" => {
            let mut client = connect(&socket, None);
            let b = arg("b");
            let snapshot_b = client.snapshot_create(None, None).expect("snapshot B");
            let c = client.branch_create(&snapshot_b.id, Some("c".into())).expect("create C");
            let c_token = c.cleanup_token.clone().expect("C's cleanup token");

            // A child process, bound down into C.
            let mut in_c = helper_command(
                &socket,
                &lower,
                "bound-in-c",
                &[
                    ("b", &b),
                    ("c", &c.id),
                    ("c_token", &c_token),
                    ("b_token", &arg("b_token")),
                ],
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
            client.branch_bind(&c.id, Some(in_c.id())).expect("bind a child down into C");
            in_c.stdin.take().unwrap().write_all(b"go\n").unwrap();
            let output = in_c.reliable_wait_with_output().unwrap();
            assert!(
                output.status.success(),
                "the process bound in C failed:\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            let in_c_report = parse_report(&String::from_utf8_lossy(&output.stdout));
            let d = in_c_report.get("d").cloned().expect("the C helper reports D");

            // B deletes its child C; D stays.
            client.branch_delete(&c.id, false).expect("B deletes its child C");
            let listed: Vec<String> =
                client.branch_list().unwrap().into_iter().map(|x| x.id).collect();
            assert!(listed.contains(&d), "D stays when C is deleted: {listed:?}");
            assert!(!listed.contains(&c.id), "C is gone: {listed:?}");
            // B cannot delete or close itself.
            expect_refused(
                "delete its own branch",
                client.branch_delete(&b, false).map(|_| ()),
                "own_branch_immutable",
            );
            expect_refused(
                "close its own branch's session",
                client.close_session(&arg("b_token")),
                "own_branch_immutable",
            );
            expect_refused(
                "close an unknown session",
                client.close_session("agentharborfs-session:unknown"),
                "outside_branch_scope",
            );
            report("c", &c.id);
            report("d", &d);
        }
        "bound-in-c" => {
            let mut client = connect(&socket, None);
            let snapshot_c = client.snapshot_create(None, None).expect("snapshot C");
            let d = client.branch_create(&snapshot_c.id, Some("d".into())).expect("create D");
            expect_refused(
                "delete the parent B from C",
                client.branch_delete(&arg("b"), false).map(|_| ()),
                "outside_branch_scope",
            );
            expect_refused(
                "close the parent B's session from C",
                client.close_session(&arg("b_token")),
                "outside_branch_scope",
            );
            expect_refused(
                "delete its own branch C",
                client.branch_delete(&arg("c"), false).map(|_| ()),
                "own_branch_immutable",
            );
            expect_refused(
                "close its own branch C's session",
                client.close_session(&arg("c_token")),
                "own_branch_immutable",
            );
            report("d", &d.id);
        }
        "create-child" => {
            let mut client = connect(&socket, None);
            let s = client.snapshot_create(Some("s".into()), None).expect("snapshot B");
            let c = client.branch_create(&s.id, Some("c".into())).expect("create C");
            report("c", &c.id);
            report("s", &s.id);
        }
        "reach-child-after-restart" => {
            let mut client = connect(&socket, None);
            let branches: Vec<String> =
                client.branch_list().unwrap().into_iter().map(|b| b.id).collect();
            assert!(
                branches.contains(&arg("c")),
                "C, created within B, is in B's scope after the restart: {branches:?}"
            );
            assert!(
                !branches.contains(&arg("sibling")),
                "the sibling is not: {branches:?}"
            );
            let snapshots: Vec<String> =
                client.snapshot_list().unwrap().into_iter().map(|s| s.id).collect();
            assert!(
                snapshots.contains(&arg("s")),
                "S, taken within B, is in B's scope after the restart: {snapshots:?}"
            );
            client
                .branch_create(&arg("s"), None)
                .expect("B still branches its own snapshot");
            client.branch_delete(&arg("c"), false).expect("B still deletes its child C");
        }
        "attempt-snapshot-delete" => {
            let mut client = connect(&socket, None);
            for (what, id) in [
                ("delete the baseline snapshot", arg("baseline_snapshot")),
                ("delete the sibling's snapshot", arg("sibling_snapshot")),
                ("delete an unknown snapshot", UNKNOWN_SNAPSHOT.to_string()),
            ] {
                expect_refused(
                    what,
                    client.snapshot_delete(&id).map(|_| ()),
                    "outside_branch_scope",
                );
            }
            let own = client.snapshot_create(None, None).expect("snapshot own branch");
            client.snapshot_delete(&own.id).expect("delete own snapshot");
            report("own_snapshot", &own.id);
        }
        "claim-another-uid" => {
            let me = ProcessConfig::current_process().unwrap();
            let mut client = connect_claiming(
                &socket,
                ProcessConfig::new(
                    me.pid,
                    me.ppid,
                    me.uid + 4242,
                    me.gid + 4242,
                    me.exe_path.clone(),
                    me.exe_name.clone(),
                ),
            );
            let path = lower.join("owned.txt");
            write_file(&mut client, &path, b"owned\n");
            match client.send_request(Request::stat(path.to_string_lossy().into_owned())).unwrap() {
                Response::Stat(stat) => {
                    report("uid", &stat.stat.st_uid.to_string());
                    report("gid", &stat.stat.st_gid.to_string());
                }
                other => panic!("stat {}: {other:?}", path.display()),
            }
        }
        other => panic!("unknown helper scenario {other}"),
    }
}

fn connect(socket: &Path, claim: Option<(u32, u32)>) -> AgentHarborFsClient {
    let mut builder = ClientConfig::builder("a2-bound-connections", env!("CARGO_PKG_VERSION"))
        .feature("control-plane")
        .read_timeout(Duration::from_secs(10))
        .write_timeout(Duration::from_secs(10));
    if let Some((pid, ppid)) = claim {
        let me = ProcessConfig::current_process().unwrap();
        builder = builder.process(ProcessConfig::new(
            pid,
            ppid,
            me.uid,
            me.gid,
            me.exe_path.clone(),
            me.exe_name.clone(),
        ));
    }
    AgentHarborFsClient::connect(socket, &builder.build().unwrap()).expect("connect to the daemon")
}

fn connect_claiming(socket: &Path, process: ProcessConfig) -> AgentHarborFsClient {
    let config = ClientConfig::builder("a2-bound-connections", env!("CARGO_PKG_VERSION"))
        .feature("control-plane")
        .read_timeout(Duration::from_secs(10))
        .write_timeout(Duration::from_secs(10))
        .process(process)
        .build()
        .unwrap();
    AgentHarborFsClient::connect(socket, &config).expect("connect to the daemon")
}

fn report(key: &str, value: &str) {
    // The helper's report to the launcher is its stdout, by design.
    let _ = writeln!(std::io::stdout(), "{OUT_PREFIX}{key}={value}");
}

fn response_result(response: Response) -> anyhow::Result<()> {
    match response {
        Response::Error(err) => Err(anyhow::anyhow!("{}", String::from_utf8_lossy(&err.error))),
        _ => Ok(()),
    }
}

fn expect_refused(what: &str, result: anyhow::Result<()>, name: &str) {
    match result {
        Ok(()) => panic!("'{what}' must be refused with {name}, but it succeeded"),
        Err(err) => {
            let text = format!("{err:#}");
            assert!(
                text.contains(name),
                "'{what}' must be refused with {name}, got: {text}"
            );
        }
    }
}

fn fs_request(client: &mut AgentHarborFsClient, request: FsRequest) -> FsResponse {
    match client.send_request(Request::fs(request)).unwrap() {
        Response::Fs(inner) => inner,
        other => panic!("expected an Fs response, got {other:?}"),
    }
}

fn write_file(client: &mut AgentHarborFsClient, path: &Path, data: &[u8]) {
    let path = path.to_string_lossy().into_owned();
    let handle = match fs_request(client, FsRequest::create(path.clone(), true, true)) {
        FsResponse::Handle(h) => h.handle,
        other => panic!("create {path}: {other:?}"),
    };
    match fs_request(client, FsRequest::write(handle, 0, data.to_vec())) {
        FsResponse::Written(_) => {}
        other => panic!("write {path}: {other:?}"),
    }
    match fs_request(client, FsRequest::close(handle)) {
        FsResponse::Ok(_) => {}
        other => panic!("close {path}: {other:?}"),
    }
}

fn unlink(client: &mut AgentHarborFsClient, path: &Path) {
    let path = path.to_string_lossy().into_owned();
    match fs_request(client, FsRequest::unlink(path.clone())) {
        FsResponse::Ok(_) => {}
        other => panic!("unlink {path}: {other:?}"),
    }
}

fn exists(client: &mut AgentHarborFsClient, path: &Path) -> bool {
    match fs_request(
        client,
        FsRequest::getattr(path.to_string_lossy().into_owned()),
    ) {
        FsResponse::Attrs(_) => true,
        FsResponse::Error(_) => false,
        other => panic!("getattr {}: {other:?}", path.display()),
    }
}
