// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! End-to-end check that the readiness handshake survives a real `fork`+`exec`
//! via [`ah_server::spawn::spawn_detached`] — the exact mechanism the
//! cold-start launcher and the upgrade hand-off coordinator rely on.
//!
//! The unit tests in `ah_ipc::readiness` already cover the primitive in
//! isolation (across a bare `fork`). These tests close the remaining gap: that
//! the write FD is actually inherited *through an `exec`* (CLOEXEC cleared on the
//! channel's write end), that the FD number transported in
//! [`ah_server::client::READY_TOKEN_ENV`] is valid in the spawned program, and
//! that the launcher's waiter observes `Ready` / `Died` accordingly.
//!
//! The "daemon" here is a trivial `/bin/sh` invocation: it signals readiness by
//! writing one byte to the inherited FD whose number it reads back from the
//! environment token — mirroring what `signal_readiness_if_requested` does in the
//! real daemon, without needing a control socket or PID file.

#![cfg(unix)]

use std::ffi::OsString;
use std::process::{Child, ExitStatus};
use std::thread;
use std::time::{Duration, Instant};

use ah_ipc::{ReadinessChannel, ReadinessError};
use ah_server::client::{EnsureDaemonOptions, READY_TOKEN_ENV, ensure_daemon_running};
use ah_server::spawn::spawn_detached;

const CHILD_EXIT_BUDGET: Duration = Duration::from_secs(10);

