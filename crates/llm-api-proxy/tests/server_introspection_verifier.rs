// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The remote proxy's server link (milestone M3 of
//! `milestones/2026-10-16-Remote-LLM-Proxy.milestones.org`; decisions Q1, Q3,
//! Q4, and Q117 for a server that does not answer):
//! `ServerIntrospectionVerifier` against the real Agent Harbor server, and a
//! running `serve-remote --token-verifier server:<URL>` that refuses a
//! revoked token before any upstream connection, keeps serving a token it
//! accepted before while the server is unreachable, and registers its CA
//! fingerprint with the server. The scripted-hub scenarios of Q117 (stalls,
//! `500`s, restarts, the answers file) are in `tests/device_token_hub_outage.rs`.
//! LOSS-T-19 of `specs/Loss-Metrics.md` (milestone LSM8): a running
//! `serve-remote` whose service token carries `account-limits:read` exports the
//! unspent-limits-loss series from the hub's history; one whose token only
//! writes keeps them at 0. LOSS-T-31 (milestone LSM9): the window of an account
//! disabled in the proxy host's registry is counted as unreachable.
//!
//! # Mocks
//!
//! - **None for the server.** The real `ah-rest-server` runs in-process on a
//!   loopback port through `RestHarness`, with its real database and REST
//!   authentication configured (an owner API key and a session secret).
//!   Tokens are minted, revoked and introspected over real HTTP.
//! - **Injected clock** (`ManualClock`) for the verifier's cache TTL: time is
//!   advanced instead of slept through (duration reduction). The token's own
//!   expiry is the real wall clock and lies far in the future.
//! - **Introspection request count** is measured at the server's port by a
//!   loopback TCP relay (`CountingRelay`) that forwards every byte unchanged
//!   and counts the introspection request lines on their way to the server:
//!   the server exposes no request counter, and counting inside the verifier
//!   would trust the code under test. The relay is a transparent forwarder,
//!   not a stand-in for the server.
//! - **Loopback HTTPS provider simulator** (`tests/support/remote_proxy.rs`)
//!   for the `serve-remote` test: external determinism, no metered API calls.
//!
//! Each test logs to its own file and prints the path only on failure.

#[cfg(unix)]
use ah_process_output::ReliableOutput;
#[path = "support/remote_proxy.rs"]
mod support;

use std::collections::HashMap;

use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use llm_api_proxy::remote::auth::{AuthFailure, authenticate};
use llm_api_proxy::remote::{
    DeviceIdentity, DeviceTokenVerifier, ManualClock, ServerClient, ServerIntrospectionVerifier,
    ServiceToken, TokenRejection, TokenVerdict, VerifierError,
};
use serde_json::{Value, json};
use support::*;

/// The real server, with the credentials the tests use.
struct Server {
    harness: RestHarness,
    http: reqwest::Client,
    owner_key: String,
}

impl Server {
    async fn start() -> Self {
        let owner_key = format!("owner-key-{}", uuid::Uuid::new_v4().simple());
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
            api_key: Some(owner_key.clone()),
            api_keys: Some(HashMap::new()),
            jwt_secret: Some(format!("session-secret-{}", uuid::Uuid::new_v4().simple())),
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
            http: reqwest::Client::new(),
            owner_key,
        }
    }

    fn url(&self) -> String {
        self.harness.rest_url.clone()
    }

    async fn call(&self, method: reqwest::Method, path: &str, body: Option<Value>) -> (u16, Value) {
        let mut request = self
            .http
            .request(method, format!("{}/api/v1/llm-proxy{path}", self.url()))
            .header("authorization", format!("ApiKey {}", self.owner_key));
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.expect("server request");
        let status = response.status().as_u16();
        let text = response.text().await.expect("body");
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    /// Mint a service token; returns `(token, token_id)`.
    async fn service_token(&self) -> (String, String) {
        let (status, body) = self
            .call(
                reqwest::Method::POST,
                "/service-tokens",
                Some(json!({"name": "test-proxy"})),
            )
            .await;
        assert_eq!(status, 201, "mint service token: {body}");
        (
            body["token"].as_str().expect("token").to_string(),
            body["token_id"].as_str().expect("token_id").to_string(),
        )
    }

    /// Mint a service token with `scopes` (`ah servers proxy service-token
    /// mint --scope …`); returns the token.
    async fn service_token_with(&self, scopes: &[&str]) -> String {
        let (status, body) = self
            .call(
                reqwest::Method::POST,
                "/service-tokens",
                Some(json!({"name": "test-proxy", "scopes": scopes})),
            )
            .await;
        assert_eq!(status, 201, "mint service token: {body}");
        body["token"].as_str().expect("token").to_string()
    }

    /// How many history rows the server holds for `account_id`'s
    /// `window_kind` window, read with the owner key.
    async fn history_rows(&self, account_id: &str, window_kind: &str) -> usize {
        let response = self
            .http
            .get(format!(
                "{}/api/v1/account-limits/{}/history?window_kind={window_kind}",
                self.url(),
                account_id.replace(':', "%3A")
            ))
            .header("authorization", format!("ApiKey {}", self.owner_key))
            .send()
            .await
            .expect("history request");
        if !response.status().is_success() {
            return 0;
        }
        let body: Value = response.json().await.expect("history json");
        body["rows"].as_array().map_or(0, Vec::len)
    }

    /// Issue a device token for `device`; returns `(token, token_id)`.
    async fn device_token(&self, device: &str) -> (String, String) {
        let (status, body) = self
            .call(
                reqwest::Method::POST,
                "/device-tokens",
                Some(json!({"device_id": device})),
            )
            .await;
        assert_eq!(status, 201, "issue device token: {body}");
        (
            body["token"].as_str().expect("token").to_string(),
            body["token_id"].as_str().expect("token_id").to_string(),
        )
    }

    async fn revoke(&self, token_id: &str) {
        let (status, body) = self
            .call(
                reqwest::Method::DELETE,
                &format!("/tokens/{token_id}"),
                None,
            )
            .await;
        assert_eq!(status, 200, "revoke: {body}");
    }

    async fn registration(&self) -> Option<Value> {
        let (status, body) = self.call(reqwest::Method::GET, "/registration", None).await;
        (status == 200).then_some(body)
    }
}

fn device_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

