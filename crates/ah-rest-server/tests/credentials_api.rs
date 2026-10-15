// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Credential-Automation M12 — the local credentials REST API.
//!
//! Hermetic tests covering the WHOLE M12 route surface, all against the real
//! `ah-rest-server` (via the shared [`RestHarness`]) and the M0 hermetic mock
//! credential-provider (`ah-cred-test-server`). No browser, no network, no live
//! secrets.
//!
//! * `test_credentials_list_returns_per_executor_health_never_plaintext` —
//!   `GET /api/v1/credentials` and `GET /:id` return per-executor
//!   urgency/expiry/health with NO secret bytes on any path; auth + owner
//!   scoping are enforced (unauthenticated and other-principal requests are
//!   refused).
//! * `e2e_refresh_endpoint_triggers_relogin` — `POST /:id/refresh` re-runs the
//!   M2 login flow against the mock via the M5 orchestrator and updates
//!   telemetry/urgency.
//! * `test_credentials_verify_reports_a_verdict_and_never_plaintext` —
//!   `POST /:id/verify`.
//! * `test_credentials_2fa_round_trip_never_returns_factor_material` —
//!   `GET`/`POST /:id/2fa` and `DELETE /:id/2fa/:factor_id`.
//! * `test_credentials_browser_session_reset_and_delete_are_metadata_only` —
//!   `GET`/`POST /:id/browser-session`, `POST /:id/reset` and `DELETE /:id`.
//!
//! Every one of them asserts the never-plaintext invariant the milestone
//! requires, and does it on the WIRE rather than on the struct definitions:
//! [`assert_metadata_only`] scans each raw body for every seeded secret AND
//! refuses any response key outside the documented metadata set, so a field
//! that could carry credential material fails here instead of shipping.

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

/// The key set a [`FactorView`] may ever serialize. A 2FA factor's seed, secret
/// key or generated code has no field to travel in, and this asserts it on the
/// wire rather than trusting the struct definition.
const FACTOR_KEYS: [&str; 4] = ["id", "kind", "autonomy", "created_at"];

/// The key set a `BrowserSessionView` may ever serialize. Cookie names/values
/// and `localStorage` contents have no field to travel in.
const BROWSER_SESSION_KEYS: [&str; 4] = ["origins", "migratability", "cookie_count", "expiry_hint"];

/// Every secret byte-string seeded anywhere in this module, plus the mock
/// provider's minted token. None of these may appear in ANY response body.
const ALL_SECRETS: [&str; 5] = [
    SEALED_SECRET,
    "ANOTHER-SEALED-SECRET-do-not-leak-987",
    "MALLORY-SEALED-SECRET-do-not-leak-555",
    "RESETTABLE-SEALED-SECRET-do-not-leak-321",
    "mock-password-token",
];

/// Assert the never-plaintext invariant over one raw response body, and that
/// every object key present is drawn from `allowed` (so a future field that
/// could carry material fails here rather than shipping).
fn assert_metadata_only(label: &str, raw: &str, allowed: &[&str]) {
    for needle in ALL_SECRETS {
        assert!(
            !raw.contains(needle),
            "{label} leaked secret material `{needle}` in: {raw}"
        );
    }
    if allowed.is_empty() {
        return;
    }
    let value: serde_json::Value = serde_json::from_str(raw)
        .unwrap_or_else(|err| panic!("{label} is not JSON ({err}): {raw}"));
    let objects: Vec<&serde_json::Map<String, serde_json::Value>> = match &value {
        serde_json::Value::Array(items) => items.iter().filter_map(|i| i.as_object()).collect(),
        serde_json::Value::Object(map) => vec![map],
        _ => Vec::new(),
    };
    for object in objects {
        for key in object.keys() {
            assert!(
                allowed.contains(&key.as_str()),
                "{label} exposes an unexpected field `{key}`; only {allowed:?} may be \
                 serialized, so a field that could carry credential material is a \
                 never-plaintext regression: {raw}"
            );
        }
    }
}

