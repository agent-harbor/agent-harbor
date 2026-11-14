// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(unix)]

//! Headless enrollment through the per-user daemon (Self-Hosted-Fleet.md
//! §3.2.1): a host whose configuration declares
//! `[servers.<name>] enroll = true` with an `api_key_file`, and on which nobody
//! ever runs `ah login`, is signed in and enrolled by its daemon alone.
//!
//! * `test_declared_enrollment_signs_in_and_enrolls_without_ah_login` — the
//!   declaration lives in the **managed** configuration file
//!   (`AH_MANAGED_CONFIG`, Configuration.md §"The managed layer") together
//!   with `daemon.autostart = true`, the way a NixOS or Home Manager module
//!   delivers it; the daemon is started the way the startup service starts it
//!   (`ah server start --at-startup`). It exchanges the key, self-enrolls, and
//!   `ah login status --json` shows the row active. After a daemon restart no
//!   second exchange and no second mint happen (the hub's audit log and its
//!   `issued_svids`, and the stored session's tokens, are unchanged) and the
//!   executor is the same. `ah logout --server <name>` says the declaration
//!   wins, and the daemon's next pass restores the session without a mint. The
//!   key appears in none of the files the host wrote, the daemon log, or any
//!   command's output.
//! * `test_declared_enrollment_with_a_wrong_key_records_and_backs_off` — a
//!   wrong key is recorded on the row, the daemon keeps running, the attempts
//!   do not hot-loop, and rotating the key file to the right key enrolls the
//!   host without a restart.
//!
//! Real hub (`ah server start`, REST + fleet QUIC), real per-user daemon, real
//! exchange, mint, redeem and mTLS handshake: `fleet_connect_harness`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use ah_enroll_config::EnrollmentSource;
use anyhow::{Context, Result};
use serde_json::Value;

#[path = "common/fleet_connect_harness.rs"]
mod fleet_connect_harness;
use fleet_connect_harness::{
    ENROLL_TIMEOUT, Platform, TestLog, UserHost, canonical_root, server_db, signal_daemon_stop,
    spawn_user_daemon_with, start_platform_authenticated, wait_for_claimed_gateway, wait_until,
};

const SUITE: &str = "declared-enrollment-e2e";

/// The catalog name the managed file declares the hub under.
const SERVER_NAME: &str = "hub";

/// The hub's audit event for one API-key exchange
/// (`ah-rest-server` `handlers::api_key_session`).
const EXCHANGE_EVENT: &str = "api_key_session_minted";

/// Stops the per-user daemon when the test ends, pass or fail.
struct DaemonStop<'a>(&'a UserHost);

impl Drop for DaemonStop<'_> {
    fn drop(&mut self) {
        if self.0.daemon_pid().is_some() {
            let _ = signal_daemon_stop(self.0);
        }
    }
}

/// Stops the hub when the test ends.
struct HubStop(Platform);

impl Drop for HubStop {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.server.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Write the managed configuration a deployment module would write for this
/// account: run at startup on, and the declared enrollment.
fn write_managed_config(path: &Path, hub_url: &str, key_file: &Path) -> Result<()> {
    let body = format!(
        "[daemon]\nautostart = true\n\n[servers.{SERVER_NAME}]\nurl = \"{hub_url}\"\n\
         auth_mode = \"api_key\"\napi_key_file = \"{}\"\nenroll = true\n",
        key_file.display()
    );
    std::fs::write(path, body).context("write the managed configuration")
}

/// A host whose daemon reads the managed file at `managed`.
fn headless_host(root: &Path, managed: &Path) -> Result<UserHost> {
    Ok(UserHost::new(root)?.with_env("AH_MANAGED_CONFIG", managed))
}

/// How many API-key exchanges the hub has served.
fn exchanges(platform: &Platform) -> usize {
    platform.server_log().matches(EXCHANGE_EVENT).count()
}

/// `SELECT COUNT(*) FROM issued_svids`: one per redeemed self-enroll mint.
async fn issued_svid_count(platform: &Platform) -> Result<i64> {
    let pool = server_db(&platform.db_path).await?;
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM issued_svids")
        .fetch_one(&pool)
        .await
        .context("count issued_svids")?;
    pool.close().await;
    Ok(count)
}

/// Every regular file under `dir`, recursively.
fn files_under(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => files_under(&path, out),
            Ok(kind) if kind.is_file() => out.push(path),
            _ => {}
        }
    }
}

