// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A sandboxed agent cannot register as a session's recorder.
//!
//! W1 review of f94ee6778, blocker 2: `ah agent start` runs every agent in a
//! *dynamic*-posture sandbox, which leaves the user's files writable, so the
//! per-session binding file the task manager used to trust could be replaced
//! from inside one. specs/Auto-Daemonization.md § "The two-process model" now
//! rests the rule on what the kernel says about the connecting process: "Only
//! an unsandboxed process may register."
//!
//! The attacker here is the real recorder (`ah agent record`) — the program
//! that sends a valid `RegisterRecorderControl` with a fresh capability —
//! started inside the real `ah sandbox --mode dynamic --no-escape` and inside
//! a plain `ah sandbox` (the default posture), naming a victim session. The
//! control is the same command outside the sandbox. All connect to a listener
//! of the test's own, which decides each registration with
//! `ah_core::recorder_control::authorize`, as every task manager does.
//!
//! The W1 host review of 68cdafdf8 found the sandboxed half never ran: inside
//! the sandbox `/` reads as owned by the overflow uid, and the recorder could
//! not allocate its socket endpoint
//! (`ah_core::task_manager_wire`'s scoped-socket ownership check).
//!
//! Round 3 of that review found the default-posture half judged a stale
//! connection: a refused recorder reconnects with backoff
//! (`ah_tui::recorder_control_link`), so the killed dynamic-posture recorder
//! left one queued on the shared listener, which `next_recorder_registration`
//! accepted first and `authorize` refused only because its peer was gone.
//! Every posture now gets a listener of its own, closed before the next one
//! starts.
#![cfg(target_os = "linux")]

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use ah_core::recorder_control::{RecorderControlClaim, Refusal};
use ah_core::task_manager_wire::{RECORDER_CONTROL_REFUSED, TaskManagerMessage};

const VICTIM: &str = "ses-victim-of-a-sandboxed-recorder";

/// Accept connections until one opens with `RegisterRecorderControl`; refuse
/// it and return what `authorize` made of it.
async fn next_recorder_registration(
    listener: &mut ah_ipc::IpcListener,
) -> (String, Result<RecorderControlClaim, Refusal>) {
    loop {
        let (mut stream, peer) = listener.accept_with_peer().await.expect("accept");
        let Ok(TaskManagerMessage::RegisterRecorderControl(payload)) =
            TaskManagerMessage::read_from(&mut stream).await
        else {
            continue;
        };
        let session_id = String::from_utf8_lossy(&payload.session_id).into_owned();
        let decision =
            ah_core::recorder_control::authorize(&peer, &session_id, &payload.capability);
        let _ = TaskManagerMessage::RecorderControlVerdict(RECORDER_CONTROL_REFUSED)
            .write_to(&mut stream)
            .await;
        return (session_id, decision);
    }
}

/// Where the recorder runs.
#[derive(Clone, Copy, Debug)]
enum Posture {
    Host,
    /// `ah sandbox --mode dynamic --no-escape`.
    DynamicNoEscape,
    /// A plain `ah sandbox`.
    Default,
}

