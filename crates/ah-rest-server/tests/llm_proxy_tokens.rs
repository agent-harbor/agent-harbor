// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! Remote LLM proxy server side (`specs/Remote-LLM-Proxy.md`; milestone M3 of
//! `milestones/2026-10-16-Remote-LLM-Proxy.milestones.org`): device proxy
//! tokens, device revocation, the proxy service token, token introspection
//! and the CA fingerprint report (`/api/v1/llm-proxy/*`).
//!
//! # Mocks
//!
//! None. Every test runs the real `ah-rest-server` on a loopback port through
//! [`RestHarness`] with its real database (the harness's migrated SQLite), in
//! single-user mode with REST authentication configured: a shared owner API
//! key, two per-user API keys (`alice`, `bob`) and a session signing secret,
//! so a "device session" is the HS256 bearer session `ah login` obtains by
//! exchanging the API key. Requests go over real HTTP with `reqwest`. The only
//! direct database access is read-only inspection (the digest-only scan) and,
//! in one test, inserting an already-expired token through the production
//! store, because waiting out the shortest lifetime the API accepts (one
//! hour) is not a test (duration reduction).
//!
//! The tenant-isolation test runs the same real server in multi-tenant mode
//! (open server, no hosted cell) and authenticates with HS256 JWTs signed by
//! the test with the server's configured secret, naming two organizations
//! and the owner and member roles; that is how such a deployment's callers
//! present their organization and role. The no-authentication test runs the
//! harness's default configuration (no API key, no JWT secret).
//!
//! Each test writes its full transcript to its own log file and prints the
//! path only on failure.

use std::collections::HashMap;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::models::SessionStore as _;
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use reqwest::StatusCode;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use sqlx::Row as _;

