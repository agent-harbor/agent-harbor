// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the tenant self-service Portal API (M31).
//!
//! These tests exercise the full request/response cycle of every `/portal/*`
//! route, and — because tenant isolation is the whole point of the milestone —
//! spend most of their length proving what a tenant *cannot* do.
//!
//! The app under test mounts the admin router and the portal router in one
//! process, exactly as the binary does. That is deliberate: it is the only
//! configuration in which "a portal credential must not reach admin
//! functionality" is a meaningful claim.

use ah_admin_api::{
    AdminApiState, AdminAuthConfig, PortalAuthConfig, create_admin_router_with_auth,
    create_portal_router_with_auth,
};
use ah_local_db::Database;
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use serde_json::json;
use std::{
    fs::{File, metadata},
    io::Write,
    path::PathBuf,
    sync::Arc,
};
use tower::ServiceExt; // for `oneshot`

const TEST_ADMIN_TOKEN: &str = "test-admin-token";

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!("ah-portal-api-{name}-{}.log", uuid::Uuid::new_v4()));
        let file = File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let bytes = metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(
                stderr,
                "test log available at {} ({} bytes)",
                self.path.display(),
                bytes
            );
        }
    }
}

/// Two orgs, a shared app, and a portal session token per org.
///
/// Every isolation test needs a second tenant to try (and fail) to reach, so
/// the fixture always creates both rather than leaving each test to remember.
struct PortalFixture {
    app: Router,
    db: Database,
    org_a: String,
    org_b: String,
}

const SESSION_A: &str = "portal-session-token-a";
const SESSION_B: &str = "portal-session-token-b";

impl PortalFixture {
    async fn new() -> Self {
        let db = Database::open_in_memory().await.unwrap();
        let state = Arc::new(AdminApiState::new(db.clone()).expect("SQLite local portal state"));

        let org_a = seed_org(&db, "portal-org-a").await;
        let org_b = seed_org(&db, "portal-org-b").await;

        let admin = create_admin_router_with_auth(
            state.clone(),
            AdminAuthConfig::new([TEST_ADMIN_TOKEN]).unwrap(),
        );

        // Both credential kinds are enabled so the tests can cover each.
        let portal_auth = PortalAuthConfig::new([
            (SESSION_A.to_string(), org_a.clone()),
            (SESSION_B.to_string(), org_b.clone()),
        ])
        .unwrap()
        .with_api_keys();
        let portal = create_portal_router_with_auth(state, portal_auth);

        Self {
            app: admin.merge(portal),
            db,
            org_a,
            org_b,
        }
    }

    /// Mint an API key for `org_id` through the admin API and return
    /// `(key_id, plaintext)`.
    ///
    /// Going through the admin route (rather than an INSERT) is what proves the
    /// two surfaces really do share one `api_keys` table and one hashing path.
    async fn mint_key(&self, org_id: &str, description: &str) -> (String, String) {
        self.mint_key_with_expiry(org_id, description, None).await
    }

    async fn mint_key_with_expiry(
        &self,
        org_id: &str,
        description: &str,
        expires_at: Option<&str>,
    ) -> (String, String) {
        let mut body = json!({ "description": description });
        if let Some(expiry) = expires_at {
            body["expires_at"] = json!(expiry);
        }

        let request = admin_request()
            .method("POST")
            .uri(format!("/admin/tenants/{org_id}/api-keys"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();

        let response = self.app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let created: serde_json::Value = serde_json::from_slice(&bytes).unwrap();

        (
            created["id"].as_str().unwrap().to_string(),
            created["key"].as_str().unwrap().to_string(),
        )
    }

    async fn send(&self, request: Request<Body>) -> (StatusCode, String) {
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, String::from_utf8_lossy(&bytes).to_string())
    }

    /// Send a request expected to succeed and parse the JSON body.
    async fn json(&self, request: Request<Body>, log: &mut TestLog) -> serde_json::Value {
        let (status, body) = self.send(request).await;
        log.record(format!("response status={status} body={body}"));
        assert!(
            status.is_success(),
            "expected success, got {status}: {body}"
        );
        serde_json::from_str(&body).unwrap()
    }
}

fn admin_request() -> axum::http::request::Builder {
    Request::builder().header("authorization", format!("Bearer {TEST_ADMIN_TOKEN}"))
}

/// Build a portal request authenticated with `credential`.
fn portal_request(credential: &str) -> axum::http::request::Builder {
    Request::builder().header("authorization", format!("Bearer {credential}"))
}

async fn seed_org(db: &Database, slug: &str) -> String {
    let org_id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

    sqlx::query(
        "INSERT INTO orgs (id, name, slug, status, created_at, updated_at)
         VALUES (?, ?, ?, 'active', ?, ?)",
    )
    .bind(&org_id)
    .bind(format!("Org {slug}"))
    .bind(slug)
    .bind(&now)
    .bind(&now)
    .execute(db.pool())
    .await
    .unwrap();

    org_id
}

/// Every portal route, as `(method, path, body)`.
///
/// Kept in one place so an added route cannot quietly escape the "requires
/// authentication" and "is not reachable with an admin token" sweeps.
fn all_portal_routes() -> Vec<(&'static str, String, Option<serde_json::Value>)> {
    vec![
        ("GET", "/portal/tenant".to_string(), None),
        ("GET", "/portal/api-keys".to_string(), None),
        (
            "POST",
            "/portal/api-keys".to_string(),
            Some(json!({ "description": "should not be created" })),
        ),
        (
            "DELETE",
            format!("/portal/api-keys/{}", uuid::Uuid::new_v4()),
            None,
        ),
        ("GET", "/portal/usage".to_string(), None),
        ("GET", "/portal/quotas".to_string(), None),
        (
            "POST",
            "/portal/support/tickets".to_string(),
            Some(json!({
                "subject": "should not be created",
                "description": "should not be created",
                "priority": "low",
                "category": "general"
            })),
        ),
        ("GET", "/portal/api-docs/openapi.json".to_string(), None),
    ]
}

fn build_portal_request(
    method: &str,
    path: &str,
    body: Option<&serde_json::Value>,
    credential: Option<&str>,
) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(credential) = credential {
        builder = builder.header("authorization", format!("Bearer {credential}"));
    }
    match body {
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    }
}

