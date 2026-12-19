// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Who may arm and redeem an elevation, and what the elevated child inherits
//! (SEC-362: a sandbox escape with no human approval).
//!
//! `RegisterDecisionToken` admitted any peer naming its own uid, and
//! `RunElevated` checked only the token. A root daemon then ran the peer's
//! argv outside any sandbox, in the environment and working directory the
//! request named. A sandboxed agent holding the daemon socket could so run
//! anything unconfined.
//!
//! These tests drive the request handler (`DaemonState::process_request`)
//! with the peer credentials the kernel would report. The daemon runs as the
//! test user, so its "own user" is the test user; a stranger peer is another
//! uid. They need no privilege: every elevation targets the test user's own
//! identity, which the daemon reaches without `setuid`.
//!
//! The checks compile against the daemon before the fix (the regression run
//! on unfixed code): they look at the responses' words and at what the child
//! wrote, not at any new API.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_fs_snapshots_daemon::server::{ActiveSessions, DaemonState, PeerCred};
use ah_fs_snapshots_daemon::types::{
    DecisionTokenRegistration, Request, Response, RunElevatedRequest,
};

/// The daemon's own identity (the test user).
fn own() -> (u32, u32) {
    // SAFETY: geteuid and getegid have no preconditions.
    unsafe { (libc::geteuid(), libc::getegid()) }
}

/// A peer that is neither root nor the daemon's own user.
fn stranger() -> PeerCred {
    let (uid, _) = own();
    let other = if uid == 4242 { 4243 } else { 4242 };
    PeerCred::new(other, other)
}

fn owner() -> PeerCred {
    let (uid, gid) = own();
    PeerCred::new(uid, gid)
}

fn log_path(test: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-logs/ah-fs-snapshots-daemon");
    std::fs::create_dir_all(&dir).expect("log dir");
    dir.join(format!("{test}-{}.log", std::process::id()))
}

fn state(temp: &Path) -> DaemonState {
    DaemonState::new(
        "info".to_string(),
        false,
        temp.join("logs"),
        Vec::new(),
        Vec::new(),
    )
}

async fn send(state: &DaemonState, request: Request, peer: PeerCred) -> Response {
    state
        .process_request(
            request,
            "elevation-test".to_string(),
            Vec::new(),
            ActiveSessions::new(),
            Some(peer),
        )
        .await
}

fn refusal(response: &Response) -> Option<String> {
    match response {
        Response::Error(message) => Some(String::from_utf8_lossy(message).into_owned()),
        _ => None,
    }
}

/// `/bin/sh -c <script>` and the canonical command a token must bind for it.
fn shell(script: &str) -> (Vec<Vec<u8>>, Vec<u8>) {
    let argv = ["/bin/sh", "-c", script];
    let canonical = shlex::try_join(argv).expect("canonical command").into_bytes();
    (
        argv.iter().map(|part| part.as_bytes().to_vec()).collect(),
        canonical,
    )
}

fn registration(token: &[u8], canonical: &[u8], peer: PeerCred) -> Request {
    Request::RegisterDecisionToken(DecisionTokenRegistration {
        decision_token: token.to_vec(),
        canonical_command: canonical.to_vec(),
        run_as_uid: peer.uid,
        run_as_gid: peer.gid,
    })
}

fn run(
    token: &[u8],
    argv: Vec<Vec<u8>>,
    canonical: &[u8],
    env: &[(&str, &str)],
    workdir: &Path,
) -> Request {
    let (uid, gid) = own();
    Request::RunElevated(RunElevatedRequest {
        argv,
        env: env
            .iter()
            .map(|(k, v)| (k.as_bytes().to_vec(), v.as_bytes().to_vec()))
            .collect(),
        workdir: workdir.as_os_str().as_encoded_bytes().to_vec(),
        run_as_uid: uid,
        run_as_gid: gid,
        decision_token: token.to_vec(),
        canonical_command: canonical.to_vec(),
        stdio_mode: 0,
        fd_count: 0,
        session_socket: Vec::new(),
    })
}

