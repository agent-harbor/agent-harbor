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
        let owner_key = random_secret("owner-key");
        let alice_key = random_secret("alice-key");
        let bob_key = random_secret("bob-key");
        let config = ServerConfig {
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
        let harness =
            RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
        Self {
            harness,
            client: reqwest::Client::new(),
            owner_key,
            alice_key,
            bob_key,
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
}

impl TenantFixture {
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