// =============================================================================
// Test: Portal Authentication Required
// =============================================================================

/// Every portal route rejects unauthenticated and badly-authenticated callers.
///
/// Verifies:
/// - No route is reachable without an `Authorization` header
/// - Unknown tokens, non-Bearer schemes, and empty tokens are rejected
/// - Rejected mutations leave no trace in the database
#[tokio::test]
async fn test_portal_routes_require_valid_credentials() {
    let fixture = PortalFixture::new().await;

    let bad_credentials = [
        None,
        Some("wrong-portal-token"),
        Some("ah_0000000000000000000000000000000000000000000000000000000000000000"),
        Some(""),
    ];

    for (method, path, body) in all_portal_routes() {
        for credential in bad_credentials {
            // An empty credential must be sent as a malformed header rather
            // than "Bearer ", which the builder would normalise.
            let request = build_portal_request(method, &path, body.as_ref(), credential);
            let (status, response_body) = fixture.send(request).await;
            assert_eq!(
                status,
                StatusCode::UNAUTHORIZED,
                "{method} {path} with credential {credential:?} returned {status}: {response_body}"
            );
        }

        // Non-Bearer schemes are not credentials either.
        let request = Request::builder()
            .method(method)
            .uri(&path)
            .header("authorization", format!("Basic {SESSION_A}"))
            .header("content-type", "application/json")
            .body(match &body {
                Some(body) => Body::from(body.to_string()),
                None => Body::empty(),
            })
            .unwrap();
        let (status, _) = fixture.send(request).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{method} {path} with Basic auth"
        );
    }

    // None of the rejected mutations may have written anything.
    let keys: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM api_keys")
        .fetch_one(fixture.db.pool())
        .await
        .unwrap();
    assert_eq!(keys, 0);

    let tickets: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM support_tickets")
        .fetch_one(fixture.db.pool())
        .await
        .unwrap();
    assert_eq!(tickets, 0);
}

/// A router built without portal credentials rejects everything.
#[tokio::test]
async fn test_portal_deny_all_config_rejects_every_credential() {
    let db = Database::open_in_memory().await.unwrap();
    let state = Arc::new(AdminApiState::new(db.clone()).expect("SQLite local portal state"));
    let org_id = seed_org(&db, "deny-all-org").await;
    let app = create_portal_router_with_auth(state, PortalAuthConfig::deny_all());

    // Even a credential that would be valid under a permissive config.
    for credential in ["anything", SESSION_A, &org_id] {
        let request = portal_request(credential)
            .method("GET")
            .uri("/portal/tenant")
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
}

// =============================================================================
// Test: Portal Identity Comes From The Credential
// =============================================================================

/// The org a portal request operates on is the credential's org, always.
///
/// Verifies:
/// - A session token yields exactly its configured org
/// - An API key yields the org that owns the key row
/// - Two different credentials on the *same* route return different orgs
/// - The response shape matches `PortalTenantInfo` exactly
#[tokio::test]
async fn test_portal_identity_is_derived_from_the_credential() {
    let mut log = TestLog::new("identity-from-credential");
    let fixture = PortalFixture::new().await;
    let (_, key_a) = fixture.mint_key(&fixture.org_a, "tenant a key").await;
    let (_, key_b) = fixture.mint_key(&fixture.org_b, "tenant b key").await;

    for (credential, expected_org, expected_slug) in [
        (SESSION_A, &fixture.org_a, "portal-org-a"),
        (SESSION_B, &fixture.org_b, "portal-org-b"),
        (key_a.as_str(), &fixture.org_a, "portal-org-a"),
        (key_b.as_str(), &fixture.org_b, "portal-org-b"),
    ] {
        let request = portal_request(credential)
            .method("GET")
            .uri("/portal/tenant")
            .body(Body::empty())
            .unwrap();
        let tenant = fixture.json(request, &mut log).await;

        assert_eq!(tenant["id"], expected_org.as_str());
        assert_eq!(tenant["slug"], expected_slug);
        assert_eq!(tenant["name"], format!("Org {expected_slug}"));
        assert!(tenant["created_at"].is_string());

        // Exactly the four fields of the frontend's `PortalTenantInfo`.
        let fields: Vec<&String> = tenant.as_object().unwrap().keys().collect();
        assert_eq!(
            fields.len(),
            4,
            "unexpected fields in tenant response: {fields:?}"
        );
        for field in ["id", "name", "slug", "created_at"] {
            assert!(tenant.get(field).is_some(), "missing {field}");
        }
        // Read-only view: operator-controlled state is not exposed.
        assert!(tenant.get("status").is_none());
        assert!(tenant.get("settings").is_none());
    }
}

/// Authenticating with an API key stamps `last_used_at` on that key only.
#[tokio::test]
async fn test_portal_api_key_auth_records_last_used() {
    let mut log = TestLog::new("last-used");
    let fixture = PortalFixture::new().await;
    let (used_id, used_key) = fixture.mint_key(&fixture.org_a, "used key").await;
    let (unused_id, _) = fixture.mint_key(&fixture.org_a, "unused key").await;

    let request = portal_request(&used_key)
        .method("GET")
        .uri("/portal/tenant")
        .body(Body::empty())
        .unwrap();
    let _ = fixture.json(request, &mut log).await;

    let used_at: Option<String> =
        sqlx::query_scalar("SELECT last_used_at FROM api_keys WHERE id = ?")
            .bind(&used_id)
            .fetch_one(fixture.db.pool())
            .await
            .unwrap();
    assert!(used_at.is_some(), "authenticating must stamp last_used_at");

    let unused_at: Option<String> =
        sqlx::query_scalar("SELECT last_used_at FROM api_keys WHERE id = ?")
            .bind(&unused_id)
            .fetch_one(fixture.db.pool())
            .await
            .unwrap();
    assert!(unused_at.is_none(), "sibling key must stay untouched");
}

/// Revoked, expired, suspended, and deleted credentials all stop working.
///
/// Every rejection is the same generic 401 so the endpoint cannot be used to
/// distinguish "wrong key" from "your org was suspended".
#[tokio::test]
async fn test_portal_rejects_revoked_expired_and_inactive_credentials() {
    let fixture = PortalFixture::new().await;

    // 1. A revoked key stops authenticating.
    let (revoked_id, revoked_key) = fixture.mint_key(&fixture.org_a, "to be revoked").await;
    let revoke = admin_request()
        .method("DELETE")
        .uri(format!(
            "/admin/tenants/{}/api-keys/{revoked_id}",
            fixture.org_a
        ))
        .body(Body::empty())
        .unwrap();
    let (status, _) = fixture.send(revoke).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // 2. An expired key never authenticated in the first place.
    let (_, expired_key) = fixture
        .mint_key_with_expiry(&fixture.org_a, "expired", Some("2000-01-01T00:00:00.000Z"))
        .await;

    // 3. A key whose expiry is unparseable fails closed.
    let (_, malformed_expiry_key) = fixture
        .mint_key_with_expiry(&fixture.org_a, "malformed expiry", Some("not-a-timestamp"))
        .await;

    // 4. A live key belonging to an org that gets suspended.
    let (_, suspended_key) = fixture.mint_key(&fixture.org_b, "soon suspended").await;

    for credential in [&revoked_key, &expired_key, &malformed_expiry_key] {
        let request = portal_request(credential)
            .method("GET")
            .uri("/portal/tenant")
            .body(Body::empty())
            .unwrap();
        let (status, body) = fixture.send(request).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "body={body}");
    }

    // Suspend org B, then both its API key and its session token stop working.
    let suspend = admin_request()
        .method("PUT")
        .uri(format!("/admin/tenants/{}", fixture.org_b))
        .header("content-type", "application/json")
        .body(Body::from(json!({ "status": "suspended" }).to_string()))
        .unwrap();
    let (status, _) = fixture.send(suspend).await;
    assert_eq!(status, StatusCode::OK);

    for credential in [suspended_key.as_str(), SESSION_B] {
        let request = portal_request(credential)
            .method("GET")
            .uri("/portal/tenant")
            .body(Body::empty())
            .unwrap();
        let (status, body) = fixture.send(request).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "suspended org must not authenticate: {body}"
        );
    }

    // Org A is unaffected by org B's suspension.
    let request = portal_request(SESSION_A)
        .method("GET")
        .uri("/portal/tenant")
        .body(Body::empty())
        .unwrap();
    let (status, _) = fixture.send(request).await;
    assert_eq!(status, StatusCode::OK);
}

