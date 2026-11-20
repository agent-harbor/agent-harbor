// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hub access by user login (`specs/Hub-User-Login.md`), end to end over real
//! HTTP against an in-process single-user `ah-rest-server` configured the way
//! `ah server start` configures a fleet hub: an owner key (`AH_API_KEY`, the
//! user's credential), a key directory with one device key (`laptop`, the
//! host's device credential, Q6) and a session signing secret.
//!
//! * HUL-AREQ1 / HUL-AREQ5: a device key, and the device session exchanged
//!   for it, are refused outside enrolment under `enrolment-only`, flagged
//!   under `warn`, accepted under `legacy`; the owner key is never affected;
//!   the enrolment endpoints accept them under every setting; the refusal is
//!   identical whatever the endpoint.
//! * HUL-AREQ3: the device-authorization grant (RFC 8628): a code requested
//!   with the device credential, pending until the owner approves it, then a
//!   user session that lists sessions under `enrolment-only`; single use,
//!   expiry, denial, and approval refused to a device credential.
//! * HUL-AREQ4: refresh rotation with a grace for the previous token, refusal
//!   of a rotated-out token after the grace, revocation (by refresh token and
//!   from the login list), the login list carrying no token, and logins
//!   surviving a restart.
//!
//! # Mocks
//!
//! The task controller is the crate's `TestTaskController`: these tests drive
//! authentication, not task execution, and need a controller only so the
//! server starts. The database is the real migrated SQLite schema (in memory,
//! or a file for the restart test). Lifetimes the spec fixes (60 s grace, 10
//! minutes device code) are shortened through the server's own settings so
//! the tests do not wait for them.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, ApiKeySources, DeploymentMode};
use ah_rest_server::hub_login::{DeviceCredentialsPolicy, HubLoginSettings};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use reqwest::StatusCode;
use serde_json::{Value, json};

/// Per-test log file (full detail on disk, minimal console output). Never
/// records a key or a token.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn create(test_name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-rest-server/hub-user-login");
        std::fs::create_dir_all(&dir).expect("create test log directory");
        let path = dir.join(format!("{test_name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn record(&mut self, line: impl AsRef<str>) {
        use std::io::Write as _;
        let _ = writeln!(self.file, "{}", line.as_ref());
    }

    fn context(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", self.path.display())
    }
}

/// One hub deployment: its secrets and key directory, kept across restarts.
struct Hub {
    _dir: tempfile::TempDir,
    jwt_secret: String,
    owner_key: String,
    device_key: String,
    keys_dir: PathBuf,
    db_path: PathBuf,
}

impl Hub {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let keys_dir = dir.path().join("api-keys");
        std::fs::create_dir(&keys_dir).expect("create key directory");
        let device_key = format!("sk-laptop-{}", uuid::Uuid::new_v4().simple());
        std::fs::write(keys_dir.join("laptop"), &device_key).expect("write device key");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(
                keys_dir.join("laptop"),
                std::fs::Permissions::from_mode(0o600),
            )
            .expect("chmod device key");
        }
        Self {
            jwt_secret: format!("jwt-{}", uuid::Uuid::new_v4().simple()),
            owner_key: format!("sk-owner-{}", uuid::Uuid::new_v4().simple()),
            device_key,
            db_path: dir.path().join("hub.sqlite"),
            keys_dir,
            _dir: dir,
        }
    }

    fn config(&self, settings: HubLoginSettings) -> ServerConfig {
        ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("valid REST bind addr"),
            jwt_secret: Some(self.jwt_secret.clone()),
            deployment_mode: DeploymentMode::SingleUser,
            acp: AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().expect("valid ACP bind addr"),
                ..AcpConfig::default()
            },
            hub_login: settings,
            ..ServerConfig::default()
        }
        .with_api_key_sources(&ApiKeySources {
            api_key: Some(self.owner_key.clone()),
            api_key_file: None,
            api_keys_dir: Some(self.keys_dir.clone()),
        })
        .expect("the configured API-key sources resolve")
    }

    /// Start with an in-memory database.
    async fn start(&self, settings: HubLoginSettings) -> RestHarness {
        RestHarness::start_with_config(Arc::new(TestTaskController::new()), self.config(settings))
            .await
    }

    /// Start over the deployment's database file (kept across restarts).
    async fn start_durable(&self, settings: HubLoginSettings) -> RestHarness {
        let db = ah_local_db::Database::open_sqlite_path(
            &self.db_path,
            &ah_local_db::PoolConfig::default(),
        )
        .await
        .expect("open the hub database");
        RestHarness::start_with_config_and_database(
            Arc::new(TestTaskController::new()),
            self.config(settings),
            Arc::new(db),
        )
        .await
    }

    fn device(&self) -> String {
        format!("ApiKey {}", self.device_key)
    }

    fn owner(&self) -> String {
        format!("ApiKey {}", self.owner_key)
    }
}

fn settings(policy: DeviceCredentialsPolicy) -> HubLoginSettings {
    HubLoginSettings {
        device_credentials: policy,
        poll_interval: Duration::from_secs(1),
        ..HubLoginSettings::default()
    }
}

/// The claims of a JWT, decoded without verification (the server verified
/// it; the test only reads what it says).
fn claims(token: &str) -> Value {
    use base64::Engine as _;
    let payload = token.split('.').nth(1).expect("a JWT has a payload");
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .expect("base64url payload");
    serde_json::from_slice(&bytes).expect("JSON claims")
}

struct Response {
    status: StatusCode,
    deprecation: Option<String>,
    body: Value,
    raw: String,
}

struct Client<'a> {
    http: reqwest::Client,
    base: String,
    log: &'a mut TestLog,
}

impl<'a> Client<'a> {
    fn new(harness: &RestHarness, log: &'a mut TestLog) -> Self {
        Self {
            http: reqwest::Client::new(),
            base: harness.rest_url.clone(),
            log,
        }
    }

