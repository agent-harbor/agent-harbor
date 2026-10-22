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
//!
//! * `e2e_registry_credentials_provider_lists_real_accounts` (Account limits
//!   AL7) — the PRODUCTION dependency builder (`DefaultServerDependencies`),
//!   given a fixture `accounts.toml` with real credential files, serves those
//!   accounts from `GET /api/v1/credentials` through the registry-backed
//!   provider, each with the `limits_summary` of the dashboard's stored rows.
//!   Its only fixtures are invented: the registry, credential files (marker
//!   strings in every secret field), a TOTP enrollment and the store rows a
//!   proxy would have written. No mock provider is involved: nothing in it
//!   talks to a provider.
//! * `e2e_credentials_reads_require_a_data_credential` (AL7 review) — the
//!   reads are SDS5 data endpoints of the `account-limits` source on that
//!   production server: `401` without a data credential, `403` for a session
//!   token without the grant, `200` for the GUI token, the WebUI cookie, a
//!   granted session token and a configured API key; the actions are not.
//!
//! The in-memory provider tests read through [`signed_in_client`] (a GUI
//! token minted from the server's own UI credential store), because the reads
//! need a data credential; the cooperative `X-User-Id` still names the owner.

#[path = "common/failure_log.rs"]
mod failure_log;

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

/// A client signed in as the Electron GUI is: every request carries a GUI
/// token minted from the server's own UI credential store. The reads of
/// `/api/v1/credentials` are SDS5 data endpoints (Account-Limits-Dashboard
/// AL7), so a read needs it; the actions are not, and ignore it. The owner is
/// still the cooperative `X-User-Id` each request names.
fn signed_in_client(harness: &RestHarness) -> reqwest::Client {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::AUTHORIZATION,
        reqwest::header::HeaderValue::from_str(&harness.gui_authorization())
            .expect("a GUI token is a header value"),
    );
    reqwest::Client::builder().default_headers(headers).build().expect("client")
}

/// The problem type of a data endpoint's refusal of a caller with no data
/// credential (`crate::data_auth`).
const DATA_AUTH_REQUIRED: &str = "https://docs.example.com/errors/data-auth-required";