// =============================================================================
// Test: Portal API Key Self-Service
// =============================================================================

/// The create → list → revoke lifecycle, entirely through the portal.
///
/// Verifies:
/// - The JSON shapes match `webui/app/src/services/portal/types.ts`
/// - `org_id` never appears in a portal response
/// - The plaintext is returned once and never listed
/// - A key minted through the portal immediately works as a portal credential
/// - Revocation is idempotent and leaves the row listed as inactive
#[tokio::test]
async fn test_portal_api_key_self_service_lifecycle() {
    let mut log = TestLog::new("api-key-self-service");
    let fixture = PortalFixture::new().await;

    // A fresh tenant has an empty list, not an error.
    let request = portal_request(SESSION_A)
        .method("GET")
        .uri("/portal/api-keys")
        .body(Body::empty())
        .unwrap();
    let listing = fixture.json(request, &mut log).await;
    assert_eq!(listing["total"], 0);
    assert_eq!(listing["keys"].as_array().unwrap().len(), 0);

    // Create two keys, one with an expiry.
    let mut created: Vec<(String, String)> = Vec::new();
    for (description, expires_at) in [
        ("Production API", Some("2030-01-01T00:00:00.000Z")),
        ("CI runner", None),
    ] {
        let mut body = json!({ "description": description });
        if let Some(expiry) = expires_at {
            body["expires_at"] = json!(expiry);
        }

        let request = portal_request(SESSION_A)
            .method("POST")
            .uri("/portal/api-keys")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let (status, response_body) = fixture.send(request).await;
        log.record(format!("create status={status} body={response_body}"));
        assert_eq!(status, StatusCode::CREATED);

        let key: serde_json::Value = serde_json::from_str(&response_body).unwrap();
        assert_eq!(key["description"], description);
        assert!(key["key"].as_str().unwrap().starts_with("ah_"));
        assert_eq!(key["key"].as_str().unwrap().len(), 3 + 64);
        assert!(key["created_at"].is_string());
        match expires_at {
            Some(expiry) => assert_eq!(key["expires_at"], expiry),
            None => assert!(key.get("expires_at").is_none()),
        }
        assert!(key.get("org_id").is_none(), "create response leaked org_id");

        created.push((
            key["id"].as_str().unwrap().to_string(),
            key["key"].as_str().unwrap().to_string(),
        ));
    }

    // Both keys listed with the frontend's field set and no org identifier.
    let request = portal_request(SESSION_A)
        .method("GET")
        .uri("/portal/api-keys")
        .body(Body::empty())
        .unwrap();
    let listing = fixture.json(request, &mut log).await;
    assert_eq!(listing["total"], 2);

    let keys = listing["keys"].as_array().unwrap();
    assert_eq!(keys.len(), 2);
    for key in keys {
        assert!(key["id"].is_string());
        assert!(key["key_prefix"].as_str().unwrap().starts_with("ah_"));
        assert!(key["key_prefix"].as_str().unwrap().ends_with("..."));
        assert_eq!(key["is_active"], true);
        assert!(key["created_at"].is_string());
        assert!(key.get("last_used_at").is_none(), "never used yet");
        // Secrets and the owning org must never appear.
        assert!(key.get("key").is_none());
        assert!(key.get("key_hash").is_none());
        assert!(key.get("org_id").is_none());
    }

    let serialized = serde_json::to_string(&listing).unwrap();
    for (_, plaintext) in &created {
        assert!(
            !serialized.contains(plaintext.as_str()),
            "list response leaked a plaintext key"
        );
    }
    assert!(!serialized.contains("$argon2id$"));
    assert!(!serialized.contains(fixture.org_a.as_str()));

    // A portal-minted key is immediately usable as a portal credential, and
    // resolves to the org that minted it.
    let (_, fresh_plaintext) = created[1].clone();
    let request = portal_request(&fresh_plaintext)
        .method("GET")
        .uri("/portal/tenant")
        .body(Body::empty())
        .unwrap();
    let tenant = fixture.json(request, &mut log).await;
    assert_eq!(tenant["id"], fixture.org_a.as_str());

    // Revoke the first key.
    let (revoked_id, _) = created[0].clone();
    let (live_id, _) = created[1].clone();

    for _ in 0..2 {
        // Twice: revocation is idempotent.
        let request = portal_request(SESSION_A)
            .method("DELETE")
            .uri(format!("/portal/api-keys/{revoked_id}"))
            .body(Body::empty())
            .unwrap();
        let (status, body) = fixture.send(request).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "body={body}");
        assert!(body.is_empty(), "204 must have no body, got {body}");
    }

    let request = portal_request(SESSION_A)
        .method("GET")
        .uri("/portal/api-keys")
        .body(Body::empty())
        .unwrap();
    let listing = fixture.json(request, &mut log).await;
    assert_eq!(listing["total"], 2, "revoked keys stay listed");

    let keys = listing["keys"].as_array().unwrap();
    let revoked = keys.iter().find(|k| k["id"] == revoked_id.as_str()).unwrap();
    let live = keys.iter().find(|k| k["id"] == live_id.as_str()).unwrap();
    assert_eq!(revoked["is_active"], false);
    assert_eq!(live["is_active"], true, "sibling key must stay active");

    // Revoking an id that exists nowhere is a 404.
    let request = portal_request(SESSION_A)
        .method("DELETE")
        .uri(format!("/portal/api-keys/{}", uuid::Uuid::new_v4()))
        .body(Body::empty())
        .unwrap();
    let (status, _) = fixture.send(request).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