    async fn call(
        &mut self,
        label: &str,
        method: reqwest::Method,
        path: &str,
        authorization: Option<&str>,
        body: Option<Value>,
    ) -> Response {
        let mut request = self.http.request(method.clone(), format!("{}{path}", self.base));
        if let Some(authorization) = authorization {
            request = request.header(reqwest::header::AUTHORIZATION, authorization);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.expect("send request");
        let status = response.status();
        let deprecation = response
            .headers()
            .get("ah-deprecation")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let raw = response.text().await.expect("read body");
        let body = serde_json::from_str(&raw).unwrap_or(Value::Null);
        // Status and the error code only: bodies may carry tokens.
        self.log.record(format!(
            "{label}: {method} {path} -> {status} deprecation={deprecation:?} code={}",
            body.get("code").or_else(|| body.get("error")).unwrap_or(&Value::Null)
        ));
        Response {
            status,
            deprecation,
            body,
            raw,
        }
    }

    async fn get(&mut self, label: &str, path: &str, authorization: Option<&str>) -> Response {
        self.call(label, reqwest::Method::GET, path, authorization, None).await
    }

    async fn post(
        &mut self,
        label: &str,
        path: &str,
        authorization: Option<&str>,
        body: Value,
    ) -> Response {
        self.call(
            label,
            reqwest::Method::POST,
            path,
            authorization,
            Some(body),
        )
        .await
    }

    /// Exchange a key for a session; returns `(access, refresh)`.
    async fn exchange(&mut self, label: &str, authorization: &str) -> (String, String) {
        let response = self
            .post(
                label,
                "/api/v1/auth/api-key/session",
                Some(authorization),
                json!({ "device_name": label }),
            )
            .await;
        assert_eq!(response.status, StatusCode::OK, "exchange {label}");
        (
            response.body["access_token"].as_str().expect("access_token").to_string(),
            response.body["refresh_token"].as_str().expect("refresh_token").to_string(),
        )
    }

    async fn refresh(&mut self, label: &str, refresh_token: &str) -> Response {
        self.post(
            label,
            "/api/v1/auth/token",
            None,
            json!({ "grant_type": "refresh_token", "refresh_token": refresh_token }),
        )
        .await
    }

    /// Run the device flow to completion with the owner's approval; returns
    /// the `device/token` success body.
    async fn device_login(&mut self, hub: &Hub) -> Value {
        let code = self
            .post(
                "device/code",
                "/api/v1/auth/device/code",
                Some(&hub.device()),
                json!({ "deviceName": "laptop (test)" }),
            )
            .await;
        assert_eq!(code.status, StatusCode::OK, "device/code");
        let device_code = code.body["device_code"].as_str().unwrap().to_string();
        let user_code = code.body["user_code"].as_str().unwrap().to_string();
        let approved = self
            .post(
                "approve",
                "/api/v1/auth/device/approve",
                Some(&hub.owner()),
                json!({ "user_code": user_code }),
            )
            .await;
        assert_eq!(approved.status, StatusCode::OK, "approve");
        let token = self
            .post(
                "device/token",
                "/api/v1/auth/device/token",
                None,
                json!({ "device_code": device_code }),
            )
            .await;
        assert_eq!(token.status, StatusCode::OK, "device/token after approval");
        token.body
    }
}

fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

/// HUL-AREQ1 / HUL-AREQ5: a device key on a non-enrolment endpoint under each
/// `auth.device-credentials` setting, and the owner key unaffected.
#[tokio::test]
async fn device_key_outside_enrolment_follows_the_setting() {
    let mut log = TestLog::create("device_key_outside_enrolment_follows_the_setting");
    let hub = Hub::new();

    for (policy, expect_ok, expect_header) in [
        (DeviceCredentialsPolicy::EnrolmentOnly, false, false),
        (DeviceCredentialsPolicy::Warn, true, true),
        (DeviceCredentialsPolicy::Legacy, true, false),
    ] {
        log.record(format!("--- policy {policy}"));
        let harness = hub.start(settings(policy)).await;
        let mut client = Client::new(&harness, &mut log);
        let device = client.get("device key", "/api/v1/sessions", Some(&hub.device())).await;
        if expect_ok {
            assert_eq!(
                device.status,
                StatusCode::OK,
                "{policy}: {}",
                client.log.context()
            );
        } else {
            assert_eq!(
                device.status,
                StatusCode::FORBIDDEN,
                "{policy}: {}",
                client.log.context()
            );
            assert_eq!(device.body["code"], "user_login_required");
            let message = device.body["message"].as_str().unwrap_or_default();
            assert!(message.contains("ah login --server <name>"), "{message}");
            assert!(
                !device.raw.contains(&hub.device_key),
                "the refusal never repeats the key"
            );
        }
        assert_eq!(
            device.deprecation.as_deref(),
            expect_header.then_some("user-login-required"),
            "{policy}: deprecation header"
        );
        let owner = client.get("owner key", "/api/v1/sessions", Some(&hub.owner())).await;
        assert_eq!(
            owner.status,
            StatusCode::OK,
            "{policy}: the owner key is the user's"
        );
        assert_eq!(
            owner.deprecation, None,
            "{policy}: no header for a user credential"
        );
        harness.shutdown();
    }
}

/// HUL-AREQ1: under `enrolment-only`, the device key and its device session
/// still enrol; the device session is otherwise refused like the key, and
/// the refusal is the same whatever the endpoint.
#[tokio::test]
async fn device_credentials_keep_enrolment_under_enrolment_only() {
    let mut log = TestLog::create("device_credentials_keep_enrolment_under_enrolment_only");
    let hub = Hub::new();
    let harness = hub.start(settings(DeviceCredentialsPolicy::EnrolmentOnly)).await;
    let mut client = Client::new(&harness, &mut log);

    // The exchange is enrolment and yields a device session.
    let (access, refresh) = client.exchange("laptop", &hub.device()).await;
    let access_claims = claims(&access);
    assert_eq!(access_claims["ah_scope"], "device");
    assert_eq!(access_claims["ah_api_key"], "laptop");

    // Its renewal is enrolment too and stays a device session.
    let renewed = client.refresh("device refresh", &refresh).await;
    assert_eq!(renewed.status, StatusCode::OK, "{}", client.log.context());
    let renewed_access = renewed.body["access_token"].as_str().unwrap().to_string();
    assert_eq!(claims(&renewed_access)["ah_scope"], "device");

    // Self-enrollment is not refused by the gate (whatever the enrolment
    // handler itself answers here).
    let enroll = client
        .post(
            "self-enroll",
            "/api/v1/executors/self-enroll",
            Some(&bearer(&renewed_access)),
            json!({}),
        )
        .await;
    assert_ne!(
        enroll.body["code"],
        "user_login_required",
        "{}",
        client.log.context()
    );
    // Asking for a user login is enrolment.
    let code = client
        .post(
            "device/code with device session",
            "/api/v1/auth/device/code",
            Some(&bearer(&renewed_access)),
            json!({}),
        )
        .await;
    assert_eq!(code.status, StatusCode::OK, "{}", client.log.context());
    assert_eq!(
        client.get("healthz", "/api/v1/healthz", Some(&hub.device())).await.status,
        StatusCode::OK
    );

    // Everything else: one refusal, the same bytes whatever exists behind it.
    let mut refusals = Vec::new();
    for (label, method, path, authorization) in [
        (
            "sessions/key",
            reqwest::Method::GET,
            "/api/v1/sessions",
            hub.device(),
        ),
        (
            "sessions/session",
            reqwest::Method::GET,
            "/api/v1/sessions",
            bearer(&renewed_access),
        ),
        (
            "executors",
            reqwest::Method::GET,
            "/api/v1/executors",
            hub.device(),
        ),
        (
            "unknown session",
            reqwest::Method::GET,
            "/api/v1/sessions/does-not-exist",
            hub.device(),
        ),
        (
            "no such route",
            reqwest::Method::GET,
            "/api/v1/no-such-route",
            hub.device(),
        ),
        (
            "approve",
            reqwest::Method::POST,
            "/api/v1/auth/device/approve",
            hub.device(),
        ),
    ] {
        let response = client
            .call(
                label,
                method.clone(),
                path,
                Some(&authorization),
                (method == reqwest::Method::POST).then(|| json!({ "user_code": "BCDF-GHJK" })),
            )
            .await;
        assert_eq!(
            response.status,
            StatusCode::FORBIDDEN,
            "{label}: {}",
            client.log.context()
        );
        refusals.push(response.raw);
    }
    assert!(
        refusals.windows(2).all(|pair| pair[0] == pair[1]),
        "the refusal reveals nothing about the endpoint"
    );
    harness.shutdown();
}

/// HUL-AREQ3: the device-authorization grant end to end under
/// `enrolment-only`, and the grant's single use.
#[tokio::test]
async fn device_flow_grants_a_user_session() {
    let mut log = TestLog::create("device_flow_grants_a_user_session");
    let hub = Hub::new();
    let harness = hub.start(settings(DeviceCredentialsPolicy::EnrolmentOnly)).await;
    let mut client = Client::new(&harness, &mut log);

    // Only a device credential asks.
    let by_owner = client
        .post(
            "device/code by owner",
            "/api/v1/auth/device/code",
            Some(&hub.owner()),
            json!({}),
        )
        .await;
    assert_eq!(by_owner.status, StatusCode::FORBIDDEN);
    assert_eq!(by_owner.body["code"], "device_credential_required");
    let anonymous = client
        .post(
            "device/code anonymous",
            "/api/v1/auth/device/code",
            None,
            json!({}),
        )
        .await;
    assert_eq!(anonymous.status, StatusCode::UNAUTHORIZED);

    let code = client
        .post(
            "device/code",
            "/api/v1/auth/device/code",
            Some(&hub.device()),
            json!({ "deviceName": "laptop (test)" }),
        )
        .await;
    assert_eq!(code.status, StatusCode::OK, "{}", client.log.context());
    for field in [
        "device_code",
        "user_code",
        "verification_uri",
        "verification_uri_complete",
    ] {
        assert!(code.body[field].is_string(), "{field}");
    }
    assert_eq!(code.body["expires_in"], 600, "Identity-Lifetimes §2 rule 5");
    assert_eq!(code.body["interval"], 1);
    let device_code = code.body["device_code"].as_str().unwrap().to_string();
    let user_code = code.body["user_code"].as_str().unwrap().to_string();
    assert_eq!(user_code.len(), 9, "XXXX-XXXX");

    let pending = client
        .post(
            "poll pending",
            "/api/v1/auth/device/token",
            None,
            json!({ "device_code": device_code }),
        )
        .await;
    assert_eq!(pending.status, StatusCode::BAD_REQUEST);
    assert_eq!(pending.body["error"], "authorization_pending");

    // The approver sees which device asks, and from where.
    let grant = client
        .get(
            "grant info",
            &format!("/api/v1/auth/device/grants/{}", user_code.to_lowercase()),
            Some(&hub.owner()),
        )
        .await;
    assert_eq!(grant.status, StatusCode::OK, "{}", client.log.context());
    assert_eq!(grant.body["device_name"], "laptop (test)");
    assert_eq!(grant.body["key_name"], "laptop");
    assert_eq!(grant.body["remote_addr"], "127.0.0.1");
    assert_eq!(grant.body["state"], "pending");
    assert!(grant.body["requested_at"].is_string());

    // A device credential never approves, whatever the setting.
    let (device_access, _) = client.exchange("laptop", &hub.device()).await;
    for (label, authorization) in [
        ("approve by device key", hub.device()),
        ("approve by device session", bearer(&device_access)),
    ] {
        let refused = client
            .post(
                label,
                "/api/v1/auth/device/approve",
                Some(&authorization),
                json!({ "user_code": user_code }),
            )
            .await;
        assert_eq!(refused.status, StatusCode::FORBIDDEN, "{label}");
        assert_eq!(refused.body["code"], "user_login_required", "{label}");
    }

    let approved = client
        .post(
            "approve",
            "/api/v1/auth/device/approve",
            Some(&hub.owner()),
            json!({ "user_code": user_code }),
        )
        .await;
    assert_eq!(approved.status, StatusCode::OK, "{}", client.log.context());
    assert_eq!(approved.body["state"], "approved");

    let token = client
        .post(
            "poll approved",
            "/api/v1/auth/device/token",
            None,
            json!({ "device_code": device_code }),
        )
        .await;
    assert_eq!(token.status, StatusCode::OK, "{}", client.log.context());
    let access = token.body["access_token"].as_str().unwrap().to_string();
    assert!(token.body["refresh_token"].as_str().unwrap().starts_with("ahul_"));
    assert_eq!(token.body["token_type"], "Bearer");
    assert_eq!(token.body["expires_in"], 3600);
    assert_eq!(token.body["user_id"], "single-user");
    let access_claims = claims(&access);
    assert_eq!(access_claims["ah_scope"], "user");
    assert_eq!(access_claims["sub"], "single-user");
    assert_eq!(access_claims["ah_device"], "laptop");
    assert_eq!(access_claims["ah_login"], token.body["login_id"]);
    assert!(
        access_claims.get("ah_api_key").is_none(),
        "a user session is not a device session"
    );

    // The user session works where the device credential is refused.
    let sessions = client
        .get(
            "user session lists",
            "/api/v1/sessions",
            Some(&bearer(&access)),
        )
        .await;
    assert_eq!(sessions.status, StatusCode::OK, "{}", client.log.context());
    assert_eq!(sessions.deprecation, None);

    // Single use.
    let again = client
        .post(
            "poll again",
            "/api/v1/auth/device/token",
            None,
            json!({ "device_code": device_code }),
        )
        .await;
    assert_eq!(again.status, StatusCode::BAD_REQUEST);
    assert_eq!(again.body["error"], "invalid_grant");
    let unknown = client
        .post(
            "unknown code",
            "/api/v1/auth/device/token",
            None,
            json!({ "device_code": "nope" }),
        )
        .await;
    assert_eq!(unknown.body["error"], "invalid_grant");
    harness.shutdown();
}

/// Ask for a device code with the hub's device key; `(device_code, user_code)`.
async fn request_code(client: &mut Client<'_>, hub: &Hub) -> (String, String) {
    let code = client
        .post(
            "device/code",
            "/api/v1/auth/device/code",
            Some(&hub.device()),
            json!({}),
        )
        .await;
    assert_eq!(code.status, StatusCode::OK);
    (
        code.body["device_code"].as_str().unwrap().to_string(),
        code.body["user_code"].as_str().unwrap().to_string(),
    )
}

/// HUL-AREQ3: a device code expires (Identity-Lifetimes §2 rule 5) and a
/// denied one is reported as denied.
#[tokio::test]
async fn device_codes_expire_and_can_be_denied() {
    let mut log = TestLog::create("device_codes_expire_and_can_be_denied");
    let hub = Hub::new();
    let harness = hub
        .start(HubLoginSettings {
            device_code_lifetime: Duration::from_secs(2),
            ..settings(DeviceCredentialsPolicy::EnrolmentOnly)
        })
        .await;
    let mut client = Client::new(&harness, &mut log);

    let (denied_code, denied_user_code) = request_code(&mut client, &hub).await;
    let denied = client
        .post(
            "deny",
            "/api/v1/auth/device/deny",
            Some(&hub.owner()),
            json!({ "user_code": denied_user_code }),
        )
        .await;
    assert_eq!(denied.status, StatusCode::OK);
    let poll = client
        .post(
            "poll denied",
            "/api/v1/auth/device/token",
            None,
            json!({ "device_code": denied_code }),
        )
        .await;
    assert_eq!(poll.body["error"], "access_denied");

    let (expired_code, expired_user_code) = request_code(&mut client, &hub).await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let late_approval = client
        .post(
            "late approve",
            "/api/v1/auth/device/approve",
            Some(&hub.owner()),
            json!({ "user_code": expired_user_code }),
        )
        .await;
    assert_eq!(
        late_approval.status,
        StatusCode::CONFLICT,
        "{}",
        client.log.context()
    );
    let poll = client
        .post(
            "poll expired",
            "/api/v1/auth/device/token",
            None,
            json!({ "device_code": expired_code }),
        )
        .await;
    assert_eq!(
        poll.body["error"],
        "expired_token",
        "{}",
        client.log.context()
    );
    harness.shutdown();
}

/// HUL-AREQ4: the refresh token rotates on every use; the previous one is
/// honored for the grace (and yields the current one), then refused.
#[tokio::test]
async fn refresh_rotates_with_a_grace_for_the_previous_token() {
    let mut log = TestLog::create("refresh_rotates_with_a_grace_for_the_previous_token");
    let hub = Hub::new();
    let harness = hub
        .start(HubLoginSettings {
            refresh_grace: Duration::from_secs(1),
            ..settings(DeviceCredentialsPolicy::EnrolmentOnly)
        })
        .await;
    let mut client = Client::new(&harness, &mut log);
    let login = client.device_login(&hub).await;
    let r0 = login["refresh_token"].as_str().unwrap().to_string();

    let first = client.refresh("refresh r0", &r0).await;
    assert_eq!(first.status, StatusCode::OK, "{}", client.log.context());
    let r1 = first.body["refresh_token"].as_str().unwrap().to_string();
    assert_ne!(r1, r0, "the refresh token rotates");
    assert_eq!(
        claims(first.body["access_token"].as_str().unwrap())["ah_scope"],
        "user"
    );

    // A concurrent renewer still holding r0 gets the current token, not a
    // new rotation that would strand the first renewer.
    let concurrent = client.refresh("refresh r0 within grace", &r0).await;
    assert_eq!(
        concurrent.status,
        StatusCode::OK,
        "{}",
        client.log.context()
    );
    assert_eq!(concurrent.body["refresh_token"].as_str().unwrap(), r1);

    let second = client.refresh("refresh r1", &r1).await;
    assert_eq!(second.status, StatusCode::OK);
    let r2 = second.body["refresh_token"].as_str().unwrap().to_string();
    assert_ne!(r2, r1);

    tokio::time::sleep(Duration::from_millis(2200)).await;
    for (label, stale) in [("r0 after grace", &r0), ("r1 after grace", &r1)] {
        let refused = client.refresh(label, stale).await;
        assert_eq!(refused.status, StatusCode::UNAUTHORIZED, "{label}");
        assert_eq!(refused.body["error"], "invalid_grant", "{label}");
    }
    let third = client.refresh("refresh r2", &r2).await;
    assert_eq!(
        third.status,
        StatusCode::OK,
        "the newest token still renews"
    );
    harness.shutdown();
}

/// HUL-AREQ4: revocation by refresh token (`ah logout`) and from the login
/// list; the list shows the device and never a token.
#[tokio::test]
async fn revoked_logins_are_refused_and_listed_without_tokens() {
    let mut log = TestLog::create("revoked_logins_are_refused_and_listed_without_tokens");
    let hub = Hub::new();
    let harness = hub.start(settings(DeviceCredentialsPolicy::EnrolmentOnly)).await;
    let mut client = Client::new(&harness, &mut log);

    let first = client.device_login(&hub).await;
    let second = client.device_login(&hub).await;
    let first_access = first["access_token"].as_str().unwrap().to_string();

    let listed = client
        .get(
            "list",
            "/api/v1/auth/sessions",
            Some(&bearer(&first_access)),
        )
        .await;
    assert_eq!(listed.status, StatusCode::OK, "{}", client.log.context());
    let sessions = listed.body["sessions"].as_array().expect("sessions").clone();
    assert_eq!(sessions.len(), 2);
    for session in &sessions {
        assert_eq!(session["device_name"], "laptop (test)");
        assert_eq!(session["key_name"], "laptop");
        assert_eq!(session["active"], true);
    }
    assert_eq!(
        sessions.iter().filter(|session| session["current"] == true).count(),
        1,
        "the listing marks the caller's own login"
    );
    for login in [&first, &second] {
        for token in ["access_token", "refresh_token"] {
            assert!(
                !listed.raw.contains(login[token].as_str().unwrap()),
                "no {token} in the list"
            );
        }
    }
    let device_list = client
        .get(
            "list by device",
            "/api/v1/auth/sessions",
            Some(&hub.device()),
        )
        .await;
    assert_eq!(device_list.status, StatusCode::FORBIDDEN);

    // `ah logout`: revoke by refresh token; renewal and the access token end.
    let revoked = client
        .post(
            "revoke first",
            "/api/v1/auth/revoke",
            None,
            json!({ "refresh_token": first["refresh_token"] }),
        )
        .await;
    assert_eq!(revoked.status, StatusCode::OK);
    assert_eq!(revoked.body["revoked"], true);
    let refused = client
        .refresh("refresh revoked", first["refresh_token"].as_str().unwrap())
        .await;
    assert_eq!(refused.status, StatusCode::UNAUTHORIZED);
    assert_eq!(refused.body["code"], "login_revoked");
    let call = client
        .get(
            "revoked access",
            "/api/v1/sessions",
            Some(&bearer(&first_access)),
        )
        .await;
    assert_eq!(call.status, StatusCode::UNAUTHORIZED);
    assert_eq!(call.body["code"], "login_revoked");

    // From the list, as the owner on another machine.
    let second_id = second["login_id"].as_str().unwrap().to_string();
    let deleted = client
        .call(
            "delete second",
            reqwest::Method::DELETE,
            &format!("/api/v1/auth/sessions/{second_id}"),
            Some(&hub.owner()),
            None,
        )
        .await;
    assert_eq!(
        deleted.status,
        StatusCode::NO_CONTENT,
        "{}",
        client.log.context()
    );
    let refused = client
        .refresh("refresh deleted", second["refresh_token"].as_str().unwrap())
        .await;
    assert_eq!(refused.body["code"], "login_revoked");
    let again = client
        .call(
            "delete again",
            reqwest::Method::DELETE,
            &format!("/api/v1/auth/sessions/{second_id}"),
            Some(&hub.owner()),
            None,
        )
        .await;
    assert_eq!(again.status, StatusCode::NOT_FOUND);
    let listed = client.get("list after", "/api/v1/auth/sessions", Some(&hub.owner())).await;
    assert!(
        listed.body["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["active"] == false && s["revoked_at"].is_string())
    );
    harness.shutdown();
}

/// HUL-AREQ4: logins live in the hub's database and survive a restart; so
/// does a revocation.
#[tokio::test]
async fn user_logins_survive_a_restart() {
    let mut log = TestLog::create("user_logins_survive_a_restart");
    let hub = Hub::new();
    let harness = hub.start_durable(settings(DeviceCredentialsPolicy::EnrolmentOnly)).await;
    let mut client = Client::new(&harness, &mut log);
    let kept = client.device_login(&hub).await;
    let ended = client.device_login(&hub).await;
    let revoked = client
        .post(
            "revoke",
            "/api/v1/auth/revoke",
            None,
            json!({ "refresh_token": ended["refresh_token"] }),
        )
        .await;
    assert_eq!(revoked.body["revoked"], true);
    harness.shutdown();

    let harness = hub.start_durable(settings(DeviceCredentialsPolicy::EnrolmentOnly)).await;
    let mut client = Client::new(&harness, &mut log);
    let renewed = client
        .refresh(
            "refresh after restart",
            kept["refresh_token"].as_str().unwrap(),
        )
        .await;
    assert_eq!(renewed.status, StatusCode::OK, "{}", client.log.context());
    let access = renewed.body["access_token"].as_str().unwrap().to_string();
    assert_eq!(
        client
            .get("list sessions", "/api/v1/sessions", Some(&bearer(&access)))
            .await
            .status,
        StatusCode::OK
    );
    let refused = client
        .refresh(
            "revoked after restart",
            ended["refresh_token"].as_str().unwrap(),
        )
        .await;
    assert_eq!(refused.body["code"], "login_revoked");
    harness.shutdown();
}

/// HUL-AREQ3 step 2: granting and managing logins is the user's act, so a
/// device credential is refused on the approval and login-list routes even
/// when the hub otherwise accepts device credentials (`legacy`).
#[tokio::test]
async fn device_credentials_never_approve_even_under_legacy() {
    let mut log = TestLog::create("device_credentials_never_approve_even_under_legacy");
    let hub = Hub::new();
    let harness = hub.start(settings(DeviceCredentialsPolicy::Legacy)).await;
    let mut client = Client::new(&harness, &mut log);
    let (_, user_code) = request_code(&mut client, &hub).await;
    let (device_access, _) = client.exchange("laptop", &hub.device()).await;
    for (label, authorization) in [
        ("device key", hub.device()),
        ("device session", bearer(&device_access)),
    ] {
        for (path, body) in [
            (
                "/api/v1/auth/device/approve",
                Some(json!({ "user_code": user_code })),
            ),
            (
                "/api/v1/auth/device/deny",
                Some(json!({ "user_code": user_code })),
            ),
            ("/api/v1/auth/sessions", None),
        ] {
            let method = if body.is_some() {
                reqwest::Method::POST
            } else {
                reqwest::Method::GET
            };
            let refused = client.call(label, method, path, Some(&authorization), body).await;
            assert_eq!(
                refused.status,
                StatusCode::FORBIDDEN,
                "{label} {path}: {}",
                client.log.context()
            );
            assert_eq!(
                refused.body["code"], "user_login_required",
                "{label} {path}"
            );
        }
    }
    let grant = client
        .get(
            "grant still pending",
            &format!("/api/v1/auth/device/grants/{user_code}"),
            Some(&hub.owner()),
        )
        .await;
    assert_eq!(grant.body["state"], "pending");
    harness.shutdown();
}

/// The WebUI's `/device` approval page (`webui/app/src/routes/auth/device.tsx`
/// with `js-libs/platform-contract/src/viewmodel/device-verification-vm.ts`):
/// the hub sends the approver to the page's path, and the page's own body,
/// `{"userCode": …}` in camelCase, approves and denies. The page needs only
/// a 2xx to report success, and on an error reads `error` and `message`.
#[tokio::test]
async fn the_webui_device_page_approves_and_denies_with_its_own_body() {
    let mut log = TestLog::create("the_webui_device_page_approves_and_denies_with_its_own_body");
    let hub = Hub::new();
    let harness = hub.start(settings(DeviceCredentialsPolicy::EnrolmentOnly)).await;
    let mut client = Client::new(&harness, &mut log);

    let code = client
        .post(
            "device/code",
            "/api/v1/auth/device/code",
            Some(&hub.device()),
            json!({}),
        )
        .await;
    assert_eq!(code.status, StatusCode::OK, "{}", client.log.context());
    let user_code = code.body["user_code"].as_str().unwrap().to_string();
    let uri = code.body["verification_uri"].as_str().unwrap();
    assert!(uri.ends_with("/auth/device"), "the page's path: {uri}");
    let complete = code.body["verification_uri_complete"].as_str().unwrap();
    assert!(
        complete.ends_with(&format!("/auth/device?user_code={user_code}")),
        "{complete}"
    );

    let approved = client
        .post(
            "page approve",
            "/api/v1/auth/device/approve",
            Some(&hub.owner()),
            json!({ "userCode": user_code }),
        )
        .await;
    assert_eq!(approved.status, StatusCode::OK, "{}", client.log.context());
    assert_eq!(approved.body["state"], "approved");

    let (_, second) = request_code(&mut client, &hub).await;
    let denied = client
        .post(
            "page deny",
            "/api/v1/auth/device/deny",
            Some(&hub.owner()),
            json!({ "userCode": second.to_ascii_lowercase() }),
        )
        .await;
    assert_eq!(denied.status, StatusCode::OK, "{}", client.log.context());
    assert_eq!(denied.body["state"], "denied");

    // An unknown code: the page maps 404 to "expired" and shows `message`.
    let unknown = client
        .post(
            "page unknown",
            "/api/v1/auth/device/approve",
            Some(&hub.owner()),
            json!({ "userCode": "BCDF-BCDF" }),
        )
        .await;
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
    assert!(unknown.body["error"].is_string() && unknown.body["message"].is_string());
    harness.shutdown();
}

/// A device id for a proxy token or an executor (32 lowercase hex).
const DEVICE_ID: &str = "9f2c4b7e1a3d5c8f0b6e2a4d7c9f1b3e";

/// Issue a remote LLM proxy device token with `authorization`; its id.
async fn issue_proxy_token(client: &mut Client<'_>, label: &str, authorization: &str) -> String {
    let issued = client
        .post(
            label,
            "/api/v1/llm-proxy/device-tokens",
            Some(authorization),
            json!({ "device_id": DEVICE_ID }),
        )
        .await;
    assert_eq!(
        issued.status,
        StatusCode::CREATED,
        "{label}: {}",
        client.log.context()
    );
    issued.body["token_id"].as_str().expect("token_id").to_string()
}

/// Whether the proxy token `token_id` is revoked, as the owner lists it.
async fn proxy_token_revoked(client: &mut Client<'_>, hub: &Hub, token_id: &str) -> bool {
    let listed = client
        .get(
            "proxy tokens",
            "/api/v1/llm-proxy/tokens",
            Some(&hub.owner()),
        )
        .await;
    assert_eq!(listed.status, StatusCode::OK, "{}", client.log.context());
    let token = listed.body["tokens"]
        .as_array()
        .expect("tokens")
        .iter()
        .find(|token| token["token_id"] == token_id)
        .cloned()
        .unwrap_or_else(|| panic!("token {token_id} is listed"));
    token["revoked_at"].is_string()
}

/// Decision Q2: revoking a host's user login revokes the remote LLM proxy
/// tokens that login issued, and only those.
#[tokio::test]
async fn revoking_a_login_revokes_the_proxy_tokens_it_issued() {
    let mut log = TestLog::create("revoking_a_login_revokes_the_proxy_tokens_it_issued");
    let hub = Hub::new();
    let harness = hub.start(settings(DeviceCredentialsPolicy::EnrolmentOnly)).await;
    let mut client = Client::new(&harness, &mut log);
    let login = client.device_login(&hub).await;
    let access = bearer(login["access_token"].as_str().unwrap());
    let by_login = issue_proxy_token(&mut client, "issue by login", &access).await;
    let by_owner = issue_proxy_token(&mut client, "issue by owner", &hub.owner()).await;
    assert!(!proxy_token_revoked(&mut client, &hub, &by_login).await);

    let login_id = login["login_id"].as_str().unwrap();
    let deleted = client
        .call(
            "revoke login",
            reqwest::Method::DELETE,
            &format!("/api/v1/auth/sessions/{login_id}"),
            Some(&hub.owner()),
            None,
        )
        .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
    assert!(
        proxy_token_revoked(&mut client, &hub, &by_login).await,
        "the login's token ends with it: {}",
        client.log.context()
    );
    assert!(
        !proxy_token_revoked(&mut client, &hub, &by_owner).await,
        "a token the owner key issued is not the login's"
    );
    harness.shutdown();
}

/// HUL-AREQ4: revoking an executor revokes the user logins granted to the
/// device key that enrolled it.
#[tokio::test]
async fn revoking_an_executor_revokes_the_logins_of_its_device() {
    let mut log = TestLog::create("revoking_an_executor_revokes_the_logins_of_its_device");
    let hub = Hub::new();
    let mut config = hub.config(settings(DeviceCredentialsPolicy::EnrolmentOnly));
    config.platform.byo_executor_enabled = true;
    config.platform.executor_gateway_url = Some("https://exec.hub.test:443".to_string());
    let harness = RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
    let mut client = Client::new(&harness, &mut log);
    let login = client.device_login(&hub).await;

    // The host enrols with its device key, as `ah login --enroll` does.
    let minted = client
        .post(
            "self-enroll",
            "/api/v1/executors/self-enroll",
            Some(&hub.device()),
            json!({ "device_id": DEVICE_ID, "device_name": "laptop" }),
        )
        .await;
    assert_eq!(minted.status, StatusCode::OK, "{}", client.log.context());
    let executor_id = minted.body["executor_id"].as_str().unwrap().to_string();
    let redeemed = client
        .post(
            "enroll",
            "/api/v1/executors/enroll",
            None,
            json!({
                "method": "jwt_token",
                "proof": { "token": minted.body["bootstrap_token"] },
            }),
        )
        .await;
    assert_eq!(redeemed.status, StatusCode::OK, "{}", client.log.context());

    // Still logged in until the executor is revoked.
    let renewed = client.refresh("refresh", login["refresh_token"].as_str().unwrap()).await;
    assert_eq!(renewed.status, StatusCode::OK);
    let revoked = client
        .post(
            "revoke executor",
            &format!("/api/v1/executors/{executor_id}/revoke"),
            Some(&hub.owner()),
            json!({}),
        )
        .await;
    assert_eq!(revoked.status, StatusCode::OK, "{}", client.log.context());
    let refused = client
        .refresh(
            "refresh after executor revoked",
            renewed.body["refresh_token"].as_str().unwrap(),
        )
        .await;
    assert_eq!(
        refused.body["code"],
        "login_revoked",
        "{}",
        client.log.context()
    );
    let call = client
        .get(
            "call after executor revoked",
            "/api/v1/sessions",
            Some(&bearer(renewed.body["access_token"].as_str().unwrap())),
        )
        .await;
    assert_eq!(call.status, StatusCode::UNAUTHORIZED);
    harness.shutdown();
}

/// HUL-AREQ4: removing a device key from `AH_API_KEYS_DIR` (read as the hub
/// starts) ends the user logins granted through it, with the proxy tokens
/// they issued; a login of another device key is untouched.
#[tokio::test]
async fn removing_a_device_key_ends_the_logins_granted_through_it() {
    let mut log = TestLog::create("removing_a_device_key_ends_the_logins_granted_through_it");
    let hub = Hub::new();
    let harness = hub.start_durable(settings(DeviceCredentialsPolicy::EnrolmentOnly)).await;
    let mut client = Client::new(&harness, &mut log);
    let login = client.device_login(&hub).await;
    let access = bearer(login["access_token"].as_str().unwrap());
    let token = issue_proxy_token(&mut client, "issue by login", &access).await;
    harness.shutdown();

    // The operator removes `laptop`'s key (another device keeps one).
    let other = hub.keys_dir.join("other");
    std::fs::write(
        &other,
        format!("sk-other-{}", uuid::Uuid::new_v4().simple()),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    std::fs::remove_file(hub.keys_dir.join("laptop")).unwrap();

    let harness = hub.start_durable(settings(DeviceCredentialsPolicy::EnrolmentOnly)).await;
    let mut client = Client::new(&harness, &mut log);
    let refused = client
        .refresh(
            "refresh after key removed",
            login["refresh_token"].as_str().unwrap(),
        )
        .await;
    assert_eq!(
        refused.body["code"],
        "login_revoked",
        "{}",
        client.log.context()
    );
    let call = client.get("call after key removed", "/api/v1/sessions", Some(&access)).await;
    assert_eq!(call.status, StatusCode::UNAUTHORIZED);
    let listed = client.get("list", "/api/v1/auth/sessions", Some(&hub.owner())).await;
    let sessions = listed.body["sessions"].as_array().expect("sessions");
    assert_eq!(sessions.len(), 1);
    assert_eq!(
        sessions[0]["active"], false,
        "the login is recorded as revoked"
    );
    assert!(
        proxy_token_revoked(&mut client, &hub, &token).await,
        "the login's proxy token ends with it"
    );
    harness.shutdown();
}

/// Read `response` until its body ends; `false` if it is still open after
/// `limit`.
async fn ends_within(response: &mut reqwest::Response, limit: Duration) -> bool {
    tokio::time::timeout(limit, async {
        // `Ok(None)`: the stream ended; `Err`: it was cut. Either closes it.
        while let Ok(Some(_)) = response.chunk().await {}
    })
    .await
    .is_ok()
}

/// HUL-AREQ4: revocation ends the connections a login's access token
/// already opened, not only the requests after it. The daemon channel (an
/// SSE stream a host keeps open for hours) closes within seconds of the
/// login's revocation.
#[tokio::test]
async fn revoking_a_login_closes_its_open_daemon_channel() {
    let mut log = TestLog::create("revoking_a_login_closes_its_open_daemon_channel");
    let hub = Hub::new();
    let harness = hub.start(settings(DeviceCredentialsPolicy::EnrolmentOnly)).await;
    let mut client = Client::new(&harness, &mut log);
    let login = client.device_login(&hub).await;
    let access = bearer(login["access_token"].as_str().unwrap());

    let mut stream = reqwest::Client::new()
        .get(format!("{}/api/v1/daemon-channel", harness.rest_url))
        .header(reqwest::header::AUTHORIZATION, &access)
        .header("X-AH-Device-Id", "laptop-device")
        .send()
        .await
        .expect("open the daemon channel");
    assert_eq!(stream.status(), StatusCode::OK);
    let hello = tokio::time::timeout(Duration::from_secs(10), stream.chunk())
        .await
        .expect("the hello arrives")
        .expect("read the hello")
        .expect("a hello chunk");
    assert!(String::from_utf8_lossy(&hello).contains("hello"));
    assert!(
        !ends_within(&mut stream, Duration::from_millis(500)).await,
        "the channel stays open while the login is active"
    );

    let login_id = login["login_id"].as_str().unwrap();
    let deleted = client
        .call(
            "revoke login",
            reqwest::Method::DELETE,
            &format!("/api/v1/auth/sessions/{login_id}"),
            Some(&hub.owner()),
            None,
        )
        .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
    assert!(
        ends_within(&mut stream, Duration::from_secs(5)).await,
        "the open daemon channel closes once its login is revoked: {}",
        client.log.context()
    );
    harness.shutdown();
}

/// HUL-AREQ1 / HUL-AREQ4 on the ACP WebSocket listener, which authenticates
/// its own callers: it applies the same gate as the REST router (a device
/// key is refused under `enrolment-only`), and a socket opened with a user
/// login's access token closes when that login is revoked over REST.
#[tokio::test]
async fn the_acp_listener_is_gated_and_closes_on_revocation() {
    use futures::StreamExt as _;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;

    let mut log = TestLog::create("the_acp_listener_is_gated_and_closes_on_revocation");
    let hub = Hub::new();
    let harness = hub.start(settings(DeviceCredentialsPolicy::EnrolmentOnly)).await;
    let state = (*harness.app_state).clone();
    let acp =
        ah_rest_server::acp::transport::router(ah_rest_server::acp::transport::AcpTransportState {
            auth: ah_rest_server::auth::AuthConfig::from_server_config(&state.config),
            permits: Arc::new(tokio::sync::Semaphore::new(4)),
            idle_timeout: Duration::from_secs(60),
            config: AcpConfig::default(),
            app_state: state,
            hosted_request_pool: None,
        });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let acp_server = tokio::spawn(async move {
        let _ = axum::serve(listener, acp).await;
    });
    let connect = |authorization: String| {
        let mut request = format!("ws://{addr}/acp/v1/connect").into_client_request().unwrap();
        request.headers_mut().insert("authorization", authorization.parse().unwrap());
        tokio_tungstenite::connect_async(request)
    };

    match connect(hub.device()).await {
        Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
            assert_eq!(response.status().as_u16(), 403, "a device key is refused");
        }
        Err(other) => panic!("the device key is refused with 403, not {other}"),
        Ok(_) => panic!("a device key opened an ACP socket under enrolment-only"),
    }

    let mut client = Client::new(&harness, &mut log);
    let login = client.device_login(&hub).await;
    let (mut socket, _) = connect(bearer(login["access_token"].as_str().unwrap()))
        .await
        .expect("a user login opens an ACP socket");
    let login_id = login["login_id"].as_str().unwrap();
    let deleted = client
        .call(
            "revoke login",
            reqwest::Method::DELETE,
            &format!("/api/v1/auth/sessions/{login_id}"),
            Some(&hub.owner()),
            None,
        )
        .await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
    let closed = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(Ok(_)) = socket.next().await {}
    })
    .await;
    assert!(
        closed.is_ok(),
        "the ACP socket closes once its login is revoked: {}",
        client.log.context()
    );

    let revoked = connect(bearer(login["access_token"].as_str().unwrap())).await;
    assert!(
        matches!(revoked, Err(tokio_tungstenite::tungstenite::Error::Http(ref r)) if r.status().as_u16() == 401),
        "the revoked login's token is refused"
    );
    acp_server.abort();
    harness.shutdown();
}