/// Assert `response` is a data endpoint's `401 data-auth-required`.
async fn assert_data_auth_required(label: &str, response: reqwest::Response) {
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{label}");
    let body: serde_json::Value = response.json().await.expect("a problem body");
    assert_eq!(body["type"], DATA_AUTH_REQUIRED, "{label}: {body}");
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
    let http = signed_in_client(&harness);
    let url = format!("{}/api/v1/credentials", harness.rest_url);

    // 1. Unauthenticated is refused — the credential surface is never
    //    reachable without a data credential (SDS5, since AL7) AND an
    //    identified principal. The cooperative X-User-Id alone, which was
    //    enough before AL7, is not a credential.
    let anon = reqwest::Client::new().get(&url).send().await.expect("anon list");
    assert_data_auth_required("anonymous list", anon).await;
    let hinted = reqwest::Client::new()
        .get(&url)
        .header("X-User-Id", "alice")
        .send()
        .await
        .expect("hinted list");
    assert_data_auth_required("X-User-Id without a credential", hinted).await;
    let ownerless = http.get(&url).send().await.expect("signed in, no owner");
    assert_eq!(
        ownerless.status(),
        StatusCode::UNAUTHORIZED,
        "a signed-in read still needs the owner it is scoped to"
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
    let http = signed_in_client(&harness);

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
    let http = signed_in_client(&harness);
    let verify_url = |id: &str| format!("{}/api/v1/credentials/{id}/verify", harness.rest_url);

    // 1. Unauthenticated is refused before the provider is ever reached.
    let anon = reqwest::Client::new()
        .post(verify_url(&shared_id))
        .send()
        .await
        .expect("anon verify");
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
    let http = signed_in_client(&harness);
    let factors_url = format!("{}/api/v1/credentials/{shared_id}/2fa", harness.rest_url);

    // 1. Unauthenticated is refused on both the read and the enrollment.
    let anon = reqwest::Client::new()
        .get(&factors_url)
        .send()
        .await
        .expect("anon list factors");
    assert_eq!(anon.status(), StatusCode::UNAUTHORIZED);
    let anon = reqwest::Client::new()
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
    let http = signed_in_client(&harness);
    let session_url = format!(
        "{}/api/v1/credentials/{shared_id}/browser-session",
        harness.rest_url
    );

    // ---- browser session -----------------------------------------------------
    // 1. Unauthenticated is refused on both verbs.
    let anon = reqwest::Client::new().get(&session_url).send().await.expect("anon get session");
    assert_eq!(anon.status(), StatusCode::UNAUTHORIZED);
    let anon = reqwest::Client::new()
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
    let anon = reqwest::Client::new()
        .post(reset_url(resettable_id))
        .send()
        .await
        .expect("anon reset");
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
    let anon = reqwest::Client::new()
        .delete(delete_url(&shared_id))
        .send()
        .await
        .expect("anon delete");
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
    let http = signed_in_client(&harness);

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

// ============================================================================
// Account limits AL7: the production builder serves the real registry
// ============================================================================

/// Marker "secrets" in the AL7 fixture's credential files, factor seed and
/// passphrases. None may appear in any response body.
const REGISTRY_MARKERS: [&str; 8] = [
    "sk-ant-oat01-AL7MARKER-claude-work-a-access-71c3",
    "sk-ant-ort01-AL7MARKER-claude-work-a-refresh-9d02",
    "AIzaAL7MARKERgeminiApiKey000000000000000",
    "AL7MARKER-cursor-session-cookie-value-5be1",
    "sk-ant-oat01-AL7MARKER-claude-sealed-access-0a7d",
    "al7-invented-at-rest-passphrase",
    "al7-invented-fleet-passphrase",
    // RFC 6238 Appendix B seed (Base32), the invented TOTP factor.
    "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ",
];

/// A Claude OAuth access expiry far in the future (2100-01-01).
const FAR_EXPIRY_MS: i64 = 4_102_444_800_000;

fn assert_no_registry_marker(label: &str, raw: &str) {
    for marker in REGISTRY_MARKERS {
        assert!(
            !raw.contains(marker),
            "{label} leaked secret material `{marker}`: {raw}"
        );
    }
}

/// A production server (`DefaultServerDependencies`, as the daemon builds it)
/// over a fixture registry and a database holding the dashboard's rows.
struct RegistryServer {
    base: String,
    /// The server's UI credential store and token issuer, to sign in as the
    /// GUI or the WebUI does, or as an agent session.
    ui_auth: Arc<ah_rest_server::data_auth::UiAuth>,
    sdk_tokens: Arc<ah_rest_server::sdk_auth::SdkTokenIssuer>,
    /// A live session a session capability token can name.
    agent_session_id: String,
    handle: tokio::task::JoinHandle<()>,
    _temp: tempfile::TempDir,
}

impl Drop for RegistryServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// Write the AL7 fixture registry: a Claude OAuth login with a TOTP factor, a
/// Gemini API key, a Cursor browser session, an encrypted Claude login, and
/// a Claude account with nothing stored.
async fn seed_al7_registry(credentials: &ah_credentials::CredentialsConfig) {
    use ah_credentials::Account;
    let work_a = Account::new("work-a".to_string(), AgentSoftware::Claude);
    let mut api_key = Account::new("api-key".to_string(), AgentSoftware::Gemini);
    api_key.credential_kind = Some(CredentialKind::StaticKey);
    let browser = Account::new("browser".to_string(), AgentSoftware::Cursor);
    let mut sealed = Account::new("sealed".to_string(), AgentSoftware::Claude);
    sealed.encrypted = true;
    let signed_out = Account::new("signed-out".to_string(), AgentSoftware::Claude);

    let mut registry = ah_credentials::types::AccountRegistry::new();
    for account in [&work_a, &api_key, &browser, &sealed, &signed_out] {
        registry.add_account(account.clone());
    }
    ah_credentials::storage::save_registry(credentials, &registry)
        .await
        .expect("write the fixture registry");

    let clear = [
        (
            &work_a,
            serde_json::json!({ "claudeAiOauth": {
                "accessToken": REGISTRY_MARKERS[0],
                "refreshToken": REGISTRY_MARKERS[1],
                "expiresAt": FAR_EXPIRY_MS,
                "refreshTokenExpiresAt": FAR_EXPIRY_MS,
                "subscriptionType": "max"
            }}),
        ),
        (
            &api_key,
            serde_json::json!({ "GEMINI_API_KEY": REGISTRY_MARKERS[2] }),
        ),
        (
            &browser,
            serde_json::json!({ "cookies": [
                {
                    "name": "session",
                    "value": REGISTRY_MARKERS[3],
                    "domain": ".cursor.example.com",
                    "expires": FAR_EXPIRY_MS / 1000
                },
                { "name": "pref", "value": "dark", "domain": "cursor.example.com", "expires": -1 }
            ]}),
        ),
    ];
    for (account, data) in clear {
        ah_credentials::storage::write_account_credentials(credentials, account, &data, None, None)
            .await
            .expect("write fixture credentials");
    }
    ah_credentials::storage::write_account_credentials(
        credentials,
        &sealed,
        &serde_json::json!({ "claudeAiOauth": { "accessToken": REGISTRY_MARKERS[4] } }),
        Some(REGISTRY_MARKERS[5]),
        None,
    )
    .await
    .expect("write the encrypted credential");

    ah_credentials::two_factor::VaultTwoFactorStore::new(credentials.clone(), REGISTRY_MARKERS[6])
        .enroll_totp("work-a", "phone", REGISTRY_MARKERS[7])
        .await
        .expect("enroll the fixture TOTP factor");
}

/// Record `windows` of `account_id` as the proxy would.
async fn record_al7_windows(
    db: &ah_local_db::Database,
    account_id: &str,
    windows: &[(
        ah_account_limits::WindowKind,
        ah_account_limits::WindowStatus,
        f64,
        i64,
    )],
) {
    use ah_account_limits::{
        LimitProvider, LimitSource, ObservationId, ResetBasis, WindowObservation, WindowValues,
    };
    let now = Utc::now().timestamp_millis();
    let (agent, _) = account_id.split_once(':').expect("an account id");
    for (kind, status, used_percent, reset_at_ms) in windows {
        let values = WindowValues {
            account_id: account_id.to_string(),
            agent: agent.to_string(),
            limit_provider: LimitProvider::Anthropic,
            window_kind: *kind,
            scope: String::new(),
            label: None,
            used_percent: Some(*used_percent),
            used: None,
            limit_value: None,
            unit: None,
            status: *status,
            reset_at_ms: Some(*reset_at_ms),
            window_seconds: None,
            observed_at_ms: now - 60_000,
            source: LimitSource::ProxyHeader,
            source_detail: Some("anthropic-ratelimit-unified".to_string()),
            device_id: "dev-al7-proxy-fixture".to_string(),
            observation_id: ObservationId::generate(now - 60_000),
        };
        ah_local_db::AccountLimitStore::new(db.pool())
            .record_observation(
                ah_local_db::DEFAULT_TENANT_ID,
                &WindowObservation {
                    observed_at_raw_ms: values.observed_at_ms,
                    values,
                    reset_basis: ResetBasis::Absolute,
                },
                None,
                now,
            )
            .await
            .expect("record a window");
    }
}

async fn start_registry_server() -> RegistryServer {
    start_registry_server_with(None).await
}

/// [`start_registry_server`], with REST authentication (`api_key`) when given.
async fn start_registry_server_with(api_key: Option<&str>) -> RegistryServer {
    use ah_account_limits::{WindowKind, WindowStatus};
    let temp = tempfile::tempdir().expect("tempdir");
    let credentials = ah_credentials::CredentialsConfig {
        storage_path: Some(temp.path().join("credentials")),
        ..ah_credentials::CredentialsConfig::default()
    };
    seed_al7_registry(&credentials).await;

    let database_path = temp.path().join("daemon.sqlite");
    let config = ah_rest_server::ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: database_path.to_string_lossy().to_string(),
        recordings_dir: Some(temp.path().join("recordings")),
        credential_registry: Some(credentials),
        api_key: api_key.map(str::to_string),
        ..ah_rest_server::ServerConfig::default()
    };
    let deps =
        ah_rest_server::dependencies::DefaultServerDependencies::new_read_only(config.clone())
            .await
            .expect("dependencies");
    let (state, _abort_handles) = deps.into_state_with_abort_handles();

    // The dashboard's rows, from a second connection (the proxy's process).
    let proxy_db = ah_local_db::Database::open_sqlite_path(
        &database_path,
        &ah_local_db::PoolConfig::default(),
    )
    .await
    .expect("open the proxy's connection");
    let now = Utc::now().timestamp_millis();
    record_al7_windows(
        &proxy_db,
        "claude:work-a",
        &[
            (
                WindowKind::Rolling5h,
                WindowStatus::Ok,
                40.0,
                now + 3_600_000,
            ),
            (
                WindowKind::Weekly,
                WindowStatus::Warning,
                85.0,
                now + 86_400_000,
            ),
        ],
    )
    .await;
    record_al7_windows(
        &proxy_db,
        "claude:sealed",
        &[(
            WindowKind::Rolling5h,
            WindowStatus::Limited,
            100.0,
            now + 1_800_000,
        )],
    )
    .await;
    // Not in the registry (removed from it): never listed.
    record_al7_windows(
        &proxy_db,
        "claude:removed",
        &[(
            WindowKind::Rolling5h,
            WindowStatus::Ok,
            10.0,
            now + 3_600_000,
        )],
    )
    .await;

    let agent_session_id = state
        .session_store
        .create_session(&RestHarness::sample_task_request())
        .await
        .expect("create a session")
        .pop()
        .expect("a session id");
    let ui_auth = Arc::clone(&state.ui_auth);
    let sdk_tokens = Arc::clone(&state.sdk_tokens);
    let server = ah_rest_server::Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let base = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    let http = reqwest::Client::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        if let Ok(response) = http.get(format!("{base}/api/v1/healthz")).send().await {
            if response.status().is_success() {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the server did not become healthy"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    RegistryServer {
        base,
        ui_auth,
        sdk_tokens,
        agent_session_id,
        handle,
        _temp: temp,
    }
}

impl RegistryServer {
    /// An `Authorization` value with a fresh Electron GUI token.
    fn gui_authorization(&self) -> String {
        let token = self
            .ui_auth
            .mint(ah_rest_server::data_auth::UiCredentialKind::GuiToken)
            .expect("mint a GUI token");
        format!("AhUiToken {token}")
    }

    /// An `Authorization` value with a capability token of the live agent
    /// session, granted `sources`.
    fn session_authorization(&self, sources: &[&str]) -> String {
        let sources: Vec<String> = sources.iter().map(|source| source.to_string()).collect();
        let token = self
            .sdk_tokens
            .mint_session_capability_token(&self.agent_session_id, &sources)
            .expect("mint a session token");
        format!("AhSessionToken {token}")
    }

    /// The WebUI's session cookie, from a redeemed login code.
    fn webui_cookie(&self) -> String {
        let code = self
            .ui_auth
            .mint(ah_rest_server::data_auth::UiCredentialKind::LoginCode)
            .expect("mint a login code");
        let secret = self
            .ui_auth
            .exchange_login_code(&code)
            .expect("redeem the login code")
            .expect("a WebUI session");
        format!("ah_ui_session={secret}")
    }
}

/// `GET` `path` as the signed-in GUI does (a GUI token and the cooperative
/// owner header), returning the status and the raw body, which is checked
/// for every marker.
async fn get_raw(
    http: &reqwest::Client,
    server: &RegistryServer,
    path: &str,
) -> (StatusCode, String) {
    let response = http
        .get(format!("{}/api/v1/credentials{path}", server.base))
        .header(reqwest::header::AUTHORIZATION, server.gui_authorization())
        .header("X-User-Id", "local-operator")
        .send()
        .await
        .expect("request");
    let status = response.status();
    let body = response.text().await.expect("body");
    assert_no_registry_marker(path, &body);
    (status, body)
}

fn view<'a>(list: &'a serde_json::Value, id: &str) -> &'a serde_json::Value {
    list.as_array()
        .expect("array of credentials")
        .iter()
        .find(|view| view["id"] == id)
        .unwrap_or_else(|| panic!("{id} is listed: {list}"))
}