// =============================================================================
// Test: Cross-Tenant Isolation (the point of M31)
// =============================================================================

/// Org A cannot read, list, or revoke org B's API keys.
///
/// This is the API-level counterpart of the skipped cases in
/// `webui/e2e-tests/tests/portal/e2e_tenant_cannot_access_other_tenants.spec.ts`.
///
/// Verifies:
/// - A's listing contains only A's keys, regardless of how many B has
/// - A revoking B's key id gets 404, not 204, and B's key stays live
/// - The 404 body names no identifier belonging to B
/// - Nothing in any of A's responses mentions B
#[tokio::test]
async fn test_portal_tenant_cannot_reach_another_tenants_api_keys() {
    let mut log = TestLog::new("cross-tenant-api-keys");
    let fixture = PortalFixture::new().await;

    let (a_key_id, _) = fixture.mint_key(&fixture.org_a, "a-only key").await;
    let (b_key_id, b_plaintext) = fixture.mint_key(&fixture.org_b, "b-only key").await;
    let (b_second_id, _) = fixture.mint_key(&fixture.org_b, "b-only key two").await;

    // A sees exactly one key: its own.
    let request = portal_request(SESSION_A)
        .method("GET")
        .uri("/portal/api-keys")
        .body(Body::empty())
        .unwrap();
    let listing = fixture.json(request, &mut log).await;
    assert_eq!(listing["total"], 1);
    assert_eq!(listing["keys"][0]["id"], a_key_id.as_str());

    let serialized = serde_json::to_string(&listing).unwrap();
    for forbidden in [
        fixture.org_b.as_str(),
        b_key_id.as_str(),
        b_second_id.as_str(),
        b_plaintext.as_str(),
        "portal-org-b",
    ] {
        assert!(
            !serialized.contains(forbidden),
            "A's key listing leaked {forbidden}: {serialized}"
        );
    }

    // A cannot revoke B's key by naming its id — and gets the same 404 an
    // entirely fictional id would produce.
    let request = portal_request(SESSION_A)
        .method("DELETE")
        .uri(format!("/portal/api-keys/{b_key_id}"))
        .body(Body::empty())
        .unwrap();
    let (status, cross_body) = fixture.send(request).await;
    log.record(format!(
        "cross-tenant revoke status={status} body={cross_body}"
    ));
    assert_eq!(status, StatusCode::NOT_FOUND);

    let request = portal_request(SESSION_A)
        .method("DELETE")
        .uri(format!("/portal/api-keys/{}", uuid::Uuid::new_v4()))
        .body(Body::empty())
        .unwrap();
    let (unknown_status, unknown_body) = fixture.send(request).await;
    assert_eq!(unknown_status, StatusCode::NOT_FOUND);
    assert_eq!(
        cross_body, unknown_body,
        "a real key id from another org must be indistinguishable from a fake one"
    );

    // The error body names nothing that belongs to B.
    for forbidden in [
        fixture.org_b.as_str(),
        b_key_id.as_str(),
        b_second_id.as_str(),
        "portal-org-b",
    ] {
        assert!(
            !cross_body.contains(forbidden),
            "404 body leaked {forbidden}: {cross_body}"
        );
    }

    // B's keys are untouched and still authenticate.
    for key_id in [&b_key_id, &b_second_id] {
        let revoked_at: Option<String> =
            sqlx::query_scalar("SELECT revoked_at FROM api_keys WHERE id = ?")
                .bind(key_id)
                .fetch_one(fixture.db.pool())
                .await
                .unwrap();
        assert!(revoked_at.is_none(), "A revoked B's key {key_id}");
    }

    let request = portal_request(&b_plaintext)
        .method("GET")
        .uri("/portal/api-keys")
        .body(Body::empty())
        .unwrap();
    let b_listing = fixture.json(request, &mut log).await;
    assert_eq!(b_listing["total"], 2);
    let b_ids: Vec<&str> = b_listing["keys"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| k["id"].as_str().unwrap())
        .collect();
    assert!(b_ids.contains(&b_key_id.as_str()));
    assert!(b_ids.contains(&b_second_id.as_str()));
    assert!(!b_ids.contains(&a_key_id.as_str()), "B saw A's key");
}

