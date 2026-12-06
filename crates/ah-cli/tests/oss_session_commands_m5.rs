// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(unix)]

//! Self-Hosted-Fleet M5: session commands authenticate to OSS servers
//! (`specs/Self-Hosted-Fleet.md` §3.5).
//!
//! * `test_session_attach_sends_authorization` — `ah session attach --server
//!   <name>` against an API-key server reaches a live session's terminal: the
//!   lookup and the WebSocket upgrade both carry the catalog entry's
//!   credential. Without a credential the attach fails with a 401 message that
//!   says how to authenticate.
//! * `test_session_commands_resolve_catalog_server` — `ah agent start`,
//!   `session list`, `show`, `prompt` and `stop`, each addressed with
//!   `--server <name>`, reach the catalog entry's URL with its API key; the
//!   same commands with no credential are refused.
//! * `test_cli_renews_oss_session_with_refresh_token` — after `ah login`, a
//!   session command whose stored access token has expired renews it through
//!   the `refresh_token` grant (`POST /api/v1/auth/token`) and succeeds, as
//!   does one whose token the server refuses before its recorded expiry; a
//!   refused refresh fails with a message that names `ah login` and leaves the
//!   stored session as it was.
//! * `test_session_view_terminal_upgrade_carries_credential` — `ah session
//!   view --server <name>` presents the catalog entry's API key on the
//!   terminal WebSocket upgrade itself (a stand-in server records the upgrade
//!   request's headers); without a credential it presents none and the 401
//!   message says so.
//!
//! The server is a real in-process single-user `ah-rest-server` with an API
//! key and a session signing secret (the same configuration `ah server start`
//! serves); the client is the real `ah` binary in an isolated HOME. The attach
//! test's session is a real recorded PTY behind a real QUIC executor, wired
//! to the server exactly as the Fleet-Connect M11 attach suite wires it.

use ah_process_output::ReliableWaitWithOutput;
#[path = "common/attach_quic_harness.rs"]
mod attach_quic_harness;
#[path = "common/fleet_connect_harness.rs"]
mod fleet_connect_harness;

use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use anyhow::{Context, Result, ensure};
use fleet_connect_harness::{TestLog, UserHost, canonical_root, signal_daemon_stop};

const SUITE: &str = "oss-session-commands-m5";

/// Catalog name the tests register the server under.
const SERVER_NAME: &str = "hub-m5";