/// Wait until `path` holds a line `DONE`, or give up after five seconds.
async fn wait_for_done(path: &Path) -> Option<String> {
    for _ in 0..250 {
        if let Ok(text) = std::fs::read_to_string(path) {
            if text.lines().any(|line| line == "DONE") {
                return Some(text);
            }
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    None
}

/// After a refusal, nothing ran: the marker the command would write stays
/// absent for a while.
async fn assert_never_ran(marker: &Path, what: &str) {
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        !marker.exists(),
        "{what}: the command ran anyway ({})",
        marker.display()
    );
}

/// A peer that is neither root nor the daemon's own user cannot register a
/// token, not even for its own uid, so it cannot arm an elevation. The
/// owner then cannot redeem the token either: nothing was registered.
#[tokio::test]
async fn elevation_a_stranger_peer_cannot_register_a_token() {
    let temp = tempfile::tempdir().expect("temp");
    let log = log_path("elevation_a_stranger_peer_cannot_register_a_token");
    let state = state(temp.path());
    let marker = temp.path().join("ran");
    let (argv, canonical) = shell(&format!("echo DONE > {}", marker.display()));
    let peer = stranger();

    let response = send(
        &state,
        registration(b"tok-stranger", &canonical, peer),
        peer,
    )
    .await;
    std::fs::write(&log, format!("stranger {peer:?} registers: {response:?}\n")).ok();
    let text = refusal(&response);
    assert!(
        text.as_deref().is_some_and(|t| t.starts_with("RegisterDecisionToken refused")),
        "a stranger peer registered a token for its own uid: {response:?} (log {})",
        log.display()
    );

    // Its uid was the stranger's, so the owner's run of it must fail too;
    // more to the point, nothing must have been stored under that token.
    let response = send(
        &state,
        run(b"tok-stranger", argv, &canonical, &[], temp.path()),
        owner(),
    )
    .await;
    assert!(refusal(&response).is_some(), "{response:?}");
    assert_never_ran(&marker, "a token a stranger registered").await;
}

/// A stranger peer that holds a token the daemon's own user registered (a
/// token that leaked into a sandbox) cannot redeem it.
#[tokio::test]
async fn elevation_a_stranger_peer_cannot_run_an_elevation() {
    let temp = tempfile::tempdir().expect("temp");
    let log = log_path("elevation_a_stranger_peer_cannot_run_an_elevation");
    let state = state(temp.path());
    let marker = temp.path().join("ran");
    let (argv, canonical) = shell(&format!("echo DONE > {}", marker.display()));

    let response = send(
        &state,
        registration(b"tok-leaked", &canonical, owner()),
        owner(),
    )
    .await;
    assert!(
        matches!(response, Response::Success(_)),
        "owner registration: {response:?}"
    );

    let response = send(
        &state,
        run(b"tok-leaked", argv, &canonical, &[], temp.path()),
        stranger(),
    )
    .await;
    std::fs::write(&log, format!("stranger runs: {response:?}\n")).ok();
    assert!(
        refusal(&response)
            .as_deref()
            .is_some_and(|t| t.starts_with("RunElevated refused")),
        "a stranger peer redeemed the owner's token: {response:?} (log {})",
        log.display()
    );
    assert_never_ran(&marker, "a stranger's RunElevated").await;
}

/// The control, and the environment and working directory: the daemon's
/// own user registers and runs a command, which runs in the daemon's fixed
/// environment whatever `env` the request named, and in the requested
/// working directory (reached with no symlink).
#[tokio::test]
async fn elevation_the_child_gets_the_daemons_env_and_the_checked_cwd() {
    let temp = tempfile::tempdir().expect("temp");
    let log = log_path("elevation_the_child_gets_the_daemons_env_and_the_checked_cwd");
    let state = state(temp.path());
    let out = temp.path().join("out");
    let (argv, canonical) = shell(&format!(
        "export -p > {out}; echo CWD=$(pwd -P) >> {out}; echo DONE >> {out}",
        out = out.display()
    ));

    let response = send(
        &state,
        registration(b"tok-env", &canonical, owner()),
        owner(),
    )
    .await;
    assert!(
        matches!(response, Response::Success(_)),
        "owner registration: {response:?}"
    );
    let peer_dir = temp.path().join("peer-cwd");
    std::fs::create_dir(&peer_dir).unwrap();
    // The physical path: a symlink anywhere in the request's workdir is
    // refused (the next test), and the temporary directory may sit below one.
    let peer_dir = std::fs::canonicalize(&peer_dir).unwrap();
    let response = send(
        &state,
        run(
            b"tok-env",
            argv,
            &canonical,
            &[
                ("PATH", "/peer/bin"),
                ("AH_PEER_CHOSEN", "1"),
                ("ENV", "/peer/rc"),
                ("TERM", "xterm-256color"),
            ],
            &peer_dir,
        ),
        owner(),
    )
    .await;
    assert!(
        matches!(response, Response::ElevatedResult(_)),
        "the owner's elevation must run (the control): {response:?}"
    );
    let text = wait_for_done(&out).await.expect("the elevated child ran");
    std::fs::write(&log, format!("child output:\n{text}")).ok();

    assert!(
        !text.contains("AH_PEER_CHOSEN"),
        "the request's env reached the child:\n{text}"
    );
    assert!(
        !text.contains("/peer/"),
        "the request's PATH or ENV reached the child:\n{text}"
    );
    assert!(
        text.contains("PATH=\"/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin\"")
            || text.contains("PATH='/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin'")
            || text.contains("PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"),
        "the child's PATH is not the daemon's:\n{text}"
    );
    assert!(
        text.contains("xterm-256color"),
        "a plain TERM is kept:\n{text}"
    );
    let expected_cwd = format!("CWD={}", peer_dir.display());
    assert!(
        text.lines().any(|line| line == expected_cwd),
        "the child's cwd is not the requested directory {}:\n{text} (log {})",
        peer_dir.display(),
        log.display()
    );
}

/// An `argv[0]` override that does not name the program is refused (a
/// multi-call binary dispatches on it); the program's own file name is
/// accepted (the control).
#[tokio::test]
async fn elevation_an_arg0_override_must_name_the_program() {
    let temp = tempfile::tempdir().expect("temp");
    let log = log_path("elevation_an_arg0_override_must_name_the_program");
    let state = state(temp.path());
    let marker = temp.path().join("ran");
    let (argv, canonical) = shell(&format!("echo DONE > {}", marker.display()));

    let response = send(
        &state,
        registration(b"tok-arg0", &canonical, owner()),
        owner(),
    )
    .await;
    assert!(matches!(response, Response::Success(_)), "{response:?}");
    let response = send(
        &state,
        run(
            b"tok-arg0",
            argv.clone(),
            &canonical,
            &[("AH_RUN_ELEVATED_ARG0", "rm")],
            temp.path(),
        ),
        owner(),
    )
    .await;
    std::fs::write(&log, format!("arg0 rm: {response:?}\n")).ok();
    assert!(
        refusal(&response)
            .as_deref()
            .is_some_and(|t| t.starts_with("RunElevated refused")),
        "an argv[0] that names another program was accepted: {response:?}"
    );
    assert_never_ran(&marker, "an argv[0] naming another program").await;

    let response = send(
        &state,
        registration(b"tok-arg0-ok", &canonical, owner()),
        owner(),
    )
    .await;
    assert!(matches!(response, Response::Success(_)), "{response:?}");
    let response = send(
        &state,
        run(
            b"tok-arg0-ok",
            argv,
            &canonical,
            &[("AH_RUN_ELEVATED_ARG0", "sh")],
            temp.path(),
        ),
        owner(),
    )
    .await;
    assert!(
        matches!(response, Response::ElevatedResult(_)),
        "{response:?}"
    );
    assert!(
        wait_for_done(&marker).await.is_some(),
        "the program's own name must run"
    );
}

/// A working directory reached through a symlink is refused and nothing
/// runs: the requester must not be able to redirect where an elevated child
/// starts after the daemon checked the path.
#[tokio::test]
async fn elevation_a_workdir_through_a_symlink_is_refused() {
    let temp = tempfile::tempdir().expect("temp");
    let log = log_path("elevation_a_workdir_through_a_symlink_is_refused");
    let state = state(temp.path());
    let marker = temp.path().join("ran");
    let (argv, canonical) = shell(&format!("echo DONE > {}", marker.display()));
    let real = std::fs::canonicalize(temp.path()).unwrap().join("real");
    std::fs::create_dir(&real).unwrap();
    let link = real.parent().unwrap().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    let response = send(
        &state,
        registration(b"tok-cwd", &canonical, owner()),
        owner(),
    )
    .await;
    assert!(matches!(response, Response::Success(_)), "{response:?}");
    let response = send(
        &state,
        run(b"tok-cwd", argv, &canonical, &[], &link),
        owner(),
    )
    .await;
    std::fs::write(&log, format!("workdir via symlink: {response:?}\n")).ok();
    assert!(
        refusal(&response)
            .as_deref()
            .is_some_and(|t| t.starts_with("RunElevated refused")),
        "a workdir through a symlink was accepted: {response:?}"
    );
    assert_never_ran(&marker, "a workdir through a symlink").await;

    // The refusal comes before the single-use token is spent: the same
    // token still runs the approved command in a usable directory.
    let (argv, _) = shell(&format!("echo DONE > {}", marker.display()));
    let response = send(
        &state,
        run(b"tok-cwd", argv, &canonical, &[], &real),
        owner(),
    )
    .await;
    assert!(
        matches!(response, Response::ElevatedResult(_)),
        "a refused workdir spent the token: {response:?}"
    );
    assert!(
        wait_for_done(&marker).await.is_some(),
        "the approved command ran"
    );
}

/// Audit SEC-720, layer 3: the elevated child holds nothing beyond its stdio.
/// The daemon is root and serves requests concurrently, so a descriptor it
/// holds for one request (here a file opened without `O_CLOEXEC`, standing
/// in for another request's received descriptor) must not survive into a
/// child spawned for another. The child checks each of its open descriptors
/// against the stand-in with the `test` builtin's `-ef` (same device and
/// inode; `/proc/self/fd/N` resolves to the open file), so the check needs
/// no program outside `/bin/sh` (the child's fixed PATH lacks coreutils on
/// NixOS).
#[cfg(target_os = "linux")]
#[tokio::test]
async fn contain_fd_the_elevated_child_holds_nothing_beyond_its_stdio() {
    use std::os::unix::ffi::OsStrExt;

    let temp = tempfile::tempdir().expect("temp");
    let log = log_path("contain_fd_the_elevated_child_holds_nothing_beyond_its_stdio");
    let state = state(temp.path());
    let out = temp.path().join("fd-check");
    let stand_in_path = temp.path().join("another-requests-descriptor");
    std::fs::write(&stand_in_path, b"not for this child").expect("write stand-in");
    let stand_in_c =
        std::ffi::CString::new(stand_in_path.as_os_str().as_bytes()).expect("stand-in path");
    // SAFETY: a plain open(2) of a NUL-terminated path; deliberately without
    // O_CLOEXEC, like a descriptor received without MSG_CMSG_CLOEXEC.
    let stand_in = unsafe { libc::open(stand_in_c.as_ptr(), libc::O_RDONLY) };
    assert!(
        stand_in >= 0,
        "open stand-in: {}",
        std::io::Error::last_os_error()
    );
    // SAFETY: F_GETFD only reads the descriptor flags.
    let flags = unsafe { libc::fcntl(stand_in, libc::F_GETFD) };
    assert!(
        flags >= 0 && flags & libc::FD_CLOEXEC == 0,
        "the stand-in must be inheritable for this test to mean anything (flags {flags})"
    );

    let quote = |path: &Path| {
        shlex::try_quote(path.to_str().expect("UTF-8 temp path"))
            .expect("quotable temp path")
            .into_owned()
    };
    // `SELF` is the control: the child's stdout is the output file, so the
    // same comparison must match it.
    let (argv, canonical) = shell(&format!(
        "{{ for f in /proc/self/fd/*; do [ \"$f\" -ef {stand_in} ] && echo \"LEAK $f\"; done; \
         [ /proc/self/fd/1 -ef {out} ] && echo SELF; echo DONE; }} > {out}",
        stand_in = quote(stand_in_path.as_path()),
        out = quote(out.as_path()),
    ));
    let response = send(
        &state,
        registration(b"tok-fd", &canonical, owner()),
        owner(),
    )
    .await;
    assert!(matches!(response, Response::Success(_)), "{response:?}");
    let response = send(
        &state,
        run(b"tok-fd", argv, &canonical, &[], temp.path()),
        owner(),
    )
    .await;
    let text = match response {
        Response::ElevatedResult(_) => wait_for_done(&out).await,
        _ => None,
    };
    // SAFETY: `stand_in` was opened above and is closed once.
    unsafe {
        libc::close(stand_in);
    }
    std::fs::write(
        &log,
        format!("response: {response:?}\nchild output:\n{text:?}\n"),
    )
    .ok();
    let text = text.unwrap_or_else(|| {
        panic!(
            "the elevated child did not run: {response:?} (log {})",
            log.display()
        )
    });

    assert!(
        text.lines().any(|line| line == "SELF"),
        "the -ef check did not recognise the child's own stdout, so it proves nothing:\n{text}"
    );
    assert!(
        !text.lines().any(|line| line.starts_with("LEAK ")),
        "the elevated child inherited another request's descriptor:\n{text} (log {})",
        log.display()
    );
}