/// Org A cannot observe org B's usage counters or quota limits.
///
/// Verifies:
/// - Usage counters are computed per-org from that org's own rows
/// - Quotas set for B are invisible to A, and vice versa
/// - Neither response carries an org identifier at all
#[tokio::test]
async fn test_portal_tenant_cannot_reach_another_tenants_usage_or_quotas() {
    let mut log = TestLog::new("cross-tenant-usage");
    let fixture = PortalFixture::new().await;

    // Give each org distinguishable traffic and quotas.
    let now = chrono::Utc::now().timestamp();
    let request_counts = [(&fixture.org_a, 3), (&fixture.org_b, 7)];
    for (org_id, count) in request_counts {
        for _ in 0..count {
            sqlx::query(
                "INSERT INTO audit_events
                     (org_id, session_id, timestamp, event_type, path, operation,
                      pid, allowed, reason, details, created_at)
                 VALUES (?, NULL, ?, 'api_access', '/api/v1/tasks', 'other', 0, 1, NULL, NULL, ?)",
            )
            .bind(org_id)
            .bind(now)
            .bind(chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
            .execute(fixture.db.pool())
            .await
            .unwrap();
        }
    }

    for (org_id, max_requests) in [(&fixture.org_a, 100u64), (&fixture.org_b, 999u64)] {
        let request = admin_request()
            .method("PUT")
            .uri(format!("/admin/tenants/{org_id}/quotas"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "max_requests_per_day": max_requests,
                    "max_storage_bytes": max_requests * 1024,
                    "max_concurrent_sessions": 5,
                    "max_executors": 10
                })
                .to_string(),
            ))
            .unwrap();
        let (status, _) = fixture.send(request).await;
        assert_eq!(status, StatusCode::OK);
    }

    // Usage: each tenant sees only its own traffic.
    for (credential, expected_requests, other_org) in [
        (SESSION_A, 3, fixture.org_b.as_str()),
        (SESSION_B, 7, fixture.org_a.as_str()),
    ] {
        let request = portal_request(credential)
            .method("GET")
            .uri("/portal/usage")
            .body(Body::empty())
            .unwrap();
        let usage = fixture.json(request, &mut log).await;

        assert_eq!(usage["requests_today"], expected_requests, "usage={usage}");
        assert!(usage["storage_bytes_used"].is_number());
        assert_eq!(usage["active_sessions"], 0);
        assert_eq!(usage["executor_count"], 0);
        assert!(usage["computed_at"].is_string());

        // Exactly the five fields of the frontend's `PortalUsageStats`.
        let fields: Vec<&String> = usage.as_object().unwrap().keys().collect();
        assert_eq!(fields.len(), 5, "unexpected usage fields: {fields:?}");
        assert!(usage.get("org_id").is_none());

        let serialized = serde_json::to_string(&usage).unwrap();
        assert!(!serialized.contains(other_org), "usage leaked {other_org}");
    }

    // Quotas: each tenant sees only its own limits.
    for (credential, expected_max_requests, other_org) in [
        (SESSION_A, 100, fixture.org_b.as_str()),
        (SESSION_B, 999, fixture.org_a.as_str()),
    ] {
        let request = portal_request(credential)
            .method("GET")
            .uri("/portal/quotas")
            .body(Body::empty())
            .unwrap();
        let quotas = fixture.json(request, &mut log).await;

        assert_eq!(quotas["max_requests_per_day"], expected_max_requests);
        assert_eq!(quotas["max_storage_bytes"], expected_max_requests * 1024);
        assert_eq!(quotas["max_concurrent_sessions"], 5);
        assert_eq!(quotas["max_executors"], 10);
        assert!(quotas.get("org_id").is_none());

        let serialized = serde_json::to_string(&quotas).unwrap();
        assert!(!serialized.contains(other_org), "quotas leaked {other_org}");
    }
}

/// An org with no quotas configured gets an empty object, not another org's.
#[tokio::test]
async fn test_portal_quotas_are_absent_when_unset() {
    let mut log = TestLog::new("quotas-unset");
    let fixture = PortalFixture::new().await;

    let request = admin_request()
        .method("PUT")
        .uri(format!("/admin/tenants/{}/quotas", fixture.org_b))
        .header("content-type", "application/json")
        .body(Body::from(
            json!({ "max_requests_per_day": 4242 }).to_string(),
        ))
        .unwrap();
    let (status, _) = fixture.send(request).await;
    assert_eq!(status, StatusCode::OK);

    let request = portal_request(SESSION_A)
        .method("GET")
        .uri("/portal/quotas")
        .body(Body::empty())
        .unwrap();
    let quotas = fixture.json(request, &mut log).await;

    // Absent fields mean "unlimited"; the frontend renders them as such.
    assert_eq!(quotas, json!({}));
}

// =============================================================================
// Test: Portal Credentials Cannot Reach Admin Functionality
// =============================================================================

/// A portal credential is rejected by every admin route, and vice versa.
///
/// This is the API-level counterpart of the spec's "portal user cannot directly
/// access admin routes" cases.
#[tokio::test]
async fn test_portal_credentials_cannot_reach_the_admin_api() {
    let fixture = PortalFixture::new().await;
    let (a_key_id, a_key) = fixture.mint_key(&fixture.org_a, "portal credential").await;

    let admin_routes: Vec<(&str, String, Option<serde_json::Value>)> = vec![
        ("GET", "/admin/tenants".to_string(), None),
        (
            "POST",
            "/admin/tenants".to_string(),
            Some(json!({ "name": "Escalated", "slug": "escalated" })),
        ),
        ("GET", format!("/admin/tenants/{}", fixture.org_b), None),
        (
            "PUT",
            format!("/admin/tenants/{}", fixture.org_b),
            Some(json!({ "status": "deleted" })),
        ),
        ("DELETE", format!("/admin/tenants/{}", fixture.org_b), None),
        (
            "GET",
            format!("/admin/tenants/{}/quotas", fixture.org_a),
            None,
        ),
        (
            "PUT",
            format!("/admin/tenants/{}/quotas", fixture.org_a),
            Some(json!({ "max_requests_per_day": 1_000_000 })),
        ),
        (
            "GET",
            format!("/admin/tenants/{}/api-keys", fixture.org_b),
            None,
        ),
        (
            "POST",
            format!("/admin/tenants/{}/api-keys", fixture.org_b),
            Some(json!({ "description": "minted into another org" })),
        ),
        (
            "DELETE",
            format!("/admin/tenants/{}/api-keys/{}", fixture.org_a, a_key_id),
            None,
        ),
        (
            "GET",
            format!("/admin/tenants/{}/usage", fixture.org_b),
            None,
        ),
        (
            "GET",
            "/admin/audit-logs?limit=10&offset=0".to_string(),
            None,
        ),
        ("GET", "/admin/docs/openapi.json".to_string(), None),
    ];

    for (method, path, body) in &admin_routes {
        for credential in [SESSION_A, a_key.as_str()] {
            let request = build_portal_request(method, path, body.as_ref(), Some(credential));
            let (status, response_body) = fixture.send(request).await;
            assert_eq!(
                status,
                StatusCode::UNAUTHORIZED,
                "{method} {path} accepted a portal credential: {status} {response_body}"
            );
        }
    }

    // Symmetrically, the admin bearer token is not a portal credential.
    for (method, path, body) in all_portal_routes() {
        let request = build_portal_request(method, &path, body.as_ref(), Some(TEST_ADMIN_TOKEN));
        let (status, response_body) = fixture.send(request).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{method} {path} accepted an admin token: {status} {response_body}"
        );
    }

    // No admin-plane mutation slipped through.
    let escalated: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM orgs WHERE slug = ?")
        .bind("escalated")
        .fetch_one(fixture.db.pool())
        .await
        .unwrap();
    assert_eq!(escalated, 0);

    let org_b_status: String = sqlx::query_scalar("SELECT status FROM orgs WHERE id = ?")
        .bind(&fixture.org_b)
        .fetch_one(fixture.db.pool())
        .await
        .unwrap();
    assert_eq!(org_b_status, "active");

    let org_b_keys: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM api_keys WHERE org_id = ?")
        .bind(&fixture.org_b)
        .fetch_one(fixture.db.pool())
        .await
        .unwrap();
    assert_eq!(org_b_keys, 0);

    let a_key_revoked: Option<String> =
        sqlx::query_scalar("SELECT revoked_at FROM api_keys WHERE id = ?")
            .bind(&a_key_id)
            .fetch_one(fixture.db.pool())
            .await
            .unwrap();
    assert!(a_key_revoked.is_none());

    // The org A quota mutation must not have been applied.
    let settings: Option<String> = sqlx::query_scalar("SELECT settings FROM orgs WHERE id = ?")
        .bind(&fixture.org_a)
        .fetch_one(fixture.db.pool())
        .await
        .unwrap();
    assert!(settings.is_none());
}