fn reap_fixture_child(child: &mut Child) -> ExitStatus {
    let deadline = Instant::now() + CHILD_EXIT_BUDGET;
    loop {
        if let Some(status) = child.try_wait().expect("poll readiness fixture child") {
            return status;
        }
        if Instant::now() >= deadline {
            let pid = child.id();
            child
                .kill()
                .unwrap_or_else(|err| panic!("kill stuck readiness fixture child {pid}: {err}"));
            let status = child
                .wait()
                .unwrap_or_else(|err| panic!("reap killed readiness fixture child {pid}: {err}"));
            panic!(
                "readiness fixture child {pid} did not exit within {CHILD_EXIT_BUDGET:?}; \
                 killed and reaped with {status}"
            );
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn base_env_with_token(token: &str) -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    // Drop any inherited stale token, then add the fresh one (last wins anyway).
    env.retain(|(k, _)| k != OsString::from(READY_TOKEN_ENV).as_os_str());
    env.push((READY_TOKEN_ENV.into(), token.into()));
    env
}

#[test]
fn ready_byte_is_delivered_through_spawn_detached() {
    let ch = ReadinessChannel::new().expect("create readiness channel");
    let token = ch.token().to_string();
    let env = base_env_with_token(&token);

    // `printf x >&N` writes a byte to inherited FD N (the token == the write FD
    // number). A short sleep first so the launcher is already parked in `wait`.
    let script = "sleep 0.2; printf x >&$AH_DAEMON_READY_TOKEN";
    let args: Vec<OsString> = vec!["/bin/sh".into(), "-c".into(), script.into()];

    let mut child = spawn_detached(args, env).expect("spawn detached readiness child");

    let mut waiter = ch.into_waiter();
    let res = waiter.wait(Duration::from_secs(10));
    let status = reap_fixture_child(&mut child);
    assert!(
        res.is_ok(),
        "expected Ready across spawn_detached, got {res:?}; child exited with {status}"
    );
    assert!(
        status.success(),
        "readiness-signalling child must exit successfully, got {status}"
    );
}

#[test]
fn child_exit_without_signal_is_detected_as_died() {
    let ch = ReadinessChannel::new().expect("create readiness channel");
    let token = ch.token().to_string();
    let env = base_env_with_token(&token);

    // Exit promptly WITHOUT writing the ready byte. The inherited write FD is
    // closed on exit, so the launcher must observe EOF -> `Died` (not a timeout).
    let args: Vec<OsString> = vec!["/bin/sh".into(), "-c".into(), "exit 0".into()];

    let mut child = spawn_detached(args, env).expect("spawn detached readiness child");

    let mut waiter = ch.into_waiter();
    let res = waiter.wait(Duration::from_secs(10));
    let status = reap_fixture_child(&mut child);
    assert!(
        matches!(res, Err(ReadinessError::Died)),
        "expected Died when the child exits without signalling, got {res:?}; child exited with \
         {status}"
    );
    assert!(
        status.success(),
        "no-signal fixture must exit normally so Died is caused only by readiness EOF, got \
         {status}"
    );
}

/// M18 regression: a daemon that crashes *during initialisation* before
/// signalling readiness (observed as readiness-pipe EOF -> `Died`) must be
/// respawned by the launcher — up to a bounded maximum — rather than failing
/// the whole discovery call on the first unlucky spawn. This is the exact
/// load-induced flake that blocked the SSH real-agent cells: under contention
/// the freshly-forked daemon loses an init race (tmux/mux spawn, socket bind)
/// and exits early, and the old launcher gave up immediately.
///
/// Here the "daemon" always dies during init (records the spawn, then exits
/// without signalling). We assert the launcher retried the spawn the bounded
/// number of times (5) and then surfaced the init-crash error.
#[tokio::test]
async fn ensure_daemon_retries_bounded_on_crash_during_init() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pid_file = dir.path().join("server.pid");
    let control_sock = dir.path().join("control.sock");
    let counter = dir.path().join("spawn-count");

    // Each spawn appends one byte to the counter file, then exits WITHOUT
    // writing the ready byte to `$AH_DAEMON_READY_TOKEN` — a crash-during-init.
    let script = format!("printf x >> '{}'; exit 0", counter.display());
    let mut opts = EnsureDaemonOptions::new(pid_file, control_sock);
    opts.spawn_args = vec!["/bin/sh".into(), "-c".into(), script.into()];
    // Generous enough to cover all attempts + backoff, so failure is due to the
    // bounded-retry cap, not the deadline.
    opts.overall_timeout = Duration::from_secs(30);

    let res = ensure_daemon_running(opts).await;
    assert!(
        res.is_err(),
        "a daemon that always dies during init must ultimately fail"
    );
    let msg = format!("{:#}", res.err().expect("err"));
    assert!(
        msg.contains("exited during initialisation"),
        "unexpected error message: {msg}"
    );

    let spawns = std::fs::read(&counter).map(|b| b.len()).unwrap_or(0);
    assert_eq!(
        spawns, 5,
        "launcher must respawn a crash-during-init daemon up to the bounded max \
         (MAX_SPAWN_ATTEMPTS = 5); observed {spawns} spawn(s)"
    );
}

/// A daemon whose home is removed while it starts is not started again there.
///
/// Regression: a real-agent test cell removed its throwaway home while an `ah`
/// client of the cell was still waiting for the daemon it had started. The
/// daemon's test-run binding shut it down ("test home removed"), the client
/// took that for a transient crash during initialisation and respawned it, the
/// respawn recreated the home, and the new daemon outlived the test
/// (`specs/Auto-Daemonization.md` § On-demand spawn). Here the stand-in daemon
/// removes the directory of its PID file and exits without signalling, as the
/// released daemon did.
#[tokio::test]
async fn ensure_daemon_does_not_respawn_into_a_removed_home() {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("home");
    std::fs::create_dir(&home).expect("create the daemon home");
    let pid_file = home.join("server.pid");
    let control_sock = home.join("control.sock");
    // Outside the home, so the count survives its removal.
    let counter = dir.path().join("spawn-count");

    let script = format!(
        "printf x >> '{counter}'; rm -rf -- '{home}'; exit 0",
        counter = counter.display(),
        home = home.display()
    );
    let mut opts = EnsureDaemonOptions::new(pid_file, control_sock);
    opts.spawn_args = vec!["/bin/sh".into(), "-c".into(), script.into()];
    opts.overall_timeout = Duration::from_secs(30);

    let res = ensure_daemon_running(opts).await;
    let msg = format!(
        "{:#}",
        res.err().expect("a daemon whose home went away is an error")
    );
    assert!(
        msg.contains("was removed") && msg.contains(&home.display().to_string()),
        "the error names the removed home: {msg}"
    );
    let spawns = std::fs::read(&counter).map(|b| b.len()).unwrap_or(0);
    assert_eq!(spawns, 1, "no respawn after the home was removed");
    assert!(!home.exists(), "the removed home was not recreated");
}

/// A daemon that neither signals readiness nor exits before the deadline is
/// reported as a timeout, and the report must not claim the daemon exited.
///
/// Regression: the timed-out branch quoted the log with the exited-daemon
/// wording, so a daemon wedged in initialisation (seen while recording
/// `ah session list` under rr: the auto-spawned daemon blocked on its own
/// migration `flock`, still alive) was reported as having "wrote nothing to its
/// log ... before exiting". This drives the real launcher, so reverting the
/// timed-out call site to the exited wording fails here.
#[tokio::test]
async fn ensure_daemon_timeout_does_not_claim_the_daemon_exited() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pid_file = dir.path().join("server.pid");
    let control_sock = dir.path().join("control.sock");
    let log = dir.path().join("daemon.log");

    // Holds the inherited readiness write end, never signals, writes nothing,
    // and outlives the deadline. `sh -c` takes the trailing words as $0.. so
    // `--log-file <path>` is visible to the launcher (which quotes that file)
    // and inert for the script.
    let mut opts = EnsureDaemonOptions::new(pid_file, control_sock);
    opts.spawn_args = vec![
        "/bin/sh".into(),
        "-c".into(),
        "sleep 5".into(),
        "sh".into(),
        "--log-file".into(),
        log.clone().into_os_string(),
    ];
    opts.overall_timeout = Duration::from_secs(1);

    let res = ensure_daemon_running(opts).await;
    let msg = format!("{:#}", res.err().expect("a never-ready daemon must fail"));
    assert!(
        msg.contains("timed out") && msg.contains("waiting for the daemon to signal readiness"),
        "a never-ready, still-running daemon must surface as a readiness timeout, got: {msg}"
    );
    assert!(
        msg.contains(&format!(
            "the daemon wrote nothing to its log {} before the readiness timeout",
            log.display()
        )),
        "the empty log must be reported with the timeout wording, got: {msg}"
    );
    assert!(
        !msg.contains("exiting") && !msg.contains("exited"),
        "a timeout proves nothing about an exit and must not claim one, got: {msg}"
    );
}

