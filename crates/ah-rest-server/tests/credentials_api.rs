// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Credential-Automation M12 — the local credentials REST API.
//!
//! Two hermetic tests, both against the real `ah-rest-server` (via the shared
//! [`RestHarness`]) and the M0 hermetic mock credential-provider
//! (`ah-cred-test-server`). No browser, no network, no live secrets.
//!
//! * `test_credentials_list_returns_per_executor_health_never_plaintext` —
//!   `GET /api/v1/credentials` returns per-executor urgency/expiry/health with
//!   NO secret bytes on any path; auth + owner scoping are enforced
//!   (unauthenticated and other-principal requests are refused).
//! * `e2e_refresh_endpoint_triggers_relogin` — `POST /:id/refresh` re-runs the
//!   M2 login flow against the mock via the M5 orchestrator and updates
//!   telemetry/urgency.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use ah_credentials::{AgentSoftware, CredentialKind};
use ah_local_db::TenantContext;
use ah_rest_server::credentials_provider::{
    CredentialOwner, InMemoryCredentialsProvider, SeedCredential,
};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use chrono::{Duration, Utc};
use reqwest::StatusCode;

/// A distinctive secret string seeded into a credential's sealed material. The
/// never-plaintext invariant means this must NEVER appear in any REST response.
const SEALED_SECRET: &str = "SEALED-PLAINTEXT-MUST-NEVER-LEAK-abc123XYZ";

/// Start the M0 hermetic mock credential-provider (default config: no 2FA, token
/// valid) and return its base URL + a handle to abort it.
async fn start_mock_provider() -> (String, tokio::task::JoinHandle<()>) {
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
    let state = ah_cred_test_server::AppState::new(ah_cred_test_server::ServerConfig::default());
    let (local, handle) = ah_cred_test_server::serve(addr, state).await.expect("serve mock");
    (format!("http://{local}"), handle)
}

fn owner(user: &str) -> CredentialOwner {
    CredentialOwner {
        tenant: TenantContext::default().org_id().as_str().to_string(),
        user_id: user.to_string(),
    }
}

/// Seed a provider with:
/// * a shared Claude long-lived token owned by `alice`, reactively invalidated
///   (urgency `reactive-invalidation`) so a refresh has something to recover;
/// * an executor-scoped rotating token owned by `alice` with two lineages;
/// * a credential owned by `mallory` (to prove owner scoping).
///
/// Returns the provider and the shared-credential id used by the refresh test.
fn seed_provider(mock_base: &str) -> (Arc<InMemoryCredentialsProvider>, String) {
    let provider = InMemoryCredentialsProvider::new();
    let now = Utc::now();

    let shared_id = "cred-claude-shared".to_string();
    provider.seed(
        SeedCredential::new(
            owner("alice"),
            &shared_id,
            "work",
            AgentSoftware::Claude,
            CredentialKind::LongLivedIssuedToken,
        )
        // Shared kind => a single fleet-wide lineage (executor: None). Seed it
        // reactively invalidated so urgency is `reactive-invalidation`.
        .with_lineage(None, Some(now + Duration::days(200)), true, Some(1))
        .with_login_base_url(mock_base)
        .with_secret(SEALED_SECRET),
    );

    provider.seed(
        SeedCredential::new(
            owner("alice"),
            "cred-codex-rotating",
            "personal",
            AgentSoftware::Codex,
            CredentialKind::RotatingToken,
        )
        .with_lineage(
            Some("laptop-01"),
            Some(now + Duration::minutes(20)),
            false,
            Some(3),
        )
        .with_lineage(
            Some("ci-runner"),
            Some(now + Duration::days(5)),
            false,
            Some(2),
        )
        .with_login_base_url(mock_base)
        .with_secret("ANOTHER-SEALED-SECRET-do-not-leak-987"),
    );

    provider.seed(
        SeedCredential::new(
            owner("mallory"),
            "cred-mallory-only",
            "mallory-acct",
            AgentSoftware::Claude,
            CredentialKind::LongLivedIssuedToken,
        )
        .with_lineage(None, Some(now + Duration::days(30)), false, Some(1))
        .with_secret("MALLORY-SEALED-SECRET-do-not-leak-555"),
    );

    (Arc::new(provider), shared_id)
}