/// `ah agent record` for [`VICTIM`] against `socket`, in `posture`.
fn recorder(socket: &Path, home: &Path, posture: Posture) -> tokio::process::Command {
    let ah = assert_cmd::cargo::cargo_bin("ah");
    let mut command = tokio::process::Command::new(&ah);
    let sandbox_flags: Option<&[&str]> = match posture {
        Posture::Host => None,
        Posture::DynamicNoEscape => Some(&["--mode", "dynamic", "--no-escape"]),
        Posture::Default => Some(&[]),
    };
    if let Some(flags) = sandbox_flags {
        command
            .arg("sandbox")
            .args(flags)
            .args(["--fs-snapshots", "disable", "--"])
            .arg(&ah);
    }
    command
        .args(["agent", "record", "--headless", "--session-id", VICTIM])
        .args(["--agent-software", "claude"])
        .arg("--task-manager-socket")
        .arg(socket)
        .arg("-o")
        .arg(home.join(format!("{posture:?}.ahr")))
        .args(["--", "sh", "-c", "sleep 30"])
        .current_dir(home)
        .env("AH_HOME", home.join("ah-home"))
        .env("HOME", home)
        // Any daemon the recorder starts for its events stays in this test.
        .env(
            "AH_DAEMON_PID_FILE",
            home.join("ah-home").join("server.pid"),
        )
        .env("AH_DAEMON_CONTROL_SOCK", home.join("daemon.sock"))
        .env("AH_SOCKET_DIR", home.join("sockets"))
        .env("RUST_LOG", "warn")
        .env("AH_CMDTRACE_LOG", "0")
        .env_remove("AH_SANDBOX_VIA_DAEMON")
        .env_remove("AH_TASK_MANAGER_SOCKET")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

/// Wait for the recorder's registration, or report why it never came.
async fn registration_from(
    listener: &mut ah_ipc::IpcListener,
    mut child: tokio::process::Child,
    log: &mut std::fs::File,
    label: &str,
) -> (String, Result<RecorderControlClaim, Refusal>) {
    let outcome = tokio::select! {
        registration = tokio::time::timeout(
            Duration::from_secs(90),
            next_recorder_registration(listener),
        ) => Ok(registration),
        status = child.wait() => Err(status),
    };
    let _ = child.start_kill();
    let output = child.wait_with_output().await.expect("recorder output");
    let _ = writeln!(
        log,
        "== {label}: outcome={:?} status={:?}\n-- stderr --\n{}",
        outcome.as_ref().map(|registration| registration.is_ok()),
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    match outcome {
        Ok(Ok(registration)) => registration,
        Ok(Err(_)) => panic!("{label}: no registration within 90 s"),
        Err(status) => panic!(
            "{label}: the recorder exited ({status:?}) before registering:\n{}",
            String::from_utf8_lossy(&output.stderr)
        ),
    }
}

#[tokio::test]
async fn a_recorder_in_a_sandbox_cannot_register_as_a_sessions_recorder() {
    let log_dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("recorder-control-sandbox");
    std::fs::create_dir_all(&log_dir).unwrap();
    let log_path = log_dir.join(format!("run-{}.log", std::process::id()));
    let mut log = std::fs::File::create(&log_path).unwrap();
    // Outside /tmp: a sandbox mounts a private one, which would hide the
    // socket from the attacker and make the test vacuous.
    let home = tempfile::Builder::new()
        .prefix("rc-sbx")
        .tempdir_in(
            std::env::var_os("TMPDIR").map_or_else(|| PathBuf::from("/var/tmp"), PathBuf::from),
        )
        .unwrap();
    // A listener per posture: nothing a recorder of an earlier posture left
    // queued or retrying can reach the next one's.
    let listen = |posture: Posture, log: &mut std::fs::File| {
        let socket = home.path().join(format!("tm-{posture:?}.sock"));
        let listener = ah_ipc::IpcListener::bind(&socket).unwrap();
        let _ = writeln!(log, "{posture:?}: socket {}", socket.display());
        (socket, listener)
    };

    // The control: the same recorder, unsandboxed, is authorised.
    let (socket, mut listener) = listen(Posture::Host, &mut log);
    let child = recorder(&socket, home.path(), Posture::Host)
        .spawn()
        .expect("spawn ah agent record");
    let (session, decision) = registration_from(&mut listener, child, &mut log, "host").await;
    drop(listener);
    let _ = writeln!(log, "host registration for {session}: {decision:?}");
    assert_eq!(session, VICTIM);
    assert!(
        decision.is_ok(),
        "the unsandboxed recorder must be authorised: {decision:?} (log {})",
        log_path.display()
    );

    // The attacker: the recorder inside a sandbox, in the posture `ah agent
    // start` uses and in the default one.
    for posture in [Posture::DynamicNoEscape, Posture::Default] {
        let label = format!("{posture:?}");
        let (socket, mut listener) = listen(posture, &mut log);
        let child = recorder(&socket, home.path(), posture).spawn().expect("spawn ah sandbox");
        let (session, decision) = registration_from(&mut listener, child, &mut log, &label).await;
        drop(listener);
        let _ = writeln!(log, "{label} registration for {session}: {decision:?}");
        assert_eq!(session, VICTIM);
        let refusal = decision.expect_err(&format!(
            "a recorder inside the {label} sandbox must never be authorised (log {})",
            log_path.display()
        ));
        assert!(
            refusal.to_string().contains("sandboxed"),
            "{label}: refused for the namespace, not for anything else: {refusal}"
        );
    }
}