fn client(server_url: &str, service_token: &str) -> Arc<ServerClient> {
    Arc::new(
        // No connection reuse: the in-process server's open connections
        // outlive its listener, and the unreachable phase must see the
        // listener gone (see `ServerClient::without_connection_reuse`).
        ServerClient::without_connection_reuse(
            server_url,
            ServiceToken::new(service_token).expect("service token"),
            None,
            std::time::Duration::from_secs(5),
        )
        .expect("server client"),
    )
}

async fn verify(
    verifier: &ServerIntrospectionVerifier,
    token: &str,
) -> Result<TokenVerdict, VerifierError> {
    verifier.verify(&DeviceToken::new(token)).await
}

#[tokio::test]
async fn server_introspection_verifier_caches_within_ttl_and_keeps_last_good_answers_when_server_unreachable()
 {
    let mut log = TestLog::new(
        "server_introspection_verifier_caches_within_ttl_and_keeps_last_good_answers_when_server_unreachable",
    );
    let server = Server::start().await;
    // Every verifier reaches the server through the counting relay, so each
    // phase asserts how many introspection requests the server received.
    let relay = CountingRelay::start(&server.url()).await;
    let (service, _) = server.service_token().await;
    let device = device_id();
    let (valid, valid_id) = server.device_token(&device).await;
    let accepted = TokenVerdict::Accepted(DeviceIdentity {
        device_id: device.clone(),
    });

    let ttl = Duration::from_secs(30);
    let clock = Arc::new(ManualClock::default());
    let verifier =
        ServerIntrospectionVerifier::with_clock(client(&relay.url, &service), ttl, clock.clone());

    // Phase 1: a valid token introspects once within the TTL.
    for _ in 0..3 {
        assert_eq!(verify(&verifier, &valid).await.expect("verdict"), accepted);
        clock.advance(Duration::from_secs(5));
    }
    log.line(format!(
        "phase 1: server saw {} introspections",
        relay.count()
    ));
    assert_eq!(relay.count(), 1, "one introspection within the TTL");

    // Phase 2: past the TTL it introspects again.
    clock.advance(ttl);
    assert_eq!(verify(&verifier, &valid).await.expect("verdict"), accepted);
    assert_eq!(relay.count(), 2, "re-introspected after the TTL");

    // Phase 3: an invalid token is checked on every request (never cached).
    for round in 1..=3 {
        assert_eq!(
            verify(&verifier, "ahpx_not-issued-by-this-server").await.expect("verdict"),
            TokenVerdict::Rejected(TokenRejection::Unknown)
        );
        assert_eq!(relay.count(), 2 + round, "a rejection is not cached");
    }

    // Phase 4: a revocation is unseen while the cached answer is fresh, seen
    // once its TTL ends, and the rejection is then not cached either.
    assert_eq!(verify(&verifier, &valid).await.expect("verdict"), accepted);
    let fresh_count = relay.count();
    server.revoke(&valid_id).await;
    assert_eq!(
        verify(&verifier, &valid).await.expect("verdict"),
        accepted,
        "within the TTL the cached answer stands (the bound Q1 accepts)"
    );
    assert_eq!(relay.count(), fresh_count, "served from the cache");
    clock.advance(ttl + Duration::from_secs(1));
    for round in 1..=2 {
        assert_eq!(
            verify(&verifier, &valid).await.expect("verdict"),
            TokenVerdict::Rejected(TokenRejection::Revoked)
        );
        assert_eq!(relay.count(), fresh_count + round);
    }
    assert_eq!(
        usize::try_from(verifier.introspections()).expect("count"),
        relay.count(),
        "the verifier's own count agrees with the server's"
    );

    // Negative control: with TTL 0 every request introspects.
    let (fresh, _) = server.device_token(&device).await;
    let uncached = ServerIntrospectionVerifier::with_clock(
        client(&relay.url, &service),
        Duration::ZERO,
        clock.clone(),
    );
    let before = relay.count();
    for round in 1..=3 {
        assert_eq!(verify(&uncached, &fresh).await.expect("verdict"), accepted);
        assert_eq!(relay.count(), before + round, "TTL 0 never caches");
    }

    // A server that refuses the service token gives no verdict: unavailable.
    let wrong_service = ServerIntrospectionVerifier::with_clock(
        client(&relay.url, "ahps_not-a-real-service-token"),
        Duration::ZERO,
        clock.clone(),
    );
    assert!(
        matches!(
            verify(&wrong_service, &fresh).await,
            Err(VerifierError::Unavailable(_))
        ),
        "a refused service token is not a verdict"
    );

    // Server stopped (decision Q117): a token the verifier accepted before
    // is accepted on that last good answer, for as long as the server does
    // not answer and past the cache TTL; a token it never accepted, and a
    // token the server answered revoked, are refused, through the same
    // authentication path the listener uses.
    let cached =
        ServerIntrospectionVerifier::with_clock(client(&relay.url, &service), ttl, clock.clone());
    assert_eq!(verify(&cached, &fresh).await.expect("verdict"), accepted);
    let url = server.url();
    server.harness.shutdown();
    // Wait until the port refuses connections.
    let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
    while reqwest::get(format!("{url}/healthz")).await.is_ok() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the server did not stop"
        );
        sleep(Duration::from_millis(50)).await;
    }
    let outage_count = relay.count();
    let header = |token: &str| vec![("Proxy-Authorization".to_string(), format!("Bearer {token}"))];
    // `uncached` (TTL 0) accepted `fresh` before the outage; `verifier`
    // never saw it, and the server answered it revoked for `valid`.
    for _ in 0..2 {
        let result = verify(&uncached, &fresh).await;
        log.line(format!("server stopped, accepted before: {result:?}"));
        assert_eq!(result.expect("last good answer"), accepted);
        assert!(authenticate(&uncached, &header(&fresh)).await.is_ok());
        for (label, token) in [
            ("never accepted", fresh.as_str()),
            ("revoked", valid.as_str()),
        ] {
            let result = verify(&verifier, token).await;
            log.line(format!("server stopped, {label}: {result:?}"));
            assert!(
                matches!(result, Err(VerifierError::Unavailable(_))),
                "{label}: no last good answer, so no verdict: {result:?}"
            );
            assert_eq!(
                authenticate(&verifier, &header(token)).await,
                Err(AuthFailure::Unavailable),
                "{label}: the listener refuses the request"
            );
        }
    }
    assert_eq!(
        relay.count(),
        outage_count,
        "nothing reached a stopped server"
    );
    // A positive answer cached before the outage is fresh until its TTL
    // ends, and the last good answer after that, however long the outage.
    assert_eq!(
        verify(&cached, &fresh).await.expect("cached verdict"),
        accepted
    );
    for _ in 0..3 {
        clock.advance(ttl * 10);
        assert_eq!(
            verify(&cached, &fresh).await.expect("last good answer"),
            accepted
        );
    }
    let status = cached.status().expect("the server verifier reports");
    log.line(format!("cached verifier: {status:?}"));
    assert_eq!(status.last_good_tokens, 1);
    assert_eq!(status.stale_acceptances, 3);
    assert!(status.unanswered_since.is_some());
    let status = verifier.status().expect("the server verifier reports");
    assert_eq!(status.stale_acceptances, 0, "nothing was answered stale");
}