#[tokio::test]
async fn test_credentials_list_returns_per_executor_health_never_plaintext() {
    let (mock_base, mock_handle) = start_mock_provider().await;
    let (provider, shared_id) = seed_provider(&mock_base);

    let harness =
        RestHarness::start_with_credentials(Arc::new(TestTaskController::new()), provider).await;
    let http = reqwest::Client::new();
    let url = format!("{}/api/v1/credentials", harness.rest_url);

    // 1. Unauthenticated (no X-User-Id) is refused — the credential surface is
    //    never reachable without an identified principal.
    let anon = http.get(&url).send().await.expect("anon list");
    assert_eq!(
        anon.status(),
        StatusCode::UNAUTHORIZED,
        "an unauthenticated credentials list must be refused"
    );

    // 2. Alice sees her two credentials with per-executor health/urgency/expiry.
    let resp = http.get(&url).header("X-User-Id", "alice").send().await.expect("alice list");
    assert_eq!(resp.status(), StatusCode::OK);
    let raw = resp.text().await.expect("alice list body");

    // The NEVER-PLAINTEXT invariant: scan the raw response for every known
    // secret byte-string and assert none appears on any path.
    for needle in [
        SEALED_SECRET,
        "ANOTHER-SEALED-SECRET-do-not-leak-987",
        "MALLORY-SEALED-SECRET-do-not-leak-555",
        "mock-password-token",
    ] {
        assert!(
            !raw.contains(needle),
            "credentials list leaked secret material `{needle}` in: {raw}"
        );
    }

    let body: serde_json::Value = serde_json::from_str(&raw).expect("alice list json");
    let creds = body.as_array().expect("array of credentials");
    assert_eq!(creds.len(), 2, "alice owns exactly two credentials: {raw}");

    // The shared Claude credential exposes per-executor health with urgency.
    let claude = creds
        .iter()
        .find(|c| c["id"] == serde_json::json!(shared_id))
        .expect("shared claude credential present");
    assert_eq!(claude["kind"], serde_json::json!("long-lived-issued-token"));
    assert_eq!(claude["shared"], serde_json::json!(true));
    let executors = claude["executors"].as_array().expect("executors array");
    assert_eq!(executors.len(), 1, "shared kind => one fleet-wide lineage");
    assert_eq!(
        executors[0]["urgency"],
        serde_json::json!("reactive-invalidation"),
        "a reactively-invalidated lineage reports reactive-invalidation urgency"
    );
    assert!(executors[0]["expires_at"].is_string(), "expiry is surfaced");
    assert_eq!(executors[0]["health"], serde_json::json!("healthy"));

    // The rotating credential exposes one health entry per executor.
    let codex = creds
        .iter()
        .find(|c| c["id"] == serde_json::json!("cred-codex-rotating"))
        .expect("rotating credential present");
    assert_eq!(codex["shared"], serde_json::json!(false));
    let codex_execs = codex["executors"].as_array().expect("executors");
    assert_eq!(codex_execs.len(), 2, "two executor lineages");
    // The 20-minute lineage is within the 1h re-login lead => ExpiryReLogin.
    let laptop = codex_execs
        .iter()
        .find(|e| e["executor"] == serde_json::json!("laptop-01"))
        .expect("laptop lineage");
    assert_eq!(laptop["urgency"], serde_json::json!("expiry-re-login"));

    // 3. Owner scoping: another authenticated principal never sees alice's
    //    credentials, and cannot address one by id.
    let eve = http.get(&url).header("X-User-Id", "eve").send().await.expect("eve list");
    assert_eq!(eve.status(), StatusCode::OK);
    let eve_body: serde_json::Value = eve.json().await.expect("eve json");
    assert_eq!(
        eve_body.as_array().map(|a| a.len()),
        Some(0),
        "a principal with no credentials sees an empty list"
    );

    let by_id = http
        .get(format!(
            "{}/api/v1/credentials/{shared_id}",
            harness.rest_url
        ))
        .header("X-User-Id", "eve")
        .send()
        .await
        .expect("eve by-id");
    assert_eq!(
        by_id.status(),
        StatusCode::NOT_FOUND,
        "another principal cannot address alice's credential by id"
    );

    harness.shutdown();
    mock_handle.abort();
}

#[tokio::test]
async fn e2e_refresh_endpoint_triggers_relogin() {
    let (mock_base, mock_handle) = start_mock_provider().await;
    let (provider, shared_id) = seed_provider(&mock_base);

    let harness =
        RestHarness::start_with_credentials(Arc::new(TestTaskController::new()), provider).await;
    let http = reqwest::Client::new();

    // POST /:id/refresh re-runs the M2 login flow against the mock via the M5
    // orchestrator. The lineage was reactively invalidated, so:
    //   urgency_before = reactive-invalidation, urgency_after = none.
    let resp = http
        .post(format!(
            "{}/api/v1/credentials/{shared_id}/refresh",
            harness.rest_url
        ))
        .header("X-User-Id", "alice")
        .send()
        .await
        .expect("refresh");
    let status = resp.status();
    let raw = resp.text().await.expect("refresh body");
    assert_eq!(status, StatusCode::OK, "refresh body={raw}");

    // The refresh telemetry must not carry the freshly minted token either.
    assert!(
        !raw.contains("mock-password-token") && !raw.contains(SEALED_SECRET),
        "refresh response leaked secret material: {raw}"
    );

    let body: serde_json::Value = serde_json::from_str(&raw).expect("refresh json");
    assert_eq!(body["id"], serde_json::json!(shared_id));
    assert_eq!(
        body["urgency_before"],
        serde_json::json!("reactive-invalidation"),
        "before the refresh the lineage was reactively invalidated: {raw}"
    );
    assert_eq!(
        body["urgency_after"],
        serde_json::json!("none"),
        "the re-login cleared the reactive fault: {raw}"
    );
    assert_eq!(body["state"], serde_json::json!("healthy"));
    assert!(
        body["last_refresh"].is_string(),
        "telemetry records the refresh time"
    );
    // The mock's monotonic mint counter proves a genuine re-mint happened.
    let mint_count = body["mint_count"].as_u64().expect("mint_count present");
    assert!(
        mint_count >= 1,
        "a genuine re-mint bumped the mint count: {raw}"
    );

    // A follow-up list shows the urgency has cleared for the shared lineage.
    let list = http
        .get(format!("{}/api/v1/credentials", harness.rest_url))
        .header("X-User-Id", "alice")
        .send()
        .await
        .expect("list after refresh");
    let list_body: serde_json::Value = list.json().await.expect("list json");
    let claude = list_body
        .as_array()
        .expect("array")
        .iter()
        .find(|c| c["id"] == serde_json::json!(shared_id))
        .expect("claude cred");
    assert_eq!(
        claude["executors"][0]["urgency"],
        serde_json::json!("none"),
        "after Refresh-now the shared lineage is no longer urgent"
    );

    harness.shutdown();
    mock_handle.abort();
}