/// The production dependency builder serves the real registry: every fixture
/// account, by its dashboard id, with its derived health and its
/// `limits_summary`, and never a byte of a stored secret. Mutations are
/// refused (read-only), and an account only the store knows is not listed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_registry_credentials_provider_lists_real_accounts() {
    let server = start_registry_server().await;
    let mut log = failure_log::FailureLog::new("credentials_api", "registry_provider");
    let http = reqwest::Client::new();

    // Unauthenticated, even with the cooperative owner header, is refused:
    // the reads are data endpoints (e2e_credentials_reads_require_a_data_credential).
    let anon = reqwest::Client::new()
        .get(format!("{}/api/v1/credentials", server.base))
        .header("X-User-Id", "local-operator")
        .send()
        .await
        .expect("anonymous list");
    assert_data_auth_required("anonymous registry list", anon).await;

    let (status, raw) = get_raw(&http, &server, "").await;
    log.record(format_args!("list: {raw}"));
    assert_eq!(status, StatusCode::OK, "{raw}");
    assert_metadata_only(
        "registry list",
        &raw,
        &[
            "id",
            "account",
            "agent",
            "kind",
            "shared",
            "executors",
            "limits_summary",
        ],
    );
    let list: serde_json::Value = serde_json::from_str(&raw).expect("JSON list");
    let mut ids: Vec<&str> = list
        .as_array()
        .expect("array")
        .iter()
        .map(|view| view["id"].as_str().expect("id"))
        .collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        [
            "claude:sealed",
            "claude:signed-out",
            "claude:work-a",
            "cursor-gui:browser",
            "gemini:api-key"
        ],
        "exactly the registry's accounts: {raw}"
    );

    // A readable Claude login: kind from its payload, signed in by its stated
    // refresh expiry, and the dashboard's summary (85 % weekly is the worst).
    let work_a = view(&list, "claude:work-a");
    assert_eq!(work_a["account"], "work-a");
    assert_eq!(work_a["agent"], "claude");
    assert_eq!(work_a["kind"], "rotating-token");
    assert_eq!(work_a["shared"], false);
    let lineage = &work_a["executors"][0];
    assert_eq!(lineage["executor"], "local");
    assert_eq!(lineage["urgency"], "none");
    assert_eq!(lineage["reactive_unauthorized"], false);
    assert_eq!(
        lineage["expires_at"],
        chrono::DateTime::<Utc>::from_timestamp_millis(FAR_EXPIRY_MS)
            .expect("expiry")
            .to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true),
        "the refresh token's expiry is the re-login expiry"
    );
    let summary = &work_a["limits_summary"];
    assert_eq!(summary["account_id"], "claude:work-a");
    assert_eq!(summary["availability"]["state"], "now");
    assert_eq!(summary["no_limit_source"], false);
    assert_eq!(summary["worst_window"]["window_kind"], "weekly");
    assert_eq!(summary["worst_window"]["used_percent"], 85.0);
    assert_eq!(summary["worst_window"]["status"], "warning");

    // A limited account is available at its window's reset.
    let sealed = view(&list, "claude:sealed");
    assert_eq!(sealed["limits_summary"]["availability"]["state"], "at");
    assert_eq!(
        sealed["limits_summary"]["worst_window"]["status"],
        "limited"
    );

    // A static key: shared, and a provider with no limit source.
    let api_key = view(&list, "gemini:api-key");
    assert_eq!(api_key["kind"], "static-key");
    assert_eq!(api_key["shared"], true);
    assert_eq!(api_key["executors"][0]["executor"], serde_json::Value::Null);
    assert_eq!(api_key["limits_summary"]["no_limit_source"], true);
    assert_eq!(
        api_key["limits_summary"]["worst_window"],
        serde_json::Value::Null
    );

    // Nothing stored: signed out, so it needs attention; no reading yet.
    let signed_out = view(&list, "claude:signed-out");
    assert_eq!(signed_out["executors"][0]["health"], "needs-attention");
    assert_eq!(
        signed_out["limits_summary"]["availability"]["state"],
        "unknown"
    );

    // One account, by its percent-encoded id, in the same shape.
    let (status, raw_one) = get_raw(&http, &server, "/claude%3Awork-a").await;
    assert_eq!(status, StatusCode::OK, "{raw_one}");
    let one: serde_json::Value = serde_json::from_str(&raw_one).expect("JSON");
    assert_eq!(one["executors"], work_a["executors"]);
    assert_eq!(one["limits_summary"]["account_id"], "claude:work-a");

    // The factor sidecar's metadata, never the seed.
    let (status, raw_factors) = get_raw(&http, &server, "/claude%3Awork-a/2fa").await;
    log.record(format_args!("factors: {raw_factors}"));
    assert_eq!(status, StatusCode::OK, "{raw_factors}");
    assert_metadata_only(
        "registry factors",
        &raw_factors,
        &["id", "kind", "autonomy", "created_at"],
    );
    let factors: serde_json::Value = serde_json::from_str(&raw_factors).expect("JSON");
    assert_eq!(factors[0]["id"], "phone");
    assert_eq!(factors[0]["kind"], "totp");

    // The browser session's count, origins and expiry, never a cookie.
    let (status, raw_session) =
        get_raw(&http, &server, "/cursor-gui%3Abrowser/browser-session").await;
    log.record(format_args!("session: {raw_session}"));
    assert_eq!(status, StatusCode::OK, "{raw_session}");
    let session: serde_json::Value = serde_json::from_str(&raw_session).expect("JSON");
    assert_eq!(session["cookie_count"], 2);
    assert_eq!(
        session["origins"],
        serde_json::json!(["https://cursor.example.com"])
    );
    assert!(session["expiry_hint"].is_string(), "{raw_session}");
    assert!(
        !raw_session.contains("dark"),
        "no cookie value: {raw_session}"
    );

    // Read-only: a mutation names the command to use, an unknown id is 404,
    // and an account only the store knows does not exist here.
    let verify = http
        .post(format!(
            "{}/api/v1/credentials/claude%3Awork-a/verify",
            server.base
        ))
        .header("X-User-Id", "local-operator")
        .send()
        .await
        .expect("verify");
    assert_eq!(verify.status(), StatusCode::BAD_REQUEST);
    let verify_body = verify.text().await.expect("body");
    assert!(
        verify_body.contains("ah credentials verify"),
        "{verify_body}"
    );
    let delete = http
        .delete(format!(
            "{}/api/v1/credentials/claude%3Awork-a",
            server.base
        ))
        .header("X-User-Id", "local-operator")
        .send()
        .await
        .expect("delete");
    assert_eq!(delete.status(), StatusCode::BAD_REQUEST);
    for path in ["/claude%3Aremoved", "/claude%3Anobody/verify"] {
        let response = http
            .request(
                if path.ends_with("/verify") {
                    reqwest::Method::POST
                } else {
                    reqwest::Method::GET
                },
                format!("{}/api/v1/credentials{path}", server.base),
            )
            .header(reqwest::header::AUTHORIZATION, server.gui_authorization())
            .header("X-User-Id", "local-operator")
            .send()
            .await
            .expect("request");
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
    // The registry is still whole: the refused delete removed nothing.
    let (_, raw_after) = get_raw(&http, &server, "").await;
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&raw_after)
            .expect("JSON")
            .as_array()
            .expect("array")
            .len(),
        5
    );
}

