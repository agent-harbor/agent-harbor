// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Self-Hosted-Fleet M3: multiple named API keys on an OSS server.
//!
//! `test_oss_multiple_named_api_keys` runs a real in-process single-user
//! `ah-rest-server` through three generations (restarts) of the same
//! deployment, configuring credentials exactly the way
//! `ah server start` does ([`ApiKeySources`]: `AH_API_KEY` + the
//! `AH_API_KEYS_DIR` key directory):
//!
//! 1. **The pre-M3 deployment** — one shared `AH_API_KEY`. A client exchanges
//!    it for a session.
//! 2. **Upgrade** — same shared key and session secret, plus a key directory with
//!    one key per client (`laptop`, `ci`). The shared key and the session
//!    minted before the upgrade keep working (nothing is re-created), and both
//!    named keys authenticate and exchange sessions.
//! 3. **Revocation** — the `ci` key file is removed and the server restarted.
//!    `ci`'s key, its access token and its refresh token are refused; `laptop`
//!    (key, access token, refresh) and the shared key are untouched.
//! 4. **Rotation** — the `laptop` key file is rewritten with a new value under
//!    the same name and the server restarted. The old value, its access token
//!    and its refresh token are refused; the new value exchanges and refreshes.
//!
//! Every key is generated per run; none is ever printed.
//!
//! The harness keeps its database in memory, so this test covers the
//! credential side of the upgrade (keys and sessions are stateless and must
//! survive on configuration alone). The upgrade of an existing *database* with
//! enrollments is covered by `test_oss_hub_restart_keeps_enrollments`
//! (crates/ah-cli/tests/oss_hub_durable_identity_m3.rs), which restarts a real
//! `ah server start` on one SQLite file.

use std::path::PathBuf;
use std::sync::Arc;

use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, ApiKeySources, DeploymentMode};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use reqwest::StatusCode;
use serde_json::Value;

/// Per-test log file (full detail on disk, minimal console output).
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn create(test_name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-rest-server/oss-named-api-keys");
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

fn generated_key(label: &str) -> String {
    format!("sk-{label}-{}", uuid::Uuid::new_v4().simple())
}

/// Start one generation of the deployment from `sources`.
async fn start_generation(jwt_secret: &str, sources: &ApiKeySources) -> RestHarness {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("valid REST bind addr"),
        jwt_secret: Some(jwt_secret.to_string()),
        deployment_mode: DeploymentMode::SingleUser,
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("valid ACP bind addr"),
            ..AcpConfig::default()
        },
        ..ServerConfig::default()
    }
    .with_api_key_sources(sources)
    .expect("the configured API-key sources resolve");
    RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await
}

struct Session {
    access: String,
    refresh: String,
}

struct Client<'a> {
    http: reqwest::Client,
    base: String,
    log: &'a mut TestLog,
}

impl Client<'_> {
    /// `GET /api/v1/executors` (an authenticated route) with `authorization`.
    async fn probe(&mut self, label: &str, authorization: &str) -> StatusCode {
        let status = self
            .http
            .get(format!("{}/api/v1/executors", self.base))
            .header(reqwest::header::AUTHORIZATION, authorization)
            .send()
            .await
            .expect("send probe")
            .status();
        self.log.record(format!("probe {label}: {status}"));
        status
    }

    async fn exchange(&mut self, label: &str, key: &str) -> (StatusCode, Option<Session>) {
        let response = self
            .http
            .post(format!("{}/api/v1/auth/api-key/session", self.base))
            .header(reqwest::header::AUTHORIZATION, format!("ApiKey {key}"))
            .json(&serde_json::json!({ "device_name": label, "scopes": [] }))
            .send()
            .await
            .expect("send exchange");
        let status = response.status();
        self.log.record(format!("exchange {label}: {status}"));
        if !status.is_success() {
            return (status, None);
        }
        let body: Value = response.json().await.expect("decode exchange body");
        let session = Session {
            access: body["access_token"].as_str().expect("access_token").to_string(),
            refresh: body["refresh_token"].as_str().expect("refresh_token").to_string(),
        };
        (status, Some(session))
    }

    async fn refresh(&mut self, label: &str, refresh_token: &str) -> StatusCode {
        let status = self
            .http
            .post(format!("{}/api/v1/auth/token", self.base))
            .json(&serde_json::json!({
                "grant_type": "refresh_token",
                "refresh_token": refresh_token,
            }))
            .send()
            .await
            .expect("send refresh")
            .status();
        self.log.record(format!("refresh {label}: {status}"));
        status
    }
}