/// Wait until the server's registration reports `sha256`.
async fn wait_for_registration(server: &Server, sha256: &str, log: &mut TestLog) -> Value {
    let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
    loop {
        if let Some(registration) = server.registration().await {
            if registration["sha256"] == sha256 {
                log.line(format!("registration: {registration}"));
                return registration;
            }
        }
        if tokio::time::Instant::now() > deadline {
            log.fail(format!("the server never reported CA {sha256}"));
        }
        sleep(Duration::from_millis(100)).await;
    }
}

/// A base-URL request to the simulated provider with `auth`.
async fn provider_request(proxy: &ProxyProcess, ca_pem: &str, auth: &str) -> HttpResponse {
    let body = r#"{"model":"test-model","messages":[]}"#;
    fetch(
        proxy.addr(),
        ca_pem,
        &post(&format!("/p/{PROVIDER_HOST}/v1/messages"), Some(auth), body),
    )
    .await
}

#[tokio::test]
async fn serve_remote_server_verifier_refuses_revoked_token_before_upstream_and_registers_ca() {
    let mut log = TestLog::new(
        "serve_remote_server_verifier_refuses_revoked_token_before_upstream_and_registers_ca",
    );
    let server = Server::start().await;
    let (service, _) = server.service_token().await;
    let device = device_id();
    let (token, token_id) = server.device_token(&device).await;
    let (other_token, other_id) = server.device_token(&device_id()).await;
    let (outage_token, _) = server.device_token(&device_id()).await;
    // Issued, but never presented to the proxy before the outage.
    let (never_token, _) = server.device_token(&device_id()).await;
    // The proxy reaches the server through a relay that can sever every
    // connection, so the outage phase below is a real unreachable server.
    let server_relay = CountingRelay::start(&server.url()).await;

    let work = tempfile::tempdir().expect("tempdir");
    let mut provider = ProviderSim::start(work.path()).await;
    let service_file = work.path().join("service-token");
    std::fs::write(&service_file, format!("{service}\n")).expect("write service token");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        // A group-readable file is refused at start.
        std::fs::set_permissions(&service_file, std::fs::Permissions::from_mode(0o640))
            .expect("chmod");
    }
    let mut setup = ProxySetup::new(work.path()).await.with_provider(&provider);
    setup.token_verifier_args = Some(vec![
        "--token-verifier".to_string(),
        format!("server:{}", server_relay.url),
        "--server-service-token-file".to_string(),
        service_file.display().to_string(),
        "--token-cache-ttl".to_string(),
        "0".to_string(),
        "--token-revalidate-interval".to_string(),
        "1".to_string(),
        "--ca-watch-interval".to_string(),
        "1".to_string(),
    ]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let refused = Command::new(env!("CARGO_BIN_EXE_llm-api-proxy"))
            .arg("serve-remote")
            // The key stays in ca-key.pem (debug builds only): a test never
            // touches the login Keychain or the Secret Service (RLP-AREQ3).
            .env(ah_proxy_ca_custody::TEST_KEY_IN_FILE_ENV, "1")
            // Nothing the proxy calls itself may reach a real provider: a host
            // not routed to a simulator is refused (ah_credentials::outbound_guard).
            .env(ah_credentials::outbound_guard::LOOPBACK_ONLY_ENV, "1")
            .args([
                "--listen",
                "127.0.0.1:0",
                "--public-name",
                PUBLIC_NAME,
                "--state-dir",
            ])
            .arg(work.path().join("refused-state"))
            .args(setup.token_verifier_args.as_ref().expect("args"))
            .reliable_output()
            .expect("run serve-remote");
        let stderr = String::from_utf8_lossy(&refused.stderr);
        log.line(format!("0640 service token: {} {stderr}", refused.status));
        assert!(
            !refused.status.success(),
            "a group-readable service token file is refused"
        );
        assert!(
            stderr.contains("0600"),
            "the refusal names the required mode: {stderr}"
        );
        std::fs::set_permissions(&service_file, std::fs::Permissions::from_mode(0o600))
            .expect("chmod");
    }

    let proxy = setup.start(&mut log, "server-verifier").await;
    let ca_pem = setup.ca_pem();

    // Registration at start: the server vouches for the CA the proxy serves.
    let registration = wait_for_registration(&server, &proxy.ca_sha256, &mut log).await;
    assert_eq!(
        registration["url"],
        format!("https://{PUBLIC_NAME}:{}", proxy.addr().port()).as_str()
    );
    let ca_json: Value = serde_json::from_str(
        &std::fs::read_to_string(setup.state_dir.join("ca.json")).expect("ca.json"),
    )
    .expect("ca.json JSON");
    assert_eq!(
        registration["name_constraints"],
        ca_json["name_constraints"]
    );
    for field in ["not_after", "rotated_at"] {
        assert_eq!(
            chrono::DateTime::parse_from_rfc3339(registration[field].as_str().expect(field))
                .expect("rfc3339"),
            chrono::DateTime::parse_from_rfc3339(ca_json[field].as_str().expect(field))
                .expect("rfc3339"),
            "{field}"
        );
    }

    // A server-issued token serves (vacuity guard).
    let session = open_capture_session(
        proxy.addr(),
        &ca_pem,
        &token,
        &json!({"ah_session_id": "server-verifier-test", "agent": "claude"}),
    )
    .await;
    assert_eq!(
        session.status,
        201,
        "capture session: {}",
        session.body_text()
    );
    let session_id = capture_session_id(&session);
    let auth = basic(&session_id, &token);
    let served = provider_request(&proxy, &ca_pem, &auth).await;
    assert_eq!(served.status, 200, "served: {}", served.body_text());
    let first = provider.next_request(&mut log).await;
    assert!(
        first.header_values("x-api-key").contains(&HOST_CLAUDE_KEY.to_string()),
        "the proxy-host credential was injected"
    );

    // An open (HTTP/2) tunnel, admitted before the revocation.
    let mut inner = h2_tunnel(&proxy, &ca_pem, PROVIDER_HOST, &auth).await;
    let (status, _) = h2_post(&mut inner, PROVIDER_HOST, "ah-proxy-managed", "{}").await;
    assert_eq!(status, 200, "served in the tunnel before the revocation");
    provider.next_request(&mut log).await;

    // Revoke on the server. With TTL 0 the very next request is refused,
    // before any upstream connection.
    server.revoke(&token_id).await;
    let accepted_before = provider.accepted();
    let refused = provider_request(&proxy, &ca_pem, &auth).await;
    log.line(format!(
        "after revocation: {} {}",
        refused.status,
        refused.body_text()
    ));
    assert_eq!(refused.status, 401, "a revoked token is refused");
    let refused_connect = connect_tunnel(
        proxy.addr(),
        &ca_pem,
        &format!("{PROVIDER_HOST}:443"),
        Some(&auth),
    )
    .await;
    assert_eq!(
        refused_connect.0, 401,
        "a revoked token cannot open a tunnel"
    );
    let reissue = open_capture_session(
        proxy.addr(),
        &ca_pem,
        &token,
        &json!({"ah_session_id": "server-verifier-test-2", "agent": "claude"}),
    )
    .await;
    assert_eq!(
        reissue.status, 401,
        "a revoked token cannot open a capture session"
    );

    // The capture session issued under the token is closed, and so is the
    // tunnel opened before the revocation.
    let session_dir = setup.state_dir.join("capture-sessions").join(&session_id);
    let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
    while !session_dir.join("session.closed.json").exists() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the capture session was not closed"
        );
        sleep(Duration::from_millis(100)).await;
    }
    assert!(
        h2_connection_closed(&mut inner, PROVIDER_HOST).await,
        "the tunnel opened before the revocation is closed"
    );
    sleep(Duration::from_millis(300)).await;
    assert_eq!(
        provider.accepted(),
        accepted_before,
        "no upstream connection after the revocation"
    );
    assert!(
        provider.drain().is_empty(),
        "no request reached the provider after the revocation"
    );

    // Negative control: another device's token still serves.
    let other_session = open_capture_session(
        proxy.addr(),
        &ca_pem,
        &other_token,
        &json!({"ah_session_id": "server-verifier-other", "agent": "claude"}),
    )
    .await;
    assert_eq!(other_session.status, 201);
    let other_auth = basic(&capture_session_id(&other_session), &other_token);
    assert_eq!(
        provider_request(&proxy, &ca_pem, &other_auth).await.status,
        200
    );
    provider.next_request(&mut log).await;

    // Revalidation: a tunnel whose device makes no new connection still
    // stops once its token is revoked (the open connection's token is
    // verified again every second here).
    let mut other_inner = h2_tunnel(&proxy, &ca_pem, PROVIDER_HOST, &other_auth).await;
    let (status, _) = h2_post(&mut other_inner, PROVIDER_HOST, "ah-proxy-managed", "{}").await;
    assert_eq!(status, 200);
    provider.next_request(&mut log).await;
    let other_session_dir = setup
        .state_dir
        .join("capture-sessions")
        .join(capture_session_id(&other_session));
    server.revoke(&other_id).await;
    let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
    while !other_session_dir.join("session.closed.json").exists() {
        if tokio::time::Instant::now() > deadline {
            log.line(proxy.output());
            log.fail("revalidation did not close the open tunnel's capture session");
        }
        sleep(Duration::from_millis(100)).await;
    }
    assert!(
        h2_connection_closed(&mut other_inner, PROVIDER_HOST).await,
        "revalidation closes the open tunnel"
    );
    sleep(Duration::from_millis(300)).await;
    assert!(
        provider.drain().is_empty(),
        "nothing reached the provider after revalidation"
    );

    // Rotation: the running proxy pushes the new fingerprint.
    let before_sha = proxy.ca_sha256.clone();
    setup.rotate_ca(&mut log);
    let rotated: Value = serde_json::from_str(
        &std::fs::read_to_string(setup.state_dir.join("ca.json")).expect("ca.json"),
    )
    .expect("ca.json JSON");
    let rotated_sha = rotated["sha256"].as_str().expect("sha256").to_string();
    assert_ne!(rotated_sha, before_sha);
    wait_for_registration(&server, &rotated_sha, &mut log).await;

    // Outage (decision Q117): the server becomes unreachable. A tunnel
    // admitted while the server answered keeps serving through several
    // revalidation ticks (TTL 0 here, so every one of them asks the server
    // and falls back to the last good answer), and a new connection of the
    // same token is admitted; a token the proxy never accepted is refused
    // with the named cause. New connections now present the rotated CA.
    let ca_pem = setup.ca_pem();
    let outage_session = open_capture_session(
        proxy.addr(),
        &ca_pem,
        &outage_token,
        &json!({"ah_session_id": "server-verifier-outage", "agent": "claude"}),
    )
    .await;
    assert_eq!(outage_session.status, 201, "{}", outage_session.body_text());
    let outage_session_id = capture_session_id(&outage_session);
    let outage_auth = basic(&outage_session_id, &outage_token);
    let mut outage_inner = h2_tunnel(&proxy, &ca_pem, PROVIDER_HOST, &outage_auth).await;
    let (status, _) = h2_post(&mut outage_inner, PROVIDER_HOST, "ah-proxy-managed", "{}").await;
    assert_eq!(status, 200, "served in the tunnel while the server answers");
    provider.next_request(&mut log).await;
    let outage_session_dir = setup.state_dir.join("capture-sessions").join(&outage_session_id);
    server_relay.stop();
    for second in 1..=3 {
        sleep(Duration::from_secs(1)).await;
        let (status, body) =
            h2_post(&mut outage_inner, PROVIDER_HOST, "ah-proxy-managed", "{}").await;
        log.line(format!(
            "in-tunnel {second} s into the outage: {status} {body}"
        ));
        assert_eq!(
            status, 200,
            "the open tunnel serves during the outage: {body}"
        );
        provider.next_request(&mut log).await;
    }
    assert!(
        !outage_session_dir.join("session.closed.json").exists(),
        "an unreachable server closes no capture session"
    );
    let served = provider_request(&proxy, &ca_pem, &outage_auth).await;
    assert_eq!(
        served.status,
        200,
        "a new connection of an accepted token is admitted during the outage: {}",
        served.body_text()
    );
    provider.next_request(&mut log).await;
    let unavailable = provider_request(&proxy, &ca_pem, &format!("Bearer {never_token}")).await;
    assert_eq!(
        unavailable.status,
        503,
        "a token never accepted is refused while the server is unreachable: {}",
        unavailable.body_text()
    );
    assert_eq!(
        error_code(&unavailable),
        "remote_proxy_token_verifier_unavailable"
    );
    sleep(Duration::from_millis(300)).await;
    assert!(
        provider.drain().is_empty(),
        "the refused token reached nothing upstream"
    );

    // Secret hygiene: no token value in the proxy's output (RUST_LOG=trace).
    let output = proxy.output();
    for secret in [&service, &token, &other_token, &outage_token, &never_token] {
        assert!(
            !output.contains(secret.as_str()),
            "a token appeared in the proxy output"
        );
    }
    assert!(
        !output.contains(&setup.key_pem()),
        "the CA key appeared in the proxy output"
    );
}

