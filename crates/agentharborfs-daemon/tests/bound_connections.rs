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
    _dir: tempfile::TempDir,
}

impl Daemon {
    fn start(tag: &str) -> Self {
        let dir = tempfile::Builder::new()
            .prefix(&format!("agentharborfs-a2-{tag}-"))
            .tempdir()
            .expect("temporary directory");
        let lower = dir.path().join("workspace");
        fs::create_dir(&lower).unwrap();
        fs::write(lower.join("base.txt"), "baseline\n").unwrap();
        let socket = dir.path().join("agentharborfs.sock");
        let log = fs::File::create(dir.path().join("daemon.log")).unwrap();
        let child = Command::new(env!("CARGO_BIN_EXE_agentharborfs-daemon"))
            .arg(&socket)
            .arg("--lower-dir")
            .arg(&lower)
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
        // The canonical path: the daemon resolves request paths against it.
        let lower = fs::canonicalize(&lower).unwrap();
        Daemon {
            child,
            socket,
            lower,
            _dir: dir,
        }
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
    if scenario != "claimed-unbound-parent" {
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
