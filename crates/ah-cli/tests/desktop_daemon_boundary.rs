// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GA7 / DMI-AREQ1: `ah desktop` input is a thin client of the daemon.
//!
//! `specs/CLI/desktop.md` § "Daemon-mediated execution on macOS" requires that
//! the `ah` process sends a desktop request over the daemon's control socket
//! and never performs the input itself, and that an unreachable daemon is
//! reported rather than worked around. This file runs the real `ah` binary as
//! a child process against a daemon and checks which process acted.
//!
//! # What is real
//!
//! * The `ah` binary (`CARGO_BIN_EXE_ah`) and its `desktop click`, `type`,
//!   `tree`, `find`, `element`, `text`, `wait`, `windows`, `list-apps`,
//!   `action`, `focus`, `screenshot`, `record`, `stop-all` and `resume` parsing,
//!   output and exit codes.
//! * The daemon's control socket, connection loop, peer attestation, wire
//!   codec and the thin client's connect path (`AH_DAEMON_INPROC`, the warm
//!   path of `ah_server::ensure_daemon_running`, which connects to the daemon
//!   named by the PID file and never spawns one).
//!
//! # Fakes, and why each is needed (mock justification)
//!
//! * [`FakeBackend`] stands in for the macOS Accessibility and `CGEvent` APIs.
//!   Those need a logged-in Mac with a grant and a display, which a hermetic
//!   Linux runner does not have. The fake records the pid of the process that
//!   performed each action, so the test can assert it was the daemon's
//!   process and not the child `ah` process.
//! * The daemon is hosted in this test process, because a daemon is a
//!   long-lived process the test must hold a handle on to read the fake. It
//!   is a real `serve_daemon_control_socket` with a real `ControlPeer`, not a
//!   stub of the RPC.
//! * `AH_DESKTOP_INPUT_VIA_DAEMON=1` makes the thin client route on Linux.
//!   On macOS routing is the default and the variable is not needed. Without
//!   the variable the Linux path is unchanged and these tests would exercise
//!   the wrong code.
//!
//! The macOS half of the boundary (the macOS desktop path links no
//! `macos_substrate` symbol into the CLI's thin client) is checked by the
//! NEEDS-LIVE build step on a Mac, not here.
#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // test diagnostics go to the console

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use ah_core::desktop_input::GrantState;
use ah_server::desktop_input::{
    DesktopService, DesktopServiceOptions, FakeBackend, ManualClock, RateLimit, RecordingAudit,
    RecordingIndicator, ScriptedConsent,
};
use ah_server::pidfile::{DaemonPidFile, write_pid_file_atomic};
use ah_server::rpc::server::{ControlPeer, serve_daemon_control_socket};
use ah_server::test_support::NullTaskManager;

/// A daemon hosted in this process: the service, its fake backend, and the
/// socket the CLI child connects to through the PID file.
struct HostedDaemon {
    _home: tempfile::TempDir,
    home: PathBuf,
    service: Arc<DesktopService>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for HostedDaemon {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl HostedDaemon {
    async fn start(backend: Arc<FakeBackend>) -> Self {
        let home_dir = tempfile::tempdir().expect("scratch home");
        let home = home_dir.path().to_path_buf();
        let control_sock = home.join("daemon.sock");
        let service = Arc::new(DesktopService::new(
            backend.clone(),
            DesktopServiceOptions {
                clock: Arc::new(ManualClock::default()),
                audit: Arc::new(RecordingAudit::default()),
                consent: Arc::new(ScriptedConsent::new(true)),
                indicator: Arc::new(RecordingIndicator::default()),
                rate: RateLimit::default(),
            },
        ));
        let listener = tokio::net::UnixListener::bind(&control_sock).expect("bind control socket");
        let serving = service.clone();
        let server = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let peer = ah_ipc::PeerProcess::of_unix_stream(&stream);
                let control =
                    ControlPeer::new(peer, None).with_desktop_service(Some(serving.clone()));
                tokio::spawn(async move {
                    let _ = serve_daemon_control_socket(
                        Arc::new(NullTaskManager),
                        stream,
                        None,
                        None,
                        None,
                        control,
                        None,
                    )
                    .await;
                });
            }
        });
        // The PID file names this process, which is alive, so the CLI's warm
        // path connects to the control socket and does not spawn a daemon.
        // Its version is the one the CLI expects of this binary: a mismatch
        // would make the CLI replace the daemon, which here is this test
        // process.
        write_pid_file_atomic(
            &home.join("server.pid"),
            &DaemonPidFile {
                pid: std::process::id(),
                version: ah_cli::daemon::payload_version_for_executable(Path::new(env!(
                    "CARGO_BIN_EXE_ah"
                ))),
                started_at: chrono::Utc::now().to_rfc3339(),
                control_sock,
                ..Default::default()
            },
        )
        .expect("write the daemon PID file");
        for _ in 0..200 {
            if home.join("daemon.sock").exists() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Self {
            _home: home_dir,
            home,
            service,
            server,
        }
    }
}