/// The request line of an introspection request as it reaches the server.
const INTROSPECTION_REQUEST_LINE: &[u8] = b"POST /api/v1/llm-proxy/tokens/introspect HTTP/1.1\r\n";

/// A loopback TCP relay in front of the real server that counts the
/// introspection requests reaching the server's port. It forwards every byte
/// unchanged in both directions; it is not a mock (module documentation,
/// "Mocks"). When the server is gone, the relay's upstream connect fails and
/// it drops the client's connection, exactly as a closed port would look to
/// the verifier after the TCP handshake.
struct CountingRelay {
    url: String,
    introspections: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
    /// Set by [`CountingRelay::stop`]; every relayed connection ends on it.
    stopped: tokio::sync::watch::Sender<bool>,
}

impl CountingRelay {
    async fn start(server_url: &str) -> Self {
        let upstream: SocketAddr = server_url
            .strip_prefix("http://")
            .expect("the harness serves plain HTTP on loopback")
            .trim_end_matches('/')
            .parse()
            .expect("server socket address");
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind relay");
        let url = format!("http://{}", listener.local_addr().expect("relay addr"));
        let introspections = Arc::new(AtomicUsize::new(0));
        let counter = introspections.clone();
        let (stopped, stop_signal) = tokio::sync::watch::channel(false);
        let task = tokio::spawn(async move {
            loop {
                let Ok((client, _)) = listener.accept().await else {
                    return;
                };
                let mut stop_signal = stop_signal.clone();
                let connection = relay_connection(client, upstream, counter.clone());
                tokio::spawn(async move {
                    tokio::select! {
                        () = connection => {}
                        _ = stop_signal.wait_for(|stopped| *stopped) => {}
                    }
                });
            }
        });
        Self {
            url,
            introspections,
            task,
            stopped,
        }
    }