/// The session store the host's `ah` writes, wherever the credentials
/// directory resolved to.
fn session_store_path(user: &UserHost) -> Option<PathBuf> {
    let mut files = Vec::new();
    for dir in [&user.ah_home, &user.home, &user.config_home, &user.state] {
        files_under(dir, &mut files);
    }
    files.into_iter().find(|path| {
        path.file_name().is_some_and(|name| name == "session.json")
            && path.parent().is_some_and(|parent| parent.ends_with("vault"))
    })
}

/// Every `*.log` file the host's processes wrote, concatenated.
///
/// A daemon started directly (`ah server start`, as the startup service starts
/// it) logs to the standard location under its isolated `HOME`, not to the
/// `--log-file` an auto-start passes ([`UserHost::daemon_log_path`]), so the
/// test reads whichever of them exist rather than one that may never be
/// written and would make a count of zero lines meaningless.
fn daemon_logs(user: &UserHost) -> String {
    let mut files = Vec::new();
    for dir in [&user.ah_home, &user.home, &user.state] {
        files_under(dir, &mut files);
    }
    files.sort();
    files.dedup();
    files
        .iter()
        .filter(|path| path.extension().is_some_and(|ext| ext == "log"))
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The tokens stored for `hub_url`, as raw JSON.
fn stored_session(user: &UserHost, hub_url: &str) -> Option<Value> {
    let path = session_store_path(user)?;
    let raw = std::fs::read_to_string(path).ok()?;
    let store: Value = serde_json::from_str(&raw).ok()?;
    store.get("sessions")?.get(hub_url).cloned()
}

/// The `ah login status --json` row of this host's automatic enrollment.
fn auto_status_row(user: &UserHost, log: &mut TestLog) -> Result<Option<Value>> {
    let status = user.run_ah(&["login", "status", "--json"], log)?;
    if !status.status.success() {
        return Ok(None);
    }
    let rows: Value = serde_json::from_slice(&status.stdout).unwrap_or(Value::Null);
    Ok(rows.as_array().and_then(|rows| {
        rows.iter()
            .find(|row| row.get("source").and_then(Value::as_str) == Some("auto"))
            .cloned()
    }))
}

/// Poll `ah login status --json` until the auto row is active and connected.
async fn wait_for_active_row(user: &UserHost, log: &mut TestLog) -> Result<Value> {
    let deadline = std::time::Instant::now() + ENROLL_TIMEOUT;
    let mut last = None;
    while std::time::Instant::now() < deadline {
        last = auto_status_row(user, log)?;
        if let Some(row) = &last {
            let active = row.get("state").and_then(Value::as_str) == Some("active");
            let connected = row.get("connection").and_then(Value::as_str) == Some("connected");
            if active && connected {
                return Ok(row.clone());
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    anyhow::bail!(
        "`ah login status --json` never showed an active, connected auto row; last={last:?}; {}",
        log.context()
    )
}

/// Wait for the daemon to exit after [`signal_daemon_stop`].
async fn wait_for_daemon_exit(user: &UserHost, log: &TestLog) -> Result<()> {
    if wait_until(Duration::from_secs(60), || user.daemon_pid().is_none()).await {
        return Ok(());
    }
    anyhow::bail!("the daemon did not exit after SIGTERM; {}", log.context())
}

/// Assert that `secret` is in no file under the host's directories, the daemon
/// log, or the test log (which holds every command's stdout and stderr and the
/// daemon's own).
fn assert_secret_nowhere(user: &UserHost, log: &TestLog, secret: &str, key_file: &Path) {
    let mut files = vec![log.path.clone(), user.daemon_log_path()];
    for dir in [
        &user.ah_home,
        &user.home,
        &user.config_home,
        &user.state,
        &user.runtime,
    ] {
        files_under(dir, &mut files);
    }
    let leaked: Vec<&PathBuf> = files
        .iter()
        .filter(|path| path.as_path() != key_file)
        .filter(|path| {
            std::fs::read(path).is_ok_and(|bytes| {
                bytes.windows(secret.len()).any(|window| window == secret.as_bytes())
            })
        })
        .collect();
    assert!(
        leaked.is_empty(),
        "the API key must reach no file the host writes and no log; found in {leaked:?}; {}",
        log.context()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_declared_enrollment_signs_in_and_enrolls_without_ah_login() -> Result<()> {
    let mut log = TestLog::create(
        SUITE,
        "test_declared_enrollment_signs_in_and_enrolls_without_ah_login",
    )?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;

    let platform = HubStop(start_platform_authenticated(&root, &mut log).await?);
    let api_key = platform.0.api_key.clone().context("the hub must carry an API key")?;
    let hub_url = platform.0.rest_base.clone();

    // The key lives outside every directory the host writes, as a secrets
    // manager would place it.
    let keys = root.join("keys");
    std::fs::create_dir_all(&keys)?;
    let key_file = keys.join("hub.key");
    std::fs::write(&key_file, format!("{api_key}\n"))?;
    let managed = root.join("managed.toml");
    write_managed_config(&managed, &hub_url, &key_file)?;

    let user = headless_host(&root, &managed)?;
    let _stop = DaemonStop(&user);

    // --- Start the daemon as the startup service does; nobody logs in ------
    let mut daemon = spawn_user_daemon_with(&user, &mut log, &["--at-startup"]).await?;

    let pool = server_db(&platform.0.db_path).await?;
    let gateway = wait_for_claimed_gateway(&pool, ENROLL_TIMEOUT, &log).await?;
    pool.close().await;
    log.record(format!("enrolled executor_id={}", gateway.executor_id));
    let row = wait_for_active_row(&user, &mut log).await?;
    assert_eq!(
        row.get("remote_server").and_then(Value::as_str),
        Some(hub_url.as_str()),
        "the auto row must point at the declared hub; {}",
        log.context()
    );
    assert!(
        row.get("last_error").is_none(),
        "an enrolled declared row carries no error: {row}; {}",
        log.context()
    );
    assert!(
        !user
            .invocations()
            .iter()
            .any(|line| line.starts_with("login") && !line.contains("status")),
        "nobody may run `ah login`: the daemon does it; {:?}; {}",
        user.invocations(),
        log.context()
    );
    assert_eq!(exchanges(&platform.0), 1, "one exchange; {}", log.context());
    let svids_before = issued_svid_count(&platform.0).await?;
    assert!(
        svids_before >= 1,
        "the mint was redeemed; {}",
        log.context()
    );
    let session_before = stored_session(&user, &hub_url)
        .with_context(|| format!("the daemon must store the session; {}", log.context()))?;

    // --- Restart: no exchange, no mint, same identity ----------------------
    signal_daemon_stop(&user)?;
    wait_for_daemon_exit(&user, &log).await?;
    drop(daemon.take());
    daemon = spawn_user_daemon_with(&user, &mut log, &["--at-startup"]).await?;
    wait_for_active_row(&user, &mut log).await?;
    // The restarted daemon's startup pass has run (the row is connected
    // again); give a stray exchange time to show before counting.
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(
        exchanges(&platform.0),
        1,
        "a restart must not exchange the key again; {}",
        log.context()
    );
    assert_eq!(
        issued_svid_count(&platform.0).await?,
        svids_before,
        "a restart must not mint; {}",
        log.context()
    );
    assert_eq!(
        stored_session(&user, &hub_url),
        Some(session_before),
        "a restart must leave the stored session as it was; {}",
        log.context()
    );
    let pool = server_db(&platform.0.db_path).await?;
    let after = wait_for_claimed_gateway(&pool, ENROLL_TIMEOUT, &log).await?;
    pool.close().await;
    assert_eq!(
        after.executor_id,
        gateway.executor_id,
        "the restarted daemon must reconnect as the same executor; {}",
        log.context()
    );

    // --- `ah logout`: the declaration wins, and says so -------------------
    let logout = user.run_ah(&["logout", "--server", SERVER_NAME], &mut log)?;
    assert!(
        logout.status.success(),
        "ah logout must succeed; {}",
        log.context()
    );
    let stdout = String::from_utf8_lossy(&logout.stdout);
    assert!(
        stdout.contains("The declaration wins"),
        "ah logout must say the declaration wins: {stdout}; {}",
        log.context()
    );
    let restored = wait_until(ENROLL_TIMEOUT, || stored_session(&user, &hub_url).is_some()).await;
    assert!(
        restored,
        "the daemon's next pass must sign in again; {}",
        log.context()
    );
    wait_for_active_row(&user, &mut log).await?;
    assert_eq!(
        exchanges(&platform.0),
        2,
        "restoring the session is one exchange; {}",
        log.context()
    );
    assert_eq!(
        issued_svid_count(&platform.0).await?,
        svids_before,
        "the declared row keeps its identity through the logout, so no mint; {}",
        log.context()
    );
    let registry = user.registry();
    assert_eq!(
        registry
            .enrollments
            .iter()
            .filter(|row| row.source == EnrollmentSource::Auto)
            .count(),
        1,
        "one auto row; {:?}; {}",
        registry.enrollments,
        log.context()
    );

    signal_daemon_stop(&user)?;
    wait_for_daemon_exit(&user, &log).await?;
    drop(daemon);
    assert_secret_nowhere(&user, &log, &api_key, &key_file);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_declared_enrollment_with_a_wrong_key_records_and_backs_off() -> Result<()> {
    let mut log = TestLog::create(
        SUITE,
        "test_declared_enrollment_with_a_wrong_key_records_and_backs_off",
    )?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;

    let platform = HubStop(start_platform_authenticated(&root, &mut log).await?);
    let api_key = platform.0.api_key.clone().context("the hub must carry an API key")?;
    let hub_url = platform.0.rest_base.clone();

    let keys = root.join("keys");
    std::fs::create_dir_all(&keys)?;
    let key_file = keys.join("hub.key");
    let wrong_key = format!("wrong-key-{}", uuid::Uuid::new_v4());
    std::fs::write(&key_file, format!("{wrong_key}\n"))?;
    let managed = root.join("managed.toml");
    write_managed_config(&managed, &hub_url, &key_file)?;

    let user = headless_host(&root, &managed)?;
    let _stop = DaemonStop(&user);
    let daemon = spawn_user_daemon_with(&user, &mut log, &["--at-startup"]).await?;

    // --- The refusal is recorded on the row --------------------------------
    let recorded = wait_until(ENROLL_TIMEOUT, || {
        user.registry().enrollments.iter().any(|row| {
            row.source == EnrollmentSource::Auto
                && row
                    .last_error
                    .as_deref()
                    .is_some_and(|err| err.contains("rejected the API key"))
        })
    })
    .await;
    assert!(
        recorded,
        "a wrong key must be recorded on the row; registry={:?}; {}",
        user.registry().enrollments,
        log.context()
    );
    let row = auto_status_row(&user, &mut log)?
        .with_context(|| format!("`ah login status` must show the row; {}", log.context()))?;
    assert!(
        row.get("last_error")
            .and_then(Value::as_str)
            .is_some_and(|err| err.contains("rejected the API key")),
        "`ah login status --json` must carry the failure: {row}; {}",
        log.context()
    );

    // --- No hot loop, and the daemon stays up ------------------------------
    let attempts = || {
        daemon_logs(&user)
            .matches("declared fleet enrollment could not sign in")
            .count()
    };
    // Polled: the file logger may write the line a moment after the row.
    let logged = wait_until(Duration::from_secs(20), || attempts() >= 1).await;
    assert!(
        logged,
        "the refused sign-in must be logged, or the count below proves nothing; {}",
        log.context()
    );
    let first = attempts();
    tokio::time::sleep(Duration::from_secs(20)).await;
    let later = attempts();
    log.record(format!("sign-in attempts: {first} then {later} after 20s"));
    assert!(
        later <= first + 1,
        "a refused key must back off, not loop: {first} then {later} attempts in 20s; {}",
        log.context()
    );
    assert!(
        user.daemon_pid().is_some(),
        "the daemon must keep running; {}",
        log.context()
    );
    assert_eq!(
        stored_session(&user, &hub_url),
        None,
        "nothing stored; {}",
        log.context()
    );

    // --- Rotating the key file enrolls the host without a restart ----------
    std::fs::write(&key_file, format!("{api_key}\n"))?;
    let pool = server_db(&platform.0.db_path).await?;
    wait_for_claimed_gateway(&pool, ENROLL_TIMEOUT, &log).await?;
    pool.close().await;
    let row = wait_for_active_row(&user, &mut log).await?;
    assert!(
        row.get("last_error").is_none(),
        "the error clears: {row}; {}",
        log.context()
    );

    signal_daemon_stop(&user)?;
    wait_for_daemon_exit(&user, &log).await?;
    drop(daemon);
    assert_secret_nowhere(&user, &log, &api_key, &key_file);
    assert_secret_nowhere(&user, &log, &wrong_key, &key_file);
    Ok(())
}