/// Run `ah desktop <args>` as a child process, pointed at `home`.
///
/// `AH_DAEMON_INPROC` stops the thin client from spawning a daemon, so a test
/// that expects no daemon gets an error, not a surprise daemon.
fn ah(home: &Path, args: &[&str]) -> std::process::Output {
    let scratch = home.join("cli-home");
    std::fs::create_dir_all(&scratch).expect("cli home");
    Command::new(env!("CARGO_BIN_EXE_ah"))
        .args(args)
        .env("AH_HOME", home)
        .env("HOME", &scratch)
        // `stop-all` also ends the desktop sessions that drive the login
        // session (SEC-498): never the developer's own registry.
        .env(
            "AH_AUTOMATION_SESSIONS_DIR",
            home.join("automation-sessions"),
        )
        .env(
            "AH_DESKTOP_REMOTE_VIEW_REGISTRY_DIR",
            home.join("remote-view-registry"),
        )
        .env("AH_DAEMON_INPROC", "1")
        .env("AH_DESKTOP_INPUT_VIA_DAEMON", "1")
        .env("AH_DESKTOP_SUBSTRATE", "native")
        .env_remove("AH_SOCKET_DIR")
        // `scripts/run-test-suite.sh` points every test at a suite-wide
        // daemon with these two, and they take precedence over `AH_HOME`
        // (`resolve_active_pid_file_path`, `resolve_control_socket_path`).
        // Inherited, they sent the CLI to that daemon's absent PID file
        // instead of this test's, so it tried to spawn one and
        // `AH_DAEMON_INPROC` refused: "no in-process daemon entry was
        // provided".
        .env_remove("AH_DAEMON_PID_FILE")
        .env_remove("AH_DAEMON_CONTROL_SOCK")
        .reliable_output()
        .expect("run the ah binary")
}

fn stdout(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Run the blocking child on a blocking thread, so the in-process daemon can
/// answer it.
async fn ah_async(home: PathBuf, args: Vec<String>) -> std::process::Output {
    tokio::task::spawn_blocking(move || {
        let refs: Vec<&str> = args.iter().map(String::as_str).collect();
        ah(&home, &refs)
    })
    .await
    .expect("the child ran")
}

/// The reason the hosted-daemon tests cannot run on macOS.
///
/// On macOS the daemon admits a desktop caller only when the caller is
/// "signed like the daemon" (`ah_server::desktop_input::classify`,
/// `specs/Sensitive-Data-Sources.md` § "Daemon authentication as implemented
/// (SDS5)"). An unsigned build accepts its own executable and nothing else
/// unless a same-build CLI record sits beside it
/// (`ah_ipc::codesign::same_build_cli`). The daemon hosted here is THIS test
/// binary, and the client is the `ah` binary, a different executable, so the
/// daemon correctly refuses every request before it reaches the backend.
/// That refusal is asserted by
/// `on_macos_the_hosted_daemon_refuses_the_ah_binary_it_cannot_attest`; the
/// routing these tests check needs a daemon that is the `ah` binary, which is
/// the NEEDS-LIVE step named in the module documentation.
const HOSTED_DAEMON_CANNOT_ATTEST: &str = "on macOS the daemon hosted in this test binary \
     refuses the `ah` binary as not signed like the daemon (an unsigned build accepts only \
     its own executable), so no desktop request reaches it; \
     on_macos_the_hosted_daemon_refuses_the_ah_binary_it_cannot_attest covers the refusal";

/// Skip (recorded, never a silent pass) a test whose `ah` child must be
/// admitted by the daemon hosted in this process, where it cannot be
/// ([`HOSTED_DAEMON_CANNOT_ATTEST`]).
macro_rules! require_an_attestable_hosted_daemon {
    () => {
        if cfg!(target_os = "macos") {
            ci_skip_tracker::skip_void!(HOSTED_DAEMON_CANNOT_ATTEST);
        }
    };
}

/// On macOS the daemon hosted in this test binary refuses the `ah` binary at
/// attestation: the request fails `not-authorized` naming the signature rule,
/// and nothing reaches the backend, so nothing is done in either process.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_macos_the_hosted_daemon_refuses_the_ah_binary_it_cannot_attest() {
    let backend = FakeBackend::granted();
    let daemon = HostedDaemon::start(backend.clone()).await;

    let output = ah_async(
        daemon.home.clone(),
        vec!["desktop".into(), "click".into(), "12".into(), "34".into()],
    )
    .await;
    assert!(
        !output.status.success(),
        "the unattested CLI must be refused"
    );
    let err = stderr(&output);
    assert!(
        err.contains("not an Agent Harbor binary signed like the daemon")
            && err.contains("accepts only its own executable"),
        "the refusal names the signature rule: {err}"
    );
    assert!(!stdout(&output).contains("clicked"), "{}", stdout(&output));
    assert!(
        backend.calls().is_empty(),
        "nothing reached the backend: {:?}",
        backend.calls()
    );
}