// =============================================================================
// Test: Support Tickets
// =============================================================================

/// A submitted ticket is stored against the authenticated org.
///
/// Verifies:
/// - The response shape matches `CreateSupportTicketResponse`
/// - The row's `org_id` is the caller's, and the body has no way to change that
/// - The ticket number is dated, random, and carries no org identifier
/// - Validation rejects empty/oversized fields and malformed emails
#[tokio::test]
async fn test_portal_support_ticket_is_scoped_to_the_caller() {
    let mut log = TestLog::new("support-ticket");
    let fixture = PortalFixture::new().await;

    // An attempt to smuggle a foreign org into the body is simply ignored:
    // there is no such field.
    let request = portal_request(SESSION_A)
        .method("POST")
        .uri("/portal/support/tickets")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "subject": "Cannot start a session",
                "description": "Every session fails at startup.",
                "priority": "urgent",
                "category": "technical",
                "contact_email": "dev@example.com",
                "org_id": fixture.org_b,
                "tenant_id": fixture.org_b
            })
            .to_string(),
        ))
        .unwrap();
    let (status, body) = fixture.send(request).await;
    log.record(format!("ticket status={status} body={body}"));
    assert_eq!(status, StatusCode::CREATED);

    let ticket: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(ticket["id"].is_string());
    assert_eq!(ticket["estimated_response_time"], "4 hours");
    assert!(ticket["message"].as_str().unwrap().contains("received"));

    let number = ticket["ticket_number"].as_str().unwrap();
    let today = chrono::Utc::now().format("%Y%m%d").to_string();
    assert!(number.starts_with(&format!("AH-{today}-")), "{number}");
    assert!(
        !number.contains(&fixture.org_a),
        "ticket number encodes the org"
    );

    // Exactly the four fields of the frontend's `CreateSupportTicketResponse`.
    let fields: Vec<&String> = ticket.as_object().unwrap().keys().collect();
    assert_eq!(fields.len(), 4, "unexpected ticket fields: {fields:?}");
    assert!(
        !body.contains(fixture.org_b.as_str()),
        "response echoed the smuggled org"
    );

    // The stored row belongs to the *authenticated* org, not the body's.
    let stored_org: String = sqlx::query_scalar("SELECT org_id FROM support_tickets WHERE id = ?")
        .bind(ticket["id"].as_str().unwrap())
        .fetch_one(fixture.db.pool())
        .await
        .unwrap();
    assert_eq!(stored_org, fixture.org_a);

    let org_b_tickets: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM support_tickets WHERE org_id = ?")
            .bind(&fixture.org_b)
            .fetch_one(fixture.db.pool())
            .await
            .unwrap();
    assert_eq!(org_b_tickets, 0);

    // Each priority advertises its own response window.
    for (priority, expected) in [
        ("high", "8 hours"),
        ("medium", "24 hours"),
        ("low", "48 hours"),
    ] {
        let request = portal_request(SESSION_A)
            .method("POST")
            .uri("/portal/support/tickets")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "subject": format!("{priority} ticket"),
                    "description": "details",
                    "priority": priority,
                    "category": "general"
                })
                .to_string(),
            ))
            .unwrap();
        let created = fixture.json(request, &mut log).await;
        assert_eq!(created["estimated_response_time"], expected);
    }

    // Invalid submissions are rejected without being stored.
    let invalid_bodies = [
        json!({ "subject": "", "description": "d", "priority": "low", "category": "general" }),
        json!({ "subject": "s", "description": "", "priority": "low", "category": "general" }),
        json!({ "subject": "x".repeat(201), "description": "d", "priority": "low", "category": "general" }),
        json!({ "subject": "s", "description": "x".repeat(10_001), "priority": "low", "category": "general" }),
        json!({ "subject": "s", "description": "d", "priority": "catastrophic", "category": "general" }),
        json!({ "subject": "s", "description": "d", "priority": "low", "category": "unknown" }),
        json!({ "subject": "s", "description": "d", "priority": "low", "category": "general", "contact_email": "nope" }),
    ];

    let before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM support_tickets")
        .fetch_one(fixture.db.pool())
        .await
        .unwrap();

    for body in invalid_bodies {
        let request = portal_request(SESSION_A)
            .method("POST")
            .uri("/portal/support/tickets")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let (status, response_body) = fixture.send(request).await;
        assert!(
            status == StatusCode::BAD_REQUEST || status == StatusCode::UNPROCESSABLE_ENTITY,
            "expected a rejection for {body}, got {status}: {response_body}"
        );
    }

    let after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM support_tickets")
        .fetch_one(fixture.db.pool())
        .await
        .unwrap();
    assert_eq!(before, after, "an invalid submission was stored");
}