/// `POST /:id/verify` — the health probe reports a verdict and a timestamp, and
/// nothing else; it is owner-scoped and refused unauthenticated.
#[tokio::test]
async fn test_credentials_verify_reports_a_verdict_and_never_plaintext() {
    let (mock_base, mock_handle) = start_mock_provider().await;
    let (provider, shared_id) = seed_provider(&mock_base);

    let harness =
        RestHarness::start_with_credentials(Arc::new(TestTaskController::new()), provider).await;
    let http = reqwest::Client::new();
    let verify_url = |id: &str| format!("{}/api/v1/credentials/{id}/verify", harness.rest_url);

    // 1. Unauthenticated is refused before the provider is ever reached.
    let anon = http.post(verify_url(&shared_id)).send().await.expect("anon verify");
    assert_eq!(
        anon.status(),
        StatusCode::UNAUTHORIZED,
        "an unauthenticated verify must be refused"
    );

    // 2. The reactively-invalidated shared lineage does NOT verify healthy, and
    //    the verdict carries only `id` / `ok` / `checked_at`.
    let resp = http
        .post(verify_url(&shared_id))
        .header("X-User-Id", "alice")
        .send()
        .await
        .expect("verify shared");
    assert_eq!(resp.status(), StatusCode::OK);
    let raw = resp.text().await.expect("verify body");
    assert_metadata_only("verify outcome", &raw, &["id", "ok", "checked_at"]);
    let body: serde_json::Value = serde_json::from_str(&raw).expect("verify json");
    assert_eq!(body["id"], serde_json::json!(shared_id));
    assert_eq!(
        body["ok"],
        serde_json::json!(false),
        "a reactively-invalidated lineage must not verify healthy: {raw}"
    );
    assert!(
        body["checked_at"].is_string(),
        "the probe records when it ran: {raw}"
    );

    // 3. A credential whose lineages are unexpired and never 401'd verifies.
    let resp = http
        .post(verify_url("cred-codex-rotating"))
        .header("X-User-Id", "alice")
        .send()
        .await
        .expect("verify rotating");
    assert_eq!(resp.status(), StatusCode::OK);
    let raw = resp.text().await.expect("verify rotating body");
    assert_metadata_only("verify outcome", &raw, &["id", "ok", "checked_at"]);
    let body: serde_json::Value = serde_json::from_str(&raw).expect("verify rotating json");
    assert_eq!(body["ok"], serde_json::json!(true), "{raw}");

    // 4. Owner scoping: another principal cannot probe alice's credential, and
    //    the refusal is the same answer as a genuinely-absent id.
    let eve = http
        .post(verify_url(&shared_id))
        .header("X-User-Id", "eve")
        .send()
        .await
        .expect("eve verify");
    assert_eq!(eve.status(), StatusCode::NOT_FOUND);
    let absent = http
        .post(verify_url("no-such-credential"))
        .header("X-User-Id", "alice")
        .send()
        .await
        .expect("absent verify");
    assert_eq!(
        absent.status(),
        StatusCode::NOT_FOUND,
        "an unknown id answers exactly like another owner's id"
    );

    harness.shutdown();
    mock_handle.abort();
}