/// The CLI's click is performed by the daemon's process, and the CLI reports
/// the daemon's result.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_cli_click_is_performed_by_the_daemon_process() {
    require_an_attestable_hosted_daemon!();
    let backend = FakeBackend::granted();
    let daemon = HostedDaemon::start(backend.clone()).await;

    let output = ah_async(
        daemon.home.clone(),
        vec!["desktop".into(), "click".into(), "12".into(), "34".into()],
    )
    .await;
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(
        stdout(&output).contains("clicked left at (12, 34)"),
        "stdout: {}",
        stdout(&output)
    );

    let calls = backend.calls();
    assert_eq!(
        calls.len(),
        1,
        "exactly one action reached the backend: {calls:?}"
    );
    assert_eq!(
        calls[0].caller_pid,
        std::process::id(),
        "the daemon's process performed the click, not the ah child process"
    );
}

/// `ah desktop type` is routed the same way and types nothing in the CLI.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_cli_type_is_performed_by_the_daemon_process() {
    require_an_attestable_hosted_daemon!();
    let backend = FakeBackend::granted();
    let daemon = HostedDaemon::start(backend.clone()).await;

    let output = ah_async(
        daemon.home.clone(),
        vec!["desktop".into(), "type".into(), "hello-invented".into()],
    )
    .await;
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let calls = backend.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0].caller_pid, std::process::id());
}

/// A missing grant is a non-zero exit that names the fix, and the CLI does not
/// perform the click itself instead.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_grant_is_reported_with_the_fix_and_nothing_is_done_in_the_cli() {
    require_an_attestable_hosted_daemon!();
    let backend = FakeBackend::with_grants(GrantState::Denied, GrantState::Granted);
    let daemon = HostedDaemon::start(backend.clone()).await;

    let output = ah_async(
        daemon.home.clone(),
        vec!["desktop".into(), "click".into(), "1".into(), "1".into()],
    )
    .await;
    assert!(
        !output.status.success(),
        "a missing grant must fail the command"
    );
    let err = stderr(&output);
    assert!(
        err.contains("Grant Agent Harbor in System Settings"),
        "{err}"
    );
    assert!(err.contains("ah health fix-accessibility"), "{err}");
    assert!(!stdout(&output).contains("clicked"), "{}", stdout(&output));
}

/// With no daemon the CLI says so and does not act on its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreachable_daemon_is_reported_and_the_cli_does_not_act() {
    let home = tempfile::tempdir().expect("scratch home");
    let path = home.path().to_path_buf();
    let output = ah_async(
        path,
        vec!["desktop".into(), "click".into(), "1".into(), "1".into()],
    )
    .await;
    assert!(!output.status.success());
    assert!(!stdout(&output).contains("clicked"), "{}", stdout(&output));
    assert!(
        stderr(&output).to_lowercase().contains("daemon"),
        "the failure names the daemon: {}",
        stderr(&output)
    );
}

