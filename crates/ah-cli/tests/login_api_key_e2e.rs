// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(unix)]

//! `ah login` against an OSS single-user (API-key) server
//! (Self-Hosted-Fleet.md §3.1):
//!
//! * `test_login_catalog_name_against_single_user_server` — `ah login --server
//!   <name>` against an in-process single-user `ah-rest-server` resolves the
//!   `[servers.<name>]` catalog entry, exchanges the key from its
//!   `api_key_file`, and stores the session; the API key never lands in the
//!   session store, and a wrong key fails the login without storing anything.
//! * `test_login_self_enrolls_executor_on_single_user_server` — after that login
//!   against a real `ah server start` single-user server (REST + fleet QUIC),
//!   the per-user daemon self-enrolls: `enrollments.toml` gains a
//!   `source = "auto"` row and the server lists the executor as connected.
//!
//! * `test_login_names_remedy_when_hub_cannot_sign_sessions` — against a
//!   single-user server with an API key and no session signing key, the
//!   exchange answers `session_signing_unavailable`; `ah login` prints the
//!   fixed message naming the hub-side remedy (`--server-token-key`,
//!   `AH_JWT_SECRET`), not only the error code.
//!
//! None of the tests uses a stand-in for the session endpoint: the real server
//! serves `POST /api/v1/auth/api-key/session`, and the real `ah` binary (through
//! the harness's invocation-recording shim) does the login. The no-key test
//! runs the server in-process, because `ah server start` now provisions a
//! default token-signing key for every API-key hub, so it cannot be started
//! without one (Self-Hosted-Fleet.md §3.3).

use ah_process_output::ReliableOutput;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_enroll_config::EnrollmentSource;
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use anyhow::{Context, Result};
use serde_json::Value;

#[path = "common/fleet_connect_harness.rs"]
mod fleet_connect_harness;
use fleet_connect_harness::{
    ENROLL_TIMEOUT, READY_TIMEOUT, TestLog, UserHost, assert_no_enroll_invocation, canonical_root,
    list_executors_authed, server_db, signal_daemon_stop, start_platform_authenticated,
    wait_for_claimed_gateway, wait_for_pid_file, wait_until,
};

const SUITE: &str = "login-api-key-e2e";

/// Catalog name the tests register the single-user server under.
const SERVER_NAME: &str = "server-a";

/// Stops the per-user daemon `ah login` spawned when the test ends, pass or
/// fail, so no daemon outlives its temp HOME.
struct DaemonStop<'a>(&'a UserHost);

impl Drop for DaemonStop<'_> {
    fn drop(&mut self) {
        if self.0.daemon_pid().is_some() {
            let _ = signal_daemon_stop(self.0);
        }
    }
}

/// Write `key` to a file under the user's HOME and register it as the
/// `[servers.<name>]` catalog entry's `api_key_file`, through the real
/// `ah servers add`.
fn add_catalog_entry(
    user: &UserHost,
    name: &str,
    url: &str,
    key: &str,
    log: &mut TestLog,
) -> Result<()> {
    let key_file = user.home.join(format!("{name}.apikey"));
    std::fs::write(&key_file, format!("{key}\n")).context("write the API key file")?;
    let key_file = key_file.to_string_lossy().to_string();
    let add = user.run_ah(
        &["servers", "add", name, url, "--api-key-file", &key_file],
        log,
    )?;
    assert!(
        add.status.success(),
        "ah servers add must succeed; {}",
        log.context()
    );
    Ok(())
}