/// `GET`/`POST`/`DELETE /:id/2fa` — a factor enrolls, lists and unenrolls, and
/// the enrollment NEVER accepts or returns factor material.
#[tokio::test]
async fn test_credentials_2fa_round_trip_never_returns_factor_material() {
    let (mock_base, mock_handle) = start_mock_provider().await;
    let (provider, shared_id) = seed_provider(&mock_base);

    let harness =
        RestHarness::start_with_credentials(Arc::new(TestTaskController::new()), provider).await;
    let http = reqwest::Client::new();
    let factors_url = format!("{}/api/v1/credentials/{shared_id}/2fa", harness.rest_url);

    // 1. Unauthenticated is refused on both the read and the enrollment.
    let anon = http.get(&factors_url).send().await.expect("anon list factors");
    assert_eq!(anon.status(), StatusCode::UNAUTHORIZED);
    let anon = http
        .post(&factors_url)
        .json(&serde_json::json!({ "kind": "totp" }))
        .send()
        .await
        .expect("anon add factor");
    assert_eq!(
        anon.status(),
        StatusCode::UNAUTHORIZED,
        "an unauthenticated enrollment must be refused"
    );

    // 2. No factors enrolled yet.
    let resp = http.get(&factors_url).header("X-User-Id", "alice").send().await.expect("list");
    assert_eq!(resp.status(), StatusCode::OK);
    let raw = resp.text().await.expect("list body");
    assert_metadata_only("2fa list", &raw, &FACTOR_KEYS);
    let body: serde_json::Value = serde_json::from_str(&raw).expect("list json");
    assert_eq!(
        body.as_array().map(Vec::len),
        Some(0),
        "a credential with no enrolled factors answers with an empty list: {raw}"
    );

    // 3. Enroll a TOTP factor. The request carries NO seed or code — the server
    //    holds the material — and the response is metadata only.
    let resp = http
        .post(&factors_url)
        .header("X-User-Id", "alice")
        .json(&serde_json::json!({ "kind": "totp", "autonomy": "human-always" }))
        .send()
        .await
        .expect("add factor");
    assert_eq!(resp.status(), StatusCode::OK);
    let raw = resp.text().await.expect("add factor body");
    assert_metadata_only("2fa enrollment", &raw, &FACTOR_KEYS);
    let factor: serde_json::Value = serde_json::from_str(&raw).expect("add factor json");
    assert_eq!(factor["kind"], serde_json::json!("totp"));
    assert_eq!(factor["autonomy"], serde_json::json!("human-always"));
    assert!(factor["created_at"].is_string(), "enrollment time: {raw}");
    let factor_id = factor["id"].as_str().expect("factor id").to_string();

    // 4. A second enrollment takes the documented default autonomy.
    let resp = http
        .post(&factors_url)
        .header("X-User-Id", "alice")
        .json(&serde_json::json!({ "kind": "passkey" }))
        .send()
        .await
        .expect("add default-autonomy factor");
    assert_eq!(resp.status(), StatusCode::OK);
    let raw = resp.text().await.expect("second factor body");
    assert_metadata_only("2fa enrollment", &raw, &FACTOR_KEYS);
    let second: serde_json::Value = serde_json::from_str(&raw).expect("second factor json");
    assert_eq!(
        second["autonomy"],
        serde_json::json!("stored-factors"),
        "an omitted autonomy enrolls at the default level: {raw}"
    );
    let second_id = second["id"].as_str().expect("second factor id").to_string();
    assert_ne!(factor_id, second_id, "each factor gets its own id");

    // 5. Both factors list, still metadata only.
    let resp = http
        .get(&factors_url)
        .header("X-User-Id", "alice")
        .send()
        .await
        .expect("relist");
    let raw = resp.text().await.expect("relist body");
    assert_metadata_only("2fa list", &raw, &FACTOR_KEYS);
    let body: serde_json::Value = serde_json::from_str(&raw).expect("relist json");
    let listed: Vec<&str> = body
        .as_array()
        .expect("array")
        .iter()
        .filter_map(|f| f["id"].as_str())
        .collect();
    assert_eq!(listed, [factor_id.as_str(), second_id.as_str()], "{raw}");

    // 6. Unenroll one factor; the other survives.
    let resp = http
        .delete(format!("{factors_url}/{factor_id}"))
        .header("X-User-Id", "alice")
        .send()
        .await
        .expect("delete factor");
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let resp = http
        .get(&factors_url)
        .header("X-User-Id", "alice")
        .send()
        .await
        .expect("list after delete");
    let raw = resp.text().await.expect("list after delete body");
    let body: serde_json::Value = serde_json::from_str(&raw).expect("json");
    let listed: Vec<&str> = body
        .as_array()
        .expect("array")
        .iter()
        .filter_map(|f| f["id"].as_str())
        .collect();
    assert_eq!(
        listed,
        [second_id.as_str()],
        "only the named factor went: {raw}"
    );

    // 7. Unenrolling it again is a 404 — the id is gone, not silently accepted.
    let resp = http
        .delete(format!("{factors_url}/{factor_id}"))
        .header("X-User-Id", "alice")
        .send()
        .await
        .expect("delete factor twice");
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    // 8. Owner scoping on all three verbs.
    let eve_list = http.get(&factors_url).header("X-User-Id", "eve").send().await.expect("eve");
    assert_eq!(eve_list.status(), StatusCode::NOT_FOUND);
    let eve_add = http
        .post(&factors_url)
        .header("X-User-Id", "eve")
        .json(&serde_json::json!({ "kind": "totp" }))
        .send()
        .await
        .expect("eve add");
    assert_eq!(
        eve_add.status(),
        StatusCode::NOT_FOUND,
        "another principal cannot enroll a factor against alice's credential"
    );
    let eve_delete = http
        .delete(format!("{factors_url}/{second_id}"))
        .header("X-User-Id", "eve")
        .send()
        .await
        .expect("eve delete");
    assert_eq!(eve_delete.status(), StatusCode::NOT_FOUND);

    harness.shutdown();
    mock_handle.abort();
}