/// `ah desktop stop-all` is the kill switch over the daemon: input is refused
/// until `ah desktop resume`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_all_and_resume_are_the_kill_switch_over_the_daemon() {
    require_an_attestable_hosted_daemon!();
    let backend = FakeBackend::granted();
    let daemon = HostedDaemon::start(backend.clone()).await;

    let stop = ah_async(
        daemon.home.clone(),
        vec!["desktop".into(), "stop-all".into()],
    )
    .await;
    assert!(stop.status.success(), "stderr: {}", stderr(&stop));
    assert!(daemon.service.is_killed());

    let refused = ah_async(
        daemon.home.clone(),
        vec!["desktop".into(), "click".into(), "5".into(), "5".into()],
    )
    .await;
    assert!(!refused.status.success(), "input after stop-all must fail");
    assert!(backend.calls().is_empty());

    let resume = ah_async(daemon.home.clone(), vec!["desktop".into(), "resume".into()]).await;
    assert!(resume.status.success(), "stderr: {}", stderr(&resume));
    let again = ah_async(
        daemon.home.clone(),
        vec!["desktop".into(), "click".into(), "5".into(), "5".into()],
    )
    .await;
    assert!(again.status.success(), "stderr: {}", stderr(&again));
    assert_eq!(backend.calls().len(), 1);
}

/// A process standing in for a desktop session's lifecycle host, detached so
/// it is not this test's child (killing it leaves no zombie of ours answering
/// signal 0).
fn detached_stand_in_host() -> u32 {
    let out = Command::new("/bin/sh")
        .arg("-c")
        .arg("sleep 300 </dev/null >/dev/null 2>&1 & echo $!")
        .reliable_output()
        .expect("spawn a stand-in lifecycle host");
    String::from_utf8_lossy(&out.stdout).trim().parse().expect("its pid")
}

fn pid_alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

/// Register desktop session `id` in `home`'s registry, hosted by `pid`, with
/// the registry tag of `backend` (`local`, `mock`).
fn register_stand_in_session(home: &Path, id: &str, backend: &str, pid: u32) {
    let start = ah_automation_sessions::read_process_info(pid)
        .expect("read the stand-in's process info")
        .expect("the stand-in is alive")
        .start_time;
    // SAFETY: the registry reads this variable; the test process sets it
    // before any registry use and every caller of this helper uses one value.
    unsafe {
        std::env::set_var(
            "AH_AUTOMATION_SESSIONS_DIR",
            home.join("automation-sessions"),
        )
    };
    ah_automation_sessions::Registry::open(ah_automation_sessions::EntityKind::Desktop)
        .expect("open the test's desktop registry")
        .register(ah_automation_sessions::NewEntity {
            id: id.to_string(),
            name: None,
            profile: "local".to_string(),
            pid,
            pid_start_time: start,
            owner_pid: pid,
            owner_pid_start_time: start,
            rpc_endpoint: Some(format!("{backend}:http://127.0.0.1:47230")),
            idle_timeout: Duration::from_secs(1800),
        })
        .expect("register the stand-in session");
}

