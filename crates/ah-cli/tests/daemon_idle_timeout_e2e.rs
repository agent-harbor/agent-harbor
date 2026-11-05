// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(unix)]

//! The per-user daemon's idle shutdown, end to end
//! (Auto-Daemonization.md §_Activity and idle shutdown_):
//!
//! * `idle_daemon_without_enrollment_exits_after_configured_timeout` — with no
//!   fleet enrollment, the daemon exits once it has been idle for
//!   `daemon.idle-timeout-secs`, read from the user's configuration file.
//! * `enrolled_daemon_stays_up_past_idle_timeout_until_logout` — while it holds
//!   an active auto-enrollment it does not idle out; once `ah logout` ends the
//!   enrollment, it does.
//!
//! Both daemons are real `ah server start --no-access-point-loop` processes
//! with their REST listener on, the configuration every `ah` command spawns.
//! The REST listener matters: a REST-enabled daemon used never to idle out at
//! all, so a daemon started without REST would pass the first test for the
//! wrong reason. The second test runs against the real platform harness of
//! the Fleet Connect suites (`common/fleet_connect_harness.rs`), whose one
//! stand-in, the device-authorization grant, is documented there. Nothing in
//! the idle path is mocked: the timeout reaches the daemon through the user's
//! configuration file, and "the daemon exited" is read from the process table.

use std::time::{Duration, Instant};

use anyhow::{Context, Result};

#[path = "common/fleet_connect_harness.rs"]
mod fleet_connect_harness;
use fleet_connect_harness::{
    ENROLL_TIMEOUT, READY_TIMEOUT, TestLog, UserHost, canonical_root, server_db,
    spawn_user_daemon_with, start_auth_proxy, start_platform, wait_for_claimed_gateway,
    wait_for_pid_file, wait_until,
};

/// The subdirectory under `target/test-logs/ah-cli/` this suite's logs land in.
const SUITE: &str = "daemon-idle-timeout-e2e";

/// The idle window both tests configure. Short so the suite stays fast, and
/// long enough that an `ah` command's own control connection (which is
/// activity) cannot be mistaken for the window.
const IDLE_TIMEOUT_SECS: u64 = 3;

/// How long past the window a daemon may take to notice it and finish its
/// shutdown sequence (bounded by the 15 s shutdown watchdog).
const EXIT_BUDGET: Duration = Duration::from_secs(45);

/// Write `daemon.idle-timeout-secs` into the user configuration file the host's
/// `ah` processes read.
fn configure_idle_timeout(user: &UserHost, secs: u64, log: &mut TestLog) -> Result<()> {
    let path = user.user_config_path();
    let contents = format!("[daemon]\nidle-timeout-secs = {secs}\n");
    std::fs::write(&path, &contents).with_context(|| format!("write {}", path.display()))?;
    log.record(format!("wrote {}:\n{contents}", path.display()));
    Ok(())
}

/// SIGTERMs a daemon the test did not spawn itself (`ah login` spawns it) if it
/// is still running when the test ends, so a failing assertion never leaves a
/// daemon behind.
struct DaemonPidGuard(Option<u32>);

impl Drop for DaemonPidGuard {
    fn drop(&mut self) {
        if let Some(pid) = self.0.take() {
            if ah_cli::daemon::is_pid_alive(pid) {
                // SAFETY: `kill(2)` on a pid read from the daemon's own PID file
                // and just confirmed alive.
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGTERM);
                }
            }
        }
    }
}

/// With no fleet enrollment, the daemon exits after `daemon.idle-timeout-secs`
/// without activity, and removes its PID file on the way out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn idle_daemon_without_enrollment_exits_after_configured_timeout() -> Result<()> {
    idle_daemon_exits(
        "idle_daemon_without_enrollment_exits_after_configured_timeout",
        &[],
    )
    .await
}

/// The VM-session path (`ah agent start` launching a VM session with no
/// daemon up) starts the same per-user daemon with a fleet listener. With no
/// VM and no executor connected to it, it idles out like any other.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn idle_daemon_with_a_fleet_listener_and_no_executor_exits() -> Result<()> {
    idle_daemon_exits(
        "idle_daemon_with_a_fleet_listener_and_no_executor_exits",
        &["--fleet-listen", "127.0.0.1:0", "--rest-port", "0"],
    )
    .await
}