/// `GET`/`POST /:id/browser-session`, `POST /:id/reset` and
/// `DELETE /:id` — the remaining M12 actions, all metadata-only and
/// owner-scoped, with `reset` gated on the provider actually having a meter.
#[tokio::test]
async fn test_credentials_browser_session_reset_and_delete_are_metadata_only() {
    let (mock_base, mock_handle) = start_mock_provider().await;
    let (provider, shared_id) = seed_provider(&mock_base);

    // A fourth credential whose provider DOES expose a usage meter, so the
    // gated and ungated `reset` paths are both exercised against real state.
    let resettable_id = "cred-claude-metered";
    provider.seed(
        SeedCredential::new(
            owner("alice"),
            resettable_id,
            "metered",
            AgentSoftware::Claude,
            CredentialKind::LongLivedIssuedToken,
        )
        .with_lineage(None, Some(Utc::now() + Duration::days(200)), true, Some(1))
        .with_reset_supported(true)
        .with_secret("RESETTABLE-SEALED-SECRET-do-not-leak-321"),
    );

    let harness =
        RestHarness::start_with_credentials(Arc::new(TestTaskController::new()), provider).await;
    let http = reqwest::Client::new();
    let session_url = format!(
        "{}/api/v1/credentials/{shared_id}/browser-session",
        harness.rest_url
    );

    // ---- browser session -----------------------------------------------------
    // 1. Unauthenticated is refused on both verbs.
    let anon = http.get(&session_url).send().await.expect("anon get session");
    assert_eq!(anon.status(), StatusCode::UNAUTHORIZED);
    let anon = http
        .post(&session_url)
        .json(&serde_json::json!({ "origins": ["https://claude.ai"] }))
        .send()
        .await
        .expect("anon set session");
    assert_eq!(anon.status(), StatusCode::UNAUTHORIZED);

    // 2. Nothing captured yet: the absence is an explicit `null`, not a 404.
    let resp = http.get(&session_url).header("X-User-Id", "alice").send().await.expect("get");
    assert_eq!(resp.status(), StatusCode::OK);
    let raw = resp.text().await.expect("get body");
    assert_metadata_only("browser session", &raw, &BROWSER_SESSION_KEYS);
    assert_eq!(
        raw.trim(),
        "null",
        "a credential with no captured session answers null: {raw}"
    );

    // 3. Capture one. The response names the origins and the migratability
    //    verdict and counts the cookies — never a cookie name or value.
    let resp = http
        .post(&session_url)
        .header("X-User-Id", "alice")
        .json(&serde_json::json!({ "origins": ["https://claude.ai", "https://api.anthropic.com"] }))
        .send()
        .await
        .expect("set session");
    assert_eq!(resp.status(), StatusCode::OK);
    let raw = resp.text().await.expect("set session body");
    assert_metadata_only("browser session", &raw, &BROWSER_SESSION_KEYS);
    let body: serde_json::Value = serde_json::from_str(&raw).expect("set session json");
    assert_eq!(
        body["origins"],
        serde_json::json!(["https://claude.ai", "https://api.anthropic.com"])
    );
    assert_eq!(body["migratability"], serde_json::json!("migratable"));
    assert_eq!(
        body["cookie_count"],
        serde_json::json!(0),
        "the view carries a COUNT, so there is no field a cookie could travel in: {raw}"
    );

    // 4. The capture is readable back, and replacing it replaces the origins.
    let resp = http
        .get(&session_url)
        .header("X-User-Id", "alice")
        .send()
        .await
        .expect("re-get");
    let raw = resp.text().await.expect("re-get body");
    assert_metadata_only("browser session", &raw, &BROWSER_SESSION_KEYS);
    let body: serde_json::Value = serde_json::from_str(&raw).expect("re-get json");
    assert_eq!(
        body["origins"],
        serde_json::json!(["https://claude.ai", "https://api.anthropic.com"]),
        "{raw}"
    );
    let resp = http
        .post(&session_url)
        .header("X-User-Id", "alice")
        .json(&serde_json::json!({ "origins": ["https://claude.ai"] }))
        .send()
        .await
        .expect("replace session");
    assert_eq!(resp.status(), StatusCode::OK);
    let resp = http
        .get(&session_url)
        .header("X-User-Id", "alice")
        .send()
        .await
        .expect("get again");
    let body: serde_json::Value = resp.json().await.expect("json");
    assert_eq!(
        body["origins"],
        serde_json::json!(["https://claude.ai"]),
        "a capture replaces the previous bundle rather than merging into it"
    );

    // 5. Owner scoping on both verbs.
    let eve = http.get(&session_url).header("X-User-Id", "eve").send().await.expect("eve get");
    assert_eq!(eve.status(), StatusCode::NOT_FOUND);
    let eve = http
        .post(&session_url)
        .header("X-User-Id", "eve")
        .json(&serde_json::json!({ "origins": ["https://evil.example"] }))
        .send()
        .await
        .expect("eve set");
    assert_eq!(
        eve.status(),
        StatusCode::NOT_FOUND,
        "another principal cannot overwrite alice's captured session"
    );

    // ---- reset ---------------------------------------------------------------
    let reset_url = |id: &str| format!("{}/api/v1/credentials/{id}/reset", harness.rest_url);

    // 6. Unauthenticated is refused.
    let anon = http.post(reset_url(resettable_id)).send().await.expect("anon reset");
    assert_eq!(anon.status(), StatusCode::UNAUTHORIZED);

    // 7. Provider-gated: a credential whose provider has no meter is refused
    //    with 400 rather than reporting a reset that never happened.
    let resp = http
        .post(reset_url(&shared_id))
        .header("X-User-Id", "alice")
        .send()
        .await
        .expect("reset unsupported");
    assert_eq!(
        resp.status(),
        StatusCode::BAD_REQUEST,
        "a provider with no reset meter must refuse, not report success"
    );
    let raw = resp.text().await.expect("reset unsupported body");
    for needle in ALL_SECRETS {
        assert!(!raw.contains(needle), "refusal leaked `{needle}`: {raw}");
    }

    // 8. A metered provider resets, and the reactive fault it cleared is gone
    //    from the health view afterwards.
    let before: serde_json::Value = http
        .get(format!(
            "{}/api/v1/credentials/{resettable_id}",
            harness.rest_url
        ))
        .header("X-User-Id", "alice")
        .send()
        .await
        .expect("get metered")
        .json()
        .await
        .expect("json");
    assert_eq!(
        before["executors"][0]["urgency"],
        serde_json::json!("reactive-invalidation"),
        "the metered credential starts reactively invalidated: {before}"
    );

    let resp = http
        .post(reset_url(resettable_id))
        .header("X-User-Id", "alice")
        .send()
        .await
        .expect("reset");
    assert_eq!(resp.status(), StatusCode::OK);
    let raw = resp.text().await.expect("reset body");
    assert_metadata_only("reset outcome", &raw, &["id", "reset"]);
    let body: serde_json::Value = serde_json::from_str(&raw).expect("reset json");
    assert_eq!(body["id"], serde_json::json!(resettable_id));
    assert_eq!(body["reset"], serde_json::json!(true), "{raw}");

    let after: serde_json::Value = http
        .get(format!(
            "{}/api/v1/credentials/{resettable_id}",
            harness.rest_url
        ))
        .header("X-User-Id", "alice")
        .send()
        .await
        .expect("get metered after")
        .json()
        .await
        .expect("json");
    assert_eq!(
        after["executors"][0]["urgency"],
        serde_json::json!("none"),
        "clearing the provider's meter cleared the reactive fault: {after}"
    );

    // 9. Owner scoping.
    let eve = http
        .post(reset_url(resettable_id))
        .header("X-User-Id", "eve")
        .send()
        .await
        .expect("eve reset");
    assert_eq!(eve.status(), StatusCode::NOT_FOUND);

    // ---- delete --------------------------------------------------------------
    let delete_url = |id: &str| format!("{}/api/v1/credentials/{id}", harness.rest_url);

    // 10. Unauthenticated is refused, and another principal's delete is a 404 —
    //     so a credential is never removed by someone who cannot see it.
    let anon = http.delete(delete_url(&shared_id)).send().await.expect("anon delete");
    assert_eq!(anon.status(), StatusCode::UNAUTHORIZED);
    let eve = http
        .delete(delete_url(&shared_id))
        .header("X-User-Id", "eve")
        .send()
        .await
        .expect("eve delete");
    assert_eq!(eve.status(), StatusCode::NOT_FOUND);
    let still_there = http
        .get(delete_url(&shared_id))
        .header("X-User-Id", "alice")
        .send()
        .await
        .expect("get after refused deletes");
    assert_eq!(
        still_there.status(),
        StatusCode::OK,
        "a refused delete must not have removed anything"
    );

    // 11. The owner's delete removes exactly that credential.
    let resp = http
        .delete(delete_url(&shared_id))
        .header("X-User-Id", "alice")
        .send()
        .await
        .expect("delete");
    assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    let gone = http
        .get(delete_url(&shared_id))
        .header("X-User-Id", "alice")
        .send()
        .await
        .expect("get deleted");
    assert_eq!(gone.status(), StatusCode::NOT_FOUND);

    let list: serde_json::Value = http
        .get(format!("{}/api/v1/credentials", harness.rest_url))
        .header("X-User-Id", "alice")
        .send()
        .await
        .expect("list after delete")
        .json()
        .await
        .expect("json");
    let remaining: Vec<&str> = list
        .as_array()
        .expect("array")
        .iter()
        .filter_map(|c| c["id"].as_str())
        .collect();
    assert_eq!(
        remaining,
        ["cred-codex-rotating", resettable_id],
        "only the named credential went: {list}"
    );

    // 12. Deleting it again is a 404 rather than a silent success.
    let resp = http
        .delete(delete_url(&shared_id))
        .header("X-User-Id", "alice")
        .send()
        .await
        .expect("delete twice");
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);

    harness.shutdown();
    mock_handle.abort();
}