/// SEC-498: the kill switch also ends every desktop session that drives the
/// operator's own login session. At the base `stop-all` only revoked input at
/// the daemon, and such a session's automation server (on macOS an
/// unauthenticated Appium in the operator's login session) kept serving.
/// Control: an isolated-backend session drives no operator desktop and is left
/// running.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_all_also_ends_the_sessions_that_drive_the_login_session() {
    require_an_attestable_hosted_daemon!();
    let backend = FakeBackend::granted();
    let daemon = HostedDaemon::start(backend.clone()).await;
    let real_session_host = detached_stand_in_host();
    let mock_session_host = detached_stand_in_host();
    register_stand_in_session(&daemon.home, "d-realsession1", "local", real_session_host);
    register_stand_in_session(&daemon.home, "d-mocksession1", "mock", mock_session_host);

    let stop = ah_async(
        daemon.home.clone(),
        vec!["desktop".into(), "stop-all".into()],
    )
    .await;

    let mut real_gone = false;
    for _ in 0..100 {
        if !pid_alive(real_session_host) {
            real_gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mock_alive = pid_alive(mock_session_host);
    for pid in [real_session_host, mock_session_host] {
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
    }

    assert!(stop.status.success(), "stderr: {}", stderr(&stop));
    assert!(
        daemon.service.is_killed(),
        "the daemon half of the switch still happens"
    );
    assert!(
        real_gone,
        "`ah desktop stop-all` left a session driving the login session running; stdout: {}",
        stdout(&stop)
    );
    assert!(
        mock_alive,
        "control: stop-all ended a session that drives no operator desktop"
    );
}

// ---------------------------------------------------------------------------
// GA7 (second slice): the observation, accessibility-action and capture verbs
// ---------------------------------------------------------------------------
//
// Before this slice `tree`, `find`, `element`, `text`, `wait`, `windows`,
// `list-apps`, `action`, `focus`, `screenshot` and `record` ran their OS calls
// in the `ah` child process on macOS. Each of them must now be one request to
// the daemon, which performs it under its own grant. These tests run the real
// `ah` binary with the routing seam (`AH_DESKTOP_INPUT_VIA_DAEMON=1`) and check
// that the fake backend recorded exactly one action, under the daemon's pid.
// Without the routing, the child runs its own (Linux) path, the backend records
// nothing, and the test fails.

/// Run `ah desktop <args>` against a fresh hosted daemon and return the child's
/// output with the calls the daemon's backend recorded.
async fn run_routed(
    backend: Arc<FakeBackend>,
    args: &[&str],
) -> (
    std::process::Output,
    Vec<ah_server::desktop_input::FakeCall>,
) {
    let daemon = HostedDaemon::start(backend.clone()).await;
    let args: Vec<String> = args.iter().map(|arg| arg.to_string()).collect();
    let output = ah_async(daemon.home.clone(), args).await;
    (output, backend.calls())
}

/// Assert that exactly one action reached the backend and that the daemon's
/// process performed it, not the `ah` child.
fn assert_one_call_by_the_daemon(
    label: &str,
    output: &std::process::Output,
    calls: &[ah_server::desktop_input::FakeCall],
) {
    assert_eq!(
        calls.len(),
        1,
        "{label}: exactly one desktop request reached the daemon's backend; \
         stderr: {}",
        stderr(output)
    );
    assert_eq!(
        calls[0].caller_pid,
        std::process::id(),
        "{label}: the daemon's process performed the verb, not the ah child"
    );
}

/// An invented accessibility tree: one window holding one button. The fake
/// backend answers every tree read with it, as the native read would answer
/// with the application's own tree.
fn invented_tree() -> serde_json::Value {
    serde_json::json!({
        "path": "0",
        "role": "window",
        "name": "Invented Window",
        "states": [],
        "actions": [],
        "children": [{
            "path": "0/0",
            "role": "button",
            "name": "Invented Button",
            "states": ["enabled"],
            "actions": ["press"],
            "children": []
        }]
    })
}

/// A granted fake backend that answers every tree read with `invented_tree`.
fn backend_with_invented_tree() -> Arc<FakeBackend> {
    let backend = FakeBackend::granted();
    for verb in ["tree", "find", "element", "text", "wait"] {
        backend.set_output(verb, invented_tree());
    }
    backend
}

/// The accessibility-tree verbs: `tree` reads it, and `find`, `element`, `text`
/// and `wait` filter the same read in the CLI. Each is one daemon read, and the
/// CLI prints the result it filtered from the daemon's tree.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_cli_tree_and_tree_filtering_verbs_are_performed_by_the_daemon() {
    require_an_attestable_hosted_daemon!();
    let cases: [(&[&str], &str); 5] = [
        (&["desktop", "tree"], "Invented Button"),
        (
            &["desktop", "find", "--role", "button"],
            "1 element(s) found.",
        ),
        (&["desktop", "element", "0/0"], "Role:    button"),
        (&["desktop", "text", "0/0"], ""),
        (
            &["desktop", "wait", "role:button", "--timeout", "1"],
            "Condition met",
        ),
    ];
    for (args, expected) in cases {
        let (output, calls) = run_routed(backend_with_invented_tree(), args).await;
        let label = args.join(" ");
        assert_one_call_by_the_daemon(&label, &output, &calls);
        assert!(
            output.status.success(),
            "{label}: stderr: {}",
            stderr(&output)
        );
        assert!(
            stdout(&output).contains(expected),
            "{label}: the CLI prints what it filtered from the daemon's tree: {}",
            stdout(&output)
        );
    }
}