    /// Make the server unreachable through this relay: stop accepting (the
    /// port then refuses connections) and sever every relayed connection, so
    /// a client's pooled keep-alive connection cannot outlive the outage.
    fn stop(&self) {
        self.task.abort();
        self.stopped.send_replace(true);
    }

    /// Introspection requests that reached the server's port so far.
    fn count(&self) -> usize {
        self.introspections.load(Ordering::SeqCst)
    }
}

impl Drop for CountingRelay {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Relay one connection, counting introspection request lines sent to the
/// server (a match split across reads is still counted once).
async fn relay_connection(client: TcpStream, upstream: SocketAddr, counter: Arc<AtomicUsize>) {
    let Ok(server) = TcpStream::connect(upstream).await else {
        return; // Dropping `client` closes it: the server is unreachable.
    };
    let (mut client_read, mut client_write) = client.into_split();
    let (mut server_read, mut server_write) = server.into_split();
    let to_server = async move {
        let mut buffer = [0u8; 8192];
        let mut window: Vec<u8> = Vec::new();
        loop {
            let read = match client_read.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(read) => read,
            };
            window.extend_from_slice(&buffer[..read]);
            let matches = window
                .windows(INTROSPECTION_REQUEST_LINE.len())
                .filter(|candidate| *candidate == INTROSPECTION_REQUEST_LINE)
                .count();
            // Count before forwarding, so the count is current once the
            // verifier has its answer.
            counter.fetch_add(matches, Ordering::SeqCst);
            // Keep fewer bytes than one request line: a counted match can
            // never be counted again, a split one completes next time.
            let keep = INTROSPECTION_REQUEST_LINE.len() - 1;
            if window.len() > keep {
                window.drain(..window.len() - keep);
            }
            if server_write.write_all(&buffer[..read]).await.is_err() {
                break;
            }
        }
        let _ = server_write.shutdown().await;
    };
    let to_client = async move {
        let _ = tokio::io::copy(&mut server_read, &mut client_write).await;
        let _ = client_write.shutdown().await;
    };
    tokio::join!(to_server, to_client);
}

// ---------------------------------------------------------------------------
// Custody: the proxy store marker and `held_accounts`
// ---------------------------------------------------------------------------

/// The vault device id of the simulated proxy host (a fake value).
const CUSTODY_DEVICE: &str = "0a1b2c3d4e5f60718293a4b5c6d7e8f9";
/// A fake identity Ed25519 public key of the simulated vault.
const CUSTODY_IDENTITY_PUBLIC: [u8; 32] = [0x5a; 32];

/// Add a rotating Codex account to the proxy host's registry, held by
/// `holder` (if any) with `status`.
async fn add_custody_account(
    setup: &ProxySetup,
    name: &str,
    holder: Option<&str>,
    status: ah_credentials::AccountStatus,
) {
    setup
        .add_account(
            ah_credentials::AgentSoftware::Codex,
            name,
            json!({"auth_mode": "chatgpt", "tokens": {"refresh_token": format!("rt-fake-{name}")}}),
        )
        .await;
    let config = ah_credentials::CredentialsConfig {
        storage_path: Some(setup.credentials_dir.clone()),
        ..Default::default()
    };
    let mut registry = ah_credentials::storage::load_registry(&config).await.expect("registry");
    let entry = registry
        .accounts
        .iter_mut()
        .find(|account| account.name == name)
        .expect("entry");
    entry.credential_kind = Some(ah_credentials::CredentialKind::RotatingToken);
    entry.holder = holder.map(|device| ah_credentials::HolderRecord::new(device, ""));
    entry.status = status;
    ah_credentials::storage::save_registry(&config, &registry).await.expect("save");
}