#[tokio::test]
async fn e2e_login_request_completion_enrolls_hard_credential_and_mints_soft_credential() {
    let provider = Arc::new(InMemoryCredentialsProvider::new());
    let harness =
        RestHarness::start_with_credentials(Arc::new(TestTaskController::new()), provider).await;
    let http = reqwest::Client::new();

    // 1. Raise a login request with hard-credential enrollment intent (matching
    //    the WebUI Add-account consent step).
    let create_resp = http
        .post(format!("{}/api/v1/login-requests", harness.rest_url))
        .header("X-User-Id", "local-operator")
        .json(&serde_json::json!({
            "provider": "claude",
            "profilePath": "~/.local/share/agent-browser-profiles/claude",
            "purpose": "mint_issued_token",
            "autonomy": "plus_email",
            "enroll": ["email_channel"]
        }))
        .send()
        .await
        .expect("create login request");
    assert_eq!(create_resp.status(), StatusCode::OK);
    let created: serde_json::Value = create_resp.json().await.expect("create json");
    let login_id = created["id"].as_str().expect("login id");

    // 2. Transition the login request to `completed` — this consumes the
    //    enrollment intent sidecar and registers the account + hard factor in
    //    the credentials provider.
    let trans_resp = http
        .post(format!(
            "{}/api/v1/login-requests/{login_id}/transition",
            harness.rest_url
        ))
        .header("X-User-Id", "local-operator")
        .json(&serde_json::json!({ "status": "completed" }))
        .send()
        .await
        .expect("transition login request");
    assert_eq!(trans_resp.status(), StatusCode::OK);

    // 3. Verify GET /api/v1/credentials now lists `cred-claude-enrolled` and
    //    GET /api/v1/credentials/cred-claude-enrolled/2fa lists `email_channel`.
    let creds: serde_json::Value = http
        .get(format!("{}/api/v1/credentials", harness.rest_url))
        .header("X-User-Id", "local-operator")
        .send()
        .await
        .expect("list credentials")
        .json()
        .await
        .expect("list json");
    let enrolled = creds
        .as_array()
        .expect("array")
        .iter()
        .find(|c| c["id"] == serde_json::json!("cred-claude-enrolled"))
        .expect("cred-claude-enrolled present");
    assert_eq!(
        enrolled["executors"][0]["urgency"],
        serde_json::json!("reactive-invalidation")
    );

    let factors: serde_json::Value = http
        .get(format!(
            "{}/api/v1/credentials/cred-claude-enrolled/2fa",
            harness.rest_url
        ))
        .header("X-User-Id", "local-operator")
        .send()
        .await
        .expect("list factors")
        .json()
        .await
        .expect("factors json");
    let factor_arr = factors.as_array().expect("factors array");
    assert_eq!(factor_arr.len(), 1);
    assert_eq!(factor_arr[0]["kind"], serde_json::json!("email_channel"));
    assert_eq!(factor_arr[0]["autonomy"], serde_json::json!("plus-email"));

    // 4. Trigger POST /api/v1/credentials/cred-claude-enrolled/refresh to mint
    //    the soft credential from the enrolled hard credential.
    let refresh_resp = http
        .post(format!(
            "{}/api/v1/credentials/cred-claude-enrolled/refresh",
            harness.rest_url
        ))
        .header("X-User-Id", "local-operator")
        .send()
        .await
        .expect("refresh enrolled credential");
    assert_eq!(refresh_resp.status(), StatusCode::OK);
    let outcome: serde_json::Value = refresh_resp.json().await.expect("refresh outcome");
    assert_eq!(
        outcome["urgency_before"],
        serde_json::json!("reactive-invalidation")
    );
    assert_eq!(outcome["urgency_after"], serde_json::json!("none"));
    assert_eq!(outcome["mint_count"], serde_json::json!(1));
    assert_eq!(outcome["state"], serde_json::json!("healthy"));

    harness.shutdown();
}