/// Per-test log file (AGENTS.md "Test writing guidelines").
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-rest-server-llm-proxy-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn line(&mut self, message: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", message.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// A running server and the credentials it accepts.
struct Fixture {
    harness: RestHarness,
    client: reqwest::Client,
    owner_key: String,
    alice_key: String,
    bob_key: String,
    /// The configuration the server was started with, so [`Fixture::restart`]
    /// starts the next one with the same keys.
    config: ServerConfig,
    /// The directory of the SQLite file database a hub that stores usage
    /// records runs on, kept for the fixture's life (and across restarts).
    _db_dir: Option<Arc<tempfile::TempDir>>,
}

fn random_secret(prefix: &str) -> String {
    format!("{prefix}-{}", uuid::Uuid::new_v4().simple())
}

fn device_id() -> String {
    // A DeviceId renders as 32 lowercase hexadecimal characters.
    uuid::Uuid::new_v4().simple().to_string()
}

fn sha256_hex(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

impl Fixture {
    async fn start() -> Self {
        Self::start_on("127.0.0.1:0".parse().expect("bind addr"), false).await
    }

    /// The server on `bind_addr` with `[llm-proxy] allow-plain-http` set to
    /// `allow_plain_http`; its URL names the bound address.
    async fn start_on(bind_addr: std::net::SocketAddr, allow_plain_http: bool) -> Self {
        Self::start_on_configured(bind_addr, allow_plain_http, |_| {}, None).await
    }

    /// [`Self::start`] with `adjust` applied to the server's configuration
    /// (a `[llm-proxy]` setting a test turns on), kept across [`Self::restart`].
    async fn start_configured(adjust: impl FnOnce(&mut ServerConfig)) -> Self {
        Self::start_on_configured(
            "127.0.0.1:0".parse().expect("bind addr"),
            false,
            adjust,
            None,
        )
        .await
    }

    /// [`Self::start_configured`] over `database` (a PostgreSQL hub database,
    /// say), kept across [`Self::restart`].
    async fn start_on_database(
        adjust: impl FnOnce(&mut ServerConfig),
        database: Arc<ah_local_db::Database>,
    ) -> Self {
        Self::start_on_configured(
            "127.0.0.1:0".parse().expect("bind addr"),
            false,
            adjust,
            Some(database),
        )
        .await
    }

    async fn start_on_configured(
        bind_addr: std::net::SocketAddr,
        allow_plain_http: bool,
        adjust: impl FnOnce(&mut ServerConfig),
        database: Option<Arc<ah_local_db::Database>>,
    ) -> Self {
        let owner_key = random_secret("owner-key");
        let alice_key = random_secret("alice-key");
        let bob_key = random_secret("bob-key");
        let mut config = ServerConfig {
            bind_addr,
            llm_proxy_allow_plain_http: allow_plain_http,
            api_key: Some(owner_key.clone()),
            api_keys: Some(HashMap::from([
                (alice_key.clone(), "alice".to_string()),
                (bob_key.clone(), "bob".to_string()),
            ])),
            jwt_secret: Some(random_secret("session-secret")),
            deployment_mode: DeploymentMode::SingleUser,
            enable_cors: true,
            acp: AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
                ..AcpConfig::default()
            },
            ..ServerConfig::default()
        };
        adjust(&mut config);
        // A hub that stores usage records runs on a SQLite file database, as
        // the fleet hub does: only a file database has a read pool apart from
        // its main pool (`Database::read_pool`), so a writer holding the write
        // lock leaves the reads a usage post makes first free. On an
        // in-memory database one pool serves both.
        let (harness, db_dir) = if let Some(db) = database {
            let harness = RestHarness::start_with_config_and_database(
                Arc::new(TestTaskController::new()),
                config.clone(),
                db,
            )
            .await;
            (harness, None)
        } else if config.llm_proxy_persist_usage {
            let dir = Arc::new(tempfile::tempdir().expect("temp dir"));
            let db = Arc::new(
                ah_local_db::Database::open_sqlite_path(
                    &dir.path().join("hub.sqlite"),
                    &ah_local_db::PoolConfig::default(),
                )
                .await
                .expect("open the hub database"),
            );
            let harness = RestHarness::start_with_config_and_database(
                Arc::new(TestTaskController::new()),
                config.clone(),
                db,
            )
            .await;
            (harness, Some(dir))
        } else {
            let harness =
                RestHarness::start_with_config(Arc::new(TestTaskController::new()), config.clone())
                    .await;
            (harness, None)
        };
        Self {
            harness,
            client: reqwest::Client::new(),
            owner_key,
            alice_key,
            bob_key,
            config,
            _db_dir: db_dir,
        }
    }

    /// A hub restart: the server stops, and a new one starts with the same
    /// configuration over the same database. Nothing the old process held in
    /// memory reaches the new one.
    async fn restart(self) -> Self {
        let Self {
            harness,
            client,
            owner_key,
            alice_key,
            bob_key,
            config,
            _db_dir,
        } = self;
        let database = Arc::clone(&harness.db);
        harness.shutdown();
        let harness = RestHarness::start_with_config_and_database(
            Arc::new(TestTaskController::new()),
            config.clone(),
            database,
        )
        .await;
        Self {
            harness,
            client,
            owner_key,
            alice_key,
            bob_key,
            config,
            _db_dir,
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api/v1/llm-proxy{path}", self.harness.rest_url)
    }

    /// A bearer session, as `ah login` obtains it from the owner API key.
    async fn bearer_session(&self) -> String {
        let response = self
            .client
            .post(format!(
                "{}/api/v1/auth/api-key/session",
                self.harness.rest_url
            ))
            .header("authorization", format!("ApiKey {}", self.owner_key))
            .json(&json!({"device_name": "laptop", "scopes": []}))
            .send()
            .await
            .expect("session exchange");
        assert_eq!(response.status(), StatusCode::OK, "session exchange");
        let body: Value = response.json().await.expect("session body");
        body["access_token"].as_str().expect("access_token").to_string()
    }

    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        authorization: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, String) {
        let mut request = self.client.request(method, self.url(path));
        if let Some(authorization) = authorization {
            request = request.header("authorization", authorization);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.expect("request");
        let status = response.status();
        (status, response.text().await.expect("body"))
    }

    async fn issue_device_token(&self, api_key: &str, device: &str) -> Value {
        let (status, body) = self
            .send(
                reqwest::Method::POST,
                "/device-tokens",
                Some(&format!("ApiKey {api_key}")),
                Some(json!({"device_id": device, "label": "test device"})),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "issue device token: {body}");
        serde_json::from_str(&body).expect("issued token JSON")
    }

    async fn mint_service_token(&self) -> String {
        let (status, body) = self
            .send(
                reqwest::Method::POST,
                "/service-tokens",
                Some(&format!("ApiKey {}", self.owner_key)),
                Some(json!({"name": "proxy-1"})),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "mint service token: {body}");
        let value: Value = serde_json::from_str(&body).expect("service token JSON");
        assert_eq!(value["kind"], "service");
        let token = value["token"].as_str().expect("token").to_string();
        assert!(token.starts_with("ahps_"), "service token prefix");
        token
    }

    async fn introspect(&self, authorization: Option<&str>, token: &str) -> (StatusCode, Value) {
        let (status, body) = self
            .send(
                reqwest::Method::POST,
                "/tokens/introspect",
                authorization,
                Some(json!({"token": token})),
            )
            .await;
        (
            status,
            serde_json::from_str(&body).unwrap_or(Value::String(body)),
        )
    }

    /// Introspection with `service` must answer 200; returns the answer.
    async fn introspect_ok(&self, service: &str, token: &str) -> Value {
        let (status, body) = self.introspect(Some(&format!("Bearer {service}")), token).await;
        assert_eq!(status, StatusCode::OK, "introspection answers: {body}");
        body
    }

    /// Every text value stored in any table of the server database.
    async fn every_stored_text(&self) -> Vec<String> {
        let pool = self.harness.db.pool();
        let tables: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
        )
        .fetch_all(pool)
        .await
        .expect("list tables");
        let mut texts = Vec::new();
        for table in tables {
            let rows = sqlx::query(&format!("SELECT * FROM \"{table}\""))
                .fetch_all(pool)
                .await
                .unwrap_or_default();
            for row in rows {
                for index in 0..row.columns().len() {
                    if let Ok(Some(text)) = row.try_get::<Option<String>, _>(index) {
                        texts.push(text);
                    }
                }
            }
        }
        texts
    }
}

#[tokio::test]
async fn llm_proxy_device_token_issue_list_revoke_roundtrip() {
    let mut log = TestLog::new("llm_proxy_device_token_issue_list_revoke_roundtrip");
    let fx = Fixture::start().await;
    let service = fx.mint_service_token().await;
    let (device_a, device_b) = (device_id(), device_id());

    // Issue: the value is returned once, with the ahpx_ prefix.
    let issued_a = fx.issue_device_token(&fx.alice_key, &device_a).await;
    let token_a = issued_a["token"].as_str().expect("token").to_string();
    let token_id_a = issued_a["token_id"].as_str().expect("token_id").to_string();
    assert!(token_a.starts_with("ahpx_"), "device token prefix");
    assert!(token_a.len() >= 5 + 43, "256 random bits after the prefix");
    assert_eq!(issued_a["device_id"], device_a.as_str());
    assert_eq!(issued_a["kind"], "device");
    assert!(issued_a["expires_at"].is_string(), "device tokens expire");
    let issued_b = fx.issue_device_token(&fx.bob_key, &device_b).await;
    let token_b = issued_b["token"].as_str().expect("token").to_string();
    log.line(format!("issued {token_id_a} and {}", issued_b["token_id"]));

    // Vacuity guard: active before revocation.
    let before = fx.introspect_ok(&service, &token_a).await;
    assert_eq!(before["active"], true, "{before}");
    assert_eq!(before["device_id"], device_a.as_str());

    // List: both tokens, never a value or a digest.
    let (status, listed) = fx
        .send(
            reqwest::Method::GET,
            "/tokens?kind=device",
            Some(&format!("ApiKey {}", fx.alice_key)),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    for secret in [
        &token_a,
        &token_b,
        &sha256_hex(&token_a),
        &sha256_hex(&token_b),
    ] {
        assert!(
            !listed.contains(secret.as_str()),
            "the list never carries a token or digest"
        );
    }
    let tokens: Value = serde_json::from_str(&listed).expect("list JSON");
    let tokens = tokens["tokens"].as_array().expect("tokens");
    let a = tokens
        .iter()
        .find(|t| t["token_id"] == token_id_a.as_str())
        .expect("A is listed");
    assert_eq!(a["active"], true);
    assert_eq!(a["user_id"], "alice");
    assert!(
        tokens.iter().any(|t| t["token_id"] == issued_b["token_id"]),
        "B is listed"
    );
    // Filtered by device.
    let (_, only_a) = fx
        .send(
            reqwest::Method::GET,
            &format!("/tokens?device_id={device_a}"),
            Some(&format!("ApiKey {}", fx.alice_key)),
            None,
        )
        .await;
    let only_a: Value = serde_json::from_str(&only_a).expect("list JSON");
    assert_eq!(only_a["tokens"].as_array().expect("tokens").len(), 1);

    // The database holds only the SHA-256: no stored text contains a token,
    // and the token row carries the digest.
    let stored = fx.every_stored_text().await;
    for token in [&token_a, &token_b, &service] {
        assert!(
            !stored.iter().any(|text| text.contains(token.as_str())),
            "a token value was stored in plaintext"
        );
    }
    assert!(
        stored.contains(&sha256_hex(&token_a)),
        "the digest of A is stored"
    );
    assert!(
        stored.contains(&sha256_hex(&service)),
        "the digest of the service token is stored"
    );

    // Revoke A.
    let (status, revoked) = fx
        .send(
            reqwest::Method::DELETE,
            &format!("/tokens/{token_id_a}"),
            Some(&format!("ApiKey {}", fx.alice_key)),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{revoked}");
    let revoked: Value = serde_json::from_str(&revoked).expect("revoke JSON");
    assert_eq!(revoked["active"], false);
    assert!(revoked["revoked_at"].is_string());

    let after = fx.introspect_ok(&service, &token_a).await;
    assert_eq!(after, json!({"active": false, "reason": "revoked"}));
    // Negative control: the other device's token is unaffected.
    let other = fx.introspect_ok(&service, &token_b).await;
    assert_eq!(other["active"], true, "{other}");
    assert_eq!(other["device_id"], device_b.as_str());

    // An unknown id, and an unauthenticated caller, are refused.
    let (status, _) = fx
        .send(
            reqwest::Method::DELETE,
            "/tokens/no-such-token",
            Some(&format!("ApiKey {}", fx.alice_key)),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = fx
        .send(
            reqwest::Method::POST,
            "/device-tokens",
            None,
            Some(json!({"device_id": device_a})),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "issuing needs a session");
    let (status, _) = fx
        .send(
            reqwest::Method::POST,
            "/device-tokens",
            Some(&format!("ApiKey {}", fx.alice_key)),
            Some(json!({"device_id": "not-a-device-id"})),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a malformed device id is refused"
    );
    fx.harness.shutdown();
}

#[tokio::test]
async fn llm_proxy_introspection_requires_service_token_and_reports_revocation() {
    let mut log =
        TestLog::new("llm_proxy_introspection_requires_service_token_and_reports_revocation");
    let fx = Fixture::start().await;
    let service = fx.mint_service_token().await;
    let device = device_id();
    let issued = fx.issue_device_token(&fx.alice_key, &device).await;
    let token = issued["token"].as_str().expect("token").to_string();
    let token_id = issued["token_id"].as_str().expect("token_id").to_string();
    let session = fx.bearer_session().await;

    // Refused: no credentials, a user API key, a device (bearer) session, the
    // device token itself, and a garbage service-shaped token.
    for (label, authorization) in [
        ("no credentials", None),
        ("user API key", Some(format!("ApiKey {}", fx.alice_key))),
        ("owner API key", Some(format!("ApiKey {}", fx.owner_key))),
        ("device session", Some(format!("Bearer {session}"))),
        ("device token", Some(format!("Bearer {token}"))),
        (
            "unknown service token",
            Some("Bearer ahps_not-a-real-token".to_string()),
        ),
    ] {
        let (status, body) = fx.introspect(authorization.as_deref(), &token).await;
        log.line(format!("{label}: {status} {body}"));
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{label} must be refused: {body}"
        );
        assert!(
            body.to_string().contains("llm_proxy_service_token_required"),
            "{label}: {body}"
        );
    }

    // With the service token: active, with the device, user, org and expiry.
    let active = fx.introspect_ok(&service, &token).await;
    assert_eq!(active["active"], true, "{active}");
    assert_eq!(active["device_id"], device.as_str());
    assert_eq!(active["token_id"], token_id.as_str());
    assert_eq!(active["user_id"], "alice");
    assert_eq!(active["org_id"], "00000000-0000-0000-0000-000000000000");
    assert_eq!(active["expires_at"], issued["expires_at"]);

    // Negative control: unknown tokens are an inactive answer (200), not an
    // error a client could treat as transient.
    let unknown = fx.introspect_ok(&service, "ahpx_unknown-token-value").await;
    assert_eq!(unknown, json!({"active": false, "reason": "unknown"}));
    assert_eq!(
        fx.introspect_ok(&service, "garbage").await["reason"],
        "unknown"
    );
    assert_eq!(
        fx.introspect_ok(&service, &service).await["reason"],
        "unknown",
        "a service token is not a device token"
    );

    // Expired: a token whose lifetime has passed (inserted through the
    // production store; see the module documentation).
    let expired_token = format!("ahpx_{}", uuid::Uuid::new_v4().simple());
    let digest = sha256_hex(&expired_token);
    let now = chrono::Utc::now().timestamp_millis();
    ah_local_db::LlmProxyStore::new(fx.harness.db.pool())
        .insert_device_token(&ah_local_db::NewProxyToken {
            token_id: &uuid::Uuid::now_v7().to_string(),
            org_id: "00000000-0000-0000-0000-000000000000",
            kind: ah_local_db::ProxyTokenKind::Device,
            token_sha256: &digest,
            device_id: Some(&device),
            label: None,
            user_id: None,
            created_at: now - 120_000,
            expires_at: Some(now - 60_000),
            scopes: "",
        })
        .await
        .expect("insert")
        .expect("device not revoked");
    assert_eq!(
        fx.introspect_ok(&service, &expired_token).await,
        json!({"active": false, "reason": "expired"})
    );

    // Revocation flips the answer.
    let (status, _) = fx
        .send(
            reqwest::Method::DELETE,
            &format!("/tokens/{token_id}"),
            Some(&format!("Bearer {session}")),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "the owner's session revokes");
    assert_eq!(
        fx.introspect_ok(&service, &token).await,
        json!({"active": false, "reason": "revoked"})
    );

    // A revoked service token no longer authenticates.
    let (status, listed) = fx
        .send(
            reqwest::Method::GET,
            "/tokens?kind=service",
            Some(&format!("ApiKey {}", fx.owner_key)),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let listed: Value = serde_json::from_str(&listed).expect("list");
    let service_id =
        listed["tokens"][0]["token_id"].as_str().expect("service token id").to_string();
    let (status, _) = fx
        .send(
            reqwest::Method::DELETE,
            &format!("/tokens/{service_id}"),
            Some(&format!("ApiKey {}", fx.owner_key)),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = fx.introspect(Some(&format!("Bearer {service}")), &token).await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "a revoked service token is refused"
    );
    fx.harness.shutdown();
}

#[tokio::test]
async fn llm_proxy_revoked_device_cannot_reissue_until_allowed() {
    let mut log = TestLog::new("llm_proxy_revoked_device_cannot_reissue_until_allowed");
    let fx = Fixture::start().await;
    let service = fx.mint_service_token().await;
    let (device, other_device) = (device_id(), device_id());
    let owner = format!("ApiKey {}", fx.owner_key);

    // Vacuity guard: issuing works before revocation.
    let first = fx.issue_device_token(&fx.alice_key, &device).await;
    let first_token = first["token"].as_str().expect("token").to_string();
    let second = fx.issue_device_token(&fx.alice_key, &device).await;
    let second_token = second["token"].as_str().expect("token").to_string();
    assert_eq!(
        fx.introspect_ok(&service, &first_token).await["active"],
        true
    );

    // Revoke the device.
    let (status, body) = fx
        .send(
            reqwest::Method::POST,
            &format!("/devices/{device}/revoke"),
            Some(&owner),
            Some(json!({"reason": "laptop lost"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let state: Value = serde_json::from_str(&body).expect("device state");
    assert_eq!(state["revoked"], true);
    assert_eq!(state["tokens_revoked"], 2);
    log.line(format!("revoked: {body}"));

    // Existing tokens are inactive, and re-issue is refused.
    for token in [&first_token, &second_token] {
        assert_eq!(
            fx.introspect_ok(&service, token).await,
            json!({"active": false, "reason": "revoked"})
        );
    }
    let (status, body) = fx
        .send(
            reqwest::Method::POST,
            "/device-tokens",
            Some(&format!("ApiKey {}", fx.alice_key)),
            Some(json!({"device_id": device})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body.contains("llm_proxy_device_revoked"), "{body}");

    // Negative control: another device issues throughout.
    let other = fx.issue_device_token(&fx.bob_key, &other_device).await;
    let other_token = other["token"].as_str().expect("token").to_string();
    assert_eq!(
        fx.introspect_ok(&service, &other_token).await["active"],
        true
    );

    // Allow: issuing works again; the revoked tokens stay revoked.
    let (status, body) = fx
        .send(
            reqwest::Method::POST,
            &format!("/devices/{device}/allow"),
            Some(&owner),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let reissued = fx.issue_device_token(&fx.alice_key, &device).await;
    let reissued_token = reissued["token"].as_str().expect("token").to_string();
    assert_eq!(
        fx.introspect_ok(&service, &reissued_token).await["active"],
        true
    );
    assert_eq!(
        fx.introspect_ok(&service, &first_token).await["reason"],
        "revoked",
        "allowing does not revive old tokens"
    );
    assert_eq!(
        fx.introspect_ok(&service, &other_token).await["active"],
        true
    );

    // Device revocation needs a session.
    let (status, _) = fx
        .send(
            reqwest::Method::POST,
            &format!("/devices/{device}/revoke"),
            None,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    fx.harness.shutdown();
}

#[tokio::test]
async fn llm_proxy_registration_writable_only_by_service_token_and_readable_by_devices() {
    let mut log = TestLog::new(
        "llm_proxy_registration_writable_only_by_service_token_and_readable_by_devices",
    );
    let fx = Fixture::start().await;
    let service = fx.mint_service_token().await;
    let session = fx.bearer_session().await;
    let device = device_id();
    let device_token = fx.issue_device_token(&fx.alice_key, &device).await["token"]
        .as_str()
        .expect("t")
        .to_string();

    let report = |sha: &str, rotated_at: &str| {
        json!({
            "url": "https://proxy.example.com:18443",
            "sha256": sha,
            "not_after": "2036-10-17T08:00:00Z",
            "rotated_at": rotated_at,
            "name_constraints": {
                "permitted_dns": ["api.anthropic.com", "api.openai.com", "proxy.example.com"],
                "permitted_ip": [],
                "excluded_dns": [],
                "excluded_ip": ["0.0.0.0/0", "::/0"]
            }
        })
    };
    let first = report(&sha256_hex("ca-1"), "2026-10-17T08:00:00.123456789Z");

    // Nothing registered yet.
    let (status, _) = fx
        .send(
            reqwest::Method::GET,
            "/registration",
            Some(&format!("Bearer {session}")),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Refused writers: a device session, a user API key, the device token,
    // no credentials.
    for (label, authorization) in [
        ("device session", Some(format!("Bearer {session}"))),
        ("user API key", Some(format!("ApiKey {}", fx.alice_key))),
        ("device token", Some(format!("Bearer {device_token}"))),
        ("no credentials", None),
    ] {
        let (status, body) = fx
            .send(
                reqwest::Method::PUT,
                "/registration",
                authorization.as_deref(),
                Some(first.clone()),
            )
            .await;
        log.line(format!("PUT as {label}: {status} {body}"));
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{label} must not write: {body}"
        );
    }
    let (status, _) = fx
        .send(
            reqwest::Method::GET,
            "/registration",
            Some(&format!("Bearer {session}")),
            None,
        )
        .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "refused writes stored nothing"
    );

    // The service token writes.
    let (status, body) = fx
        .send(
            reqwest::Method::PUT,
            "/registration",
            Some(&format!("Bearer {service}")),
            Some(first.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // A malformed report is refused (and a CA key field is not a field).
    let mut with_key = first.clone();
    with_key["ca_key"] = json!("never");
    let (status, _) = fx
        .send(
            reqwest::Method::PUT,
            "/registration",
            Some(&format!("Bearer {service}")),
            Some(with_key),
        )
        .await;
    assert!(
        status.is_client_error(),
        "unknown fields are refused, got {status}"
    );

    // An enrolled device reads every pushed field back.
    let read = |authorization: String| {
        let fx = &fx;
        async move {
            let (status, body) = fx
                .send(
                    reqwest::Method::GET,
                    "/registration",
                    Some(&authorization),
                    None,
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            serde_json::from_str::<Value>(&body).expect("registration JSON")
        }
    };
    let assert_matches = |got: &Value, pushed: &Value| {
        for field in ["url", "sha256", "name_constraints"] {
            assert_eq!(got[field], pushed[field], "{field}");
        }
        for field in ["not_after", "rotated_at"] {
            let got = chrono::DateTime::parse_from_rfc3339(got[field].as_str().expect(field))
                .expect("rfc3339");
            let pushed = chrono::DateTime::parse_from_rfc3339(pushed[field].as_str().expect(field))
                .expect("rfc3339");
            assert_eq!(got, pushed, "{field} at full precision");
        }
    };
    let got = read(format!("Bearer {session}")).await;
    assert_matches(&got, &first);
    assert!(got["updated_at"].is_string());
    assert_matches(&read(format!("ApiKey {}", fx.bob_key)).await, &first);

    // Reading needs a session.
    let (status, _) = fx.send(reqwest::Method::GET, "/registration", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Negative control: a push after a rotation replaces what devices see.
    let rotated = report(&sha256_hex("ca-2"), "2026-10-17T09:30:00Z");
    let (status, body) = fx
        .send(
            reqwest::Method::PUT,
            "/registration",
            Some(&format!("Bearer {service}")),
            Some(rotated.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let got = read(format!("Bearer {session}")).await;
    assert_matches(&got, &rotated);
    assert_ne!(got["sha256"], first["sha256"]);
    fx.harness.shutdown();
}

/// Signed JWT claims of a multi-tenant caller (the `Claims` the server
/// validates; the role comes from `roles` when no hosted request pool is
/// configured, `middleware::tenant::resolve_jwt_caller`).
#[derive(serde::Serialize)]
struct TenantClaims {
    sub: String,
    exp: usize,
    org_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

fn tenant_jwt(secret: &str, user: &str, org_id: &str, role: &str) -> String {
    let claims = TenantClaims {
        sub: user.to_string(),
        exp: usize::try_from((chrono::Utc::now() + chrono::Duration::hours(1)).timestamp())
            .expect("positive timestamp"),
        org_id: Some(org_id.to_string()),
        project_id: None,
        roles: vec![role.to_string()],
    };
    jsonwebtoken::encode(
        &jsonwebtoken::Header::default(),
        &claims,
        &jsonwebtoken::EncodingKey::from_secret(secret.as_bytes()),
    )
    .expect("encode JWT")
}

/// A server in multi-tenant mode (open server, no hosted cell): two
/// organizations, each with an owner, and two plain members in the first.
struct TenantFixture {
    harness: RestHarness,
    client: reqwest::Client,
    owner_a: String,
    member_a: String,
    member_a2: String,
    owner_b: String,
    /// The first organization's id.
    org_a: String,
}

impl TenantFixture {
    /// Record `user` as the launcher of `session`: the creator of its task
    /// (`tasks.created_by_user_id`). The open server's task route writes that
    /// task itself. The sessions these tests make through the session store
    /// (to choose a team the caller is not in) have none, so the test writes
    /// the task row the route would have written and links the session to it.
    async fn set_launcher(&self, session: &str, user: &str) {
        let pool = self.harness.db.pool();
        let task = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO tasks (id, prompt, status, org_id, created_by_user_id) \
             VALUES (?, 'usage test', 'running', ?, ?)",
        )
        .bind(&task)
        .bind(&self.org_a)
        .bind(user)
        .execute(pool)
        .await
        .expect("record the session's task");
        let linked = sqlx::query("UPDATE sessions SET task_id = ? WHERE id = ?")
            .bind(&task)
            .bind(session)
            .execute(pool)
            .await
            .expect("link the session to its task");
        assert_eq!(linked.rows_affected(), 1, "the session has a row");
    }

    /// The device token `authorization` issues for a fresh device: its id
    /// and its value.
    async fn device(&self, authorization: &str) -> (String, String) {
        let device = device_id();
        let token = self
            .created(
                "/device-tokens",
                authorization,
                json!({"device_id": device}),
            )
            .await["token"]
            .as_str()
            .expect("device token")
            .to_string();
        (device, token)
    }

    /// The text of `session`'s event stream as `authorization` reads it
    /// within `wait` (its status, and what arrived).
    async fn read_events(
        &self,
        session: &str,
        authorization: &str,
        wait: std::time::Duration,
    ) -> (StatusCode, String) {
        use futures::StreamExt as _;
        let response = self
            .client
            .get(format!(
                "{}/api/v1/sessions/{session}/events",
                self.harness.rest_url
            ))
            .header("authorization", authorization)
            .send()
            .await
            .expect("events request");
        let status = response.status();
        let mut text = String::new();
        if status == StatusCode::OK {
            let mut stream = response.bytes_stream();
            let deadline = tokio::time::Instant::now() + wait;
            while let Ok(Some(Ok(chunk))) = tokio::time::timeout_at(deadline, stream.next()).await {
                text.push_str(&String::from_utf8_lossy(&chunk));
            }
        }
        (status, text)
    }

    async fn start() -> Self {
        let secret = random_secret("tenant-session-secret");
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
            jwt_secret: Some(secret.clone()),
            deployment_mode: DeploymentMode::MultiTenant,
            enable_cors: true,
            acp: AcpConfig {
                enabled: false,
                bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
                ..AcpConfig::default()
            },
            ..ServerConfig::default()
        };
        let harness =
            RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
        let org_a = uuid::Uuid::new_v4().to_string();
        let org_b = uuid::Uuid::new_v4().to_string();
        let bearer = |user: &str, org: &str, role: &str| {
            format!("Bearer {}", tenant_jwt(&secret, user, org, role))
        };
        Self {
            client: reqwest::Client::new(),
            owner_a: bearer("owner-a", &org_a, "owner"),
            member_a: bearer("member-a", &org_a, "user"),
            member_a2: bearer("member-a2", &org_a, "user"),
            owner_b: bearer("owner-b", &org_b, "owner"),
            org_a,
            harness,
        }
    }

    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        authorization: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = self
            .client
            .request(
                method,
                format!("{}/api/v1/llm-proxy{path}", self.harness.rest_url),
            )
            .header("authorization", authorization);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.expect("request");
        let status = response.status();
        let text = response.text().await.expect("body");
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    async fn created(&self, path: &str, authorization: &str, body: Value) -> Value {
        let (status, body) =
            self.send(reqwest::Method::POST, path, authorization, Some(body)).await;
        assert_eq!(status, StatusCode::CREATED, "{path}: {body}");
        body
    }

    async fn listed_ids(&self, authorization: &str) -> Vec<String> {
        let (status, body) = self.send(reqwest::Method::GET, "/tokens", authorization, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["tokens"]
            .as_array()
            .expect("tokens")
            .iter()
            .map(|token| token["token_id"].as_str().expect("token_id").to_string())
            .collect()
    }

    async fn introspect(&self, service: &str, token: &str) -> Value {
        let (status, body) = self
            .send(
                reqwest::Method::POST,
                "/tokens/introspect",
                &format!("Bearer {service}"),
                Some(json!({"token": token})),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }
}

fn registration_report(sha: &str) -> Value {
    json!({
        "url": "https://proxy.example.com:18443",
        "sha256": sha,
        "not_after": "2036-10-17T08:00:00Z",
        "rotated_at": "2026-10-17T08:00:00Z",
        "name_constraints": {
            "permitted_dns": ["api.anthropic.com"],
            "permitted_ip": [],
            "excluded_dns": [],
            "excluded_ip": ["0.0.0.0/0", "::/0"]
        }
    })
}

/// Tenant isolation and roles on a multi-tenant open server: a member cannot
/// take organization-level actions or see another member's tokens; another
/// organization's owner can neither list, revoke nor introspect (with its own
/// service token) the first organization's tokens, nor read its
/// registration; and a device revocation in one organization leaves the same
/// device id in another untouched.
#[tokio::test]
async fn llm_proxy_tenants_are_isolated_and_org_actions_need_owner_or_operator() {
    let mut log =
        TestLog::new("llm_proxy_tenants_are_isolated_and_org_actions_need_owner_or_operator");
    let fx = TenantFixture::start().await;
    let device = device_id();

    // A member cannot take organization-level actions.
    for (label, path, body) in [
        (
            "mint a service token",
            "/service-tokens".to_string(),
            Some(json!({"name": "proxy"})),
        ),
        ("revoke a device", format!("/devices/{device}/revoke"), None),
        ("allow a device", format!("/devices/{device}/allow"), None),
    ] {
        let (status, body) = fx.send(reqwest::Method::POST, &path, &fx.member_a, body).await;
        log.line(format!("member {label}: {status} {body}"));
        assert_eq!(status, StatusCode::FORBIDDEN, "a member may not {label}");
        assert!(
            body.to_string().contains("llm_proxy_requires_operator"),
            "{label}: {body}"
        );
    }

    // Vacuity guard: the owners can.
    let service_a =
        fx.created("/service-tokens", &fx.owner_a, json!({"name": "proxy-a"})).await["token"]
            .as_str()
            .expect("token")
            .to_string();
    let service_b =
        fx.created("/service-tokens", &fx.owner_b, json!({"name": "proxy-b"})).await["token"]
            .as_str()
            .expect("token")
            .to_string();

    // Members issue device tokens; each sees and revokes only their own.
    let issued_a = fx.created("/device-tokens", &fx.member_a, json!({"device_id": device})).await;
    let token_a = issued_a["token"].as_str().expect("token").to_string();
    let token_id_a = issued_a["token_id"].as_str().expect("token_id").to_string();
    let issued_a2 = fx
        .created(
            "/device-tokens",
            &fx.member_a2,
            json!({"device_id": device_id()}),
        )
        .await;
    let token_id_a2 = issued_a2["token_id"].as_str().expect("token_id").to_string();
    assert_eq!(fx.listed_ids(&fx.member_a).await, vec![token_id_a.clone()]);
    let owner_view = fx.listed_ids(&fx.owner_a).await;
    for id in [&token_id_a, &token_id_a2] {
        assert!(owner_view.contains(id), "the owner sees every token");
    }
    let (status, _) = fx
        .send(
            reqwest::Method::DELETE,
            &format!("/tokens/{token_id_a}"),
            &fx.member_a2,
            None,
        )
        .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "another member's token is invisible"
    );

    // Another organization sees nothing of the first.
    let foreign_view = fx.listed_ids(&fx.owner_b).await;
    assert!(
        !foreign_view.contains(&token_id_a) && !foreign_view.contains(&token_id_a2),
        "org B lists org A's tokens: {foreign_view:?}"
    );
    let (status, _) = fx
        .send(
            reqwest::Method::DELETE,
            &format!("/tokens/{token_id_a}"),
            &fx.owner_b,
            None,
        )
        .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "org B cannot revoke org A's token"
    );
    let foreign = fx.introspect(&service_b, &token_a).await;
    assert_eq!(
        foreign,
        json!({"active": false, "reason": "unknown"}),
        "org B's proxy cannot introspect org A's device token"
    );
    let own = fx.introspect(&service_a, &token_a).await;
    assert_eq!(own["active"], true, "{own}");
    assert_eq!(own["device_id"], device.as_str());

    // A device revocation in org B leaves the same device id in org A alone.
    let (status, body) = fx
        .send(
            reqwest::Method::POST,
            &format!("/devices/{device}/revoke"),
            &fx.owner_b,
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["tokens_revoked"], 0,
        "org B holds none of org A's tokens"
    );
    assert_eq!(fx.introspect(&service_a, &token_a).await["active"], true);
    fx.created("/device-tokens", &fx.member_a, json!({"device_id": device})).await;
    let (status, body) = fx
        .send(
            reqwest::Method::POST,
            "/device-tokens",
            &fx.owner_b,
            Some(json!({"device_id": device})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "revoked in org B: {body}");

    // Registrations are per organization.
    let (status, body) = fx
        .send(
            reqwest::Method::PUT,
            "/registration",
            &format!("Bearer {service_a}"),
            Some(registration_report(&sha256_hex("ca-a"))),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _) = fx.send(reqwest::Method::GET, "/registration", &fx.owner_b, None).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "org B cannot read org A's registration"
    );
    let (status, body) = fx
        .send(
            reqwest::Method::PUT,
            "/registration",
            &format!("Bearer {service_b}"),
            Some(registration_report(&sha256_hex("ca-b"))),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, seen_a) = fx.send(reqwest::Method::GET, "/registration", &fx.member_a, None).await;
    assert_eq!(status, StatusCode::OK, "{seen_a}");
    assert_eq!(
        seen_a["sha256"],
        sha256_hex("ca-a").as_str(),
        "org B's push did not replace org A's report"
    );
    let (_, seen_b) = fx.send(reqwest::Method::GET, "/registration", &fx.owner_b, None).await;
    assert_eq!(seen_b["sha256"], sha256_hex("ca-b").as_str());
    fx.harness.shutdown();
}

/// A server that authenticates nobody refuses every user route: anyone who
/// reaches its port could otherwise mint tokens for a proxy that injects real
/// credentials.
#[tokio::test]
async fn llm_proxy_user_routes_refused_without_rest_authentication() {
    let mut log = TestLog::new("llm_proxy_user_routes_refused_without_rest_authentication");
    let harness = RestHarness::start(Arc::new(TestTaskController::new())).await;
    let client = reqwest::Client::new();
    let url = |path: &str| format!("{}/api/v1/llm-proxy{path}", harness.rest_url);
    let device = device_id();
    for (method, path, body) in [
        (
            reqwest::Method::POST,
            "/device-tokens".to_string(),
            Some(json!({"device_id": device})),
        ),
        (
            reqwest::Method::POST,
            "/service-tokens".to_string(),
            Some(json!({"name": "proxy"})),
        ),
        (reqwest::Method::GET, "/tokens".to_string(), None),
        (reqwest::Method::GET, "/registration".to_string(), None),
        (
            reqwest::Method::POST,
            format!("/devices/{device}/revoke"),
            None,
        ),
    ] {
        let mut request = client.request(method.clone(), url(&path));
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.expect("request");
        let status = response.status();
        let text = response.text().await.expect("body");
        log.line(format!("{method} {path}: {status} {text}"));
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {text}");
        assert!(
            text.contains("llm_proxy_requires_authentication"),
            "{method} {path}: {text}"
        );
    }
    // Nothing was stored.
    let tokens: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM llm_proxy_tokens")
        .fetch_one(harness.db.pool())
        .await
        .expect("count");
    assert_eq!(tokens, 0);
    harness.shutdown();
}

/// A non-loopback address of this host (the source address of a route to a
/// documentation address; nothing is sent), or `None` when there is none.
fn non_loopback_local_ip() -> Option<std::net::IpAddr> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

/// Decision Q29 on the server: the token-issuing routes refuse a request
/// that arrived over plain HTTP from a non-loopback peer, with
/// `llm_proxy_plain_http_refused`, unless `[llm-proxy] allow-plain-http` is
/// set; a loopback peer is served, and so is a non-loopback one when allowed.
#[tokio::test]
async fn llm_proxy_token_issue_refused_over_plain_http_from_another_host() {
    let mut log = TestLog::new("llm_proxy_token_issue_refused_over_plain_http_from_another_host");
    // Positive control: a loopback peer is issued both kinds.
    let local = Fixture::start().await;
    local.issue_device_token(&local.owner_key, &device_id()).await;
    local.mint_service_token().await;

    let Some(ip) = non_loopback_local_ip() else {
        log.line("no non-loopback interface: the non-loopback phases cannot run");
        ci_skip_tracker::skip_void!("this host has no non-loopback interface address");
    };
    let strict = Fixture::start_on(std::net::SocketAddr::new(ip, 0), false).await;
    assert!(
        !strict.harness.rest_url.contains("127.0.0.1"),
        "the requests come from a non-loopback peer"
    );
    let owner = format!("ApiKey {}", strict.owner_key);
    for (path, body) in [
        ("/device-tokens", json!({"device_id": device_id()})),
        ("/service-tokens", json!({"name": "proxy-1"})),
    ] {
        let (status, text) =
            strict.send(reqwest::Method::POST, path, Some(&owner), Some(body)).await;
        log.line(format!("{path}: {status} {text}"));
        assert_eq!(status, StatusCode::FORBIDDEN, "{path} is refused");
        assert!(
            text.contains("llm_proxy_plain_http_refused") && text.contains("allow-plain-http"),
            "{path}: the refusal names the code and the setting: {text}"
        );
        assert!(
            !text.contains("ahpx_") && !text.contains("ahps_"),
            "no token in the refusal"
        );
    }
    // Nothing was issued.
    let (status, text) = strict.send(reqwest::Method::GET, "/tokens", Some(&owner), None).await;
    assert_eq!(status, StatusCode::OK, "list: {text}");
    let list: Value = serde_json::from_str(&text).expect("list JSON");
    assert_eq!(
        list["tokens"].as_array().map(Vec::len),
        Some(0),
        "nothing issued"
    );

    // With the setting, the same requests are served.
    let lenient = Fixture::start_on(std::net::SocketAddr::new(ip, 0), true).await;
    lenient.issue_device_token(&lenient.owner_key, &device_id()).await;
    lenient.mint_service_token().await;
}

/// LRC-AREQ1 (`specs/LLM-Request-Capture.md`; `specs/REST-Service/API.md`
/// `POST /api/v1/llm-proxy/usage`): the remote proxy posts the usage records
/// of a capture session with a service token scoped `llm-usage:write`, naming
/// the device token the capture session runs on. The hub binds the session to
/// that token's user and serves the records, for a session it holds no row
/// for, to that user alone. Another user's device cannot attach records to it
/// (they are refused and never reach the owner's stream), and another user
/// cannot read it (404). A token without the scope is refused (403), a
/// malformed or oversized item refuses its whole batch (400), and a session no
/// proxy announced stays unknown (404).
#[tokio::test]
async fn llm_proxy_usage_records_reach_the_sessions_event_stream() {
    use futures::StreamExt as _;
    let mut log = TestLog::new("llm_proxy_usage_records_reach_the_sessions_event_stream");
    let fx = Fixture::start().await;
    let mint = |scopes: Value| {
        let fx = &fx;
        async move {
            let (status, body) = fx
                .send(
                    reqwest::Method::POST,
                    "/service-tokens",
                    Some(&format!("ApiKey {}", fx.owner_key)),
                    Some(json!({"name": "proxy-usage", "scopes": scopes})),
                )
                .await;
            assert_eq!(status, StatusCode::CREATED, "mint service token: {body}");
            serde_json::from_str::<Value>(&body).expect("token JSON")["token"]
                .as_str()
                .expect("token")
                .to_string()
        }
    };
    let scoped = mint(json!(["llm-usage:write"])).await;
    let unscoped = mint(json!([])).await;
    // Alice's device runs the session; Bob's device is another user's.
    let alice_device = device_id();
    let alice_token = fx.issue_device_token(&fx.alice_key, &alice_device).await["token"]
        .as_str()
        .expect("token")
        .to_string();
    let bob_device = device_id();
    let bob_token = fx.issue_device_token(&fx.bob_key, &bob_device).await["token"]
        .as_str()
        .expect("token")
        .to_string();
    let session = "ses-usage-e2e-1";
    let item = |device: &str, token: &str, record: Option<Value>| {
        let mut item = json!({
            "capture_session_id": "cs-1",
            "ah_session_id": session,
            "device_id": device,
            "token_sha256": sha256_hex(token),
        });
        if let Some(record) = record {
            item["record"] = record;
        }
        item
    };
    let record = |id: &str| {
        json!({
            "requestId": id, "role": "subagent", "model": "claude-sonnet-4-5",
            "estimated": false, "source": "remote-proxy", "sessionId": session,
            "startedAtMs": 1, "completedAtMs": 2, "timestamp": 0
        })
    };
    let events_url = format!("{}/api/v1/sessions/{session}/events", fx.harness.rest_url);
    let get_events = |key: String, query: &'static str| {
        let fx = &fx;
        let url = format!("{events_url}{query}");
        async move {
            fx.client
                .get(url)
                .header("authorization", format!("ApiKey {key}"))
                .send()
                .await
                .expect("events request")
        }
    };
    let post = |token: String, batch: Value| {
        let fx = &fx;
        async move {
            fx.send(
                reqwest::Method::POST,
                "/usage",
                Some(&format!("Bearer {token}")),
                Some(batch),
            )
            .await
        }
    };

    // Not yet announced: the hub does not know the session.
    let unknown = get_events(fx.alice_key.clone(), "").await;
    assert_eq!(
        unknown.status(),
        StatusCode::NOT_FOUND,
        "unannounced session"
    );

    let batch = json!({"items": [
        item(&alice_device, &alice_token, None),
        item(&alice_device, &alice_token, Some(record("req_usage_1"))),
    ]});
    let (status, body) = post(unscoped.clone(), batch.clone()).await;
    log.line(format!("unscoped: {status} {body}"));
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "a token without the scope: {body}"
    );
    let mut malformed = batch.clone();
    malformed["items"][0]["ah_session_id"] = json!("");
    let (status, body) = post(scoped.clone(), malformed).await;
    log.line(format!("malformed: {status} {body}"));
    assert_eq!(status, StatusCode::BAD_REQUEST, "a malformed item: {body}");
    let mut oversized = batch.clone();
    oversized["items"][1]["record"]["model"] = json!("m".repeat(257));
    let (status, body) = post(scoped.clone(), oversized).await;
    log.line(format!("oversized: {status} {body}"));
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "an oversized model: {body}"
    );
    let unknown = get_events(fx.alice_key.clone(), "").await;
    assert_eq!(
        unknown.status(),
        StatusCode::NOT_FOUND,
        "nothing of a refused batch is taken"
    );

    let (status, body) = post(scoped.clone(), batch).await;
    log.line(format!("scoped: {status} {body}"));
    assert_eq!(status, StatusCode::OK, "the scoped token's batch: {body}");
    let answer: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(
        (answer["accepted"].clone(), answer["refused"].clone()),
        (json!(2), json!(0))
    );

    // Bob's device names Alice's session: not attached.
    let forged = json!({"items": [
        item(&bob_device, &bob_token, None),
        item(&bob_device, &bob_token, Some(record("req_forged"))),
    ]});
    let (status, body) = post(scoped.clone(), forged).await;
    log.line(format!("forged: {status} {body}"));
    assert_eq!(status, StatusCode::OK, "{body}");
    let answer: Value = serde_json::from_str(&body).expect("json");
    assert_eq!(
        (answer["accepted"].clone(), answer["refused"].clone()),
        (json!(0), json!(2))
    );
    // A device naming another device's token is not attached either.
    let mismatched = json!({"items": [item(&bob_device, &alice_token, Some(record("req_x")))]});
    let (_, body) = post(scoped.clone(), mismatched).await;
    assert_eq!(
        serde_json::from_str::<Value>(&body).expect("json")["refused"],
        json!(1)
    );

    // Bob cannot read Alice's session; a shared view gets none of it.
    let bobs = get_events(fx.bob_key.clone(), "").await;
    assert_eq!(bobs.status(), StatusCode::NOT_FOUND, "another user's read");
    let shared = get_events(fx.alice_key.clone(), "?view=shared").await;
    assert_eq!(
        shared.status(),
        StatusCode::NOT_FOUND,
        "a shared view of the session"
    );

    // Alice's stream carries her record and not Bob's forgery.
    let (status, body) = post(
        scoped.clone(),
        json!({"items": [item(&alice_device, &alice_token, Some(record("req_usage_2")))]}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let response = get_events(fx.alice_key.clone(), "").await;
    assert_eq!(response.status(), StatusCode::OK, "the owner's stream");
    let mut stream = response.bytes_stream();
    let mut text = String::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    while !(text.contains("req_usage_1") && text.contains("req_usage_2")) {
        match tokio::time::timeout_at(deadline, stream.next()).await {
            Ok(Some(Ok(chunk))) => text.push_str(&String::from_utf8_lossy(&chunk)),
            other => panic!("the stream ended without the records: {other:?}; got {text}"),
        }
    }
    log.line(format!("stream: {text}"));
    assert!(
        text.contains("\"llm_usage\"") && text.contains("subagent"),
        "{text}"
    );
    assert!(
        !text.contains("req_forged") && !text.contains("req_x"),
        "{text}"
    );
}

/// LRC-AREQ1, the session-scope middleware: usage records that a remote
/// proxy bound to the caller do not open a session the hub holds a row for
/// and the caller may not address, on any route. A member launched a session
/// owned by a team (a team-owned row, which no caller of this open server,
/// with no team selected, may address), so its device's usage for it is
/// accepted. Its JSON, event
/// stream and terminal still answer 404. A session with no row that the same
/// member's device bound is served to that member (200), so the 404s are not
/// the usage path failing.
#[tokio::test]
async fn usage_bound_to_the_caller_does_not_open_a_session_it_may_not_address() {
    let fx = TenantFixture::start().await;
    let service = fx
        .created(
            "/service-tokens",
            &fx.owner_a,
            json!({"name": "usage-proxy", "scopes": ["llm-usage:write"]}),
        )
        .await["token"]
        .as_str()
        .expect("service token")
        .to_string();
    let device = device_id();
    let device_token =
        fx.created("/device-tokens", &fx.member_a, json!({"device_id": device})).await["token"]
            .as_str()
            .expect("device token")
            .to_string();
    let mut request = RestHarness::sample_task_request();
    request.org_id = Some(fx.org_a.clone());
    let team = ah_local_db::TeamId::new(uuid::Uuid::new_v4().to_string()).expect("team id");
    let session = fx
        .harness
        .session_store
        .create_session_for_team(&request, Some(&team))
        .await
        .expect("create the organization's session")
        .into_iter()
        .next()
        .expect("a session");
    // The member launched it (its task's creator), so its device may post its
    // usage; the team it belongs to is still not the member's to address.
    fx.set_launcher(&session, "member-a").await;
    let rowless = format!("ses-rowless-{}", uuid::Uuid::new_v4());
    let item = |session: &str| {
        json!({
            "capture_session_id": "cs-1",
            "ah_session_id": session,
            "device_id": device,
            "token_sha256": sha256_hex(&device_token),
            "record": {"requestId": format!("req-{session}"), "role": "main", "model": "m",
                "estimated": false, "source": "remote-proxy", "sessionId": session,
                "startedAtMs": 1, "completedAtMs": 2, "timestamp": 0}
        })
    };
    let (status, body) = fx
        .send(
            reqwest::Method::POST,
            "/usage",
            &format!("Bearer {service}"),
            Some(json!({"items": [item(&session), item(&rowless)]})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accepted"], json!(2), "bound to the member: {body}");
    let get = |path: String, authorization: &str| {
        fx.client
            .get(format!(
                "{}/api/v1/sessions/{session}{path}",
                fx.harness.rest_url
            ))
            .header("authorization", authorization)
            .send()
    };
    for (route, path) in [("JSON", String::new()), ("SSE", "/events".to_string())] {
        let response = get(path, &fx.member_a).await.expect("request");
        assert_eq!(
            response.status(),
            StatusCode::NOT_FOUND,
            "{route}: usage bound to the caller must not open a session it may not address"
        );
    }
    let terminal = fx
        .client
        .get(fx.harness.terminal_ws_url(&session, ""))
        .header("authorization", &fx.member_a)
        .header("connection", "upgrade")
        .header("upgrade", "websocket")
        .header("sec-websocket-version", "13")
        .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
        .send()
        .await;
    // `reqwest` does not speak `ws://`; the terminal route is the same path on http.
    let terminal_status = match terminal {
        Ok(response) => response.status(),
        Err(_) => fx
            .client
            .get(format!(
                "{}/api/v1/sessions/{session}/terminal",
                fx.harness.rest_url
            ))
            .header("authorization", &fx.member_a)
            .header("connection", "upgrade")
            .header("upgrade", "websocket")
            .header("sec-websocket-version", "13")
            .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
            .send()
            .await
            .expect("terminal request")
            .status(),
    };
    assert_eq!(
        terminal_status,
        StatusCode::NOT_FOUND,
        "WS: no terminal either"
    );
    // The member's own session with no row is served to the member.
    let own = fx
        .client
        .get(format!(
            "{}/api/v1/sessions/{rowless}/events",
            fx.harness.rest_url
        ))
        .header("authorization", &fx.member_a)
        .send()
        .await
        .expect("request");
    assert_eq!(
        own.status(),
        StatusCode::OK,
        "the member's own rowless session"
    );
}

/// One usage item: `record_id` names the record, `None` the opening notice.
fn usage_item(session: &str, device: &str, token: &str, record_id: Option<&str>) -> Value {
    let mut item = json!({
        "capture_session_id": format!("cs-{device}"),
        "ah_session_id": session,
        "device_id": device,
        "token_sha256": sha256_hex(token),
    });
    if let Some(id) = record_id {
        item["record"] = json!({"requestId": id, "role": "main", "model": "m",
            "estimated": false, "source": "remote-proxy", "sessionId": session,
            "startedAtMs": 1, "completedAtMs": 2, "timestamp": 0});
    }
    item
}

/// LRC-AREQ1, attack A (M2 re-review): a session the hub holds a row for takes
/// usage only from its launcher's devices. Mallory, another member of the
/// organization, posts first for the session her colleague launched. Her item
/// is refused and never bound, the launcher's own record is accepted after
/// it, and no reader's stream (the owner's, the launcher's) carries the
/// forgery.
#[tokio::test]
async fn usage_for_a_session_with_a_row_is_taken_only_from_its_launcher() {
    let fx = TenantFixture::start().await;
    let service = fx
        .created(
            "/service-tokens",
            &fx.owner_a,
            json!({"name": "usage-proxy", "scopes": ["llm-usage:write"]}),
        )
        .await["token"]
        .as_str()
        .expect("service token")
        .to_string();
    let (victim_device, victim_token) = fx.device(&fx.member_a).await;
    let (mallory_device, mallory_token) = fx.device(&fx.member_a2).await;
    let mut request = RestHarness::sample_task_request();
    request.org_id = Some(fx.org_a.clone());
    let session = fx
        .harness
        .session_store
        .create_session(&request)
        .await
        .expect("create the session")
        .into_iter()
        .next()
        .expect("a session");
    fx.set_launcher(&session, "member-a").await;
    let post = |items: Vec<Value>| {
        let fx = &fx;
        let service = service.clone();
        async move {
            let (status, body) = fx
                .send(
                    reqwest::Method::POST,
                    "/usage",
                    &format!("Bearer {service}"),
                    Some(json!({"items": items})),
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            (body["accepted"].clone(), body["refused"].clone())
        }
    };
    // Mallory first: refused, and nothing bound.
    let forged = post(vec![
        usage_item(&session, &mallory_device, &mallory_token, None),
        usage_item(
            &session,
            &mallory_device,
            &mallory_token,
            Some("req_forged"),
        ),
    ])
    .await;
    assert_eq!(
        forged,
        (json!(0), json!(2)),
        "another member's items for the row's session"
    );
    // The launcher's record is taken.
    let real = post(vec![usage_item(
        &session,
        &victim_device,
        &victim_token,
        Some("req_real"),
    )])
    .await;
    assert_eq!(real, (json!(1), json!(0)), "the launcher's record");
    for (reader, authorization) in [("owner", &fx.owner_a), ("launcher", &fx.member_a)] {
        let (status, text) =
            fx.read_events(&session, authorization, std::time::Duration::from_secs(3)).await;
        assert_eq!(status, StatusCode::OK, "{reader} reads the row's stream");
        assert!(
            text.contains("req_real"),
            "{reader} sees the launcher's record: {text}"
        );
        assert!(
            !text.contains("req_forged"),
            "{reader} never sees the forgery: {text}"
        );
    }
}

/// LRC-AREQ1, attack B (M2 re-review): one user's traffic never evicts or
/// replaces another user's binding. Mallory opens more capture sessions than
/// an owner may keep (1,200 fresh ids), then posts for the session id her
/// colleague's device bound. Her item is refused, the victim's later record is
/// still accepted and read, and Mallory cannot read the session.
#[tokio::test]
async fn a_flood_of_bindings_cannot_evict_or_rebind_another_users_session() {
    let fx = TenantFixture::start().await;
    let service = fx
        .created(
            "/service-tokens",
            &fx.owner_a,
            json!({"name": "usage-proxy", "scopes": ["llm-usage:write"]}),
        )
        .await["token"]
        .as_str()
        .expect("service token")
        .to_string();
    let (victim_device, victim_token) = fx.device(&fx.member_a).await;
    let (mallory_device, mallory_token) = fx.device(&fx.member_a2).await;
    let session = format!("ses-victim-{}", uuid::Uuid::new_v4());
    let post = |items: Vec<Value>| {
        let fx = &fx;
        let service = service.clone();
        async move {
            let (status, body) = fx
                .send(
                    reqwest::Method::POST,
                    "/usage",
                    &format!("Bearer {service}"),
                    Some(json!({"items": items})),
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            (body["accepted"].clone(), body["refused"].clone())
        }
    };
    let bound = post(vec![usage_item(
        &session,
        &victim_device,
        &victim_token,
        Some("req_v1"),
    )])
    .await;
    assert_eq!(bound, (json!(1), json!(0)));
    // The flood: 1,200 fresh capture sessions of Mallory's, in batches.
    for batch in 0..3 {
        let items = (0..400)
            .map(|index| {
                usage_item(
                    &format!("ses-flood-{batch}-{index}"),
                    &mallory_device,
                    &mallory_token,
                    None,
                )
            })
            .collect();
        post(items).await;
    }
    let takeover = post(vec![
        usage_item(&session, &mallory_device, &mallory_token, None),
        usage_item(
            &session,
            &mallory_device,
            &mallory_token,
            Some("req_forged"),
        ),
    ])
    .await;
    assert_eq!(
        takeover,
        (json!(0), json!(2)),
        "the victim's session is not Mallory's to take"
    );
    let later = post(vec![usage_item(
        &session,
        &victim_device,
        &victim_token,
        Some("req_v2"),
    )])
    .await;
    assert_eq!(
        later,
        (json!(1), json!(0)),
        "the victim's binding survived the flood"
    );
    let (status, text) =
        fx.read_events(&session, &fx.member_a, std::time::Duration::from_secs(3)).await;
    assert_eq!(status, StatusCode::OK, "the victim keeps reading");
    assert!(text.contains("req_v1") && text.contains("req_v2"), "{text}");
    assert!(!text.contains("req_forged"), "{text}");
    let (mallorys, _) =
        fx.read_events(&session, &fx.member_a2, std::time::Duration::from_secs(1)).await;
    assert_eq!(mallorys, StatusCode::NOT_FOUND, "Mallory cannot read it");
}

/// Post `items` with `service`; `(accepted, refused)`.
async fn usage_post(fx: &TenantFixture, service: &str, items: Vec<Value>) -> (Value, Value) {
    let (status, body) = fx
        .send(
            reqwest::Method::POST,
            "/usage",
            &format!("Bearer {service}"),
            Some(json!({"items": items})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    (body["accepted"].clone(), body["refused"].clone())
}

async fn usage_service(fx: &TenantFixture) -> String {
    fx.created(
        "/service-tokens",
        &fx.owner_a,
        json!({"name": "usage-proxy", "scopes": ["llm-usage:write"]}),
    )
    .await["token"]
        .as_str()
        .expect("service")
        .to_string()
}

/// LRC-AREQ1, attack X1 (M2 review 3): Alice holds an open stream of her
/// rowless session; her own traffic evicts its binding (her quota); Mallory
/// binds the same id and posts. Alice's open stream must never carry
/// Mallory's record: a stream is pinned to the owner it was admitted for, and
/// a rowless session's stream ends when that binding goes.
#[tokio::test]
async fn an_open_stream_never_carries_a_rebound_sessions_forgery() {
    use futures::StreamExt as _;
    let fx = TenantFixture::start().await;
    let service = usage_service(&fx).await;
    let (alice_dev, alice_tok) = fx.device(&fx.member_a).await;
    let (mal_dev, mal_tok) = fx.device(&fx.member_a2).await;
    let session = format!("ses-victim-{}", uuid::Uuid::new_v4());
    assert_eq!(
        usage_post(
            &fx,
            &service,
            vec![usage_item(&session, &alice_dev, &alice_tok, Some("req_a1"))]
        )
        .await,
        (json!(1), json!(0))
    );
    let response = fx
        .client
        .get(format!(
            "{}/api/v1/sessions/{session}/events",
            fx.harness.rest_url
        ))
        .header("authorization", &fx.member_a)
        .send()
        .await
        .expect("events");
    assert_eq!(response.status(), StatusCode::OK);
    let reader = tokio::spawn(async move {
        let mut text = String::new();
        let mut stream = response.bytes_stream();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
        while let Ok(Some(Ok(chunk))) = tokio::time::timeout_at(deadline, stream.next()).await {
            text.push_str(&String::from_utf8_lossy(&chunk));
            if text.contains("req_forged") {
                break;
            }
        }
        text
    });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    // Alice's own traffic: more sessions than her quota; her LRU (the victim) goes.
    for batch in 0..3 {
        let items = (0..400)
            .map(|i| {
                usage_item(
                    &format!("ses-own-{batch}-{i}"),
                    &alice_dev,
                    &alice_tok,
                    None,
                )
            })
            .collect();
        usage_post(&fx, &service, items).await;
    }
    let takeover = usage_post(
        &fx,
        &service,
        vec![
            usage_item(&session, &mal_dev, &mal_tok, None),
            usage_item(&session, &mal_dev, &mal_tok, Some("req_forged")),
        ],
    )
    .await;
    // Alice's own quota dropped the session, so the id was free to bind.
    assert_eq!(takeover, (json!(2), json!(0)));
    let text = reader.await.expect("reader");
    assert!(
        !text.contains("req_forged"),
        "Alice's open stream carried Mallory's record after the rebind"
    );
}

/// LRC-AREQ1, attack X2 (M2 review 3): Mallory binds a session id before its
/// row exists; then the row appears with Alice as its launcher. Alice's
/// record must be taken (it replaces Mallory's binding and drops her
/// records), and the forgery must surface to no reader. The row is made by
/// copying another session's row under the bound id: no route makes a row
/// under an id a caller chooses, which is what the attack needs.
#[tokio::test]
async fn the_launcher_replaces_a_binding_made_before_the_row_existed() {
    let fx = TenantFixture::start().await;
    let service = usage_service(&fx).await;
    let (alice_dev, alice_tok) = fx.device(&fx.member_a).await;
    let (mal_dev, mal_tok) = fx.device(&fx.member_a2).await;
    let mut request = RestHarness::sample_task_request();
    request.org_id = Some(fx.org_a.clone());
    let template = fx
        .harness
        .session_store
        .create_session(&request)
        .await
        .expect("create")
        .into_iter()
        .next()
        .expect("a session");
    let pool = fx.harness.db.pool();
    let session = format!("ses-later-{}", uuid::Uuid::new_v4().simple());
    let pre = usage_post(
        &fx,
        &service,
        vec![
            usage_item(&session, &mal_dev, &mal_tok, None),
            usage_item(&session, &mal_dev, &mal_tok, Some("req_forged")),
        ],
    )
    .await;
    assert_eq!(
        pre,
        (json!(2), json!(0)),
        "no row yet: Mallory may bind the id"
    );
    // The row appears now (a copy of the template's, under the bound id).
    let mut tx = pool.begin().await.expect("tx");
    sqlx::query("CREATE TEMP TABLE session_copy AS SELECT * FROM sessions WHERE id = ?")
        .bind(&template)
        .execute(&mut *tx)
        .await
        .expect("copy");
    sqlx::query("UPDATE session_copy SET id = ?")
        .bind(&session)
        .execute(&mut *tx)
        .await
        .expect("rename");
    sqlx::query("INSERT INTO sessions SELECT * FROM session_copy")
        .execute(&mut *tx)
        .await
        .expect("insert");
    sqlx::query("DROP TABLE session_copy").execute(&mut *tx).await.expect("drop");
    tx.commit().await.expect("commit");
    fx.set_launcher(&session, "member-a").await;
    let real = usage_post(
        &fx,
        &service,
        vec![usage_item(
            &session,
            &alice_dev,
            &alice_tok,
            Some("req_real"),
        )],
    )
    .await;
    for (reader, auth) in [("owner", &fx.owner_a), ("launcher", &fx.member_a)] {
        let (status, text) =
            fx.read_events(&session, auth, std::time::Duration::from_secs(2)).await;
        assert_eq!(status, StatusCode::OK, "{reader} reads the row's stream");
        assert!(
            text.contains("req_real"),
            "{reader} sees the launcher's record: {text}"
        );
        assert!(
            !text.contains("req_forged"),
            "the forgery surfaced to {reader}"
        );
    }
    // A row is served under its ordinary rules, which let any member of the
    // organization read an organization-level session; Mallory's read, too,
    // carries the launcher's records and never her own.
    let (_, mtext) =
        fx.read_events(&session, &fx.member_a2, std::time::Duration::from_secs(1)).await;
    assert!(
        !mtext.contains("req_forged"),
        "Mallory's own forgery reached her: {mtext}"
    );
    assert_eq!(
        real,
        (json!(1), json!(0)),
        "the launcher's own record is taken though Mallory bound first"
    );
}

/// LRC-AREQ1 (M2 review 3): a session row with no launcher on record takes no
/// item from any device whose token names a user.
#[tokio::test]
async fn a_row_without_a_launcher_refuses_everyone_with_a_user() {
    let fx = TenantFixture::start().await;
    let service = usage_service(&fx).await;
    let (mal_dev, mal_tok) = fx.device(&fx.member_a2).await;
    let (own_dev, own_tok) = fx.device(&fx.owner_a).await;
    let mut request = RestHarness::sample_task_request();
    request.org_id = Some(fx.org_a.clone());
    let session = fx
        .harness
        .session_store
        .create_session(&request)
        .await
        .expect("create")
        .into_iter()
        .next()
        .expect("a session");
    let r = usage_post(
        &fx,
        &service,
        vec![
            usage_item(&session, &mal_dev, &mal_tok, Some("req_m")),
            usage_item(&session, &own_dev, &own_tok, Some("req_o")),
        ],
    )
    .await;
    assert_eq!(r, (json!(0), json!(2)));
}

/// LRC-AREQ1, a direct session (`PUT /api/v1/sessions/{id}/direct`): its
/// launcher on record is the user its registration was authenticated as, so
/// the hub takes the records of that user's devices. The local daemon
/// registers every launch, usually before the proxy posts the first record,
/// and a direct session has no task, so without this every record of a
/// device token issued by a user was refused as "not the launcher's".
///
/// Alice's daemon registers the session from her device. A binding Bob's
/// device made before the registration is replaced by her first record, and
/// Bob's later record, and his registering the same id again, change
/// nothing: his record is refused and never reaches a stream. Her stream,
/// opened once her records are bound, carries her later ones live, and a
/// stream opened afterwards carries them all from the backlog. Like a task's
/// launcher, Alice is the launcher on all of her devices.
#[tokio::test]
async fn usage_for_a_direct_session_is_taken_from_the_device_that_registered_it() {
    let mut log =
        TestLog::new("usage_for_a_direct_session_is_taken_from_the_device_that_registered_it");
    let fx = Fixture::start().await;
    let (status, body) = fx
        .send(
            reqwest::Method::POST,
            "/service-tokens",
            Some(&format!("ApiKey {}", fx.owner_key)),
            Some(json!({"name": "proxy-usage", "scopes": ["llm-usage:write"]})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "mint service token: {body}");
    let service = serde_json::from_str::<Value>(&body).expect("token JSON")["token"]
        .as_str()
        .expect("token")
        .to_string();
    let token_of = |issued: Value| issued["token"].as_str().expect("token").to_string();
    let alice_device = device_id();
    let alice_token = token_of(fx.issue_device_token(&fx.alice_key, &alice_device).await);
    let alice_laptop = device_id();
    // Alice's second device.
    let alice_laptop_token = token_of(fx.issue_device_token(&fx.alice_key, &alice_laptop).await);
    let bob_device = device_id();
    let bob_token = token_of(fx.issue_device_token(&fx.bob_key, &bob_device).await);
    let session = format!("ses-direct-usage-{}", uuid::Uuid::new_v4().simple());
    let post = |items: Vec<Value>| {
        let (fx, service) = (&fx, &service);
        async move {
            let (status, body) = fx
                .send(
                    reqwest::Method::POST,
                    "/usage",
                    Some(&format!("Bearer {service}")),
                    Some(json!({"items": items})),
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let answer: Value = serde_json::from_str(&body).expect("json");
            (answer["accepted"].clone(), answer["refused"].clone())
        }
    };
    let open_events = || {
        let fx = &fx;
        let url = format!("{}/api/v1/sessions/{session}/events", fx.harness.rest_url);
        async move {
            let response = fx
                .client
                .get(url)
                .header("authorization", format!("ApiKey {}", fx.alice_key))
                .send()
                .await
                .expect("events request");
            assert_eq!(response.status(), StatusCode::OK, "Alice's stream");
            response.bytes_stream()
        }
    };

    // Before the registration Bob's device binds the id (no row yet).
    let bound = post(vec![usage_item(
        &session,
        &bob_device,
        &bob_token,
        Some("req_bob_early"),
    )])
    .await;
    log.line(format!("bob before the registration: {bound:?}"));
    assert_eq!(bound, (json!(1), json!(0)), "a session with no row binds");

    // Alice's daemon registers the session from her device.
    let response = fx
        .client
        .put(format!(
            "{}/api/v1/sessions/{session}/direct",
            fx.harness.rest_url
        ))
        .header("authorization", format!("ApiKey {}", fx.alice_key))
        .header(
            ah_rest_api_contract::DIRECT_SESSION_ORIGIN_HEADER,
            &alice_device,
        )
        .json(&json!({"status": "running", "agent": "claude-code"}))
        .send()
        .await
        .expect("register the direct session");
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    log.line(format!("registration: {status} {body}"));
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let answer = post(vec![
        usage_item(&session, &alice_device, &alice_token, None),
        usage_item(&session, &alice_device, &alice_token, Some("req_alice_1")),
    ])
    .await;
    log.line(format!("alice's device: {answer:?}"));
    assert_eq!(answer, (json!(2), json!(0)), "the origin device's records");
    // A stream follows a session's usage once a proxy bound it to the
    // stream's owner (before that it ends with the session's history, and
    // the device's feed reconnects): Alice's, opened now, follows hers.
    let live_stream = open_events().await;

    // Bob registers the same id from the same device label: a
    // re-registration, which never changes the launcher.
    let response = fx
        .client
        .put(format!(
            "{}/api/v1/sessions/{session}/direct",
            fx.harness.rest_url
        ))
        .header("authorization", format!("ApiKey {}", fx.bob_key))
        .header(
            ah_rest_api_contract::DIRECT_SESSION_ORIGIN_HEADER,
            &alice_device,
        )
        .json(&json!({"status": "running", "agent": "claude-code"}))
        .send()
        .await
        .expect("re-register the direct session");
    log.line(format!("bob's re-registration: {}", response.status()));
    assert_eq!(response.status(), StatusCode::OK, "a re-registration");
    let answer = post(vec![usage_item(
        &session,
        &bob_device,
        &bob_token,
        Some("req_bob"),
    )])
    .await;
    log.line(format!("bob's device: {answer:?}"));
    assert_eq!(answer, (json!(0), json!(1)), "another user's device");
    let answer = post(vec![usage_item(
        &session,
        &alice_laptop,
        &alice_laptop_token,
        Some("req_alice_laptop"),
    )])
    .await;
    log.line(format!("alice's other device: {answer:?}"));
    assert_eq!(answer, (json!(1), json!(0)), "the launcher's other device");
    let answer = post(vec![usage_item(
        &session,
        &alice_device,
        &alice_token,
        Some("req_alice_2"),
    )])
    .await;
    assert_eq!(
        answer,
        (json!(1), json!(0)),
        "the origin device's next record"
    );

    let ids = ["req_alice_1", "req_alice_laptop", "req_alice_2"];
    let live = read_records(live_stream, &ids).await;
    log.line(format!("live stream: {live:?}"));
    let live = live.expect("the stream opened after the binding carries the later records live");
    let late = read_records(open_events().await, &ids).await;
    log.line(format!("late stream: {late:?}"));
    let late = late.expect("a stream opened later carries them from the backlog");
    for text in [&live, &late] {
        assert!(
            !text.contains("req_bob"),
            "never another user's records, the replaced binding's included: {text}"
        );
    }
}

/// What `stream` carried up to the last of `ids`, within 10 s; `Err` with
/// what it carried when it ended or the time ran out first.
async fn read_records<B: AsRef<[u8]>>(
    stream: impl futures::Stream<Item = reqwest::Result<B>>,
    ids: &[&str],
) -> Result<String, String> {
    use futures::StreamExt as _;
    let mut stream = std::pin::pin!(stream);
    let mut text = String::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    while !ids.iter().all(|id| text.contains(id)) {
        match tokio::time::timeout_at(deadline, stream.next()).await {
            Ok(Some(Ok(chunk))) => text.push_str(&String::from_utf8_lossy(chunk.as_ref())),
            other => {
                let ended = other.map(|next| next.map(|chunk| chunk.map(|_| ())));
                return Err(format!(
                    "the stream ended without {ids:?}: {ended:?}; got {text}"
                ));
            }
        }
    }
    Ok(text)
}

/// A service token with the `llm-usage:write` scope, minted with the owner key.
async fn usage_writer(fx: &Fixture) -> String {
    let (status, body) = fx
        .send(
            reqwest::Method::POST,
            "/service-tokens",
            Some(&format!("ApiKey {}", fx.owner_key)),
            Some(json!({"name": "proxy-usage", "scopes": ["llm-usage:write"]})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "mint service token: {body}");
    serde_json::from_str::<Value>(&body).expect("token JSON")["token"]
        .as_str()
        .expect("token")
        .to_string()
}

/// `POST /api/v1/llm-proxy/usage` with `service`; the `(accepted, refused)`
/// counts of a `200` answer.
async fn post_usage_items(fx: &Fixture, service: &str, items: Vec<Value>) -> (Value, Value) {
    let (status, body) = fx
        .send(
            reqwest::Method::POST,
            "/usage",
            Some(&format!("Bearer {service}")),
            Some(json!({ "items": items })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "usage post: {body}");
    let answer: Value = serde_json::from_str(&body).expect("usage answer JSON");
    (answer["accepted"].clone(), answer["refused"].clone())
}

/// `GET /api/v1/sessions/{session}/events` with the API key `key`.
async fn open_session_events(fx: &Fixture, key: &str, session: &str) -> reqwest::Response {
    fx.client
        .get(format!(
            "{}/api/v1/sessions/{session}/events",
            fx.harness.rest_url
        ))
        .header("authorization", format!("ApiKey {key}"))
        .send()
        .await
        .expect("events request")
}

/// The owner the hub has stored for `session`'s usage binding, waiting up to
/// ten seconds for its writer, which stores bindings after the post that
/// made them is answered (read-only inspection of the server's database).
async fn wait_for_stored_binding(fx: &Fixture, session: &str) -> Option<String> {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        let user: Option<Option<String>> = sqlx::query_scalar(
            "SELECT user_id FROM llm_proxy_usage_bindings WHERE ah_session_id = ?",
        )
        .bind(session)
        .fetch_optional(fx.harness.db.pool())
        .await
        .expect("read the stored bindings");
        if let Some(user) = user {
            return user;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the binding of {session} was not stored within ten seconds"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// LRC-AREQ1, "A binding outlasts a hub restart" (operator decision of
/// 2026-11-18, "Persist bindings in the DB"; issue
/// `2026-11-18-a-hub-restart-forgets-every-remote-proxy-usage-binding-...`).
/// The remote proxy announces a capture session once. Before the fix a
/// restarted hub forgot the binding that announcement made, and answered the
/// owner's recorder `404` on every reconnect until the agent's next request.
/// Here the session the hub holds no row for is bound to Alice, the hub
/// restarts over the same database, and with no new item Alice's stream is
/// still served, Bob is still refused, and Alice's next record reaches her
/// open stream. The records the old process held are gone (they lived in its
/// memory); only the binding is stored.
#[tokio::test]
async fn a_bound_rowless_session_keeps_its_event_stream_across_a_hub_restart() {
    use futures::StreamExt as _;
    let mut log =
        TestLog::new("a_bound_rowless_session_keeps_its_event_stream_across_a_hub_restart");
    let fx = Fixture::start().await;
    let service = usage_writer(&fx).await;
    let alice_device = device_id();
    let alice_token = fx.issue_device_token(&fx.alice_key, &alice_device).await["token"]
        .as_str()
        .expect("token")
        .to_string();
    let bob_device = device_id();
    let bob_token = fx.issue_device_token(&fx.bob_key, &bob_device).await["token"]
        .as_str()
        .expect("token")
        .to_string();
    let session = "ses-usage-restart-1";

    // The proxy's opening notice and one record: the session is Alice's.
    let counts = post_usage_items(
        &fx,
        &service,
        vec![
            usage_item(session, &alice_device, &alice_token, None),
            usage_item(session, &alice_device, &alice_token, Some("req_before")),
        ],
    )
    .await;
    assert_eq!(
        counts,
        (json!(2), json!(0)),
        "the opening notice and a record"
    );
    assert_eq!(
        wait_for_stored_binding(&fx, session).await.as_deref(),
        Some("alice"),
        "the binding is stored with its owner"
    );
    let before = open_session_events(&fx, &fx.alice_key, session).await;
    assert_eq!(
        before.status(),
        StatusCode::OK,
        "the owner's stream before the restart"
    );
    drop(before);

    let fx = fx.restart().await;

    // No item since the restart: the owner's recorder reconnects and is served.
    let after = open_session_events(&fx, &fx.alice_key, session).await;
    let status = after.status();
    log.line(format!("owner after the restart: {status}"));
    assert_eq!(
        status,
        StatusCode::OK,
        "the owner's stream after a hub restart, with no new item: {}",
        after.text().await.unwrap_or_default()
    );
    // The reloaded binding keeps its owner: another user is still refused.
    let bobs = open_session_events(&fx, &fx.bob_key, session).await;
    assert_eq!(
        bobs.status(),
        StatusCode::NOT_FOUND,
        "another user after the restart"
    );
    // ... and so are another owner's items.
    let counts = post_usage_items(
        &fx,
        &service,
        vec![usage_item(
            session,
            &bob_device,
            &bob_token,
            Some("req_forged"),
        )],
    )
    .await;
    assert_eq!(
        counts,
        (json!(0), json!(1)),
        "another owner's item after the restart"
    );

    // The owner's next record reaches the stream that was opened before it.
    let counts = post_usage_items(
        &fx,
        &service,
        vec![usage_item(
            session,
            &alice_device,
            &alice_token,
            Some("req_after"),
        )],
    )
    .await;
    assert_eq!(
        counts,
        (json!(1), json!(0)),
        "the owner's record after the restart"
    );
    let mut stream = after.bytes_stream();
    let mut text = String::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    while !text.contains("req_after") {
        match tokio::time::timeout_at(deadline, stream.next()).await {
            Ok(Some(Ok(chunk))) => text.push_str(&String::from_utf8_lossy(&chunk)),
            other => panic!("the stream ended without the record: {other:?}; got {text}"),
        }
    }
    log.line(format!("stream: {text}"));
    assert!(
        !text.contains("req_before") && !text.contains("req_forged"),
        "only the binding outlasts the restart, and only the owner's records are sent: {text}"
    );
}

/// LRC-AREQ1, "A binding outlasts a hub restart": only for its day. A stored
/// binding whose owner last posted more than a day ago is not reloaded (its
/// owner's stream is `404` after the restart) and its row is deleted. The row
/// is written through the production store with a time 25 hours back, because
/// waiting out the day is not a test (duration reduction).
#[tokio::test]
async fn a_binding_past_its_day_is_not_reloaded_after_a_hub_restart() {
    let fx = Fixture::start().await;
    let alice_device = device_id();
    let session = "ses-usage-restart-expired";
    let now_ms = chrono::Utc::now().timestamp_millis();
    let stale = ah_local_db::ProxyUsageBinding {
        org_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
        ah_session_id: session.to_string(),
        user_id: Some("alice".to_string()),
        device_id: alice_device.clone(),
        capture_session_id: "cs-expired".to_string(),
        last_item_at_ms: now_ms - 25 * 60 * 60 * 1000,
    };
    let fresh = ah_local_db::ProxyUsageBinding {
        ah_session_id: "ses-usage-restart-fresh".to_string(),
        last_item_at_ms: now_ms - 23 * 60 * 60 * 1000,
        ..stale.clone()
    };
    let store = ah_local_db::ProxyUsageBindingStore::new(fx.harness.db.pool());
    store.upsert(&stale).await.expect("store the stale binding");
    store.upsert(&fresh).await.expect("store the fresh binding");

    let fx = fx.restart().await;

    let expired = open_session_events(&fx, &fx.alice_key, session).await;
    assert_eq!(
        expired.status(),
        StatusCode::NOT_FOUND,
        "a binding past its day is not reloaded"
    );
    let kept = open_session_events(&fx, &fx.alice_key, "ses-usage-restart-fresh").await;
    assert_eq!(
        kept.status(),
        StatusCode::OK,
        "a binding within its day is reloaded"
    );
    let rows: Vec<String> =
        sqlx::query_scalar("SELECT ah_session_id FROM llm_proxy_usage_bindings ORDER BY 1")
            .fetch_all(fx.harness.db.pool())
            .await
            .expect("stored bindings");
    assert_eq!(
        rows,
        vec!["ses-usage-restart-fresh".to_string()],
        "the expired row is deleted"
    );
}

/// Alice's event stream of `session` once it carried every one of `ids`, read
/// one more second so a copy queued after them is caught too.
async fn alice_stream_text(fx: &Fixture, session: &str, ids: &[&str]) -> String {
    use futures::StreamExt as _;
    let response = fx
        .client
        .get(format!(
            "{}/api/v1/sessions/{session}/events",
            fx.harness.rest_url
        ))
        .header("authorization", format!("ApiKey {}", fx.alice_key))
        .send()
        .await
        .expect("events request");
    assert_eq!(response.status(), StatusCode::OK, "alice's stream");
    let mut stream = Box::pin(response.bytes_stream());
    let mut text = read_records(&mut stream, ids).await.unwrap_or_else(|error| panic!("{error}"));
    let settle = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
    while let Ok(Some(Ok(chunk))) = tokio::time::timeout_at(settle, stream.next()).await {
        text.push_str(&String::from_utf8_lossy(&chunk));
    }
    text
}

/// LRC-AREQ1 re-posts (`POST /api/v1/llm-proxy/usage`, "Re-posts"): the proxy
/// posts a batch again when it got no answer, without knowing whether the hub
/// took it. Here the hub took it: the re-post is answered as taken, item for
/// item, and the session's stream carries each record once. A later batch
/// that repeats one record beside a new one adds only the new one.
///
/// The hub cannot tell a re-post after a timeout from any other second post
/// of the same records, so posting the batch twice is that case exactly; the
/// proxy's timeout itself is driven in llm-api-proxy's
/// `tests/usage_feed_reposts.rs`.
#[tokio::test]
async fn a_reposted_usage_batch_the_hub_took_adds_no_record() {
    let mut log = TestLog::new("a_reposted_usage_batch_the_hub_took_adds_no_record");
    let fx = Fixture::start().await;
    let service = usage_writer(&fx).await;
    let device = device_id();
    let token = fx.issue_device_token(&fx.alice_key, &device).await["token"]
        .as_str()
        .expect("token")
        .to_string();
    let session = "ses-repost-taken";
    let batch = [
        usage_item(session, &device, &token, None),
        usage_item(session, &device, &token, Some("req_repost_a")),
        usage_item(session, &device, &token, Some("req_repost_b")),
    ];
    let first = post_usage_items(&fx, &service, batch.to_vec()).await;
    log.line(format!("first post: {first:?}"));
    assert_eq!(first, (json!(3), json!(0)), "the first post");
    let again = post_usage_items(&fx, &service, batch.to_vec()).await;
    log.line(format!("re-post: {again:?}"));
    assert_eq!(
        again,
        (json!(3), json!(0)),
        "a re-post is answered as taken, so the proxy stops"
    );
    let mixed = post_usage_items(
        &fx,
        &service,
        vec![
            usage_item(session, &device, &token, Some("req_repost_b")),
            usage_item(session, &device, &token, Some("req_repost_c")),
        ],
    )
    .await;
    assert_eq!(mixed, (json!(2), json!(0)), "a repeated and a new record");
    let text = alice_stream_text(
        &fx,
        session,
        &["req_repost_a", "req_repost_b", "req_repost_c"],
    )
    .await;
    log.line(format!("stream: {text}"));
    for id in ["req_repost_a", "req_repost_b", "req_repost_c"] {
        assert_eq!(
            text.matches(id).count(),
            1,
            "{id} once on the stream: {text}"
        );
    }
}

/// LRC-AREQ1 re-posts, the other side: a post the hub took only part of (the
/// server drops a handler whose client went away, and the items it had
/// attached stay) or none of. The whole batch posted again is taken with each
/// record exactly once.
#[tokio::test]
async fn a_reposted_usage_batch_the_hub_took_part_of_is_taken_once() {
    let mut log = TestLog::new("a_reposted_usage_batch_the_hub_took_part_of_is_taken_once");
    let fx = Fixture::start().await;
    let service = usage_writer(&fx).await;
    let device = device_id();
    let token = fx.issue_device_token(&fx.alice_key, &device).await["token"]
        .as_str()
        .expect("token")
        .to_string();
    let session = "ses-repost-partial";
    let batch = [
        usage_item(session, &device, &token, None),
        usage_item(session, &device, &token, Some("req_part_a")),
        usage_item(session, &device, &token, Some("req_part_b")),
        usage_item(session, &device, &token, Some("req_part_c")),
    ];
    // The part the hub took before the post was cut.
    let part = post_usage_items(&fx, &service, batch[..2].to_vec()).await;
    assert_eq!(part, (json!(2), json!(0)), "the part taken");
    let whole = post_usage_items(&fx, &service, batch.to_vec()).await;
    log.line(format!("re-post: {whole:?}"));
    assert_eq!(whole, (json!(4), json!(0)), "the whole batch again");
    // A session the hub took none of: its re-post is its first post.
    let untouched = "ses-repost-none";
    let none_taken = [
        usage_item(untouched, &device, &token, Some("req_none_a")),
        usage_item(untouched, &device, &token, Some("req_none_b")),
    ];
    assert_eq!(
        post_usage_items(&fx, &service, none_taken.to_vec()).await,
        (json!(2), json!(0)),
        "a batch the hub never took"
    );
    let text = alice_stream_text(&fx, session, &["req_part_a", "req_part_b", "req_part_c"]).await;
    log.line(format!("stream: {text}"));
    for id in ["req_part_a", "req_part_b", "req_part_c"] {
        assert_eq!(
            text.matches(id).count(),
            1,
            "{id} once on the stream: {text}"
        );
    }
    let text = alice_stream_text(&fx, untouched, &["req_none_a", "req_none_b"]).await;
    for id in ["req_none_a", "req_none_b"] {
        assert_eq!(
            text.matches(id).count(),
            1,
            "{id} once on the stream: {text}"
        );
    }
}

/// M2f (LLM-Request-Capture.md LRC-AREQ1, "Record numbers"; REST-Service/API.md
/// `POST /api/v1/llm-proxy/usage`): the hub takes an item that carries the
/// proxy's `seq` and, from a proxy that predates it, one that does not; and it
/// refuses a malformed item's batch with `400`, the stable code
/// `llm_usage_item_invalid` and the item's index, naming no record content, so
/// the proxy can split the batch and log why.
#[tokio::test]
async fn usage_items_carry_seq_and_a_malformed_item_is_named_by_its_index() {
    let fx = TenantFixture::start().await;
    let service = usage_service(&fx).await;
    let (device, token) = fx.device(&fx.member_a).await;
    let session = format!("ses-seq-{}", uuid::Uuid::new_v4());

    let mut numbered = usage_item(&session, &device, &token, Some("req_seq_1"));
    numbered["seq"] = json!(1);
    let unnumbered = usage_item(&session, &device, &token, Some("req_seq_2"));
    let (accepted, refused) = usage_post(&fx, &service, vec![numbered, unnumbered]).await;
    assert_eq!(
        (accepted, refused),
        (json!(2), json!(0)),
        "an item with seq and one without are both taken"
    );

    let good = usage_item(&session, &device, &token, Some("req_seq_3"));
    let mut bad = usage_item(&session, &device, &token, Some(""));
    bad["record"]["model"] = json!("model-name-that-must-not-leak");
    let (status, body) = fx
        .send(
            reqwest::Method::POST,
            "/usage",
            &format!("Bearer {service}"),
            Some(json!({"items": [good, bad]})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "llm_usage_item_invalid", "{body}");
    assert_eq!(body["itemIndex"], 1, "{body}");
    assert!(
        !body.to_string().contains("model-name-that-must-not-leak"),
        "the refusal names no record content: {body}"
    );
}

/// The stored usage rows of `session` (read-only inspection of the server's
/// database).
async fn stored_usage_rows(fx: &Fixture, session: &str) -> i64 {
    let sql = ah_local_db::dialect::portable(
        fx.harness.db.pool(),
        "SELECT COUNT(*) FROM llm_proxy_usage_records WHERE ah_session_id = ?",
    )
    .await
    .expect("portable SQL");
    sqlx::query_scalar::<sqlx::Any, i64>(&sql)
        .bind(session)
        .fetch_one(fx.harness.db.pool())
        .await
        .expect("count stored usage rows")
}

/// Alice's records `req_<tag>_<n>` numbered `n` for each `n` in `seqs`.
fn numbered_items(
    session: &str,
    device: &str,
    token: &str,
    tag: &str,
    seqs: std::ops::RangeInclusive<u64>,
) -> Vec<Value> {
    seqs.map(|n| {
        let mut item = usage_item(session, device, token, Some(&format!("req_{tag}_{n}")));
        item["seq"] = json!(n);
        item
    })
    .collect()
}

/// Where each of `ids` first appears in `text`; panics on one that is absent.
fn positions(text: &str, ids: &[String]) -> Vec<usize> {
    ids.iter()
        .map(|id| text.find(&format!("\"{id}\"")).unwrap_or_else(|| panic!("{id} absent: {text}")))
        .collect()
}

/// LRC-AREQ7 (M2g): with `llm-proxy.persist-usage` on, a usage record the hub
/// answered `200` for outlives a hub restart that comes before any reader.
/// Five records of one capture session (`seq` 1-5) are posted and answered;
/// their rows are committed before the answer (counted at once, with no
/// writer to wait for); the hub restarts; Alice's stream, opened only then,
/// carries all five in `seq` order. A re-post of the five after the restart
/// is answered as taken (`accepted` 5), adds no row and is not sent again.
/// Control: with the setting off, the same run's stream carries none of the
/// five, only the next record (`seq` 6), which is the gap the recorder marks
/// (its marking is M2f's, `usage_record_numbers_e2e`).
#[tokio::test]
async fn a_hub_restart_between_post_and_read_loses_no_usage_record() {
    let mut log = TestLog::new("a_hub_restart_between_post_and_read_loses_no_usage_record");
    for persist in [true, false] {
        let fx = Fixture::start_configured(|config| config.llm_proxy_persist_usage = persist).await;
        let service = usage_writer(&fx).await;
        let device = device_id();
        let token = fx.issue_device_token(&fx.alice_key, &device).await["token"]
            .as_str()
            .expect("token")
            .to_string();
        let session = format!("ses-persist-{persist}-{}", uuid::Uuid::new_v4());
        let tag = if persist { "on" } else { "off" };

        let counts = post_usage_items(
            &fx,
            &service,
            vec![usage_item(&session, &device, &token, None)],
        )
        .await;
        assert_eq!(counts, (json!(1), json!(0)), "the opening notice");
        let five = numbered_items(&session, &device, &token, tag, 1..=5);
        let counts = post_usage_items(&fx, &service, five.clone()).await;
        assert_eq!(
            counts,
            (json!(5), json!(0)),
            "persist={persist}: the five records"
        );
        let rows = stored_usage_rows(&fx, &session).await;
        log.line(format!("persist={persist}: rows after the answer: {rows}"));
        assert_eq!(
            rows,
            if persist { 5 } else { 0 },
            "persist={persist}: committed before the answer, and the notice is not a row"
        );

        let fx = fx.restart().await;
        let stream = open_session_events(&fx, &fx.alice_key, &session).await;
        assert_eq!(
            stream.status(),
            StatusCode::OK,
            "persist={persist}: Alice's stream"
        );

        if persist {
            // The negative control: a re-post of the five after the restart
            // is taken, stores nothing and is not forwarded again.
            let counts = post_usage_items(&fx, &service, five).await;
            assert_eq!(counts, (json!(5), json!(0)), "the re-post is taken");
            assert_eq!(
                stored_usage_rows(&fx, &session).await,
                5,
                "the re-post adds no row"
            );
        }
        let next = numbered_items(&session, &device, &token, tag, 6..=6);
        let counts = post_usage_items(&fx, &service, next).await;
        assert_eq!(
            counts,
            (json!(1), json!(0)),
            "persist={persist}: the next record"
        );

        let next_id = format!("req_{tag}_6");
        let text = read_records(stream.bytes_stream(), &[next_id.as_str()])
            .await
            .unwrap_or_else(|error| panic!("persist={persist}: {error}"));
        log.line(format!("persist={persist}: stream: {text}"));
        let ids: Vec<String> = (1..=5).map(|n| format!("req_{tag}_{n}")).collect();
        if persist {
            let at = positions(&text, &ids);
            assert!(
                at.windows(2).all(|pair| pair[0] < pair[1]),
                "in seq order: {text}"
            );
            assert!(
                at[4] < text.find(&format!("\"{next_id}\"")).expect("next"),
                "the stored rows come before the live record: {text}"
            );
            for id in &ids {
                assert_eq!(
                    text.matches(&format!("\"{id}\"")).count(),
                    1,
                    "{id} is sent once, the re-post not again: {text}"
                );
            }
        } else {
            // Vacuity guard: without the setting the restart does lose them,
            // so the test above can fail.
            for id in &ids {
                assert!(
                    !text.contains(id.as_str()),
                    "persist=off keeps nothing: {text}"
                );
            }
        }
    }
}

/// LRC-AREQ7, "The hub answers before the proxy gives up": with the
/// setting on and the database's write lock held past the 5-second bound, a
/// post is answered `503` with `Retry-After` and none of its rows is
/// visible; while four such posts wait, a fifth finds no writer free and is
/// answered `429` with `Retry-After` at once, without trying. Once the lock
/// is released the re-post is answered `200` and all of its rows are
/// committed. In this mode, too, a malformed record refuses its post with
/// `400 llm_usage_item_invalid` naming its index, and stores nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_busy_hub_answers_transiently_and_never_acknowledges_an_uncommitted_post() {
    let mut log =
        TestLog::new("a_busy_hub_answers_transiently_and_never_acknowledges_an_uncommitted_post");
    let fx = Fixture::start_configured(|config| config.llm_proxy_persist_usage = true).await;
    let service = usage_writer(&fx).await;
    let device = device_id();
    let token = fx.issue_device_token(&fx.alice_key, &device).await["token"]
        .as_str()
        .expect("token")
        .to_string();
    let session = format!("ses-busy-{}", uuid::Uuid::new_v4());
    let items = numbered_items(&session, &device, &token, "busy", 1..=3);
    let post = |items: Vec<Value>| {
        let fx = &fx;
        let service = service.clone();
        async move {
            let response = fx
                .client
                .post(format!("{}/api/v1/llm-proxy/usage", fx.harness.rest_url))
                .header("authorization", format!("Bearer {service}"))
                .json(&json!({ "items": items }))
                .send()
                .await
                .expect("usage post");
            let status = response.status();
            let retry_after = response
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .map(|value| value.to_str().unwrap_or_default().to_string());
            let body: Value = response.json().await.unwrap_or(Value::Null);
            (status, retry_after, body)
        }
    };

    // Hold the write lock: a transaction on the hub's own database that has
    // written and not committed.
    let mut holder = fx.harness.db.pool().begin().await.expect("begin the holder");
    let holder_row = ah_local_db::StoredUsageRecord {
        org_id: "holder-org".to_string(),
        ah_session_id: "holder".to_string(),
        request_id: "holder".to_string(),
        seq: None,
        capture_session_id: "holder".to_string(),
        user_id: None,
        device_id: "holder".to_string(),
        record_json: "{}".to_string(),
        written_at_ms: 0,
    };
    ah_local_db::ProxyUsageRecordStore::insert_new(&mut holder, &[holder_row])
        .await
        .expect("take the write lock");

    let started = std::time::Instant::now();
    let waiting = futures::future::join_all((0..4).map(|_| post(items.clone())));
    let saturated = async {
        // The four take every writer before the fifth is sent.
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        post(items.clone()).await
    };
    let (waited, fifth) = tokio::join!(waiting, saturated);
    log.line(format!(
        "waited: {waited:?}; fifth: {fifth:?}; after {:?}",
        started.elapsed()
    ));
    for (status, retry_after, body) in &waited {
        assert_eq!(
            *status,
            StatusCode::SERVICE_UNAVAILABLE,
            "past the bound: {body}"
        );
        assert!(retry_after.is_some(), "503 carries Retry-After: {body}");
    }
    assert!(
        started.elapsed() < std::time::Duration::from_secs(9),
        "answered before the proxy's 10-second limit: {:?}",
        started.elapsed()
    );
    let (status, retry_after, body) = &fifth;
    assert_eq!(
        *status,
        StatusCode::TOO_MANY_REQUESTS,
        "no writer free: {body}"
    );
    assert!(retry_after.is_some(), "429 carries Retry-After: {body}");
    holder.rollback().await.expect("release the write lock");
    assert_eq!(
        stored_usage_rows(&fx, &session).await,
        0,
        "no row of a post the hub did not answer 200"
    );

    let (status, _, body) = post(items.clone()).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the re-post once the lock is free: {body}"
    );
    assert_eq!(body["accepted"], json!(3), "{body}");
    assert_eq!(
        stored_usage_rows(&fx, &session).await,
        3,
        "all of its rows are committed"
    );

    let mut bad = numbered_items(&session, &device, &token, "bad", 4..=5);
    bad[1]["record"]["requestId"] = json!("");
    let (status, _, body) = post(bad).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "llm_usage_item_invalid", "{body}");
    assert_eq!(body["itemIndex"], 1, "{body}");
    assert_eq!(
        stored_usage_rows(&fx, &session).await,
        3,
        "a refused post stores nothing"
    );
}

/// LRC-AREQ7, "A retention bound": with `usage-retention-days` 1, the sweep
/// deletes a row written two days ago and keeps one written today (the
/// clock is the sweep's parameter); deleting a session through the API
/// deletes its rows and no other session's.
#[tokio::test]
async fn stored_usage_records_expire_after_the_retention_bound() {
    let fx = Fixture::start_configured(|config| {
        config.llm_proxy_persist_usage = true;
        config.llm_proxy_usage_retention_days = std::num::NonZeroU32::new(1).expect("1");
    })
    .await;
    let pool = fx.harness.db.pool();
    let day_ms = 24 * 60 * 60 * 1000_i64;
    let now_ms = chrono::Utc::now().timestamp_millis();
    let row = |session: &str, request: &str, written_at_ms: i64| ah_local_db::StoredUsageRecord {
        org_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
        ah_session_id: session.to_string(),
        request_id: request.to_string(),
        seq: Some(1),
        capture_session_id: "cs".to_string(),
        user_id: Some("alice".to_string()),
        device_id: "d".to_string(),
        record_json: "{}".to_string(),
        written_at_ms,
    };
    let mut request = RestHarness::sample_task_request();
    request.org_id = None;
    let deleted_session = fx
        .harness
        .session_store
        .create_session(&request)
        .await
        .expect("create the session")
        .into_iter()
        .next()
        .expect("a session");
    let mut tx = pool.begin().await.expect("begin");
    ah_local_db::ProxyUsageRecordStore::insert_new(
        &mut tx,
        &[
            row("kept", "old", now_ms - 2 * day_ms),
            row("kept", "new", now_ms),
            row(&deleted_session, "gone", now_ms),
        ],
    )
    .await
    .expect("insert");
    tx.commit().await.expect("commit");

    let swept = ah_rest_server::proxy_usage::sweep_stored_usage(
        pool,
        std::num::NonZeroU32::new(1).expect("1"),
        now_ms,
    )
    .await
    .expect("sweep");
    assert_eq!(swept, 1, "the row two days old");
    assert_eq!(stored_usage_rows(&fx, "kept").await, 1, "today's row stays");

    let response = fx
        .client
        .delete(format!(
            "{}/api/v1/sessions/{deleted_session}",
            fx.harness.rest_url
        ))
        .header("authorization", format!("ApiKey {}", fx.owner_key))
        .send()
        .await
        .expect("delete request");
    let status = response.status();
    assert!(
        status.is_success(),
        "delete the session: {status} {}",
        response.text().await.unwrap_or_default()
    );
    assert_eq!(
        stored_usage_rows(&fx, &deleted_session).await,
        0,
        "its rows go with it"
    );
    assert_eq!(
        stored_usage_rows(&fx, "kept").await,
        1,
        "another session's rows stay"
    );
}

/// A hub database on PostgreSQL as the open server runs on it
/// (single-owner PostgreSQL mode): a fresh database owned by a fresh ordinary
/// role (`NOSUPERUSER NOBYPASSRLS`), so no superuser right hides a privilege
/// the server's own role lacks. The cluster's superuser URL is
/// `DATABASE_URL` (`scripts/with-ephemeral-postgres.sh`); PostgreSQL is
/// mandatory, and its absence fails the test rather than skipping half of it.
struct OwnedPostgres {
    name: String,
    /// The URL the hub connects with, as the owner role.
    url: String,
}

impl OwnedPostgres {
    fn admin_url() -> String {
        let url = std::env::var("DATABASE_URL").expect(
            "DATABASE_URL must name the ephemeral PostgreSQL the test recipes provide; \
             refusing a vacuous pass",
        );
        assert!(
            url.starts_with("postgres"),
            "DATABASE_URL must be PostgreSQL, got {url}"
        );
        url
    }

    async fn connect(url: &str) -> sqlx::AnyPool {
        sqlx::any::install_default_drivers();
        sqlx::any::AnyPoolOptions::new()
            .max_connections(2)
            .acquire_timeout(std::time::Duration::from_secs(20))
            .connect(url)
            .await
            .unwrap_or_else(|error| panic!("connect to {url}: {error}"))
    }

    /// A pool of its own on `url` (SQLite or PostgreSQL).
    async fn connect_any(url: &str) -> sqlx::AnyPool {
        Self::connect(url).await
    }

    async fn create() -> Self {
        let admin_url = Self::admin_url();
        let name = format!("hub_{}", uuid::Uuid::new_v4().simple());
        let admin = Self::connect(&admin_url).await;
        for statement in [
            format!("CREATE ROLE {name} LOGIN NOSUPERUSER NOBYPASSRLS"),
            format!("CREATE DATABASE {name} OWNER {name}"),
        ] {
            sqlx::query(&statement).execute(&admin).await.expect(&statement);
        }
        admin.close().await;
        let authority = admin_url
            .split_once("://")
            .and_then(|(_, rest)| rest.split_once('@'))
            .and_then(|(_, rest)| rest.split_once('/'))
            .map(|(authority, _)| authority.to_string())
            .expect("DATABASE_URL has the shape postgres://user@host:port/db");
        Self {
            url: format!("postgres://{name}@{authority}/{name}"),
            name,
        }
    }

    async fn drop_it(&self) {
        let admin = Self::connect(&Self::admin_url()).await;
        let _ = sqlx::query(&format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
            self.name
        ))
        .execute(&admin)
        .await;
        let _ = sqlx::query(&format!("DROP ROLE IF EXISTS {}", self.name)).execute(&admin).await;
    }
}

/// The stored usage rows of `session` read through `pool`, a connection of
/// its own (not the hub's), as `request_id` in the reading order.
async fn rows_seen_elsewhere(pool: &sqlx::AnyPool, session: &str) -> Vec<String> {
    let sql = ah_local_db::dialect::portable(
        pool,
        "SELECT request_id FROM llm_proxy_usage_records WHERE ah_session_id = ? \
         ORDER BY request_id",
    )
    .await
    .expect("portable SQL");
    sqlx::query_scalar::<sqlx::Any, String>(&sql)
        .bind(session)
        .fetch_all(pool)
        .await
        .expect("read the rows from a second connection")
}

/// LRC-AREQ7 on both database backends (M2g; hub-ha's PostgreSQL check): the
/// real hub with `llm-proxy.persist-usage` on, over a SQLite file and over
/// PostgreSQL in the open server's own mode (single-owner, the database owned
/// by an ordinary role, `Database::open_single_owner_postgres`). On each:
///
/// 1. one post carrying the same request twice and a later re-post of two of
///    its records add each row once (the batched
///    `INSERT … ON CONFLICT DO NOTHING`), and both posts are answered as taken;
/// 2. when a post returns `200` its rows are readable from a connection of the
///    test's own (committed before the answer);
/// 3. after a restart, the owner's stream carries the rows by capture session
///    then `seq`, a record without `seq` after the numbered ones of its
///    capture session, then the live record;
/// 4. the retention sweep deletes the rows past the bound, and a session's
///    delete removes its rows alone;
/// 5. all of it on the HA hub's path (hub-ha, FHA-M10): PostgreSQL is opened
///    with `Database::open_single_owner_postgres`, what `AH_HUB_POSTGRES_URL`
///    selects (`ensure_no_hosted_security_layer`, the migrations and
///    `SingleOwnerTenantContext`), as a role that owns the database and is
///    neither superuser nor `BYPASSRLS`; the batch, the replay and the sweep
///    all run through it.
///
/// SQLite sorts a NULL `seq` first and PostgreSQL's ascending order sorts it
/// last; the reading query orders it explicitly (unnumbered last), which
/// item 3 holds on both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stored_usage_records_behave_the_same_on_both_backends() {
    let mut log = TestLog::new("stored_usage_records_behave_the_same_on_both_backends");
    let sqlite_dir = tempfile::tempdir().expect("temp dir");
    let sqlite_path = sqlite_dir.path().join("hub.sqlite");
    let postgres = OwnedPostgres::create().await;
    let backends: Vec<(&str, Arc<ah_local_db::Database>, String)> = vec![
        (
            "sqlite",
            Arc::new(
                ah_local_db::Database::open_sqlite_path(
                    &sqlite_path,
                    &ah_local_db::PoolConfig::default(),
                )
                .await
                .expect("open SQLite"),
            ),
            format!("sqlite://{}?mode=rw", sqlite_path.display()),
        ),
        (
            "postgres",
            Arc::new(
                ah_local_db::Database::open_single_owner_postgres(
                    &postgres.url,
                    &ah_local_db::PoolConfig::default(),
                )
                .await
                .expect("open the owner's PostgreSQL in single-owner mode"),
            ),
            postgres.url.clone(),
        ),
    ];
    for (backend, db, url) in backends {
        let elsewhere = OwnedPostgres::connect_any(&url).await;
        let fx = Fixture::start_on_database(
            |config| config.llm_proxy_persist_usage = true,
            Arc::clone(&db),
        )
        .await;
        let service = usage_writer(&fx).await;
        let device = device_id();
        let token = fx.issue_device_token(&fx.alice_key, &device).await["token"]
            .as_str()
            .expect("token")
            .to_string();
        let session = format!("ses-backends-{backend}-{}", uuid::Uuid::new_v4());
        let item = |request: &str, capture: &str, seq: Option<u64>| {
            let mut item = usage_item(&session, &device, &token, Some(request));
            item["capture_session_id"] = json!(capture);
            if let Some(seq) = seq {
                item["seq"] = json!(seq);
            }
            item
        };

        let counts = post_usage_items(
            &fx,
            &service,
            vec![usage_item(&session, &device, &token, None)],
        )
        .await;
        assert_eq!(
            counts,
            (json!(1), json!(0)),
            "{backend}: the opening notice"
        );
        // (1, 2) The same request twice in one post; numbered and unnumbered
        // records of two capture sessions, out of order.
        let batch = vec![
            item("req_a2", "csA", Some(2)),
            item("req_b1", "csB", Some(1)),
            item("req_anon", "csA", None),
            item("req_a1", "csA", Some(1)),
            item("req_a1", "csA", Some(1)),
        ];
        let counts = post_usage_items(&fx, &service, batch).await;
        assert_eq!(
            counts,
            (json!(5), json!(0)),
            "{backend}: all taken, the repeat included"
        );
        let rows = rows_seen_elsewhere(&elsewhere, &session).await;
        log.line(format!(
            "{backend}: rows seen elsewhere after the answer: {rows:?}"
        ));
        assert_eq!(
            rows,
            ["req_a1", "req_a2", "req_anon", "req_b1"],
            "{backend}: committed before the answer, each request once"
        );
        let counts = post_usage_items(
            &fx,
            &service,
            vec![
                item("req_a1", "csA", Some(1)),
                item("req_b1", "csB", Some(1)),
            ],
        )
        .await;
        assert_eq!(
            counts,
            (json!(2), json!(0)),
            "{backend}: a re-post is taken"
        );
        assert_eq!(
            rows_seen_elsewhere(&elsewhere, &session).await.len(),
            4,
            "{backend}: a re-post adds no row"
        );

        // (3) The reading order after a restart.
        let fx = fx.restart().await;
        let stream = open_session_events(&fx, &fx.alice_key, &session).await;
        assert_eq!(
            stream.status(),
            StatusCode::OK,
            "{backend}: the owner's stream"
        );
        let counts = post_usage_items(&fx, &service, vec![item("req_live", "csB", Some(2))]).await;
        assert_eq!(counts, (json!(1), json!(0)), "{backend}: the live record");
        let text = read_records(stream.bytes_stream(), &["req_live"])
            .await
            .unwrap_or_else(|error| panic!("{backend}: {error}"));
        log.line(format!("{backend}: stream: {text}"));
        let order: Vec<String> = ["req_a1", "req_a2", "req_anon", "req_b1", "req_live"]
            .iter()
            .map(|id| id.to_string())
            .collect();
        let at = positions(&text, &order);
        assert!(
            at.windows(2).all(|pair| pair[0] < pair[1]),
            "{backend}: by capture session, then seq, unnumbered last, then live: {at:?} {text}"
        );

        // (4) The sweep and a session's delete.
        let pool = db.pool();
        let swept = ah_rest_server::proxy_usage::sweep_stored_usage(
            pool,
            std::num::NonZeroU32::new(1).expect("1"),
            chrono::Utc::now().timestamp_millis() - 1,
        )
        .await
        .expect("sweep");
        assert_eq!(swept, 0, "{backend}: nothing within the bound is swept");
        let other = format!("ses-other-{backend}-{}", uuid::Uuid::new_v4());
        let mut tx = pool.begin().await.expect("begin");
        ah_local_db::ProxyUsageRecordStore::insert_new(
            &mut tx,
            &[ah_local_db::StoredUsageRecord {
                org_id: "org-sweep".to_string(),
                ah_session_id: other.clone(),
                request_id: "req_old".to_string(),
                seq: Some(1),
                capture_session_id: "csO".to_string(),
                user_id: Some("alice".to_string()),
                device_id: device.clone(),
                record_json: "{}".to_string(),
                written_at_ms: chrono::Utc::now().timestamp_millis() - 3 * 24 * 60 * 60 * 1000,
            }],
        )
        .await
        .expect("an old row");
        tx.commit().await.expect("commit");
        let swept = ah_rest_server::proxy_usage::sweep_stored_usage(
            pool,
            std::num::NonZeroU32::new(1).expect("1"),
            chrono::Utc::now().timestamp_millis(),
        )
        .await
        .expect("sweep");
        assert_eq!(swept, 1, "{backend}: the row three days old");
        assert!(rows_seen_elsewhere(&elsewhere, &other).await.is_empty());
        // The organization the hub stored the rows under (the service
        // token's).
        let org_sql = ah_local_db::dialect::portable(
            &elsewhere,
            "SELECT org_id FROM llm_proxy_usage_records WHERE ah_session_id = ? LIMIT 1",
        )
        .await
        .expect("portable SQL");
        let org: String = sqlx::query_scalar::<sqlx::Any, String>(&org_sql)
            .bind(&session)
            .fetch_one(&elsewhere)
            .await
            .expect("the session's organization");
        let deleted = ah_local_db::ProxyUsageRecordStore::new(pool)
            .delete_session(&org, &session)
            .await
            .expect("delete the session's rows");
        assert_eq!(
            deleted, 5,
            "{backend}: the session's rows, the live one included"
        );
        assert!(rows_seen_elsewhere(&elsewhere, &session).await.is_empty());
        elsewhere.close().await;
    }
    postgres.drop_it().await;
}