/// Wait until the server's registration lists exactly `accounts` as held.
async fn wait_for_held(server: &Server, accounts: &[&str], log: &mut TestLog) -> Value {
    let deadline = tokio::time::Instant::now() + STEP_TIMEOUT;
    loop {
        if let Some(registration) = server.registration().await {
            let held: Vec<&str> = registration["held_accounts"]
                .as_array()
                .map(|list| list.iter().filter_map(|entry| entry["account"].as_str()).collect())
                .unwrap_or_default();
            if held == accounts {
                log.line(format!("registration: {registration}"));
                return registration;
            }
        }
        if tokio::time::Instant::now() > deadline {
            log.fail(format!(
                "the server never reported held accounts {accounts:?}"
            ));
        }
        sleep(Duration::from_millis(100)).await;
    }
}

/// `serve-remote` marks the store it serves and reports the logins it holds
/// (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § How a login reaches the proxy host, § Sync
/// of held logins): the marker names this host's vault device (mode 0600),
/// the registration carries the vault device, the vault fingerprint and only
/// the logins held here (not an unheld, another device's or a retired one),
/// never a token, and a login taken into custody later is pushed again.
#[tokio::test]
async fn serve_remote_marks_its_store_and_registers_held_accounts() {
    let mut log = TestLog::new("serve_remote_marks_its_store_and_registers_held_accounts");
    let server = Server::start().await;
    let (service, _) = server.service_token().await;

    let work = tempfile::tempdir().expect("tempdir");
    let service_file = work.path().join("service-token");
    std::fs::write(&service_file, format!("{service}\n")).expect("write service token");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&service_file, std::fs::Permissions::from_mode(0o600))
            .expect("chmod");
    }
    let mut setup = ProxySetup::new(work.path()).await;
    setup.token_verifier_args = Some(vec![
        "--token-verifier".to_string(),
        format!("server:{}", server.url()),
        "--server-service-token-file".to_string(),
        service_file.display().to_string(),
        "--ca-watch-interval".to_string(),
        "1".to_string(),
    ]);
    let vault = setup.credentials_dir.join("vault");
    std::fs::create_dir_all(&vault).expect("vault dir");
    std::fs::write(
        vault.join("this-device.json"),
        json!({"version": 1, "id": CUSTODY_DEVICE}).to_string(),
    )
    .expect("this-device.json");
    std::fs::write(
        vault.join("umk.json"),
        json!({"ed25519_public": hex::encode(CUSTODY_IDENTITY_PUBLIC)}).to_string(),
    )
    .expect("umk.json");
    use ah_credentials::AccountStatus::{Active, Retired};
    add_custody_account(&setup, "held-here", Some(CUSTODY_DEVICE), Active).await;
    add_custody_account(&setup, "unheld", None, Active).await;
    add_custody_account(
        &setup,
        "held-elsewhere",
        Some("ffeeddccbbaa99887766554433221100"),
        Active,
    )
    .await;
    add_custody_account(&setup, "retired", Some(CUSTODY_DEVICE), Retired).await;

    let proxy = setup.start(&mut log, "custody").await;

    let marker_path = setup.credentials_dir.join(ah_credentials::proxy_store::PROXY_STORE_FILE);
    let marker: Value =
        serde_json::from_str(&std::fs::read_to_string(&marker_path).expect("marker written"))
            .expect("marker JSON");
    log.check(
        marker["format"] == ah_credentials::proxy_store::PROXY_STORE_FORMAT
            && marker["vault_device"] == CUSTODY_DEVICE,
        format!("the marker names this host's vault device: {marker}"),
    );
    // The mode is a Unix permission (`support::mode_of` is Unix-only); a
    // Windows file has an ACL instead.
    #[cfg(unix)]
    log.check(
        mode_of(&marker_path) & 0o777 == 0o600,
        "the marker is mode 0600",
    );

    let registration = wait_for_held(&server, &["held-here"], &mut log).await;
    log.check(
        registration["sha256"] == proxy.ca_sha256.as_str(),
        "the custody fields travel with the CA report",
    );
    log.check(
        registration["vault_device"] == CUSTODY_DEVICE,
        "the registration names the vault device",
    );
    let fingerprint = {
        use sha2::Digest as _;
        hex::encode(sha2::Sha256::digest(CUSTODY_IDENTITY_PUBLIC))
    };
    log.check(
        registration["vault_fingerprint"] == fingerprint.as_str(),
        "the registration carries the vault fingerprint",
    );
    let entry = &registration["held_accounts"][0];
    log.check(
        entry["agent"] == "codex"
            && entry["holder_device"] == CUSTODY_DEVICE
            && entry["state"] == "ok"
            && entry.as_object().is_some_and(|fields| fields.len() == 6),
        format!("one held entry with names and a state only: {entry}"),
    );
    log.check(
        !registration.to_string().contains("rt-fake-"),
        "no refresh token reaches the server",
    );

    // A login taken into custody while the proxy runs is pushed again.
    add_custody_account(&setup, "held-later", Some(CUSTODY_DEVICE), Active).await;
    wait_for_held(&server, &["held-here", "held-later"], &mut log).await;
    // A held login removed from the registry disappears from the report.
    let config = ah_credentials::CredentialsConfig {
        storage_path: Some(setup.credentials_dir.clone()),
        ..Default::default()
    };
    let mut registry = ah_credentials::storage::load_registry(&config).await.expect("registry");
    registry.accounts.retain(|account| account.name != "held-here");
    ah_credentials::storage::save_registry(&config, &registry).await.expect("save");
    wait_for_held(&server, &["held-later"], &mut log).await;
    drop(proxy);
}

// ---------------------------------------------------------------------------
// LOSS-T-19: the unspent-limits-loss series of a running serve-remote
// ---------------------------------------------------------------------------

const LOSS_ADMIN_TOKEN: &str = "ahadm_test_admin_token_loss_t19";