/// A single-user, API-key-authenticated server with a session signing secret.
async fn start_hub() -> Result<(RestHarness, String)> {
    let api_key = format!("m5-api-key-{}", uuid::Uuid::new_v4().simple());
    let harness = RestHarness::start_with_config(
        Arc::new(TestTaskController::new()),
        ah_rest_server::ServerConfig {
            bind_addr: "127.0.0.1:0".parse().context("REST bind addr")?,
            api_key: Some(api_key.clone()),
            jwt_secret: Some(format!(
                "m5-session-secret-{}",
                uuid::Uuid::new_v4().simple()
            )),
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
    Ok((harness, api_key))
}

/// Register `url` as the `[servers.<name>]` entry `name` with `key` in an
/// `api_key_file`, through the real `ah servers add`.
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
    ensure!(
        add.status.success(),
        "ah servers add must succeed; {}",
        log.context()
    );
    Ok(())
}

fn stderr_of(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Accumulate a child's stdout on a thread (the attaching client never closes
/// it, so reading inline would hang the test rather than fail it).
fn drain(mut stdout: std::process::ChildStdout) -> Arc<std::sync::Mutex<Vec<u8>>> {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    std::thread::spawn(move || {
        use std::io::Read;
        let mut buf = [0u8; 4096];
        loop {
            match stdout.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => sink.lock().expect("sink").extend_from_slice(&buf[..n]),
            }
        }
    });
    seen
}

async fn wait_for(seen: &Arc<std::sync::Mutex<Vec<u8>>>, needle: &str, secs: u64) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_secs(secs);
    while std::time::Instant::now() < deadline {
        if String::from_utf8_lossy(&seen.lock().expect("seen")).contains(needle) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    false
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_session_attach_sends_authorization() -> Result<()> {
    use attach_quic_harness::{ExecutorFixture, RecordedSession, socket_root};

    const MARKER: &str = "M5-ATTACH-IS-UP";
    let mut log = TestLog::create(SUITE, "test_session_attach_sends_authorization")?;
    let (harness, api_key) = start_hub().await?;

    // A live session on an executor, routed through the server (M11).
    let root = socket_root("ah-m5-")?;
    let recorded = RecordedSession::start(root, "m5-attach", MARKER).await?;
    let executor = ExecutorFixture::connect(recorded.socket.clone()).await?;
    let session_id = harness.create_session().await;
    harness
        .executor_presence
        .register("m5-executor", "m5-vm", std::time::Instant::now())
        .await;
    harness
        .executor_presence
        .set_connection("m5-executor", executor.connection.clone())
        .await;
    harness
        .executor_router
        .set_executor_route_alias(
            session_id.clone(),
            "m5-attach",
            "m5-executor",
            Arc::new(ah_rest_server::executor_routing::QuicPullClient::new(
                executor.connection.clone(),
            )),
        )
        .await;

    let tmp = tempfile::tempdir().context("tempdir")?;
    let user = UserHost::new(&canonical_root(&tmp)?)?;
    add_catalog_entry(&user, SERVER_NAME, &harness.rest_url, &api_key, &mut log)?;

    // --- With the catalog entry's credential: the terminal is reached -----
    let mut client = user
        .command()
        .args(["session", "attach", "--server", SERVER_NAME, &session_id])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("spawn ah session attach")?;
    let seen = drain(client.stdout.take().context("client stdout")?);
    let reached = wait_for(&seen, MARKER, 60).await;
    let _ = client.kill();
    let output = client.reliable_wait_with_output().context("collect the attach client")?;
    log.record(format!(
        "attach --server {SERVER_NAME}: reached={reached} stdout={:?} stderr={}",
        String::from_utf8_lossy(&seen.lock().expect("seen")),
        stderr_of(&output)
    ));
    ensure!(
        reached,
        "the authenticated attach must paint the session's terminal; {}",
        log.context()
    );

    // --- Without a credential: a clear 401 --------------------------------
    let anonymous = UserHost::new(&canonical_root(&tmp)?.join("anonymous"))?;
    let refused = anonymous.run_ah(
        &[
            "session",
            "attach",
            "--server",
            &harness.rest_url,
            &session_id,
        ],
        &mut log,
    )?;
    let stderr = stderr_of(&refused);
    ensure!(
        !refused.status.success(),
        "an attach without a credential must fail; {}",
        log.context()
    );
    ensure!(
        stderr.contains("401") && stderr.contains("ah login"),
        "the refusal must say the server answered 401 and how to sign in: {stderr}; {}",
        log.context()
    );
    ensure!(!stderr.contains(&api_key), "no credential in the message");

    executor.shutdown();
    recorded.cleanup().await;
    harness.shutdown();
    log.record("passed");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_session_commands_resolve_catalog_server() -> Result<()> {
    let mut log = TestLog::create(SUITE, "test_session_commands_resolve_catalog_server")?;
    let (harness, api_key) = start_hub().await?;
    let tmp = tempfile::tempdir().context("tempdir")?;
    let root = canonical_root(&tmp)?;
    let workspace = root.join("workspace");
    std::fs::create_dir_all(&workspace)?;
    let user = UserHost::new(&root)?.with_workspace(workspace.clone());
    add_catalog_entry(&user, SERVER_NAME, &harness.rest_url, &api_key, &mut log)?;

    // `agent start --server <name>` creates the session on the catalog server.
    let start = user.run_ah(
        &[
            "agent",
            "start",
            "--no-sandbox",
            "--server",
            SERVER_NAME,
            "--agent",
            "claude",
            "--non-interactive",
            "--prompt",
            "Self-Hosted-Fleet M5 probe",
            "--output-format",
            "json",
        ],
        &mut log,
    )?;
    ensure!(
        start.status.success(),
        "ah agent start --server {SERVER_NAME} must create the session on the server: {}; {}",
        stderr_of(&start),
        log.context()
    );
    let created: serde_json::Value =
        serde_json::from_slice(&start.stdout).context("decode the CreateTaskResponse")?;
    let started_id = created["session_ids"]
        .as_array()
        .or_else(|| created["sessionIds"].as_array())
        .and_then(|ids| ids.first())
        .and_then(serde_json::Value::as_str)
        .context("a created session id")?
        .to_string();

    // A session the other commands act on, running so it can be prompted.
    let session_id = harness.create_session().await;
    harness
        .set_session_status(&session_id, ah_rest_api_contract::SessionStatus::Running)
        .await;

    let list = user.run_ah(&["session", "list", "--server", SERVER_NAME], &mut log)?;
    let listed = String::from_utf8_lossy(&list.stdout);
    let lists = |id: &str| list_shows_session(&listed, id);
    ensure!(
        list.status.success() && lists(&session_id) && lists(&started_id),
        "session list --server must list the catalog server's sessions: {listed} {}; {}",
        stderr_of(&list),
        log.context()
    );

    let show = user.run_ah(
        &["session", "show", "--server", SERVER_NAME, &session_id],
        &mut log,
    )?;
    ensure!(
        show.status.success() && String::from_utf8_lossy(&show.stdout).contains(&session_id),
        "session show --server must read the session: {}; {}",
        stderr_of(&show),
        log.context()
    );

    let prompt = user.run_ah(
        &[
            "session",
            "prompt",
            "--server",
            SERVER_NAME,
            &session_id,
            "--message",
            "hello from M5",
        ],
        &mut log,
    )?;
    ensure!(
        prompt.status.success(),
        "session prompt --server must deliver: {}; {}",
        stderr_of(&prompt),
        log.context()
    );

    let stop = user.run_ah(
        &["session", "stop", "--server", SERVER_NAME, &session_id],
        &mut log,
    )?;
    ensure!(
        stop.status.success(),
        "session stop --server must reach the server: {}; {}",
        stderr_of(&stop),
        log.context()
    );

    // The same server without its credential refuses every one of them, so
    // the successes above are the catalog key's doing.
    let anonymous = UserHost::new(&root.join("anonymous"))?.with_workspace(workspace);
    for args in [
        vec!["session", "list", "--server", harness.rest_url.as_str()],
        vec![
            "session",
            "show",
            "--server",
            harness.rest_url.as_str(),
            session_id.as_str(),
        ],
    ] {
        let refused = anonymous.run_ah(&args, &mut log)?;
        ensure!(
            !refused.status.success() && stderr_of(&refused).contains("401"),
            "{args:?} without a credential must be refused with 401: {}; {}",
            stderr_of(&refused),
            log.context()
        );
    }

    // An unknown name says how to register it.
    let unknown = user.run_ah(&["session", "list", "--server", "not-registered"], &mut log)?;
    ensure!(
        !unknown.status.success() && stderr_of(&unknown).contains("ah servers add not-registered"),
        "an unknown server name must say how to register it: {}; {}",
        stderr_of(&unknown),
        log.context()
    );

    harness.shutdown();
    log.record("passed");
    Ok(())
}

/// Stops the per-user daemon `ah login` spawned, pass or fail.
struct DaemonStop<'a>(&'a UserHost);

impl Drop for DaemonStop<'_> {
    fn drop(&mut self) {
        if self.0.daemon_pid().is_some() {
            let _ = signal_daemon_stop(self.0);
        }
    }
}

/// Rewrite the stored session for `server` with `edit`.
fn edit_session(
    path: &std::path::Path,
    server: &str,
    edit: impl FnOnce(&mut ah_cli::login::session::SessionEntry),
) -> Result<()> {
    use ah_cli::login::session::SessionStore;
    let mut store = SessionStore::load(path).context("load the session store")?;
    let mut entry = store.get(server).cloned().context("a stored session for the server")?;
    edit(&mut entry);
    store.upsert(entry);
    store.save(path).context("save the session store")
}

fn stored(path: &std::path::Path, server: &str) -> Result<ah_cli::login::session::SessionEntry> {
    ah_cli::login::session::SessionStore::load(path)?
        .get(server)
        .cloned()
        .context("a stored session for the server")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_cli_renews_oss_session_with_refresh_token() -> Result<()> {
    use ah_cli::login::session::SessionKind;

    let mut log = TestLog::create(SUITE, "test_cli_renews_oss_session_with_refresh_token")?;
    let (harness, api_key) = start_hub().await?;
    let server_url = harness.rest_url.clone();
    let tmp = tempfile::tempdir().context("tempdir")?;
    let user = UserHost::new(&canonical_root(&tmp)?)?;
    let _daemon_stop = DaemonStop(&user);
    add_catalog_entry(&user, SERVER_NAME, &server_url, &api_key, &mut log)?;

    let login = user.run_ah(&["login", "--server", SERVER_NAME, "--json"], &mut log)?;
    ensure!(
        login.status.success(),
        "ah login must succeed: {}; {}",
        stderr_of(&login),
        log.context()
    );
    let login_json: serde_json::Value =
        serde_json::from_slice(&login.stdout).context("decode the login JSON")?;
    let session_path = std::path::PathBuf::from(
        login_json["session_path"].as_str().context("login reports the session path")?,
    );
    let first = stored(&session_path, &server_url)?;
    assert_eq!(
        first.kind,
        Some(SessionKind::OssApiKey),
        "the login records an OSS session"
    );

    let session_id = harness.create_session().await;
    let list = |log: &mut TestLog| user.run_ah(&["session", "list", "--server", SERVER_NAME], log);

    // --- An access token past its recorded expiry is renewed first ---------
    // The access token is also replaced by one the server would refuse, so a
    // success can only come from the renewal, never from the old token.
    edit_session(&session_path, &server_url, |entry| {
        entry.access_token = "expired-access-token".to_string();
        entry.access_token_expires_at = Some(chrono::Utc::now().timestamp() - 60);
    })?;
    let renewed = list(&mut log)?;
    ensure!(
        renewed.status.success()
            && list_shows_session(&String::from_utf8_lossy(&renewed.stdout), &session_id),
        "a session command with an expired access token must renew it and succeed: {}; {}",
        stderr_of(&renewed),
        log.context()
    );
    let second = stored(&session_path, &server_url)?;
    ensure!(
        second.access_token != "expired-access-token"
            && second.refresh_token != first.refresh_token,
        "the renewal must store a fresh access + refresh pair; {}",
        log.context()
    );
    ensure!(
        second
            .access_token_expires_at
            .is_some_and(|exp| exp > chrono::Utc::now().timestamp()),
        "the renewed session records its new expiry; {}",
        log.context()
    );
    assert_eq!(second.kind, Some(SessionKind::OssApiKey));

    // --- A token the server refuses before its expiry: renewed on the 401 --
    edit_session(&session_path, &server_url, |entry| {
        entry.access_token = "refused-access-token".to_string();
        entry.access_token_expires_at = Some(chrono::Utc::now().timestamp() + 3000);
    })?;
    let on_401 = list(&mut log)?;
    ensure!(
        on_401.status.success(),
        "a session command whose token is refused must renew on the 401 and succeed: {}; {}",
        stderr_of(&on_401),
        log.context()
    );
    let third = stored(&session_path, &server_url)?;
    ensure!(
        third.access_token != "refused-access-token" && third.refresh_token != second.refresh_token,
        "the 401 renewal stores a fresh pair; {}",
        log.context()
    );

    // --- A refused refresh names `ah login` --------------------------------
    edit_session(&session_path, &server_url, |entry| {
        entry.access_token = "expired-access-token".to_string();
        entry.refresh_token = "revoked-refresh-token".to_string();
        entry.access_token_expires_at = Some(chrono::Utc::now().timestamp() - 60);
    })?;
    let refused = list(&mut log)?;
    let stderr = stderr_of(&refused);
    ensure!(
        !refused.status.success() && stderr.contains("ah login"),
        "a refused refresh must fail with a message naming `ah login`: {stderr}; {}",
        log.context()
    );
    ensure!(
        !stderr.contains("revoked-refresh-token") && !stderr.contains(&api_key),
        "no credential in the message: {stderr}"
    );
    let kept = stored(&session_path, &server_url)?;
    ensure!(
        kept.access_token == "expired-access-token"
            && kept.refresh_token == "revoked-refresh-token",
        "a refused refresh must leave the stored session as it was; {}",
        log.context()
    );

    harness.shutdown();
    log.record("passed");
    Ok(())
}

/// A stand-in server that records the `Authorization` header of every
/// terminal WebSocket upgrade it is asked for and refuses it with `401`, so
/// the test sees exactly what `ah session view` presented on the upgrade
/// request itself (not on an earlier REST call).
async fn start_upgrade_recorder() -> Result<(String, Arc<std::sync::Mutex<Vec<Option<String>>>>)> {
    use axum::http::{HeaderMap, StatusCode, header};
    let seen: Arc<std::sync::Mutex<Vec<Option<String>>>> = Arc::default();
    let sink = Arc::clone(&seen);
    let app = axum::Router::new().route(
        "/api/v1/sessions/:id/terminal",
        axum::routing::get(move |headers: HeaderMap| {
            let sink = Arc::clone(&sink);
            async move {
                let presented = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned);
                sink.lock().expect("upgrade log").push(presented);
                StatusCode::UNAUTHORIZED
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .context("bind the recorder")?;
    let url = format!(
        "http://{}",
        listener.local_addr().context("recorder address")?
    );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((url, seen))
}

/// `ah session view --server <name>` presents the catalog entry's credential
/// on its terminal WebSocket upgrade, and a refused upgrade fails with a 401
/// message that says how to sign in (Self-Hosted-Fleet M5 review).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_session_view_terminal_upgrade_carries_credential() -> Result<()> {
    let mut log = TestLog::create(
        SUITE,
        "test_session_view_terminal_upgrade_carries_credential",
    )?;
    let (server_url, seen) = start_upgrade_recorder().await?;
    let api_key = format!("m5-view-key-{}", uuid::Uuid::new_v4().simple());
    // A full UUID: `session view` skips the id-prefix lookup, and no session
    // socket for it exists on this machine, so the terminal WebSocket is the
    // only route to it.
    let session_id = uuid::Uuid::new_v4().to_string();
    let tmp = tempfile::tempdir().context("tempdir")?;
    let user = UserHost::new(&canonical_root(&tmp)?)?;
    let _daemon_stop = DaemonStop(&user);
    add_catalog_entry(&user, SERVER_NAME, &server_url, &api_key, &mut log)?;

    let viewed = user.run_ah(
        &["session", "view", "--server", SERVER_NAME, &session_id],
        &mut log,
    )?;
    let stderr = stderr_of(&viewed);
    let presented = seen.lock().expect("upgrade log").clone();
    ensure!(
        presented.first().cloned().flatten() == Some(format!("ApiKey {api_key}")),
        "the terminal upgrade must carry the catalog entry's API key (saw {} upgrades, \
         first with a credential: {}); {}",
        presented.len(),
        presented.first().is_some_and(Option::is_some),
        log.context()
    );
    ensure!(
        !viewed.status.success() && stderr.contains("401") && stderr.contains("ah login"),
        "a refused upgrade must fail with a 401 message naming `ah login`: {stderr}; {}",
        log.context()
    );
    ensure!(!stderr.contains(&api_key), "no credential in the message");

    // Without a credential the upgrade carries none, and the message says so.
    seen.lock().expect("upgrade log").clear();
    let anonymous = UserHost::new(&canonical_root(&tmp)?.join("anonymous"))?;
    let _anonymous_stop = DaemonStop(&anonymous);
    let refused = anonymous.run_ah(
        &["session", "view", "--server", &server_url, &session_id],
        &mut log,
    )?;
    let stderr = stderr_of(&refused);
    let presented = seen.lock().expect("upgrade log").clone();
    ensure!(
        !presented.is_empty() && presented.iter().all(Option::is_none),
        "an anonymous upgrade presents no credential (saw {presented:?}); {}",
        log.context()
    );
    ensure!(
        !refused.status.success()
            && stderr.contains("401")
            && stderr.contains("no credential was presented"),
        "the anonymous refusal must say no credential was presented: {stderr}; {}",
        log.context()
    );

    log.record("passed");
    Ok(())
}

/// Whether `ah session list` text output lists the session `id`. The id
/// column prints the short form of the id (a prefix the session verbs
/// accept, `specs/CLI/session.md` § "Session id prefixes"), so a line matches
/// when its first column is a non-empty prefix of `id`.
fn list_shows_session(listed: &str, id: &str) -> bool {
    listed.lines().any(|line| {
        line.split('\t')
            .next()
            .is_some_and(|short| !short.is_empty() && id.starts_with(short))
    })
}
