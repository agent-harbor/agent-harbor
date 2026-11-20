// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per the Logging Guidelines, test code may use print macros for progress.
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]
#![cfg(unix)]

//! Hub access by user login, client side (`specs/Hub-User-Login.md`
//! HUL-AREQ3, HUL-AREQ4, HUL-AREQ5; `specs/CLI/login.md`).
//!
//! * `test_user_login_approve_relogin_status_rotation_revoke` — a host whose
//!   catalog entry is `auth_mode = "login"` with a `device_key_file` runs
//!   `ah login --server hub`, which prints a user code and no token; a second
//!   machine holding the owner key runs `ah login approve <code>` (seeing the
//!   device's name and enrolment identity first), and the first login
//!   completes. Re-running `ah login` is a no-op. `ah login status --json`
//!   reports `user_login.state == "active"`. An expired access token is
//!   renewed and the rotated `ahul_` refresh token persisted. The approver
//!   lists the logins and revokes this one; the host's next hub command
//!   exits 3 with `user login for hub ended: run ah login --server hub`, and
//!   its status reads `ended`; `ah logout` clears it. The approver's
//!   `auth_mode = "api_key"` entry prints the HUL-AREQ5 deprecation warning.
//! * `test_daemon_parks_login_required_without_retrying` — the per-user
//!   daemon's connection pool (built exactly as the daemon builds it, with
//!   shortened intervals) reaches the hub as the user; once the login is
//!   revoked, the first request that learns it parks the server as
//!   `login_required`, after which the hub receives **no** request at all
//!   for several retry, probe and catalog intervals; a new login stored in
//!   the session store brings it back online.
//!
//! The hub is a real in-process single-user `ah-rest-server` configured the
//! way `ah server start` configures a fleet hub (owner key, a key directory
//! holding the host's device key, a session signing secret) under
//! `auth.device-credentials = "enrolment-only"`, so every call that succeeds
//! with the host's credential proves it ran as the user. The CLI is the real
//! `ah` binary in isolated homes.
//!
//! # Mocks
//!
//! One stand-in sits in front of the hub in the daemon test: a transparent
//! HTTP forwarder that counts the requests it passes on. It exists only to
//! count what the daemon sends (the bound HUL-AREQ4 asks for: "no further
//! request"); every request still reaches and is answered by the real hub.
//! No other component is faked.

#[path = "common/fleet_connect_harness.rs"]
mod fleet_connect_harness;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use ah_cli::login::session::{SessionEntry, SessionKind, SessionStore, UserLogin};
use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, ApiKeySources, DeploymentMode};
use ah_rest_server::hub_login::{DeviceCredentialsPolicy, HubLoginSettings};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use anyhow::{Context, Result, bail, ensure};
use fleet_connect_harness::{ChildGuard, TestLog, UserHost, canonical_root, signal_daemon_stop};

const SUITE: &str = "hub-user-login-cli";

/// The catalog name every host gives the hub.
const HUB: &str = "hub";

/// The name the logging-in host advertises (shown to the approver).
const HOST_NAME: &str = "hul-host-a";

/// Budget for one `ah` command or one wait on a loaded host.
const DEADLINE: Duration = Duration::from_secs(120);

/// The hub's secrets: the owner key (the user's credential) and one device
/// key (`laptop`, the host's device credential).
struct Hub {
    harness: RestHarness,
    owner_key: String,
    device_key: String,
    _dir: tempfile::TempDir,
}