/// The value of the sample `series` (name and labels, as written) in `text`.
fn sample(text: &str, series: &str) -> Option<f64> {
    text.lines()
        .find_map(|line| line.strip_prefix(series)?.strip_prefix(' ')?.parse().ok())
}

/// Whether `text` holds a sample of `family` whose value is not 0.
fn has_nonzero_samples(text: &str, family: &str) -> bool {
    text.lines().filter(|line| line.starts_with(family)).any(|line| {
        line.rsplit_once(' ').and_then(|(_, value)| value.parse::<f64>().ok()) != Some(0.0)
    })
}

/// A running `serve-remote` that verifies its device tokens at the hub and has
/// served one Claude response whose weekly window stands at 40%.
struct WeeklyProxy {
    proxy: ProxyProcess,
    ca_pem: String,
    setup: ProxySetup,
    _provider: ProviderSim,
    _work: tempfile::TempDir,
}

impl WeeklyProxy {
    /// Start it with a service token of `scopes`; the window resets at
    /// `reset_secs` (Unix seconds).
    async fn start(
        server: &Server,
        name: &str,
        scopes: &[&str],
        reset_secs: i64,
        log: &mut TestLog,
    ) -> Self {
        let work = tempfile::tempdir().expect("tempdir");
        let provider = ProviderSim::start_with(
            work.path(),
            Arc::new(move |_: &ObservedRequest| {
                let mut response = SimResponse::ok();
                response.headers.extend([
                    (
                        "anthropic-ratelimit-unified-7d-utilization".to_string(),
                        "0.40".to_string(),
                    ),
                    (
                        "anthropic-ratelimit-unified-7d-reset".to_string(),
                        reset_secs.to_string(),
                    ),
                    (
                        "anthropic-ratelimit-unified-7d-status".to_string(),
                        "allowed".to_string(),
                    ),
                ]);
                response
            }),
        )
        .await;
        let service = server.service_token_with(scopes).await;
        let service_file = work.path().join("service-token");
        std::fs::write(&service_file, format!("{service}\n")).expect("write service token");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&service_file, std::fs::Permissions::from_mode(0o600))
                .expect("chmod");
        }
        let hashes = work.path().join("admin-token-hashes");
        std::fs::write(
            &hashes,
            format!(
                "# throwaway admin token\n{} ops\n",
                DeviceToken::new(LOSS_ADMIN_TOKEN).sha256_hex()
            ),
        )
        .expect("write admin hashes");
        let mut setup = ProxySetup::new(work.path()).await.with_provider(&provider);
        setup.token_verifier_args = Some(vec![
            "--token-verifier".to_string(),
            format!("server:{}", server.url()),
            "--server-service-token-file".to_string(),
            service_file.display().to_string(),
        ]);
        setup.extra_args.extend([
            "--admin-auth".to_string(),
            format!("token-hashes:{}", hashes.display()),
        ]);
        let proxy = setup.start(log, name).await;
        let ca_pem = setup.ca_pem();
        let (token, _) = server.device_token(&device_id()).await;
        let session = open_capture_session(
            proxy.addr(),
            &ca_pem,
            &token,
            &json!({"ah_session_id": format!("loss-t19-{name}"), "agent": "claude"}),
        )
        .await;
        assert_eq!(
            session.status,
            201,
            "capture session: {}",
            session.body_text()
        );
        let auth = basic(&capture_session_id(&session), &token);
        let served = provider_request(&proxy, &ca_pem, &auth).await;
        assert_eq!(served.status, 200, "served: {}", served.body_text());
        Self {
            proxy,
            ca_pem,
            setup,
            _provider: provider,
            _work: work,
        }
    }

    /// The `/metrics` text once a refresh has counted a read as `settled`. A
    /// scrape never waits on the hub (LOSS-AREQ6): the first one starts the
    /// refresh and serves the series at 0.
    async fn settled_metrics(&self, name: &str, settled: &str, log: &mut TestLog) -> String {
        let request = format!(
            "GET /.well-known/agent-harbor/metrics HTTP/1.1\r\nHost: proxy\r\nAuthorization: {}\r\nConnection: close\r\n\r\n",
            bearer(LOSS_ADMIN_TOKEN)
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            let response = fetch(self.proxy.addr(), &self.ca_pem, &request).await;
            assert_eq!(
                response.status,
                200,
                "{name} metrics: {}",
                response.body_text()
            );
            let text = response.body_text();
            if sample(&text, settled).is_some_and(|reads| reads >= 1.0) {
                log.line(format!("{name} metrics:\n{text}"));
                return text;
            }
            if std::time::Instant::now() > deadline {
                log.fail(format!("{name}: no {settled} after 30 s:\n{text}"));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
}

/// Wait until the hub holds a weekly reading of `account_id` and the window has
/// reset. The first scrape starts the background refresh (the counters are then
/// kept for a refresh interval, LOSS-AREQ6), so nothing is scraped before.
async fn wait_for_the_reset(server: &Server, account_id: &str, reset_secs: i64, log: &mut TestLog) {
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        let stored = server.history_rows(account_id, "weekly").await;
        if stored > 0 && chrono::Utc::now().timestamp() > reset_secs + 1 {
            log.line(format!(
                "the hub holds {stored} weekly reading(s); the window has reset"
            ));
            break;
        }
        if std::time::Instant::now() > deadline {
            log.fail(format!("the hub holds {stored} weekly readings after 60 s"));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// LOSS-T-19 (`specs/Loss-Metrics.md`; milestones LSM2b and LSM8). Two real
/// `serve-remote` processes verify device tokens at the real hub; one's
/// service token carries `account-limits:read` and `account-limits:write`,
/// the other's only `account-limits:write`. Each serves one Claude response
/// whose weekly window stands at 40% and resets six seconds later; each
/// reports it to the hub. Once the hub holds the reading and the reset has
/// passed, the first proxy's `/metrics` counts one ended window as a loss of
/// 0.60 (the hub's history, read with its token); the second keeps the
/// two families at 0, because the hub refuses it the read.
///
/// Mocks: the simulated provider (this file's header), which supplies the
/// limit headers; everything else is real: both proxy binaries, the hub, its
/// mint, ingest and history routes, and the clock (the reset is six seconds
/// away, not simulated).
#[tokio::test]
async fn serve_remote_exports_the_unspent_limit_loss_from_the_hub() {
    let mut log = TestLog::new("serve_remote_exports_the_unspent_limit_loss_from_the_hub");
    let server = Server::start().await;
    let reset_secs = chrono::Utc::now().timestamp() + 6;
    let account_id = format!("claude:{HOST_CLAUDE_ACCOUNT}");
    let ratio = format!(
        "ah_llm_proxy_account_unspent_limit_loss_ratio_total{{agent=\"claude\",account=\"{HOST_CLAUDE_ACCOUNT}\",window=\"weekly\",cause=\"expired\"}}"
    );
    let ended = format!(
        "ah_llm_proxy_account_windows_ended_total{{agent=\"claude\",account=\"{HOST_CLAUDE_ACCOUNT}\",window=\"weekly\",outcome=\"loss\"}}"
    );
    let reads_ok = "ah_llm_proxy_loss_history_reads_total{result=\"ok\"}".to_string();
    let reads_failed = "ah_llm_proxy_loss_history_reads_total{result=\"failed\"}".to_string();

    let mut proxies = Vec::new();
    for (name, scopes) in [
        (
            "reader",
            &["account-limits:write", "account-limits:read"][..],
        ),
        ("writer", &["account-limits:write"][..]),
    ] {
        proxies.push((
            name,
            WeeklyProxy::start(&server, name, scopes, reset_secs, &mut log).await,
        ));
    }

    wait_for_the_reset(&server, &account_id, reset_secs, &mut log).await;

    for (name, weekly) in &proxies {
        // `ok` for the reader and `failed` for the writer, whose read the hub
        // refuses.
        let settled = if *name == "reader" {
            &reads_ok
        } else {
            &reads_failed
        };
        let text = weekly.settled_metrics(name, settled, &mut log).await;
        log.check(
            // A sample line, not the family's HELP or TYPE line.
            sample(&text, "ah_llm_proxy_loss_last_refresh_timestamp_seconds").is_some()
                == (*name == "reader"),
            format!("{name}: the refresh timestamp is set only after a history was read"),
        );
        for family in [
            "ah_llm_proxy_account_unspent_limit_loss_ratio_total",
            "ah_llm_proxy_account_windows_ended_total",
        ] {
            log.check(
                text.contains(&format!("# TYPE {family} counter")),
                format!("{name}: {family} is described"),
            );
        }
        if *name == "reader" {
            log.check(
                sample(&text, &ended) == Some(1.0),
                format!("reader: one weekly window ended as a loss ({ended})"),
            );
            let loss = sample(&text, &ratio).unwrap_or(-1.0);
            log.check(
                (loss - 0.60).abs() < 1e-9,
                format!("reader: the loss is 0.60 of the window, got {loss}"),
            );
        } else {
            for family in [
                "ah_llm_proxy_account_unspent_limit_loss_ratio_total",
                "ah_llm_proxy_account_windows_ended_total",
            ] {
                // The account is declared at 0 from the first scrape
                // (LOSS-AREQ7); without the read scope nothing is counted.
                log.check(
                    !has_nonzero_samples(&text, family),
                    format!("writer: no {family} count without the read scope"),
                );
            }
        }
    }
}

/// LOSS-T-31 (`specs/Loss-Metrics.md`; milestone LSM9), the wiring: the real
/// `serve-remote` reads the standing records of its own registry. Its account
/// serves one response whose weekly window stands at 40%, is then disabled
/// through the registry's write path (`set_standing`) before the window resets,
/// and `/metrics` counts the window as unreachable and no loss. LOSS-T-19 above
/// is the vacuity guard: the same window of an account with no record is a loss
/// of 0.60.
///
/// Mocks: the simulated provider, as in LOSS-T-19.
#[tokio::test]
async fn serve_remote_reads_the_recorded_standing() {
    use ah_credentials::standing::{StandingChange, StandingSource, StandingState, set_standing};
    let mut log = TestLog::new("serve_remote_reads_the_recorded_standing");
    let server = Server::start().await;
    let reset_secs = chrono::Utc::now().timestamp() + 20;
    let account_id = format!("claude:{HOST_CLAUDE_ACCOUNT}");
    let weekly = WeeklyProxy::start(
        &server,
        "standing",
        &["account-limits:write", "account-limits:read"],
        reset_secs,
        &mut log,
    )
    .await;

    let config = ah_credentials::CredentialsConfig {
        storage_path: Some(weekly.setup.credentials_dir.clone()),
        ..Default::default()
    };
    let disabled_ms = chrono::Utc::now().timestamp_millis();
    let write = set_standing(
        &config,
        HOST_CLAUDE_ACCOUNT,
        ah_credentials::AgentSoftware::Claude,
        StandingChange {
            state: StandingState::Disabled,
            detail: String::new(),
            source: StandingSource::Operator,
            actor: "device-a/operator".to_string(),
        },
        disabled_ms,
    )
    .await
    .expect("disable the account");
    // Vacuity guard: the record is written, and it began before the reset.
    assert!(write.changed, "{write:?}");
    assert!(
        disabled_ms < reset_secs * 1000,
        "the window reset before the account was disabled"
    );
    wait_for_the_reset(&server, &account_id, reset_secs, &mut log).await;

    let text = weekly
        .settled_metrics(
            "standing",
            "ah_llm_proxy_loss_history_reads_total{result=\"ok\"}",
            &mut log,
        )
        .await;
    let ended = |outcome: &str| {
        sample(
            &text,
            &format!(
                "ah_llm_proxy_account_windows_ended_total{{agent=\"claude\",account=\"{HOST_CLAUDE_ACCOUNT}\",window=\"weekly\",outcome=\"{outcome}\"}}"
            ),
        )
    };
    let (unreachable, lost) = (ended("unreachable"), ended("loss"));
    log.check(
        unreachable == Some(1.0) && lost == Some(0.0),
        format!("the window is unreachable: {unreachable:?}, not lost: {lost:?}"),
    );
    log.check(
        !has_nonzero_samples(&text, "ah_llm_proxy_account_unspent_limit_loss_ratio_total"),
        "a disabled account's window adds no loss",
    );
    // The host's other accounts have no history at the hub.
    let failed = sample(
        &text,
        "ah_llm_proxy_loss_history_reads_total{result=\"failed\"}",
    );
    log.check(
        failed == Some(0.0),
        format!("no history is not a failed read: {failed:?}"),
    );
}