// =============================================================================
// Test: Portal Traffic Is Attributed To The Tenant
// =============================================================================

/// Portal mutations are audited against the caller's org and counted as that
/// tenant's own API traffic.
///
/// Verifies:
/// - `create_api_key`/`revoke_api_key`/`create_support_ticket` produce audit
///   events under the caller's org
/// - Those events are attributed to the tenant plane (`portal:…`), so they
///   count towards `requests_today` — unlike operator actions (`admin:…`)
/// - Another org's counters are unaffected
/// - The audit trail records a credential fingerprint, never the credential
#[tokio::test]
async fn test_portal_mutations_are_audited_as_tenant_traffic() {
    let mut log = TestLog::new("portal-audit");
    let fixture = PortalFixture::new().await;
    let (_, a_key) = fixture.mint_key(&fixture.org_a, "auditing key").await;

    // Minting via the *admin* API above is an operator action and must not have
    // counted against the tenant.
    let request = portal_request(SESSION_A)
        .method("GET")
        .uri("/portal/usage")
        .body(Body::empty())
        .unwrap();
    let usage = fixture.json(request, &mut log).await;
    assert_eq!(
        usage["requests_today"], 0,
        "admin actions must not count: {usage}"
    );

    // Three tenant-plane mutations, authenticated with the API key.
    let request = portal_request(&a_key)
        .method("POST")
        .uri("/portal/api-keys")
        .header("content-type", "application/json")
        .body(Body::from(json!({ "description": "audited" }).to_string()))
        .unwrap();
    let (status, body) = fixture.send(request).await;
    assert_eq!(status, StatusCode::CREATED);
    let new_key_id = serde_json::from_str::<serde_json::Value>(&body).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let request = portal_request(&a_key)
        .method("DELETE")
        .uri(format!("/portal/api-keys/{new_key_id}"))
        .body(Body::empty())
        .unwrap();
    let (status, _) = fixture.send(request).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let request = portal_request(&a_key)
        .method("POST")
        .uri("/portal/support/tickets")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "subject": "audited ticket",
                "description": "secret detail that must not reach the audit log",
                "priority": "low",
                "category": "security"
            })
            .to_string(),
        ))
        .unwrap();
    let (status, _) = fixture.send(request).await;
    assert_eq!(status, StatusCode::CREATED);

    let request = portal_request(SESSION_A)
        .method("GET")
        .uri("/portal/usage")
        .body(Body::empty())
        .unwrap();
    let usage = fixture.json(request, &mut log).await;
    assert_eq!(usage["requests_today"], 3, "usage={usage}");

    // Org B is untouched.
    let request = portal_request(SESSION_B)
        .method("GET")
        .uri("/portal/usage")
        .body(Body::empty())
        .unwrap();
    let other_usage = fixture.json(request, &mut log).await;
    assert_eq!(other_usage["requests_today"], 0, "usage={other_usage}");

    // Inspect the audit trail through the admin API.
    let request = admin_request()
        .method("GET")
        .uri(format!(
            "/admin/audit-logs?org_id={}&event_type=api_access&limit=50&offset=0",
            fixture.org_a
        ))
        .body(Body::empty())
        .unwrap();
    let audit = fixture.json(request, &mut log).await;
    let entries = audit["entries"].as_array().unwrap();

    let operations: std::collections::HashSet<&str> =
        entries.iter().filter_map(|entry| entry["operation"].as_str()).collect();
    for operation in ["create_api_key", "revoke_api_key", "create_support_ticket"] {
        assert!(
            operations.contains(operation),
            "missing portal audit event {operation}; entries={entries:?}"
        );
    }

    for entry in entries {
        let path = entry["path"].as_str().unwrap_or_default();
        if !path.starts_with("portal:") {
            continue;
        }
        let credential_id = entry["details"]["actor_credential_id"].as_str().unwrap_or_default();
        assert!(
            credential_id.starts_with("portal-api-key:"),
            "portal audit event must identify its credential: {entry:?}"
        );
        assert!(
            !credential_id.contains(&a_key),
            "audit log leaked the credential"
        );
    }

    let serialized = serde_json::to_string(&audit).unwrap();
    assert!(!serialized.contains(&a_key), "audit log leaked the API key");
    assert!(!serialized.contains("$argon2id$"));
    assert!(
        !serialized.contains("secret detail that must not reach the audit log"),
        "audit log captured customer free-form ticket text"
    );
    assert!(
        !serialized.contains(SESSION_A),
        "audit log leaked a session token"
    );
}

// =============================================================================
// Test: No Portal Route Accepts A Tenant Identifier
// =============================================================================