async fn start_hub() -> Result<Hub> {
    let dir = tempfile::tempdir().context("tempdir")?;
    let keys_dir = dir.path().join("api-keys");
    std::fs::create_dir(&keys_dir)?;
    let device_key = format!("sk-laptop-{}", uuid::Uuid::new_v4().simple());
    let key_file = keys_dir.join("laptop");
    std::fs::write(&key_file, &device_key)?;
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&key_file, std::fs::Permissions::from_mode(0o600))?;
    }
    let owner_key = format!("sk-owner-{}", uuid::Uuid::new_v4().simple());
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        jwt_secret: Some(format!("jwt-{}", uuid::Uuid::new_v4().simple())),
        deployment_mode: DeploymentMode::SingleUser,
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse()?,
            ..AcpConfig::default()
        },
        hub_login: HubLoginSettings {
            device_credentials: DeviceCredentialsPolicy::EnrolmentOnly,
            poll_interval: Duration::from_secs(1),
            ..HubLoginSettings::default()
        },
        ..ServerConfig::default()
    }
    .with_api_key_sources(&ApiKeySources {
        api_key: Some(owner_key.clone()),
        api_key_file: None,
        api_keys_dir: Some(keys_dir),
    })
    .map_err(|error| anyhow::anyhow!("the hub's key sources: {error}"))?;
    let harness = RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
    Ok(Hub {
        harness,
        owner_key,
        device_key,
        _dir: dir,
    })
}

/// Write `[servers.hub]` into `host`'s user configuration as `body`.
fn write_catalog(host: &UserHost, body: &str) -> Result<()> {
    std::fs::write(host.user_config_path(), body).context("write the catalog")
}

/// The session store of `host` (`{config-dir}/credentials/vault/session.json`).
fn session_store_path(host: &UserHost) -> Result<PathBuf> {
    fn find(dir: &Path) -> Option<PathBuf> {
        for entry in std::fs::read_dir(dir).ok()?.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if let Some(found) = find(&path) {
                    return Some(found);
                }
            } else if path.file_name().is_some_and(|name| name == "session.json")
                && path.parent().is_some_and(|parent| parent.ends_with("vault"))
            {
                return Some(path);
            }
        }
        None
    }
    find(&host.ah_home)
        .or_else(|| find(&host.config_home))
        .or_else(|| find(&host.home))
        .context("the host's session store")
}

fn stored_login(path: &Path, url: &str) -> Result<UserLogin> {
    SessionStore::load(path)?
        .user_login_for_url(url)
        .cloned()
        .context("a stored user login")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// No credential of the hub or of a login may reach output.
fn assert_no_secret(output: &str, hub: &Hub, what: &str) -> Result<()> {
    for secret in [
        hub.owner_key.as_str(),
        hub.device_key.as_str(),
        "ahul_",
        "eyJ",
    ] {
        ensure!(!output.contains(secret), "{what} leaks a credential");
    }
    Ok(())
}

/// Stops the per-user daemons `ah login` spawned, pass or fail. Only daemons
/// this test's own `ah` processes started (their PID files are the hosts').
struct DaemonStop<'a>(Vec<&'a UserHost>);

impl Drop for DaemonStop<'_> {
    fn drop(&mut self) {
        for host in &self.0 {
            if host.daemon_pid().is_some() {
                let _ = signal_daemon_stop(host);
            }
        }
    }
}

/// Accumulate a child's stream on a thread.
fn drain(mut stream: impl std::io::Read + Send + 'static) -> Arc<std::sync::Mutex<Vec<u8>>> {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match stream.read(&mut buf) {
                Ok(0) | Err(_) => return,
                Ok(n) => sink.lock().expect("sink").extend_from_slice(&buf[..n]),
            }
        }
    });
    seen
}