/// The `ah login --json` stdout, decoded.
fn login_json(output: &std::process::Output, log: &TestLog) -> Result<Value> {
    let stdout = String::from_utf8_lossy(&output.stdout);
    serde_json::from_str(stdout.trim()).with_context(|| {
        format!(
            "ah login --json must emit JSON: {stdout}; {}",
            log.context()
        )
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_login_catalog_name_against_single_user_server() -> Result<()> {
    let mut log = TestLog::create(SUITE, "test_login_catalog_name_against_single_user_server")?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;

    // An in-process single-user server with an API key and a session signing
    // secret, both generated for this run.
    let api_key = format!("test-api-key-{}", uuid::Uuid::new_v4());
    let harness = RestHarness::start_with_config(
        Arc::new(TestTaskController::new()),
        ah_rest_server::ServerConfig {
            bind_addr: "127.0.0.1:0".parse().context("REST bind addr")?,
            api_key: Some(api_key.clone()),
            jwt_secret: Some(format!("test-session-secret-{}", uuid::Uuid::new_v4())),
            deployment_mode: DeploymentMode::SingleUser,
            acp: AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().context("ACP bind addr")?,
                ..AcpConfig::default()
            },
            ..ah_rest_server::ServerConfig::default()
        },
    )
    .await;
    let server_url = harness.rest_url.clone();

    let user = UserHost::new(&root)?;
    let _daemon_stop = DaemonStop(&user);
    add_catalog_entry(&user, SERVER_NAME, &server_url, &api_key, &mut log)?;

    // --- The act: log in by catalog NAME ----------------------------------
    let login = user.run_ah(
        &[
            "login",
            "--server",
            SERVER_NAME,
            "--device-name",
            "server-a-host",
            "--json",
        ],
        &mut log,
    )?;
    assert!(
        login.status.success(),
        "ah login must succeed; {}",
        log.context()
    );
    let json = login_json(&login, &log)?;
    assert_eq!(
        json["auth"].as_str(),
        Some("api_key"),
        "the login must take the OSS API-key path; {}",
        log.context()
    );
    assert_eq!(
        json["server"].as_str(),
        Some(server_url.as_str()),
        "the catalog entry's URL must be the login target; {}",
        log.context()
    );
    let session_path = json["session_path"]
        .as_str()
        .with_context(|| format!("login JSON carries a session_path; {}", log.context()))?
        .to_string();

    // --- The session was stored, keyed by the catalog server's URL ---------
    let session_raw = std::fs::read_to_string(&session_path)
        .with_context(|| format!("read stored session {session_path}; {}", log.context()))?;
    let store = ah_cli::login::session::SessionStore::load(std::path::Path::new(&session_path))
        .context("load the session store")?;
    let entry = store.get(&server_url).with_context(|| {
        format!(
            "the session store must hold an entry for {server_url}; {}",
            log.context()
        )
    })?;
    assert!(!entry.refresh_token.is_empty(), "a refresh token is stored");
    assert!(
        entry.access_token_expires_at.is_some(),
        "the session's expiry is recorded"
    );
    assert_eq!(entry.device_name.as_deref(), Some("server-a-host"));

    // The stored access token is a real session minted by THIS server: it
    // authenticates a protected read the server refuses without credentials.
    let executors = format!("{server_url}/api/v1/executors");
    let http = reqwest::Client::new();
    let unauth = http.get(&executors).send().await.context("unauthenticated read")?;
    assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);
    let authed = http
        .get(&executors)
        .bearer_auth(&entry.access_token)
        .send()
        .await
        .context("authenticated read")?;
    assert_eq!(
        authed.status(),
        reqwest::StatusCode::OK,
        "the stored session must authenticate against the server it came from"
    );

    // --- The API key NEVER lands in the store -----------------------------
    assert!(
        !session_raw.contains(&api_key),
        "the API key must never be written into the session store"
    );

    // --- A wrong key fails the login and leaves the stored session alone --
    add_catalog_entry(&user, "server-wrong", &server_url, "not-the-key", &mut log)?;
    let rejected = user.run_ah(&["login", "--server", "server-wrong", "--json"], &mut log)?;
    assert!(
        !rejected.status.success(),
        "a login with a wrong API key must fail; {}",
        log.context()
    );
    let stderr = String::from_utf8_lossy(&rejected.stderr);
    assert!(
        stderr.contains("401"),
        "the failure must say the server rejected the key: {stderr}"
    );
    assert!(
        !stderr.contains("not-the-key"),
        "the error must not echo the key"
    );
    let after = std::fs::read_to_string(&session_path).context("re-read the session store")?;
    assert_eq!(
        after, session_raw,
        "a rejected login must not touch the stored session"
    );

    harness.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_login_names_remedy_when_hub_cannot_sign_sessions() -> Result<()> {
    let mut log = TestLog::create(
        SUITE,
        "test_login_names_remedy_when_hub_cannot_sign_sessions",
    )?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;

    // A single-user server with an API key and NO session signing secret. Its
    // exchange answers `session_signing_unavailable` (503) from the real
    // handler. The default token-signing key of `ah server start` is not in
    // play here: this server is in-process.
    let api_key = format!("test-api-key-{}", uuid::Uuid::new_v4());
    let harness = RestHarness::start_with_config(
        Arc::new(TestTaskController::new()),
        ah_rest_server::ServerConfig {
            bind_addr: "127.0.0.1:0".parse().context("REST bind addr")?,
            api_key: Some(api_key.clone()),
            jwt_secret: None,
            deployment_mode: DeploymentMode::SingleUser,
            acp: AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().context("ACP bind addr")?,
                ..AcpConfig::default()
            },
            ..ah_rest_server::ServerConfig::default()
        },
    )
    .await;
    let server_url = harness.rest_url.clone();

    let user = UserHost::new(&root)?;
    let _daemon_stop = DaemonStop(&user);
    add_catalog_entry(&user, SERVER_NAME, &server_url, &api_key, &mut log)?;

    let login = user.run_ah(&["login", "--server", SERVER_NAME, "--json"], &mut log)?;
    assert!(
        !login.status.success(),
        "a login against a hub that cannot sign sessions must fail; {}",
        log.context()
    );
    let stderr = String::from_utf8_lossy(&login.stderr);
    assert!(
        stderr.contains(&format!("the server at {server_url} cannot issue sessions")),
        "the failure must name the server and what it cannot do: {stderr}"
    );
    assert!(
        stderr.contains("--server-token-key") && stderr.contains("AH_JWT_SECRET"),
        "the failure must name the hub-side remedy: {stderr}"
    );
    assert!(
        !user.pid_file.exists(),
        "a failed login must not spawn the per-user daemon; {}",
        log.context()
    );

    harness.shutdown();
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_login_self_enrolls_executor_on_single_user_server() -> Result<()> {
    let mut log = TestLog::create(
        SUITE,
        "test_login_self_enrolls_executor_on_single_user_server",
    )?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;

    // A real `ah server start` single-user server (REST + fleet QUIC over one
    // database) with an API key and a session signing secret.
    let mut platform = start_platform_authenticated(&root, &mut log).await?;
    let api_key = platform
        .api_key
        .clone()
        .context("the authenticated platform must carry an API key")?;
    let user = UserHost::new(&root)?;
    let _daemon_stop = DaemonStop(&user);
    add_catalog_entry(&user, SERVER_NAME, &platform.rest_base, &api_key, &mut log)?;

    // --- Log in: the whole act. No enrollment by hand -----------------
    let login = user.run_ah(&["login", "--server", SERVER_NAME, "--json"], &mut log)?;
    assert!(
        login.status.success(),
        "ah login must succeed; {}",
        log.context()
    );
    assert_eq!(login_json(&login, &log)?["auth"].as_str(), Some("api_key"));

    // `ah login` pokes the daemon (ReconcileFleet), spawning it when absent.
    wait_for_pid_file(&user.pid_file, READY_TIMEOUT, false).await.with_context(|| {
        format!(
            "`ah login` must spawn the per-user daemon; {}",
            log.context()
        )
    })?;

    // --- The daemon wrote a `source = auto` enrollment row ----------------
    let has_auto = wait_until(ENROLL_TIMEOUT, || {
        user.registry()
            .enrollments
            .iter()
            .any(|row| row.source == EnrollmentSource::Auto)
    })
    .await;
    let registry = user.registry();
    assert!(
        has_auto,
        "the daemon must write a `source = auto` enrollment row; registry={:?}; {}",
        registry.enrollments,
        log.context()
    );
    let auto = registry
        .enrollments
        .iter()
        .find(|row| row.source == EnrollmentSource::Auto)
        .expect("just asserted");
    assert_eq!(
        auto.remote_server,
        platform.rest_base,
        "the auto row must point at the server the user logged into; {}",
        log.context()
    );
    assert_eq!(
        auto.fleet_url.as_deref(),
        Some(platform.fleet_url.as_str()),
        "the auto row must dial the fleet URL the mint handed back; {}",
        log.context()
    );

    // --- The server accepted a real mTLS QUIC connection ------------------
    let pool = server_db(&platform.db_path).await?;
    let gateway = wait_for_claimed_gateway(&pool, ENROLL_TIMEOUT, &log).await?;
    log.record(format!(
        "gateway executor_id={} owner={:?} serial={:?}",
        gateway.executor_id, gateway.owner_node, gateway.svid_serial
    ));
    let serial = gateway.svid_serial.clone().context("claimed rows carry a serial")?;
    let owner: Option<String> =
        sqlx::query_scalar("SELECT owner_user_id FROM issued_svids WHERE serial_hex = ?")
            .bind(&serial)
            .fetch_optional(&pool)
            .await
            .context("query issued_svids")?
            .flatten();
    assert_eq!(
        owner.as_deref(),
        Some("single-user"),
        "the SVID behind the connection must be owned by the deployment owner the \
         exchanged session names; {}",
        log.context()
    );

    // --- …and the server lists it as a connected, self-enrolled executor --
    let deadline = Instant::now() + ENROLL_TIMEOUT;
    let mut listed = None;
    let mut last: Vec<Value> = Vec::new();
    while Instant::now() < deadline {
        last = list_executors_authed(&platform.rest_base, Some(&api_key))
            .await
            .unwrap_or_default();
        if let Some(found) = last.iter().find(|item| {
            item.get("id").and_then(Value::as_str) == Some(gateway.executor_id.as_str())
                && item.get("source").and_then(Value::as_str) == Some("auto")
        }) {
            listed = Some(found.clone());
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let listed = listed.with_context(|| {
        format!(
            "GET /api/v1/executors must list the connected executor {} with source=auto; \
             last={last:?}; {}",
            gateway.executor_id,
            log.context()
        )
    })?;
    log.record(format!("listed executor={listed}"));
    assert_eq!(
        listed.get("health").and_then(Value::as_str),
        Some("healthy"),
        "the listed executor must be connected; {}",
        log.context()
    );
    let same_id = last
        .iter()
        .filter(|item| item.get("id").and_then(Value::as_str) == Some(gateway.executor_id.as_str()))
        .count();
    assert_eq!(
        same_id,
        1,
        "the connected executor must be listed exactly once; last={last:?}; {}",
        log.context()
    );

    // --- The milestone's claim: login alone did it ------------------------
    assert_no_enroll_invocation(&user, &log);

    if let Some(mut child) = platform.server.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    Ok(())
}

/// `ah login` signals the daemon that is running; it never replaces it
/// (Auto-Daemonization.md § "Automatic fleet enrollment", step 2; CLI/login.md,
/// "What logging in gets you"; issue
/// `2026-11-03-ah-login-replaces-a-running-daemon-of-another-build-and-ends-its-sessions`).
///
/// A daemon of another build is the ordinary case when a host's `ah` moves to a
/// new pin, or the daemon runs from an app bundle while the login runs from a
/// Nix profile. Replacing it would end the sessions it runs. The test makes
/// "another build" without a second binary: the daemon's identity is the path
/// and file metadata of its executable (`AH_BIN`), so starting it through a
/// second copy of the harness shim gives it an identity the next login's
/// strict check would not accept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_login_reuses_a_running_daemon_of_another_build() -> Result<()> {
    let mut log = TestLog::create(SUITE, "test_login_reuses_a_running_daemon_of_another_build")?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let root = canonical_root(&tmp)?;

    let mut platform = start_platform_authenticated(&root, &mut log).await?;
    let api_key = platform
        .api_key
        .clone()
        .context("the authenticated platform must carry an API key")?;
    let user = UserHost::new(&root)?;
    let _daemon_stop = DaemonStop(&user);
    add_catalog_entry(&user, SERVER_NAME, &platform.rest_base, &api_key, &mut log)?;

    // A second executable identity for the same build: a copy of the shim at
    // another path.
    let other_build = root.join("ah-shim-other-build");
    std::fs::copy(&user.shim, &other_build).context("copy the ah shim")?;

    // --- The first login starts the daemon under the other identity -------
    let first = user
        .command()
        .env("AH_BIN", &other_build)
        .args(["login", "--server", SERVER_NAME, "--json"])
        .reliable_output()
        .context("run the first ah login")?;
    log.record(format!(
        "$ AH_BIN=<other build> ah login\nstatus={:?}\n--- stderr ---\n{}\n",
        first.status.code(),
        String::from_utf8_lossy(&first.stderr)
    ));
    assert!(
        first.status.success(),
        "the first ah login must succeed; {}",
        log.context()
    );
    wait_for_pid_file(&user.pid_file, READY_TIMEOUT, false).await.with_context(|| {
        format!(
            "the first `ah login` must spawn the daemon; {}",
            log.context()
        )
    })?;
    let running = user.daemon_pid().context("the daemon must be running after the first login")?;
    let identity = |log: &TestLog| -> Result<String> {
        let raw = std::fs::read_to_string(&user.pid_file).context("read the PID file")?;
        let parsed: Value = serde_json::from_str(&raw)
            .with_context(|| format!("parse the PID file; {}", log.context()))?;
        Ok(parsed["version"].as_str().unwrap_or_default().to_string())
    };
    let started_as = identity(&log)?;
    assert!(
        started_as.contains("ah-shim-other-build"),
        "the daemon must carry the other identity: {started_as}; {}",
        log.context()
    );

    // --- A login from this build signals that daemon ----------------------
    let second = user.run_ah(&["login", "--server", SERVER_NAME, "--json"], &mut log)?;
    assert!(
        second.status.success(),
        "the second ah login must succeed; {}",
        log.context()
    );
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(
        !stderr.contains("terminating and respawning daemon"),
        "ah login must not replace the running daemon; {}",
        log.context()
    );
    assert_eq!(
        user.daemon_pid(),
        Some(running),
        "the daemon that was running must still be the one serving; {}",
        log.context()
    );
    assert_eq!(
        identity(&log)?,
        started_as,
        "the PID file must still name the daemon that was running; {}",
        log.context()
    );

    // The poke reached that daemon: `--json` carries the daemon's reconcile
    // summary only when the `ReconcileFleet` request was answered (a failed
    // poke leaves the login successful, with a warning and no `fleet`).
    let second_json = login_json(&second, &log)?;
    assert!(
        second_json["fleet"].is_object(),
        "the second login must carry the running daemon's reconcile summary: {second_json}; {}",
        log.context()
    );

    // The enrollment is in place without a restart.
    let has_auto = wait_until(ENROLL_TIMEOUT, || {
        user.registry()
            .enrollments
            .iter()
            .any(|row| row.source == EnrollmentSource::Auto)
    })
    .await;
    assert!(
        has_auto,
        "the running daemon must hold the `auto` row; {}",
        log.context()
    );
    assert_eq!(
        user.daemon_pid(),
        Some(running),
        "still the same daemon; {}",
        log.context()
    );

    if let Some(mut child) = platform.server.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    Ok(())
}