/// Start the per-user daemon with `extra` flags and no enrollment, and check
/// that it exits once its window has passed.
async fn idle_daemon_exits(test_name: &str, extra: &[&str]) -> Result<()> {
    let mut log = TestLog::create(SUITE, test_name)?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let user = UserHost::new(&root)?;
    configure_idle_timeout(&user, IDLE_TIMEOUT_SECS, &mut log)?;

    let mut daemon = spawn_user_daemon_with(&user, &mut log, extra).await?;
    let ready_at = Instant::now();
    let pid = wait_for_pid_file(&user.pid_file, READY_TIMEOUT, false)
        .await
        .with_context(|| format!("the daemon must publish its PID file; {}", log.context()))?;
    log.record(format!(
        "daemon pid={} rest={:?} (REST must be on for this test to mean anything)",
        pid.pid, pid.rest
    ));
    assert!(
        pid.rest.is_some(),
        "the daemon must serve REST, the configuration that used never to idle out; {}",
        log.context()
    );

    let child = daemon.0.as_mut().expect("spawn_user_daemon returns a child");
    let deadline = ready_at + Duration::from_secs(IDLE_TIMEOUT_SECS) + EXIT_BUDGET;
    let status = loop {
        if let Some(status) = child.try_wait().context("poll the daemon")? {
            break Some(status);
        }
        if Instant::now() >= deadline {
            break None;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let elapsed = ready_at.elapsed();
    log.record(format!("daemon exit status={status:?} after {elapsed:?}"));
    let status = status.unwrap_or_else(|| {
        panic!(
            "an idle daemon with no enrollment must exit after its {IDLE_TIMEOUT_SECS} s \
             daemon.idle-timeout-secs; still running after {elapsed:?}; {}",
            log.context()
        )
    });
    assert!(
        status.success(),
        "an idle shutdown is a clean exit (status={status:?}); {}",
        log.context()
    );
    // The window is measured from the last activity, which precedes readiness
    // by at most the readiness handshake; it cannot be much shorter than the
    // configured timeout without the timeout being ignored.
    assert!(
        elapsed >= Duration::from_secs(IDLE_TIMEOUT_SECS - 1),
        "the daemon exited after {elapsed:?}, before its {IDLE_TIMEOUT_SECS} s window; {}",
        log.context()
    );
    assert!(
        !user.pid_file.exists(),
        "an idle shutdown removes the PID file; {}",
        log.context()
    );
    Ok(())
}

/// While the daemon holds an active auto-enrollment it stays up well past
/// `daemon.idle-timeout-secs`; once `ah logout` ends the enrollment, the
/// window applies again and the daemon exits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn enrolled_daemon_stays_up_past_idle_timeout_until_logout() -> Result<()> {
    let mut log = TestLog::create(
        SUITE,
        "enrolled_daemon_stays_up_past_idle_timeout_until_logout",
    )?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;
    let platform = start_platform(&root, &mut log).await?;
    let proxy = start_auth_proxy(&platform.rest_base).await?;
    let user = UserHost::new(&root)?;
    let pool = server_db(&platform.db_path).await?;
    configure_idle_timeout(&user, IDLE_TIMEOUT_SECS, &mut log)?;

    // `ah login` spawns the daemon and the daemon enrolls this host.
    let login = user.run_ah(
        &["login", "--server", &proxy.base, "--device-code", "--json"],
        &mut log,
    )?;
    assert!(
        login.status.success(),
        "ah login must succeed; {}",
        log.context()
    );
    let pid = wait_for_pid_file(&user.pid_file, READY_TIMEOUT, false)
        .await
        .with_context(|| format!("`ah login` must spawn the daemon; {}", log.context()))?
        .pid;
    let _cleanup = DaemonPidGuard(Some(pid));
    let gateway = wait_for_claimed_gateway(&pool, ENROLL_TIMEOUT, &log).await?;
    log.record(format!(
        "daemon pid={pid} enrolled as executor_id={}",
        gateway.executor_id
    ));

    // Several idle windows with no client at all: only the enrollment holds
    // the daemon up. The wait reads the server's database and the process
    // table, never the daemon, so it is not activity.
    let hold = Duration::from_secs(IDLE_TIMEOUT_SECS * 3 + 2);
    tokio::time::sleep(hold).await;
    assert!(
        ah_cli::daemon::is_pid_alive(pid),
        "a daemon with an active fleet enrollment must not idle out; it exited within \
         {hold:?} of enrolling with a {IDLE_TIMEOUT_SECS} s window; {}",
        log.context()
    );
    assert!(
        user.pid_file.exists(),
        "the enrolled daemon keeps its PID file; {}",
        log.context()
    );

    // Ending the enrollment makes the daemon subject to its timer again.
    let logout = user.run_ah(&["logout", "--server", &proxy.base, "--json"], &mut log)?;
    assert!(
        logout.status.success(),
        "ah logout must succeed; {}",
        log.context()
    );
    let logged_out_at = Instant::now();
    let exited = wait_until(Duration::from_secs(IDLE_TIMEOUT_SECS) + EXIT_BUDGET, || {
        !ah_cli::daemon::is_pid_alive(pid)
    })
    .await;
    let elapsed = logged_out_at.elapsed();
    log.record(format!(
        "daemon exited={exited} {elapsed:?} after the logout"
    ));
    assert!(
        exited,
        "once its enrollment has ended, the daemon must idle out after its \
         {IDLE_TIMEOUT_SECS} s window; still running {elapsed:?} after the logout; {}",
        log.context()
    );
    assert!(
        elapsed >= Duration::from_secs(IDLE_TIMEOUT_SECS - 1),
        "the window starts in full when the enrollment ends; the daemon exited {elapsed:?} \
         after the logout; {}",
        log.context()
    );

    drop(platform);
    Ok(())
}