/// The `ah_api_key` claim of a JWT (payload decoded without verification —
/// the server is what verifies; this only inspects what the token says).
fn key_name_claim(token: &str) -> Option<String> {
    use base64::Engine as _;
    let payload = token.split('.').nth(1).expect("JWT payload");
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .expect("base64url");
    let claims: Value = serde_json::from_slice(&bytes).expect("JSON claims");
    claims[ah_rest_server::auth::API_KEY_NAME_CLAIM].as_str().map(str::to_string)
}

#[tokio::test]
async fn test_oss_multiple_named_api_keys() {
    let mut log = TestLog::create("test_oss_multiple_named_api_keys");
    let tmp = tempfile::tempdir().expect("tempdir");
    let keys_dir = tmp.path().join("api-keys");
    let jwt_secret = generated_key("jwt");
    let shared_key = generated_key("shared");
    let laptop_key = generated_key("laptop");
    let ci_key = generated_key("ci");

    // ------------------------------------------------------------------
    // (1) The pre-M3 deployment: one shared AH_API_KEY.
    // ------------------------------------------------------------------
    let legacy_sources = ApiKeySources {
        api_key: Some(shared_key.clone()),
        ..ApiKeySources::default()
    };
    let harness = start_generation(&jwt_secret, &legacy_sources).await;
    let mut client = Client {
        http: reqwest::Client::new(),
        base: harness.rest_url.clone(),
        log: &mut log,
    };
    assert_eq!(
        client.probe("legacy shared key", &format!("ApiKey {shared_key}")).await,
        StatusCode::OK
    );
    let (status, legacy_session) = client.exchange("legacy", &shared_key).await;
    assert_eq!(status, StatusCode::OK);
    let legacy_session = legacy_session.expect("legacy session");
    assert_eq!(
        key_name_claim(&legacy_session.access),
        None,
        "a shared-key session is not key-bound"
    );
    harness.shutdown();

    // ------------------------------------------------------------------
    // (2) Upgrade: same shared key, plus named per-client keys.
    // ------------------------------------------------------------------
    std::fs::create_dir(&keys_dir).expect("create key directory");
    std::fs::write(keys_dir.join("laptop"), format!("{laptop_key}\n")).expect("write laptop key");
    std::fs::write(keys_dir.join("ci"), &ci_key).expect("write ci key");
    // The server accepts the directory and its keys only when they are its
    // user's alone (Self-Hosted-Fleet.md §3.3); the umask decides the defaults.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let private = |path: &std::path::Path, mode: u32| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
                .expect("make the key private");
        };
        private(&keys_dir, 0o700);
        private(&keys_dir.join("laptop"), 0o600);
        private(&keys_dir.join("ci"), 0o600);
    }
    let upgraded_sources = ApiKeySources {
        api_key: Some(shared_key.clone()),
        api_key_file: None,
        api_keys_dir: Some(keys_dir.clone()),
    };
    let harness = start_generation(&jwt_secret, &upgraded_sources).await;
    let mut client = Client {
        http: reqwest::Client::new(),
        base: harness.rest_url.clone(),
        log: &mut log,
    };
    // Existing credentials keep working: nothing had to be re-created.
    assert_eq!(
        client.probe("shared key after upgrade", &format!("ApiKey {shared_key}")).await,
        StatusCode::OK
    );
    assert_eq!(
        client
            .probe(
                "pre-upgrade session",
                &format!("Bearer {}", legacy_session.access)
            )
            .await,
        StatusCode::OK,
        "a session minted before the upgrade stays valid"
    );
    // Both named keys authenticate, directly and through the exchange.
    assert_eq!(
        client.probe("laptop key", &format!("ApiKey {laptop_key}")).await,
        StatusCode::OK
    );
    assert_eq!(
        client.probe("ci key", &format!("ApiKey {ci_key}")).await,
        StatusCode::OK
    );
    assert_eq!(
        client.probe("unknown key", "ApiKey sk-not-configured").await,
        StatusCode::UNAUTHORIZED
    );
    let (_, laptop_session) = client.exchange("laptop", &laptop_key).await;
    let laptop_session = laptop_session.expect("laptop session");
    let (_, ci_session) = client.exchange("ci", &ci_key).await;
    let ci_session = ci_session.expect("ci session");
    assert_eq!(
        key_name_claim(&laptop_session.access).as_deref(),
        Some("laptop")
    );
    assert_eq!(key_name_claim(&ci_session.access).as_deref(), Some("ci"));
    for session in [&laptop_session, &ci_session] {
        assert!(
            !session.access.contains(&laptop_key) && !session.access.contains(&ci_key),
            "a session never embeds key material"
        );
    }
    assert_eq!(
        client
            .probe(
                "laptop session",
                &format!("Bearer {}", laptop_session.access)
            )
            .await,
        StatusCode::OK
    );
    assert_eq!(
        client.probe("ci session", &format!("Bearer {}", ci_session.access)).await,
        StatusCode::OK
    );
    harness.shutdown();

    // ------------------------------------------------------------------
    // (3) Remove the ci key: only the ci client is revoked.
    // ------------------------------------------------------------------
    std::fs::remove_file(keys_dir.join("ci")).expect("remove the ci key");
    let harness = start_generation(&jwt_secret, &upgraded_sources).await;
    let mut client = Client {
        http: reqwest::Client::new(),
        base: harness.rest_url.clone(),
        log: &mut log,
    };
    assert_eq!(
        client.probe("ci key after removal", &format!("ApiKey {ci_key}")).await,
        StatusCode::UNAUTHORIZED
    );
    let (status, _) = client.exchange("ci after removal", &ci_key).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(
        client
            .probe(
                "ci session after removal",
                &format!("Bearer {}", ci_session.access)
            )
            .await,
        StatusCode::UNAUTHORIZED,
        "a session exchanged for a removed key is revoked with it"
    );
    assert_eq!(
        client.refresh("ci refresh after removal", &ci_session.refresh).await,
        StatusCode::UNAUTHORIZED,
        "a removed key's refresh token cannot extend its session"
    );

    assert_eq!(
        client
            .probe(
                "laptop key after ci removal",
                &format!("ApiKey {laptop_key}")
            )
            .await,
        StatusCode::OK
    );
    assert_eq!(
        client
            .probe(
                "laptop session after ci removal",
                &format!("Bearer {}", laptop_session.access)
            )
            .await,
        StatusCode::OK
    );
    assert_eq!(
        client.refresh("laptop refresh", &laptop_session.refresh).await,
        StatusCode::OK
    );
    assert_eq!(
        client
            .probe(
                "shared key after ci removal",
                &format!("ApiKey {shared_key}")
            )
            .await,
        StatusCode::OK
    );
    assert_eq!(
        client
            .probe(
                "legacy session after ci removal",
                &format!("Bearer {}", legacy_session.access)
            )
            .await,
        StatusCode::OK
    );
    assert_eq!(
        client.refresh("legacy refresh", &legacy_session.refresh).await,
        StatusCode::OK
    );
    harness.shutdown();

    // ------------------------------------------------------------------
    // (4) Replace the laptop key in place (same name, new value), the way an
    //     operator rotates a compromised client's key: the sessions the old
    //     value was exchanged for die with it; the new value works.
    // ------------------------------------------------------------------
    let rotated_laptop_key = generated_key("laptop-rotated");
    std::fs::write(keys_dir.join("laptop"), &rotated_laptop_key).expect("rotate the laptop key");
    let harness = start_generation(&jwt_secret, &upgraded_sources).await;
    let mut client = Client {
        http: reqwest::Client::new(),
        base: harness.rest_url.clone(),
        log: &mut log,
    };
    assert_eq!(
        client
            .probe(
                "old laptop key after rotation",
                &format!("ApiKey {laptop_key}")
            )
            .await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .probe(
                "old laptop session after rotation",
                &format!("Bearer {}", laptop_session.access)
            )
            .await,
        StatusCode::UNAUTHORIZED,
        "a session exchanged for a replaced key value is revoked with it"
    );
    assert_eq!(
        client
            .refresh("old laptop refresh after rotation", &laptop_session.refresh)
            .await,
        StatusCode::UNAUTHORIZED,
        "a replaced key value's refresh token cannot extend its session"
    );
    let (status, rotated_session) = client.exchange("laptop rotated", &rotated_laptop_key).await;
    assert_eq!(status, StatusCode::OK);
    let rotated_session = rotated_session.expect("rotated laptop session");
    assert_eq!(
        client
            .probe(
                "rotated laptop session",
                &format!("Bearer {}", rotated_session.access)
            )
            .await,
        StatusCode::OK
    );
    assert_eq!(
        client.refresh("rotated laptop refresh", &rotated_session.refresh).await,
        StatusCode::OK
    );
    assert_eq!(
        client
            .probe(
                "legacy session after laptop rotation",
                &format!("Bearer {}", legacy_session.access)
            )
            .await,
        StatusCode::OK,
        "rotating a named key leaves shared-key sessions alone"
    );
    harness.shutdown();

    drop(client);
    let context = log.context();
    log.record(format!("passed; {context}"));
}