/// The user code a running `ah login` printed (`enter the code: XXXX-XXXX`).
async fn wait_for_user_code(seen: &Arc<std::sync::Mutex<Vec<u8>>>) -> Option<String> {
    let deadline = Instant::now() + DEADLINE;
    while Instant::now() < deadline {
        let out = text(&seen.lock().expect("seen"));
        if let Some(line) = out.lines().find(|line| line.contains("enter the code:")) {
            return line.split("enter the code:").nth(1).map(|code| code.trim().to_string());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    None
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_user_login_approve_relogin_status_rotation_revoke() -> Result<()> {
    let mut log = TestLog::create(
        SUITE,
        "test_user_login_approve_relogin_status_rotation_revoke",
    )?;
    let hub = start_hub().await?;
    let url = hub.harness.rest_url.trim_end_matches('/').to_string();
    let tmp = tempfile::tempdir()?;
    let root = canonical_root(&tmp)?;
    let host = UserHost::new(&root.join("a"))?;
    let approver = UserHost::new(&root.join("b"))?;
    let _stop = DaemonStop(vec![&host, &approver]);

    // The host: HUL-AREQ5's login entry, the device key in its own file.
    let device_key_file = host.home.join("hub.apikey");
    std::fs::write(&device_key_file, format!("{}\n", hub.device_key))?;
    write_catalog(
        &host,
        &format!(
            "[servers.{HUB}]\nurl = \"{url}\"\nauth_mode = \"login\"\ndevice_key_file = \"{}\"\n",
            device_key_file.display()
        ),
    )?;
    // The approver: the operator's workstation with the owner key, still
    // spelled `auth_mode = "api_key"` (read as a login entry, with a warning).
    let owner_key_file = approver.home.join("hub.apikey");
    std::fs::write(&owner_key_file, format!("{}\n", hub.owner_key))?;
    write_catalog(
        &approver,
        &format!(
            "[servers.{HUB}]\nurl = \"{url}\"\nauth_mode = \"api_key\"\napi_key_file = \"{}\"\n",
            owner_key_file.display()
        ),
    )?;

    // --- `ah login`: a user code, no token; approved from the other machine --
    let mut login = ChildGuard(Some(
        host.command()
            .args(["login", "--server", HUB, "--device-name", HOST_NAME])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("spawn ah login")?,
    ));
    let child = login.0.as_mut().context("the login child")?;
    let stdout = drain(child.stdout.take().context("stdout")?);
    let stderr = drain(child.stderr.take().context("stderr")?);
    let code = wait_for_user_code(&stdout).await;
    log.record(format!(
        "login stdout so far:\n{}",
        text(&stdout.lock().unwrap())
    ));
    let Some(code) = code else {
        bail!(
            "ah login must print a user code; stderr: {}; {}",
            text(&stderr.lock().unwrap()),
            log.context()
        );
    };

    let approve = approver.run_ah(
        &["login", "approve", &code, "--server", HUB, "--yes"],
        &mut log,
    )?;
    let approve_out = text(&approve.stdout);
    ensure!(
        approve.status.success(),
        "ah login approve must succeed: {}; {}",
        text(&approve.stderr),
        log.context()
    );
    ensure!(
        approve_out.contains(HOST_NAME) && approve_out.contains("laptop"),
        "the approval shows the device's name and enrolment identity first; {}",
        log.context()
    );
    ensure!(
        text(&approve.stderr).contains("auth_mode = \"api_key\" is deprecated"),
        "an api_key entry is read as a login entry, with a warning naming it; {}",
        log.context()
    );
    assert_no_secret(&approve_out, &hub, "ah login approve")?;

    let deadline = Instant::now() + DEADLINE;
    let status = loop {
        if let Some(status) = login.0.as_mut().context("child")?.try_wait()? {
            break status;
        }
        ensure!(
            Instant::now() < deadline,
            "ah login must finish once approved; {}",
            log.context()
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    };
    let login_out = text(&stdout.lock().unwrap());
    let login_err = text(&stderr.lock().unwrap());
    log.record(format!(
        "$ ah login\nstatus={status:?}\n{login_out}\n--- stderr ---\n{login_err}"
    ));
    ensure!(
        status.success(),
        "ah login must succeed: {login_err}; {}",
        log.context()
    );
    ensure!(login_out.contains("Logged in to hub"), "{}", log.context());
    assert_no_secret(&login_out, &hub, "ah login")?;
    assert_no_secret(&login_err, &hub, "ah login's stderr")?;

    let store_path = session_store_path(&host)?;
    let first = stored_login(&store_path, &url)?;
    ensure!(
        first.session.kind == Some(SessionKind::User)
            && first.session.refresh_token.starts_with("ahul_")
            && first.is_active(),
        "the login is stored as kind `user` with its ahul_ refresh token"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&store_path)?.permissions().mode() & 0o777;
        ensure!(mode == 0o600, "the session store is 0600, got {mode:o}");
    }

    // --- Re-running `ah login` is a no-op --------------------------------
    let again = host.run_ah(&["login", "--server", HUB], &mut log)?;
    let again_out = text(&again.stdout);
    ensure!(
        again.status.success()
            && again_out.contains("Already logged in")
            && !again_out.contains("enter the code"),
        "a host already logged in is told so and shown no code; {}",
        log.context()
    );

    // --- `ah login status --json` -----------------------------------------
    let status = host.run_ah(&["login", "status", "--server", HUB, "--json"], &mut log)?;
    ensure!(status.status.success(), "{}", log.context());
    let status_json: serde_json::Value = serde_json::from_slice(&status.stdout)?;
    ensure!(
        status_json["user_login"]["state"] == "active"
            && status_json["user_login"]["verified"] == true
            && status_json["user_login"]["login_id"] == first.login_id.as_str(),
        "status reports the active login: {status_json}; {}",
        log.context()
    );
    assert_no_secret(&text(&status.stdout), &hub, "ah login status")?;

    // --- An expired access token is renewed; the rotation is persisted ---
    let session_id = hub.harness.create_session().await;
    SessionStore::update(&store_path, |store| {
        let mut login = store.user_login_for_url(&url).cloned().expect("login");
        login.session.access_token = "expired-access-token".to_string();
        login.session.access_token_expires_at = Some(chrono::Utc::now().timestamp() - 60);
        store.upsert_user_login(login);
    })?;
    let list = host.run_ah(&["session", "list", "--server", HUB], &mut log)?;
    ensure!(
        list.status.success() && text(&list.stdout).contains(&session_id[..8]),
        "a hub command renews the expired login and runs as the user under \
         enrolment-only: {}; {}",
        text(&list.stderr),
        log.context()
    );
    let rotated = stored_login(&store_path, &url)?;
    ensure!(
        rotated.session.refresh_token != first.session.refresh_token
            && rotated.session.refresh_token.starts_with("ahul_")
            && rotated.session.access_token != "expired-access-token"
            && rotated
                .session
                .access_token_expires_at
                .is_some_and(|exp| exp > chrono::Utc::now().timestamp()),
        "the rotated pair is persisted; {}",
        log.context()
    );

    // --- The approver lists the logins and revokes this one --------------
    let sessions = approver.run_ah(&["login", "sessions", "--server", HUB, "--json"], &mut log)?;
    ensure!(sessions.status.success(), "{}", log.context());
    let listed: serde_json::Value = serde_json::from_slice(&sessions.stdout)?;
    let ours = listed["sessions"]
        .as_array()
        .and_then(|all| all.iter().find(|login| login["id"] == first.login_id.as_str()))
        .context("the approver sees the host's login")?;
    ensure!(
        ours["active"] == true && ours["device_name"] == HOST_NAME,
        "{ours}"
    );
    assert_no_secret(&text(&sessions.stdout), &hub, "ah login sessions")?;
    let revoke = approver.run_ah(
        &[
            "login",
            "sessions",
            "revoke",
            &first.login_id,
            "--server",
            HUB,
        ],
        &mut log,
    )?;
    ensure!(revoke.status.success(), "{}", log.context());

    // --- The host's next hub command: exit 3 with the fixed message -------
    let ended = host.run_ah(&["session", "list", "--server", HUB], &mut log)?;
    let ended_err = text(&ended.stderr);
    ensure!(
        ended.status.code() == Some(3)
            && ended_err.contains("user login for hub ended: run ah login --server hub"),
        "a revoked login fails with exit 3 and the fixed message: {:?} {ended_err}; {}",
        ended.status.code(),
        log.context()
    );
    assert_no_secret(&ended_err, &hub, "the ended-login error")?;
    let status = host.run_ah(&["login", "status", "--server", HUB, "--json"], &mut log)?;
    let status_json: serde_json::Value = serde_json::from_slice(&status.stdout)?;
    ensure!(
        status_json["user_login"]["state"] == "ended",
        "status reads ended: {status_json}; {}",
        log.context()
    );

    // --- `ah logout` clears it --------------------------------------------
    let logout = host.run_ah(&["logout", "--server", HUB, "--json"], &mut log)?;
    ensure!(logout.status.success(), "{}", log.context());
    let status = host.run_ah(&["login", "status", "--server", HUB, "--json"], &mut log)?;
    let status_json: serde_json::Value = serde_json::from_slice(&status.stdout)?;
    ensure!(
        status_json["user_login"]["state"] == "none",
        "{status_json}"
    );

    hub.harness.shutdown();
    log.record("passed");
    Ok(())
}

/// `ah logout` asks the hub to end the login before deleting it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_logout_revokes_the_login_on_the_hub() -> Result<()> {
    let mut log = TestLog::create(SUITE, "test_logout_revokes_the_login_on_the_hub")?;
    let hub = start_hub().await?;
    let url = hub.harness.rest_url.trim_end_matches('/').to_string();
    let tmp = tempfile::tempdir()?;
    let host = UserHost::new(&canonical_root(&tmp)?)?;
    let _stop = DaemonStop(vec![&host]);
    write_catalog(
        &host,
        &format!(
            "[servers.{HUB}]\nurl = \"{url}\"\nauth_mode = \"login\"\ndevice_key_file = \"/nonexistent\"\n"
        ),
    )?;
    // A login granted over the wire, stored where `ah login` stores it.
    let grant = grant_login(&url, &hub, HOST_NAME).await?;
    let credentials = host.ah_home.join("credentials");
    let store_path = SessionStore::path_in(&credentials);
    store_login(&store_path, &url, &grant)?;
    let status = host.run_ah(&["login", "status", "--server", HUB, "--json"], &mut log)?;
    let status_json: serde_json::Value = serde_json::from_slice(&status.stdout)
        .with_context(|| format!("status JSON; {}", log.context()))?;
    ensure!(
        status_json["user_login"]["state"] == "active",
        "the stored login is the host's (store {}): {status_json}; {}",
        store_path.display(),
        log.context()
    );

    let logout = host.run_ah(&["logout", "--server", HUB, "--json"], &mut log)?;
    ensure!(logout.status.success(), "{}", log.context());
    let out: serde_json::Value = serde_json::from_slice(&logout.stdout)?;
    ensure!(
        out["user_login_revoked"] == true,
        "{out}; {}",
        log.context()
    );
    let listed = owner_logins(&url, &hub).await?;
    ensure!(
        listed
            .iter()
            .any(|login| login["id"] == grant.login_id.as_str() && login["active"] == false),
        "the hub lists the login as revoked: {listed:?}"
    );
    hub.harness.shutdown();
    log.record("passed");
    Ok(())
}

/// A login the hub granted: what `device/token` returned.
struct Grant {
    access_token: String,
    refresh_token: String,
    expires_in: i64,
    login_id: String,
}

/// Run the device-authorization grant over the wire, as `ah login` does,
/// approving it with the owner key.
async fn grant_login(url: &str, hub: &Hub, device_name: &str) -> Result<Grant> {
    let http = reqwest::Client::new();
    let session: serde_json::Value = http
        .post(format!("{url}/api/v1/auth/api-key/session"))
        .header("Authorization", format!("ApiKey {}", hub.device_key))
        .json(&serde_json::json!({ "device_name": device_name }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let device_token = session["access_token"].as_str().context("device session")?.to_string();
    let code: serde_json::Value = http
        .post(format!("{url}/api/v1/auth/device/code"))
        .bearer_auth(&device_token)
        .json(&serde_json::json!({ "deviceName": device_name }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    http.post(format!("{url}/api/v1/auth/device/approve"))
        .header("Authorization", format!("ApiKey {}", hub.owner_key))
        .json(&serde_json::json!({ "user_code": code["user_code"] }))
        .send()
        .await?
        .error_for_status()?;
    let deadline = Instant::now() + DEADLINE;
    loop {
        let response = http
            .post(format!("{url}/api/v1/auth/device/token"))
            .json(&serde_json::json!({ "device_code": code["device_code"] }))
            .send()
            .await?;
        if response.status().is_success() {
            let tokens: serde_json::Value = response.json().await?;
            return Ok(Grant {
                access_token: tokens["access_token"].as_str().context("access")?.to_string(),
                refresh_token: tokens["refresh_token"].as_str().context("refresh")?.to_string(),
                expires_in: tokens["expires_in"].as_i64().unwrap_or(3600),
                login_id: tokens["login_id"].as_str().context("login id")?.to_string(),
            });
        }
        ensure!(Instant::now() < deadline, "the grant must complete");
        tokio::time::sleep(Duration::from_millis(1100)).await;
    }
}

fn store_login(path: &Path, url: &str, grant: &Grant) -> Result<()> {
    SessionStore::update(path, |store| {
        store.upsert_user_login(UserLogin {
            session: SessionEntry {
                server: url.to_string(),
                access_token: grant.access_token.clone(),
                refresh_token: grant.refresh_token.clone(),
                access_token_expires_at: Some(chrono::Utc::now().timestamp() + grant.expires_in),
                device_name: Some(HOST_NAME.to_string()),
                kind: Some(SessionKind::User),
            },
            login_id: grant.login_id.clone(),
            user_id: None,
            granted_at: chrono::Utc::now().timestamp(),
            ended: None,
        })
    })
}

async fn owner_logins(url: &str, hub: &Hub) -> Result<Vec<serde_json::Value>> {
    let listed: serde_json::Value = reqwest::Client::new()
        .get(format!("{url}/api/v1/auth/sessions"))
        .header("Authorization", format!("ApiKey {}", hub.owner_key))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(listed["sessions"].as_array().cloned().unwrap_or_default())
}

/// The counting forwarder of the module docs: every request is passed to
/// `upstream` unchanged (but for `Host`) and its answer streamed back.
async fn start_counting_proxy(upstream: String) -> Result<(String, Arc<AtomicUsize>)> {
    use axum::body::Body;
    use axum::extract::Request;
    use axum::response::Response;

    let count = Arc::new(AtomicUsize::new(0));
    let http = reqwest::Client::new();
    let counter = Arc::clone(&count);
    let app = axum::Router::new().fallback(move |request: Request| {
        let http = http.clone();
        let upstream = upstream.clone();
        let counter = Arc::clone(&counter);
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            let (parts, body) = request.into_parts();
            let path = parts.uri.path_and_query().map_or("/", |pq| pq.as_str()).to_string();
            let body = axum::body::to_bytes(body, 16 * 1024 * 1024).await.unwrap_or_default();
            let mut forwarded = http.request(parts.method.clone(), format!("{upstream}{path}"));
            for (name, value) in &parts.headers {
                if name != axum::http::header::HOST && name != axum::http::header::CONTENT_LENGTH {
                    forwarded = forwarded.header(name, value);
                }
            }
            match forwarded.body(body).send().await {
                Ok(answer) => {
                    let mut response = Response::builder().status(answer.status());
                    for (name, value) in answer.headers() {
                        if name != axum::http::header::TRANSFER_ENCODING
                            && name != axum::http::header::CONTENT_LENGTH
                            && name != axum::http::header::CONNECTION
                        {
                            response = response.header(name, value);
                        }
                    }
                    response
                        .body(Body::from_stream(answer.bytes_stream()))
                        .unwrap_or_else(|_| Response::new(Body::empty()))
                }
                Err(_) => Response::builder()
                    .status(502)
                    .body(Body::empty())
                    .unwrap_or_else(|_| Response::new(Body::empty())),
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((url, count))
}

async fn wait_for_state(
    pool: &ah_server::server_pool::ServerConnectionPool,
    state: ah_server::server_pool::ConnectionState,
) -> Result<ah_server::server_pool::ServerConnectionStatus> {
    let deadline = Instant::now() + DEADLINE;
    loop {
        if let Some(status) = pool.status_of(HUB).filter(|status| status.state == state) {
            return Ok(status);
        }
        ensure!(
            Instant::now() < deadline,
            "the server never reached {state:?}: {:?}",
            pool.status_of(HUB)
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn test_daemon_parks_login_required_without_retrying() -> Result<()> {
    use ah_server::server_pool::{BackoffPolicy, ConnectionState, FailureKind, ServerPoolConfig};

    let hub = start_hub().await?;
    let hub_url = hub.harness.rest_url.trim_end_matches('/').to_string();
    let (proxy_url, requests) = start_counting_proxy(hub_url.clone()).await?;
    let dir = tempfile::tempdir()?;
    let catalog = dir.path().join("config.toml");
    let device_key_file = dir.path().join("device.key");
    std::fs::write(&device_key_file, &hub.device_key)?;
    std::fs::write(
        &catalog,
        format!(
            "[servers.{HUB}]\nurl = \"{proxy_url}\"\nauth_mode = \"login\"\ndevice_key_file = \"{}\"\n",
            device_key_file.display()
        ),
    )?;
    let credentials = dir.path().join("credentials");
    let store_path = SessionStore::path_in(&credentials);
    // The login is granted on the hub directly; the daemon reaches it through
    // the forwarder, under the forwarder's URL.
    let grant = grant_login(&hub_url, &hub, HOST_NAME).await?;
    store_login(&store_path, &proxy_url, &grant)?;

    let ctx = ah_cli::server_access::ServerAccessContext {
        user_config_path: catalog.clone(),
        credentials_dir: Some(credentials.clone()),
        catalog_read: ah_cli::server_catalog::CatalogRead::ReadOnly,
    };
    let config = ServerPoolConfig {
        backoff: BackoffPolicy {
            initial: Duration::from_millis(100),
            max: Duration::from_millis(400),
            jitter: 0.0,
        },
        probe_interval: Duration::from_millis(250),
        catalog_poll_interval: Duration::from_millis(200),
        stability_window: Duration::from_millis(200),
        ..ServerPoolConfig::default()
    };
    let pool = ah_cli::daemon::server_pool::build_with_config(ctx, &catalog, config);
    ah_cli::daemon::server_pool::start(&pool, catalog.clone());
    pool.watch_credentials_file(store_path.clone());
    wait_for_state(&pool, ConnectionState::Online).await?;

    // The user login works where a device credential is refused.
    let client = pool.client(HUB).context("an online client")?;
    client
        .get_json::<serde_json::Value>("/api/v1/sessions")
        .await
        .context("the daemon's upstream runs as the user")?;

    // Revoke the login on the hub, around the forwarder.
    let revoked = reqwest::Client::new()
        .delete(format!("{hub_url}/api/v1/auth/sessions/{}", grant.login_id))
        .header("Authorization", format!("ApiKey {}", hub.owner_key))
        .send()
        .await?;
    ensure!(
        revoked.status().as_u16() == 204,
        "revoke: {}",
        revoked.status()
    );

    // The next request learns it: one refused call, one refused renewal.
    let refused = client.get_json::<serde_json::Value>("/api/v1/sessions").await;
    ensure!(refused.is_err(), "a revoked login is refused");
    let parked = wait_for_state(&pool, ConnectionState::LoginRequired).await?;
    ensure!(
        parked.last_failure == Some(FailureKind::LoginRequired)
            && parked.next_retry_ms.is_none()
            && parked
                .last_error
                .as_deref()
                .is_some_and(|error| error.contains("ah login --server hub")),
        "the row says login_required and schedules no retry: {parked:?}"
    );
    ensure!(
        pool.client(HUB).is_none(),
        "nothing may be sent with the dead login"
    );
    let stored = SessionStore::load(&store_path)?.user_login_for_url(&proxy_url).cloned();
    ensure!(
        stored.is_some_and(|login| !login.is_active()),
        "the login is marked ended in the store"
    );

    // HUL-AREQ4: no retry loop, no backoff schedule. Over ten backoff caps,
    // twelve probe intervals and fifteen catalog polls the hub gets nothing.
    let before = requests.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let after = requests.load(Ordering::SeqCst);
    ensure!(
        after == before,
        "a server waiting for a login is sent nothing; {} requests in 3 s",
        after - before
    );
    let row = pool.status_of(HUB);
    ensure!(
        row.as_ref().is_some_and(|row| row.state == ConnectionState::LoginRequired),
        "the server stays parked: {row:?}"
    );

    // A new login in the session store resumes it.
    let regrant = grant_login(&hub_url, &hub, HOST_NAME).await?;
    store_login(&store_path, &proxy_url, &regrant)?;
    wait_for_state(&pool, ConnectionState::Online).await?;
    pool.client(HUB)
        .context("online again")?
        .get_json::<serde_json::Value>("/api/v1/sessions")
        .await
        .context("the new login is used")?;

    pool.shutdown();
    hub.harness.shutdown();
    Ok(())
}