/// Naming another org in a path, query string, or body changes nothing.
///
/// This encodes the spec's "API calls should be scoped to current tenant" case:
/// the portal API has no tenant-parameterised route, so an attempt to add one
/// must 404 (unknown path) rather than silently work.
#[tokio::test]
async fn test_portal_ignores_client_supplied_tenant_identifiers() {
    let mut log = TestLog::new("no-tenant-parameter");
    let fixture = PortalFixture::new().await;
    fixture.mint_key(&fixture.org_b, "b key").await;

    // Admin-shaped, tenant-parameterised paths do not exist under /portal.
    for path in [
        format!("/portal/tenants/{}", fixture.org_b),
        format!("/portal/tenants/{}/api-keys", fixture.org_b),
        format!("/portal/tenants/{}/usage", fixture.org_b),
        format!("/portal/tenant/{}", fixture.org_b),
    ] {
        let request =
            portal_request(SESSION_A).method("GET").uri(&path).body(Body::empty()).unwrap();
        let (status, body) = fixture.send(request).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path} exists: {body}");
    }

    // Query parameters naming another org are ignored, not honoured.
    for path in [
        format!("/portal/tenant?org_id={}", fixture.org_b),
        format!("/portal/usage?org_id={}", fixture.org_b),
        format!("/portal/quotas?tenant_id={}", fixture.org_b),
        format!("/portal/api-keys?org_id={}", fixture.org_b),
    ] {
        let request =
            portal_request(SESSION_A).method("GET").uri(&path).body(Body::empty()).unwrap();
        let response = fixture.json(request, &mut log).await;
        let serialized = serde_json::to_string(&response).unwrap();
        assert!(
            !serialized.contains(fixture.org_b.as_str()),
            "{path} honoured a client-supplied org: {serialized}"
        );
    }

    // The same for a body field on a mutation.
    let request = portal_request(SESSION_A)
        .method("POST")
        .uri("/portal/api-keys")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "description": "smuggled",
                "org_id": fixture.org_b,
                "tenant_id": fixture.org_b
            })
            .to_string(),
        ))
        .unwrap();
    let (status, _) = fixture.send(request).await;
    assert_eq!(status, StatusCode::CREATED);

    let smuggled: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM api_keys WHERE org_id = ? AND description = ?")
            .bind(&fixture.org_b)
            .bind("smuggled")
            .fetch_one(fixture.db.pool())
            .await
            .unwrap();
    assert_eq!(smuggled, 0, "a body field placed a key in another org");

    let owned: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM api_keys WHERE org_id = ? AND description = ?")
            .bind(&fixture.org_a)
            .bind("smuggled")
            .fetch_one(fixture.db.pool())
            .await
            .unwrap();
    assert_eq!(owned, 1);
}

/// A portal request must survive an unrelated concurrent SQLite writer.
///
/// `validate_and_stamp_api_key` runs on every portal request and both reads
/// `api_keys`/`orgs` lifecycle state and writes `api_keys.last_used_at`. When
/// it read first and wrote afterwards inside a DEFERRED WAL transaction,
/// SQLite refused to promote the stale read snapshot and reported it
/// immediately as SQLITE_BUSY_SNAPSHOT (517) -- or plain SQLITE_BUSY (5) while
/// another connection held the write lock -- *without* invoking the busy
/// handler, so `PRAGMA busy_timeout` never applied and the portal answered
/// 500. The portal dashboard issues four requests concurrently against one
/// credential, so this was reached on ordinary page loads rather than only
/// under stress.
///
/// See https://www.sqlite.org/isolation.html#isolation_and_concurrency and the
/// same lock-first treatment in `ah_local_db`
/// (`task_store_update_does_not_promote_a_stale_sqlite_read_snapshot`).
#[tokio::test]
async fn portal_authentication_does_not_promote_a_stale_sqlite_read_snapshot() {
    let mut log = TestLog::new("portal-auth-sqlite-writer-race");
    let temp = tempfile::tempdir().expect("create SQLite test directory");
    let database_url = format!("sqlite:{}", temp.path().join("portal.db").display());
    // A file-backed database with room for a second connection: the in-memory
    // fixture is capped at one connection and therefore cannot express writer
    // contention at all.
    let db = ah_local_db::Database::open(
        &database_url,
        &ah_local_db::PoolConfig {
            min_connections: 1,
            max_connections: 4,
            ..ah_local_db::PoolConfig::default()
        },
    )
    .await
    .expect("open file-backed SQLite database");

    let state = Arc::new(AdminApiState::new(db.clone()).expect("SQLite local portal state"));
    let org = seed_org(&db, "portal-writer-race").await;
    let admin = create_admin_router_with_auth(
        state.clone(),
        AdminAuthConfig::new([TEST_ADMIN_TOKEN]).unwrap(),
    );
    let portal = create_portal_router_with_auth(
        state,
        PortalAuthConfig::new([(SESSION_A.to_string(), org.clone())])
            .unwrap()
            .with_api_keys(),
    );
    let app: Router = admin.merge(portal);

    // Mint the credential through the admin route, as the other tests do.
    let mint = admin_request()
        .method("POST")
        .uri(format!("/admin/tenants/{org}/api-keys"))
        .header("content-type", "application/json")
        .body(Body::from(
            json!({ "description": "writer race" }).to_string(),
        ))
        .unwrap();
    let minted = app.clone().oneshot(mint).await.unwrap();
    assert_eq!(minted.status(), StatusCode::CREATED);
    let bytes = minted.into_body().collect().await.unwrap().to_bytes();
    let minted: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let key = minted["key"].as_str().expect("minted key").to_string();

    // Hold the SQLite write lock on another connection, exactly as a
    // concurrent portal or admin request would, and release it shortly after
    // the portal request starts. The read-then-write ordering failed here
    // instead of waiting for the lock.
    let mut blocker = db
        .pool()
        .acquire()
        .await
        .expect("acquire writer connection");
    sqlx::query("BEGIN IMMEDIATE")
        .execute(&mut *blocker)
        .await
        .expect("acquire SQLite writer lock");
    sqlx::query("UPDATE orgs SET name = ? WHERE CAST(id AS TEXT) = ?")
        .bind("concurrent writer committed")
        .bind(&org)
        .execute(&mut *blocker)
        .await
        .expect("stage a concurrent write");
    log.record("held a WAL writer transaction while portal authentication started");

    let request = portal_request(&key)
        .uri("/portal/tenant")
        .body(Body::empty())
        .unwrap();
    let portal_call = app.clone().oneshot(request);
    let release_writer = async {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        sqlx::query("COMMIT")
            .execute(&mut *blocker)
            .await
            .expect("commit concurrent writer");
    };
    let (response, ()) = tokio::join!(portal_call, release_writer);
    let response = response.expect("portal response");
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let body = String::from_utf8_lossy(&body).to_string();
    log.record(format!("portal status={status} body={body}"));

    assert_eq!(
        status,
        StatusCode::OK,
        "a concurrent SQLite writer must not fail portal authentication: {body}"
    );

    // The stamp is still applied, so the lock-first ordering did not silently
    // skip the write it exists to protect.
    let stamped: Option<String> =
        sqlx::query_scalar("SELECT CAST(last_used_at AS TEXT) FROM api_keys WHERE id = ?")
            .bind(minted["id"].as_str().expect("minted id"))
            .fetch_one(db.pool())
            .await
            .expect("read last_used_at");
    assert!(
        stamped.is_some(),
        "portal authentication must still stamp last_used_at"
    );
}