/// M18 regression (happy recovery): a *transient* init crash must not be fatal.
/// The first spawn dies during init; the respawn signals readiness and the
/// launcher connects successfully — exactly the recovery the SSH cells need
/// under load.
#[tokio::test]
async fn ensure_daemon_recovers_after_transient_init_crash() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pid_file = dir.path().join("server.pid");
    let control_sock = dir.path().join("control.sock");
    let counter = dir.path().join("spawn-count");
    let marker = dir.path().join("first-attempt-done");

    // Resilient control-socket server: (re)bind whenever the socket file is
    // absent and accept+drop connections. The launcher's `cleanup_stale`
    // unlinks the socket between retry attempts, so the server must rebind for
    // the final `connect_with_retry` to succeed — mirroring how the real daemon
    // rebinds its control socket on each (re)start.
    let sock = control_sock.clone();
    let server = tokio::spawn(async move {
        loop {
            if !sock.exists() {
                if let Ok(mut listener) = ah_ipc::IpcListener::bind(&sock) {
                    tokio::spawn(async move {
                        while let Ok(stream) = listener.accept().await {
                            drop(stream);
                        }
                    });
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    });

    // First spawn: record + exit without signalling (Died). Second spawn (marker
    // present): record + signal readiness, then linger so the launcher observes
    // Ready before this process exits.
    let script = format!(
        "printf x >> '{cnt}'; if [ -e '{mk}' ]; then printf x >&$AH_DAEMON_READY_TOKEN; sleep 3; \
         else : > '{mk}'; exit 0; fi",
        cnt = counter.display(),
        mk = marker.display()
    );
    let mut opts = EnsureDaemonOptions::new(pid_file, control_sock);
    opts.spawn_args = vec!["/bin/sh".into(), "-c".into(), script.into()];
    opts.overall_timeout = Duration::from_secs(30);

    let res = ensure_daemon_running(opts).await;
    server.abort();
    assert!(
        res.is_ok(),
        "launcher must recover once a respawn signals readiness"
    );

    let spawns = std::fs::read(&counter).map(|b| b.len()).unwrap_or(0);
    assert_eq!(
        spawns, 2,
        "expected exactly one crash-during-init spawn then one successful respawn; \
         observed {spawns} spawn(s)"
    );
}