/// Send `request`, scan its body for every registry marker, and return the
/// status, the body and the problem type (when it is a problem).
async fn send_scanned(
    label: &str,
    request: reqwest::RequestBuilder,
) -> (StatusCode, String, Option<String>) {
    let response = request.send().await.expect("request");
    let status = response.status();
    let body = response.text().await.expect("body");
    assert_no_registry_marker(label, &body);
    let problem = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|value| value["type"].as_str().map(str::to_string));
    (status, body, problem)
}

/// Account-Limits-Dashboard AL7 review: since the daemon serves its real
/// registry from `/api/v1/credentials`, the reads (`GET`, `HEAD`) are SDS5
/// data endpoints of the `account-limits` source, gated exactly as
/// `/api/v1/account-limits` is: no data credential is `401
/// data-auth-required` (the cooperative `X-User-Id` alone, enough before, is
/// not a credential), a session token not granted `account-limits` is `403`,
/// and the GUI token, the WebUI cookie (same-origin `GET`), a granted session
/// token and, on a daemon with REST authentication, its API key are admitted.
/// The actions are not data endpoints: they keep the M12 path (here the
/// registry provider's read-only `400`) and refuse a session token. Every
/// body is scanned for the registry's secret markers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_credentials_reads_require_a_data_credential() {
    let server = start_registry_server().await;
    let mut log = failure_log::FailureLog::new("credentials_api", "reads_require_data_credential");
    let http = reqwest::Client::new();
    let url = |path: &str| format!("{}/api/v1/credentials{path}", server.base);
    let reads = [
        "",
        "/claude%3Awork-a",
        "/claude%3Awork-a/2fa",
        "/cursor-gui%3Abrowser/browser-session",
    ];
    let get = |path: &str, authorization: Option<&str>| {
        let request = http.get(url(path)).header("X-User-Id", "local-operator");
        match authorization {
            Some(value) => request.header(reqwest::header::AUTHORIZATION, value),
            None => request,
        }
    };

    // No data credential: 401 data-auth-required on every read, GET and HEAD,
    // with the challenge naming the accepted schemes.
    for path in reads {
        let response = get(path, None).send().await.expect("request");
        assert_eq!(
            response
                .headers()
                .get(reqwest::header::WWW_AUTHENTICATE)
                .and_then(|value| value.to_str().ok()),
            Some("AhSessionToken, AhUiToken"),
            "anonymous {path}"
        );
        assert_data_auth_required(&format!("anonymous GET {path}"), response).await;
        let head = http
            .head(url(path))
            .header("X-User-Id", "local-operator")
            .send()
            .await
            .expect("head");
        assert_eq!(
            head.status(),
            StatusCode::UNAUTHORIZED,
            "anonymous HEAD {path}"
        );
    }
    // A REST credential proves nothing on a daemon without REST authentication.
    let (status, body, problem) = send_scanned(
        "unverifiable API key",
        get("", Some("ApiKey al7-invented-key")),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(problem.as_deref(), Some(DATA_AUTH_REQUIRED));

    // A session token without the grant: 403 data-source-not-granted.
    for sources in [&[][..], &["llm-chat-history", "session-history"][..]] {
        let authorization = server.session_authorization(sources);
        for path in reads {
            let (status, body, problem) = send_scanned(
                &format!("session {sources:?} {path}"),
                get(path, Some(&authorization)),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{sources:?} {path}: {body}");
            assert_eq!(
                problem.as_deref(),
                Some("https://docs.example.com/errors/data-source-not-granted"),
                "{sources:?} {path}"
            );
        }
    }

    // Admitted: the GUI token, a session granted `account-limits`, and the
    // WebUI cookie on a same-origin GET. Each sees the whole registry.
    let gui = server.gui_authorization();
    let granted = server.session_authorization(&["account-limits"]);
    for (label, authorization) in [("GUI token", &gui), ("granted session", &granted)] {
        for path in reads {
            let (status, body, _) =
                send_scanned(&format!("{label} {path}"), get(path, Some(authorization))).await;
            log.record(format_args!("{label} {path}: {status}"));
            assert_eq!(status, StatusCode::OK, "{label} {path}: {body}");
            if path.is_empty() {
                let list: serde_json::Value = serde_json::from_str(&body).expect("JSON");
                assert_eq!(list.as_array().map(Vec::len), Some(5), "{label}: {body}");
            }
        }
    }
    let head = http
        .head(url(""))
        .header("X-User-Id", "local-operator")
        .header(reqwest::header::AUTHORIZATION, &gui)
        .send()
        .await
        .expect("head");
    assert_eq!(head.status(), StatusCode::OK, "GUI HEAD");
    let cookie = server.webui_cookie();
    for path in reads {
        let (status, body, _) = send_scanned(
            &format!("cookie {path}"),
            get(path, None)
                .header(reqwest::header::COOKIE, &cookie)
                .header("sec-fetch-site", "same-origin"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "cookie {path}: {body}");
    }
    let (status, _, problem) = send_scanned(
        "cross-site cookie",
        get("", None)
            .header(reqwest::header::COOKIE, &cookie)
            .header("sec-fetch-site", "same-site"),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "the cookie from another origin"
    );
    assert_eq!(problem.as_deref(), Some(DATA_AUTH_REQUIRED));

    // The actions are not data endpoints: without a credential they reach the
    // M12 handlers (here the read-only refusal), and a session token, which is
    // a data credential only, is refused there even when granted.
    let verify = url("/claude%3Awork-a/verify");
    let (status, body, _) = send_scanned(
        "anonymous verify",
        http.post(&verify).header("X-User-Id", "local-operator"),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("ah credentials verify"), "{body}");
    let (status, body, _) = send_scanned(
        "session verify",
        http.post(&verify)
            .header("X-User-Id", "local-operator")
            .header(reqwest::header::AUTHORIZATION, &granted),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // A daemon with REST authentication: its API key is a data credential,
    // a wrong one is refused, and nothing is still 401.
    const API_KEY: &str = "al7-invented-api-key";
    let authenticated = start_registry_server_with(Some(API_KEY)).await;
    let authenticated_url = format!("{}/api/v1/credentials", authenticated.base);
    let (status, body, _) = send_scanned(
        "API key",
        http.get(&authenticated_url)
            .header("X-User-Id", "local-operator")
            .header(reqwest::header::AUTHORIZATION, format!("ApiKey {API_KEY}")),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let list: serde_json::Value = serde_json::from_str(&body).expect("JSON");
    assert_eq!(list.as_array().map(Vec::len), Some(5), "{body}");
    let (status, _, _) = send_scanned(
        "wrong API key",
        http.get(&authenticated_url)
            .header("X-User-Id", "local-operator")
            .header(reqwest::header::AUTHORIZATION, "ApiKey al7-not-the-key"),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "a wrong API key");
    let (status, _, problem) = send_scanned(
        "no credential",
        http.get(&authenticated_url).header("X-User-Id", "local-operator"),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "no credential");
    assert_eq!(problem.as_deref(), Some(DATA_AUTH_REQUIRED));
}