/// `windows` and `list-apps` are observations of the window server. The CLI
/// prints the lists the daemon answered with.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_cli_windows_and_list_apps_are_performed_by_the_daemon() {
    require_an_attestable_hosted_daemon!();
    let windows = FakeBackend::granted();
    windows.set_output(
        "windows",
        serde_json::json!([{
            "app": "Invented App",
            "title": "Invented Title",
            "document": null,
            "focused": true,
            "bounds": null
        }]),
    );
    let (output, calls) = run_routed(windows, &["desktop", "windows"]).await;
    assert_one_call_by_the_daemon("desktop windows", &output, &calls);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(
        stdout(&output).contains("Invented App: \"Invented Title\" *focused*"),
        "{}",
        stdout(&output)
    );

    let apps = FakeBackend::granted();
    apps.set_output(
        "list-apps",
        serde_json::json!([{"name": "Invented App", "pid": 4242}]),
    );
    let (output, calls) = run_routed(apps, &["desktop", "list-apps"]).await;
    assert_one_call_by_the_daemon("desktop list-apps", &output, &calls);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(
        stdout(&output).contains("Invented App (pid 4242)"),
        "{}",
        stdout(&output)
    );
}

/// `action` and `focus` drive an element, so they are input and go through the
/// daemon like `click`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_cli_action_and_focus_are_performed_by_the_daemon() {
    require_an_attestable_hosted_daemon!();
    let (output, calls) =
        run_routed(FakeBackend::granted(), &["desktop", "action", "0", "click"]).await;
    assert_one_call_by_the_daemon("desktop action", &output, &calls);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(
        stdout(&output).contains("performed click on 0"),
        "{}",
        stdout(&output)
    );

    let (output, calls) = run_routed(FakeBackend::granted(), &["desktop", "focus", "0"]).await;
    assert_one_call_by_the_daemon("desktop focus", &output, &calls);
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    assert!(stdout(&output).contains("focused 0"), "{}", stdout(&output));
}

/// `screenshot` and `record` capture the screen. The output path is resolved in
/// the CLI, because the daemon's working directory is not the caller's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_cli_screenshot_and_record_are_performed_by_the_daemon() {
    require_an_attestable_hosted_daemon!();
    let scratch = tempfile::tempdir().expect("scratch output dir");
    let shot = scratch.path().join("shot.png");
    let shot_arg = shot.to_string_lossy().into_owned();
    let (output, calls) = run_routed(
        FakeBackend::granted(),
        &["desktop", "screenshot", "--output", &shot_arg],
    )
    .await;
    assert_one_call_by_the_daemon("desktop screenshot", &output, &calls);

    let movie = scratch.path().join("movie.mov");
    let movie_arg = movie.to_string_lossy().into_owned();
    let (output, calls) = run_routed(
        FakeBackend::granted(),
        &[
            "desktop",
            "record",
            "--duration",
            "0.1",
            "--output",
            &movie_arg,
        ],
    )
    .await;
    assert_one_call_by_the_daemon("desktop record", &output, &calls);
}

/// A capture without Screen Recording is the structured `grant-missing` naming
/// Screen Recording, not Accessibility, and nothing is captured in the CLI.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_capture_without_screen_recording_is_grant_missing_and_nothing_is_done_in_the_cli() {
    require_an_attestable_hosted_daemon!();
    let backend = FakeBackend::with_grants(GrantState::Granted, GrantState::Denied);
    let scratch = tempfile::tempdir().expect("scratch output dir");
    let shot = scratch.path().join("denied.png");
    let shot_arg = shot.to_string_lossy().into_owned();
    let (output, calls) =
        run_routed(backend, &["desktop", "screenshot", "--output", &shot_arg]).await;
    assert!(
        !output.status.success(),
        "a missing grant must fail the capture"
    );
    let err = stderr(&output);
    assert!(
        err.contains("Screen Recording"),
        "the grant is named: {err}"
    );
    assert!(err.contains("ah health fix-screen-recording"), "{err}");
    assert!(calls.is_empty(), "nothing is captured: {calls:?}");
    assert!(!shot.exists(), "no file is written by the CLI");
}
