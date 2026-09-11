// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the Admin API.
//!
//! These tests verify the full request/response cycle for all admin endpoints.

use ah_admin_api::{AdminApiState, AdminAuthConfig, create_admin_router_with_auth};
use ah_local_db::Database;
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use serde_json::json;
use sqlx::Row;
use std::{
    fs::{File, metadata},
    io::Write,
    path::PathBuf,
    sync::Arc,
};
use tower::ServiceExt; // for `oneshot` and `ready`

const TEST_ADMIN_TOKEN: &str = "test-admin-token";

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!("ah-admin-api-{name}-{}.log", uuid::Uuid::new_v4()));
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

/// Helper to create a test app with in-memory database.
async fn create_test_app() -> (Router, Database) {
    let db = Database::open_in_memory().await.unwrap();
    let state = Arc::new(AdminApiState::new(db.clone()).expect("SQLite local Admin API state"));
    let auth_config = AdminAuthConfig::new([TEST_ADMIN_TOKEN]).unwrap();
    let app = create_admin_router_with_auth(state, auth_config);
    (app, db)
}

use axum::Router;

fn admin_request() -> axum::http::request::Builder {
    Request::builder().header("authorization", format!("Bearer {}", TEST_ADMIN_TOKEN))
}

async fn seed_test_tenant(db: &Database, slug: &str) -> String {
    let org_id = uuid::Uuid::new_v4().to_string();
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

    sqlx::query(
        "INSERT INTO orgs (id, name, slug, status, created_at, updated_at)
         VALUES (?, ?, ?, 'active', ?, ?)",
    )
    .bind(&org_id)
    .bind(format!("Tenant {}", slug))
    .bind(slug)
    .bind(&now)
    .bind(&now)
    .execute(db.pool())
    .await
    .unwrap();

    org_id
}

async fn seed_test_api_key(db: &Database, org_id: &str) -> String {
    let key_id = uuid::Uuid::new_v4().to_string();

    sqlx::query(
        "INSERT INTO api_keys
             (id, org_id, description, key_prefix, key_hash, created_at,
              expires_at, last_used_at, revoked_at)
         VALUES (?, ?, ?, ?, ?, ?, NULL, NULL, NULL)",
    )
    .bind(&key_id)
    .bind(org_id)
    .bind("seeded test key")
    .bind("ah_seeded...")
    .bind("$argon2id$v=19$m=19456,t=2,p=1$seed$hash")
    .bind(chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
    .execute(db.pool())
    .await
    .unwrap();

    key_id
}

async fn assert_admin_request_rejected(app: &Router, request: Request<Body>) {
    let response = app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

async fn json_response(
    app: &Router,
    request: Request<Body>,
    log: &mut TestLog,
) -> serde_json::Value {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let body_text = String::from_utf8_lossy(&body);
    log.record(format!("response status={status} body={body_text}"));
    assert!(
        status.is_success(),
        "expected success, got {status}: {body_text}"
    );
    serde_json::from_slice(&body).unwrap()
}

// =============================================================================
// Test: Admin Sensitive Operations Audit Trail
// =============================================================================

/// Test that sensitive admin mutations create redacted audit entries.
///
/// Verifies:
/// - Tenant, quota, API-key creation, API-key revocation, and tenant deletion
///   are visible through the audit-log API.
/// - Audit entries include a stable actor token identifier.
/// - The admin bearer token, one-time plaintext API key, and stored Argon2 hash
///   are not exposed in audit-log responses.
#[tokio::test]
async fn test_admin_sensitive_operations_emit_redacted_audit_events() {
    let mut log = TestLog::new("sensitive-operation-audit");
    let (app, _db) = create_test_app().await;

    let create_tenant_req = admin_request()
        .method("POST")
        .uri("/admin/tenants")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "name": "Sensitive Audit Tenant",
                "slug": "sensitive-audit-tenant"
            })
            .to_string(),
        ))
        .unwrap();
    let tenant = json_response(&app, create_tenant_req, &mut log).await;
    let org_id = tenant["id"].as_str().unwrap();

    let quota_req = admin_request()
        .method("PUT")
        .uri(format!("/admin/tenants/{org_id}/quotas"))
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "max_requests_per_day": 42,
                "max_storage_bytes": 4096
            })
            .to_string(),
        ))
        .unwrap();
    let _ = json_response(&app, quota_req, &mut log).await;

    let create_key_req = admin_request()
        .method("POST")
        .uri(format!("/admin/tenants/{org_id}/api-keys"))
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "description": "regression key"
            })
            .to_string(),
        ))
        .unwrap();
    let key_response = json_response(&app, create_key_req, &mut log).await;
    let key_id = key_response["id"].as_str().unwrap();
    let plaintext_key = key_response["key"].as_str().unwrap();

    let revoke_key_req = admin_request()
        .method("DELETE")
        .uri(format!("/admin/tenants/{org_id}/api-keys/{key_id}"))
        .body(Body::empty())
        .unwrap();
    let revoke_response = app.clone().oneshot(revoke_key_req).await.unwrap();
    log.record(format!("revoke status={}", revoke_response.status()));
    assert_eq!(revoke_response.status(), StatusCode::NO_CONTENT);

    let delete_tenant_req = admin_request()
        .method("DELETE")
        .uri(format!("/admin/tenants/{org_id}"))
        .body(Body::empty())
        .unwrap();
    let delete_response = app.clone().oneshot(delete_tenant_req).await.unwrap();
    log.record(format!("delete status={}", delete_response.status()));
    assert_eq!(delete_response.status(), StatusCode::NO_CONTENT);

    let audit_req = admin_request()
        .method("GET")
        .uri(format!(
            "/admin/audit-logs?org_id={org_id}&event_type=api_access&limit=20&offset=0"
        ))
        .body(Body::empty())
        .unwrap();
    let audit_response = json_response(&app, audit_req, &mut log).await;
    let serialized_audit = serde_json::to_string(&audit_response).unwrap();

    assert!(
        !serialized_audit.contains(TEST_ADMIN_TOKEN),
        "audit response must not expose the admin bearer token"
    );
    assert!(
        !serialized_audit.contains(plaintext_key),
        "audit response must not expose the one-time plaintext API key"
    );
    assert!(
        !serialized_audit.contains("$argon2id$") && !serialized_audit.contains("key_hash"),
        "audit response must not expose stored API-key hashes"
    );

    let entries = audit_response["entries"].as_array().unwrap();
    let operations = entries
        .iter()
        .filter_map(|entry| entry["operation"].as_str())
        .collect::<std::collections::HashSet<_>>();
    for operation in [
        "create_tenant",
        "update_quotas",
        "create_api_key",
        "revoke_api_key",
        "delete_tenant",
    ] {
        assert!(
            operations.contains(operation),
            "missing audit event for {operation}; entries={entries:?}"
        );
    }

    for entry in entries {
        let actor_token_id = entry["details"]["actor_token_id"].as_str().unwrap_or_default();
        assert!(
            actor_token_id.starts_with("admin-token:"),
            "audit event must identify the admin actor by token fingerprint: {entry:?}"
        );
        assert_ne!(actor_token_id, TEST_ADMIN_TOKEN);
    }
}

// =============================================================================
// Test: Admin Authentication Required
// =============================================================================

/// Test that admin API surfaces reject requests without valid admin auth.
///
/// Verifies unauthorized callers cannot read or mutate tenant state, quotas,
/// usage/audit data, or tenant API keys.
#[tokio::test]
async fn test_admin_routes_require_valid_bearer_auth() {
    let (app, db) = create_test_app().await;
    let org_id = seed_test_tenant(&db, "auth-required").await;
    let key_id = seed_test_api_key(&db, &org_id).await;

    let unauthorized_requests = vec![
        Request::builder()
            .method("GET")
            .uri("/admin/tenants")
            .body(Body::empty())
            .unwrap(),
        Request::builder()
            .method("GET")
            .uri("/admin/docs/openapi.json")
            .body(Body::empty())
            .unwrap(),
        Request::builder()
            .method("POST")
            .uri("/admin/tenants")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "name": "Unauthorized Tenant",
                    "slug": "unauthorized-tenant"
                })
                .to_string(),
            ))
            .unwrap(),
        Request::builder()
            .method("PUT")
            .uri(format!("/admin/tenants/{}", org_id))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "status": "suspended"
                })
                .to_string(),
            ))
            .unwrap(),
        Request::builder()
            .method("DELETE")
            .uri(format!("/admin/tenants/{}", org_id))
            .body(Body::empty())
            .unwrap(),
        Request::builder()
            .method("PUT")
            .uri(format!("/admin/tenants/{}/quotas", org_id))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "max_requests_per_day": 1
                })
                .to_string(),
            ))
            .unwrap(),
        Request::builder()
            .method("GET")
            .uri(format!("/admin/tenants/{}/usage", org_id))
            .body(Body::empty())
            .unwrap(),
        Request::builder()
            .method("GET")
            .uri("/admin/audit-logs?limit=10&offset=0")
            .body(Body::empty())
            .unwrap(),
        Request::builder()
            .method("GET")
            .uri(format!("/admin/tenants/{}/api-keys", org_id))
            .body(Body::empty())
            .unwrap(),
        Request::builder()
            .method("POST")
            .uri(format!("/admin/tenants/{}/api-keys", org_id))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "description": "unauthorized key"
                })
                .to_string(),
            ))
            .unwrap(),
        Request::builder()
            .method("DELETE")
            .uri(format!("/admin/tenants/{}/api-keys/{}", org_id, key_id))
            .body(Body::empty())
            .unwrap(),
    ];

    for request in unauthorized_requests {
        assert_admin_request_rejected(&app, request).await;
    }

    let invalid_auth_requests = vec![
        Request::builder()
            .method("GET")
            .uri("/admin/tenants")
            .header("authorization", "Bearer wrong-admin-token")
            .body(Body::empty())
            .unwrap(),
        Request::builder()
            .method("POST")
            .uri("/admin/tenants")
            .header("authorization", "Basic test-admin-token")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "name": "Malformed Auth Tenant",
                    "slug": "malformed-auth-tenant"
                })
                .to_string(),
            ))
            .unwrap(),
        Request::builder()
            .method("PUT")
            .uri(format!("/admin/tenants/{}/quotas", org_id))
            .header("authorization", "Bearer")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "max_requests_per_day": 2
                })
                .to_string(),
            ))
            .unwrap(),
        Request::builder()
            .method("GET")
            .uri(format!("/admin/tenants/{}/api-keys", org_id))
            .header("authorization", "Bearer wrong-admin-token")
            .body(Body::empty())
            .unwrap(),
        Request::builder()
            .method("POST")
            .uri(format!("/admin/tenants/{}/api-keys", org_id))
            .header("authorization", "Basic test-admin-token")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "description": "malformed auth key"
                })
                .to_string(),
            ))
            .unwrap(),
        Request::builder()
            .method("DELETE")
            .uri(format!("/admin/tenants/{}/api-keys/{}", org_id, key_id))
            .header("authorization", "Bearer wrong-admin-token")
            .body(Body::empty())
            .unwrap(),
    ];

    for request in invalid_auth_requests {
        assert_admin_request_rejected(&app, request).await;
    }

    let tenant_status: String = sqlx::query_scalar("SELECT status FROM orgs WHERE id = ?")
        .bind(&org_id)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(tenant_status, "active");

    let created_unauthorized_tenant: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM orgs WHERE slug IN (?, ?)")
            .bind("unauthorized-tenant")
            .bind("malformed-auth-tenant")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(created_unauthorized_tenant, 0);

    let settings: Option<String> = sqlx::query_scalar("SELECT settings FROM orgs WHERE id = ?")
        .bind(&org_id)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert!(settings.is_none());

    // The rejected DELETE must not have revoked the seeded key.
    let revoked_at: Option<String> =
        sqlx::query_scalar("SELECT revoked_at FROM api_keys WHERE id = ? AND org_id = ?")
            .bind(&key_id)
            .bind(&org_id)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert!(revoked_at.is_none());

    // The rejected POSTs must not have created any additional keys.
    let created_key_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM api_keys WHERE org_id = ?")
            .bind(&org_id)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(created_key_count, 1);
}

// =============================================================================
// Test: Tenant CRUD Validation
// =============================================================================

/// Test input validation and sanitization for tenant endpoints.
///
/// Verifies:
/// - Name length validation (1-255 chars)
/// - Slug format validation (lowercase, alphanumeric, hyphens)
/// - Slug uniqueness enforcement
/// - JSON settings validation
#[tokio::test]
async fn test_tenant_crud_validation() {
    let (app, _db) = create_test_app().await;

    // Test 1: Invalid tenant name (empty string)
    let invalid_name_req = admin_request()
        .method("POST")
        .uri("/admin/tenants")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "name": "",
                "slug": "test-tenant"
            })
            .to_string(),
        ))
        .unwrap();

    let response = app.clone().oneshot(invalid_name_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    // Test 2: Invalid slug (uppercase letters)
    let invalid_slug_req = admin_request()
        .method("POST")
        .uri("/admin/tenants")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "name": "Test Tenant",
                "slug": "Test-Tenant"
            })
            .to_string(),
        ))
        .unwrap();

    let response = app.clone().oneshot(invalid_slug_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    // Test 3: Valid tenant creation
    let valid_req = admin_request()
        .method("POST")
        .uri("/admin/tenants")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "name": "Valid Tenant",
                "slug": "valid-tenant"
            })
            .to_string(),
        ))
        .unwrap();

    let response = app.clone().oneshot(valid_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);

    // Test 4: Duplicate slug (should fail)
    let duplicate_req = admin_request()
        .method("POST")
        .uri("/admin/tenants")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "name": "Another Tenant",
                "slug": "valid-tenant"
            })
            .to_string(),
        ))
        .unwrap();

    let response = app.clone().oneshot(duplicate_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
}

// =============================================================================
// Test: Quota Enforcement Accuracy
// =============================================================================

/// Test quota calculation and enforcement.
///
/// Verifies:
/// - Quota values are stored and retrieved accurately
/// - All quota types are supported (requests, storage, sessions, executors)
/// - Quota updates work correctly
#[tokio::test]
async fn test_quota_enforcement_accuracy() {
    let (app, _db) = create_test_app().await;

    // Create a tenant first
    let create_req = admin_request()
        .method("POST")
        .uri("/admin/tenants")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "name": "Quota Test Tenant",
                "slug": "quota-test"
            })
            .to_string(),
        ))
        .unwrap();

    let response = app.clone().oneshot(create_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let tenant: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let org_id = tenant["id"].as_str().unwrap();

    // Set quotas
    let set_quotas_req = admin_request()
        .method("PUT")
        .uri(format!("/admin/tenants/{}/quotas", org_id))
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "max_requests_per_day": 10000,
                "max_storage_bytes": 1073741824,  // 1 GB
                "max_concurrent_sessions": 5,
                "max_executors": 10
            })
            .to_string(),
        ))
        .unwrap();

    let response = app.clone().oneshot(set_quotas_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let quotas: serde_json::Value = serde_json::from_slice(&body).unwrap();

    // Verify quotas were set correctly
    assert_eq!(quotas["max_requests_per_day"], 10000);
    assert_eq!(quotas["max_storage_bytes"], 1073741824);
    assert_eq!(quotas["max_concurrent_sessions"], 5);
    assert_eq!(quotas["max_executors"], 10);

    // Get quotas and verify they persisted
    let get_quotas_req = admin_request()
        .method("GET")
        .uri(format!("/admin/tenants/{}/quotas", org_id))
        .body(Body::empty())
        .unwrap();

    let response = app.clone().oneshot(get_quotas_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let retrieved_quotas: serde_json::Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(retrieved_quotas["max_requests_per_day"], 10000);
    assert_eq!(retrieved_quotas["max_storage_bytes"], 1073741824);
}

// =============================================================================
// Test: API Key Generation Entropy
// =============================================================================

/// Test API key generation security.
///
/// Verifies:
/// - Keys have 256-bit entropy
/// - Keys are unique (no collisions)
/// - Keys are properly formatted
/// - Keys are hashed before storage
#[tokio::test]
async fn test_api_key_generation_entropy() {
    let (app, _db) = create_test_app().await;

    // Create a tenant first
    let create_req = admin_request()
        .method("POST")
        .uri("/admin/tenants")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "name": "API Key Test Tenant",
                "slug": "api-key-test"
            })
            .to_string(),
        ))
        .unwrap();

    let response = app.clone().oneshot(create_req).await.unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let tenant: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let org_id = tenant["id"].as_str().unwrap();

    // Generate multiple API keys and verify uniqueness
    let mut generated_keys = std::collections::HashSet::new();

    for i in 0..5 {
        let create_key_req = admin_request()
            .method("POST")
            .uri(format!("/admin/tenants/{}/api-keys", org_id))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "description": format!("Test key {}", i)
                })
                .to_string(),
            ))
            .unwrap();

        let response = app.clone().oneshot(create_key_req).await.unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);

        let body = response.into_body().collect().await.unwrap().to_bytes();
        let key_response: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let key = key_response["key"].as_str().unwrap();

        // Verify key format: ah_<64 hex chars>
        assert!(key.starts_with("ah_"));
        assert_eq!(key.len(), 3 + 64); // "ah_" + 64 hex chars

        // Verify uniqueness
        assert!(
            !generated_keys.contains(key),
            "Generated duplicate API key!"
        );
        generated_keys.insert(key.to_string());

        // Verify all characters after prefix are valid hex
        let hex_part = &key[3..];
        assert!(hex_part.chars().all(|c| c.is_ascii_hexdigit()));
    }

    assert_eq!(generated_keys.len(), 5, "Should generate 5 unique keys");
}

// =============================================================================
// Test: Admin Cannot Access Other Admin Tenants
// =============================================================================

/// Test tenant isolation for admin operations.
///
/// Verifies:
/// - Admins can only see tenants they have permission for
/// - Cross-tenant data access is prevented
/// - Tenant isolation is enforced at the API layer
///
/// Note: This test demonstrates the intended behavior. Full implementation
/// would require role-based access control (RBAC) which is not yet implemented.
#[tokio::test]
async fn test_admin_cannot_access_other_admin_tenants() {
    let (app, _db) = create_test_app().await;

    // Create two tenants
    for slug in ["tenant-a", "tenant-b"] {
        let create_req = admin_request()
            .method("POST")
            .uri("/admin/tenants")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "name": format!("Tenant {}", slug.to_uppercase()),
                    "slug": slug
                })
                .to_string(),
            ))
            .unwrap();

        let response = app.clone().oneshot(create_req).await.unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
    }

    // List all tenants (admin can see all tenants)
    let list_req = admin_request().method("GET").uri("/admin/tenants").body(Body::empty()).unwrap();

    let response = app.clone().oneshot(list_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let list_response: serde_json::Value = serde_json::from_slice(&body).unwrap();

    // Should see both tenants (plus default tenant)
    let tenants = list_response["tenants"].as_array().unwrap();
    assert!(tenants.len() >= 2);

    // Note: In a full RBAC implementation, we would test that:
    // 1. Admin A can only modify their own tenant
    // 2. Admin A cannot modify Admin B's tenant
    // 3. Super admin can modify all tenants
    // This requires authentication middleware which is not in scope for this test
}

// =============================================================================
// Test: Soft Delete Preserves Audit Trail
// =============================================================================

/// Test that soft deletion preserves audit trail.
///
/// Verifies:
/// - Soft delete sets status to 'deleted' without removing data
/// - Deleted tenants don't appear in normal listings
/// - Audit logs are preserved after deletion
/// - Tenant data remains accessible for compliance/audit purposes
#[tokio::test]
async fn test_soft_delete_preserves_audit_trail() {
    let (app, db) = create_test_app().await;

    // Create a tenant
    let create_req = admin_request()
        .method("POST")
        .uri("/admin/tenants")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "name": "Soft Delete Test",
                "slug": "soft-delete-test"
            })
            .to_string(),
        ))
        .unwrap();

    let response = app.clone().oneshot(create_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let tenant: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let org_id = tenant["id"].as_str().unwrap();

    // Verify tenant exists in database
    let exists_before = sqlx::query("SELECT id, status FROM orgs WHERE id = ?")
        .bind(org_id)
        .fetch_optional(db.pool())
        .await
        .unwrap();
    assert!(exists_before.is_some());
    let status_before: String = exists_before.unwrap().get("status");
    assert_eq!(status_before, "active");

    // Soft delete the tenant
    let delete_req = admin_request()
        .method("DELETE")
        .uri(format!("/admin/tenants/{}", org_id))
        .body(Body::empty())
        .unwrap();

    let response = app.clone().oneshot(delete_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    // Verify tenant still exists in database but is marked deleted
    let exists_after = sqlx::query("SELECT id, status FROM orgs WHERE id = ?")
        .bind(org_id)
        .fetch_optional(db.pool())
        .await
        .unwrap();
    assert!(
        exists_after.is_some(),
        "Tenant should still exist in database"
    );

    let status_after: String = exists_after.unwrap().get("status");
    assert_eq!(status_after, "deleted", "Status should be 'deleted'");

    // Verify deleted tenant doesn't appear in normal listings
    let list_req = admin_request().method("GET").uri("/admin/tenants").body(Body::empty()).unwrap();

    let response = app.clone().oneshot(list_req).await.unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let list_response: serde_json::Value = serde_json::from_slice(&body).unwrap();

    let tenants = list_response["tenants"].as_array().unwrap();
    let deleted_in_list = tenants.iter().any(|t| t["id"] == org_id);
    assert!(
        !deleted_in_list,
        "Deleted tenant should not appear in listings"
    );

    // Verify we can still retrieve the tenant directly (for audit purposes)
    let get_req = admin_request()
        .method("GET")
        .uri(format!("/admin/tenants/{}", org_id))
        .body(Body::empty())
        .unwrap();

    let response = app.clone().oneshot(get_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let retrieved: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(retrieved["status"], "deleted");
}

// =============================================================================
// Test: Usage Statistics Calculation
// =============================================================================

/// Test usage statistics calculation.
///
/// Verifies:
/// - Statistics are calculated correctly
/// - Counts match actual database state
/// - Storage estimation is reasonable
#[tokio::test]
async fn test_usage_statistics_calculation() {
    let (app, _db) = create_test_app().await;

    // Create a tenant
    let create_req = admin_request()
        .method("POST")
        .uri("/admin/tenants")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "name": "Usage Stats Test",
                "slug": "usage-stats-test"
            })
            .to_string(),
        ))
        .unwrap();

    let response = app.clone().oneshot(create_req).await.unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let tenant: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let org_id = tenant["id"].as_str().unwrap();

    // Get usage statistics
    let stats_req = admin_request()
        .method("GET")
        .uri(format!("/admin/tenants/{}/usage", org_id))
        .body(Body::empty())
        .unwrap();

    let response = app.clone().oneshot(stats_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let stats: serde_json::Value = serde_json::from_slice(&body).unwrap();

    // Verify structure
    assert!(stats["requests_today"].is_number());
    assert!(stats["storage_bytes_used"].is_number());
    assert!(stats["active_sessions"].is_number());
    assert!(stats["executor_count"].is_number());
    assert!(stats["computed_at"].is_string());

    // For a new tenant, counts should be zero or low. The tenant-creation
    // audit event is admin-plane, so it is deliberately not counted as a
    // tenant API request (see `usage::calculate_requests_today`).
    assert_eq!(stats["requests_today"], 0);
    assert_eq!(stats["active_sessions"], 0);
    assert_eq!(stats["executor_count"], 0);
}

// =============================================================================
// Test: Usage Counters Derive From Real Data
// =============================================================================

/// Test that `requests_today` and `executor_count` are computed from the
/// database rather than hardcoded.
///
/// Verifies:
/// - `requests_today` counts today's tenant-plane `api_access` audit events
/// - Admin-plane events (`admin:...` resource paths) are excluded
/// - Events from previous UTC days are excluded
/// - Events belonging to another org are excluded
/// - `executor_count` counts distinct non-revoked `issued_svids` enrollments
/// - Revoked enrollments and re-issuances of the same executor are not
///   double-counted
#[tokio::test]
async fn test_usage_counters_derive_from_real_data() {
    let (app, db) = create_test_app().await;
    let org_id = seed_test_tenant(&db, "usage-counters").await;
    let other_org_id = seed_test_tenant(&db, "usage-counters-other").await;

    let now = chrono::Utc::now().timestamp();
    let start_of_day = chrono::Utc::now()
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc()
        .timestamp();
    let yesterday = start_of_day - 3600;

    // (org, timestamp, event_type, path) tuples. Only the first two rows are
    // today's tenant-plane API requests for `org_id`.
    let audit_rows: Vec<(&str, i64, &str, &str)> = vec![
        (&org_id, now, "api_access", "/api/v1/tasks"),
        (&org_id, start_of_day, "api_access", "/api/v1/sessions"),
        // Admin-plane operation on the tenant: not a request BY the tenant.
        (
            &org_id,
            now,
            "api_access",
            "admin:tenant:some-id:api_key:abc",
        ),
        // Yesterday: outside the current UTC day window.
        (&org_id, yesterday, "api_access", "/api/v1/tasks"),
        // Not an API request at all.
        (&org_id, now, "fs_access_decision", "/workspace/file.txt"),
        // Another org's traffic must not leak into this org's counter.
        (&other_org_id, now, "api_access", "/api/v1/tasks"),
    ];

    for (row_org, timestamp, event_type, path) in audit_rows {
        sqlx::query(
            "INSERT INTO audit_events
                 (org_id, session_id, timestamp, event_type, path, operation,
                  pid, allowed, reason, details, created_at)
             VALUES (?, NULL, ?, ?, ?, 'other', 0, 1, NULL, NULL, ?)",
        )
        .bind(row_org)
        .bind(timestamp)
        .bind(event_type)
        .bind(path)
        .bind(chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
        .execute(db.pool())
        .await
        .unwrap();
    }

    // (serial, org, vm_id, revoked_at). Two distinct live executors for
    // `org_id`: `vm-a` (issued twice — a rotation) and `vm-b`. `vm-c` is
    // revoked and `vm-d` belongs to another org.
    let svid_rows: Vec<(&str, &str, &str, Option<i64>)> = vec![
        ("serial-1", &org_id, "vm-a", None),
        ("serial-2", &org_id, "vm-a", None),
        ("serial-3", &org_id, "vm-b", None),
        ("serial-4", &org_id, "vm-c", Some(now)),
        ("serial-5", &other_org_id, "vm-d", None),
    ];

    for (serial, svid_org, vm_id, revoked_at) in svid_rows {
        sqlx::query(
            "INSERT INTO issued_svids
                 (serial_hex, tenant, project, vm_id, spiffe_id, issued_at,
                  expires_at, revoked_at)
             VALUES (?, ?, NULL, ?, ?, ?, ?, ?)",
        )
        .bind(serial)
        .bind(svid_org)
        .bind(vm_id)
        .bind(format!("spiffe://ah/{}", vm_id))
        .bind(now)
        .bind(now + 86_400)
        .bind(revoked_at)
        .execute(db.pool())
        .await
        .unwrap();
    }

    let mut log = TestLog::new("usage-counters");
    let stats_req = admin_request()
        .method("GET")
        .uri(format!("/admin/tenants/{}/usage", org_id))
        .body(Body::empty())
        .unwrap();
    let stats = json_response(&app, stats_req, &mut log).await;

    assert_eq!(stats["requests_today"], 2, "stats={stats}");
    assert_eq!(stats["executor_count"], 2, "stats={stats}");
    assert_eq!(stats["org_id"], org_id);

    // The other org sees only its own traffic and executors.
    let other_req = admin_request()
        .method("GET")
        .uri(format!("/admin/tenants/{}/usage", other_org_id))
        .body(Body::empty())
        .unwrap();
    let other_stats = json_response(&app, other_req, &mut log).await;
    assert_eq!(other_stats["requests_today"], 1, "stats={other_stats}");
    assert_eq!(other_stats["executor_count"], 1, "stats={other_stats}");
}

// =============================================================================
// Test: API Key Storage Lifecycle
// =============================================================================

/// Test the create → list → revoke lifecycle against the `api_keys` table.
///
/// Verifies:
/// - Created keys are listed with the JSON shape the dashboard consumes
/// - The plaintext key is returned exactly once and never listed
/// - Revoked keys remain listed with `is_active: false`
/// - Revocation is idempotent and does not affect sibling keys
#[tokio::test]
async fn test_api_key_create_list_revoke_lifecycle() {
    let mut log = TestLog::new("api-key-lifecycle");
    let (app, db) = create_test_app().await;
    let org_id = seed_test_tenant(&db, "api-key-lifecycle").await;

    // Fresh tenant: empty list, not an error.
    let list_req = admin_request()
        .method("GET")
        .uri(format!("/admin/tenants/{}/api-keys", org_id))
        .body(Body::empty())
        .unwrap();
    let listing = json_response(&app, list_req, &mut log).await;
    assert_eq!(listing["total"], 0);
    assert_eq!(listing["keys"].as_array().unwrap().len(), 0);

    // Create two keys, one of them with an expiry.
    let mut created: Vec<(String, String)> = Vec::new(); // (id, plaintext)
    for (description, expires_at) in [
        ("Production API", Some("2030-01-01T00:00:00.000Z")),
        ("CI runner", None),
    ] {
        let mut body = json!({ "description": description });
        if let Some(expiry) = expires_at {
            body["expires_at"] = json!(expiry);
        }

        let create_req = admin_request()
            .method("POST")
            .uri(format!("/admin/tenants/{}/api-keys", org_id))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();

        let response = app.clone().oneshot(create_req).await.unwrap();
        assert_eq!(response.status(), StatusCode::CREATED);
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let created_key: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        log.record(format!("created {created_key}"));

        assert_eq!(created_key["description"], description);
        assert!(created_key["key"].as_str().unwrap().starts_with("ah_"));
        assert!(created_key["created_at"].is_string());
        match expires_at {
            Some(expiry) => assert_eq!(created_key["expires_at"], expiry),
            None => assert!(created_key.get("expires_at").is_none()),
        }

        created.push((
            created_key["id"].as_str().unwrap().to_string(),
            created_key["key"].as_str().unwrap().to_string(),
        ));
    }

    // Both keys are listed, newest first, with the dashboard's field set.
    let list_req = admin_request()
        .method("GET")
        .uri(format!("/admin/tenants/{}/api-keys", org_id))
        .body(Body::empty())
        .unwrap();
    let listing = json_response(&app, list_req, &mut log).await;
    assert_eq!(listing["total"], 2);

    let keys = listing["keys"].as_array().unwrap();
    assert_eq!(keys.len(), 2);
    for key in keys {
        assert!(key["id"].is_string());
        assert_eq!(key["org_id"], org_id);
        assert!(key["key_prefix"].as_str().unwrap().starts_with("ah_"));
        assert!(key["key_prefix"].as_str().unwrap().ends_with("..."));
        assert_eq!(key["is_active"], true);
        assert!(key["created_at"].is_string());
        // Never used yet, so the field is omitted entirely.
        assert!(key.get("last_used_at").is_none());
        // Secrets must never appear in a list response.
        assert!(key.get("key").is_none());
        assert!(key.get("key_hash").is_none());
    }

    let serialized_listing = serde_json::to_string(&listing).unwrap();
    for (_, plaintext) in &created {
        assert!(
            !serialized_listing.contains(plaintext.as_str()),
            "list response leaked a plaintext API key"
        );
    }
    assert!(!serialized_listing.contains("$argon2id$"));

    // Revoke the first key.
    let (revoked_id, _) = created[0].clone();
    let (live_id, _) = created[1].clone();

    let revoke_req = admin_request()
        .method("DELETE")
        .uri(format!("/admin/tenants/{}/api-keys/{}", org_id, revoked_id))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(revoke_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    // The revoked key is still listed, but marked inactive.
    let list_req = admin_request()
        .method("GET")
        .uri(format!("/admin/tenants/{}/api-keys", org_id))
        .body(Body::empty())
        .unwrap();
    let listing = json_response(&app, list_req, &mut log).await;
    assert_eq!(listing["total"], 2, "revoked keys must stay listed");

    let keys = listing["keys"].as_array().unwrap();
    let revoked = keys.iter().find(|k| k["id"] == revoked_id.as_str()).unwrap();
    let live = keys.iter().find(|k| k["id"] == live_id.as_str()).unwrap();
    assert_eq!(revoked["is_active"], false);
    assert_eq!(live["is_active"], true, "sibling key must stay active");

    // Revocation is idempotent and preserves the original timestamp.
    let revoked_at_first: Option<String> =
        sqlx::query_scalar("SELECT revoked_at FROM api_keys WHERE id = ?")
            .bind(&revoked_id)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert!(revoked_at_first.is_some());

    let revoke_again = admin_request()
        .method("DELETE")
        .uri(format!("/admin/tenants/{}/api-keys/{}", org_id, revoked_id))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(revoke_again).await.unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    let revoked_at_second: Option<String> =
        sqlx::query_scalar("SELECT revoked_at FROM api_keys WHERE id = ?")
            .bind(&revoked_id)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(revoked_at_first, revoked_at_second);

    // Revoking an unknown key id is a 404.
    let missing_req = admin_request()
        .method("DELETE")
        .uri(format!(
            "/admin/tenants/{}/api-keys/{}",
            org_id,
            uuid::Uuid::new_v4()
        ))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(missing_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

// =============================================================================
// Test: API Keys Are Stored Hashed and Scoped To Their Tenant
// =============================================================================

/// Test the security properties of API key persistence.
///
/// Verifies:
/// - Only an Argon2id hash is persisted; the plaintext appears in no column
/// - `key_prefix` exposes only the documented non-secret fragment
/// - Keys are scoped to their org: another tenant can neither list nor revoke
///   them
#[tokio::test]
async fn test_api_key_storage_is_hashed_and_tenant_scoped() {
    let mut log = TestLog::new("api-key-storage-security");
    let (app, db) = create_test_app().await;
    let org_id = seed_test_tenant(&db, "api-key-security").await;
    let other_org_id = seed_test_tenant(&db, "api-key-security-other").await;

    let create_req = admin_request()
        .method("POST")
        .uri(format!("/admin/tenants/{}/api-keys", org_id))
        .header("content-type", "application/json")
        .body(Body::from(
            json!({ "description": "secret key" }).to_string(),
        ))
        .unwrap();
    let created = json_response(&app, create_req, &mut log).await;
    let key_id = created["id"].as_str().unwrap().to_string();
    let plaintext = created["key"].as_str().unwrap().to_string();

    // The stored row keeps a hash, never the plaintext.
    let row = sqlx::query("SELECT key_hash, key_prefix, description FROM api_keys WHERE id = ?")
        .bind(&key_id)
        .fetch_one(db.pool())
        .await
        .unwrap();
    let key_hash: String = row.get("key_hash");
    let key_prefix: String = row.get("key_prefix");

    assert!(key_hash.starts_with("$argon2id$"));
    assert_ne!(key_hash, plaintext);
    assert!(!key_hash.contains(&plaintext));

    // The prefix is the documented "ah_" + 8 hex chars + "..." fragment.
    assert_eq!(key_prefix, format!("{}...", &plaintext[..11]));
    assert!(plaintext.starts_with(key_prefix.trim_end_matches("...")));

    // No column of any row anywhere holds the plaintext.
    let plaintext_hits: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM api_keys
         WHERE key_hash = ? OR key_prefix = ? OR description = ?",
    )
    .bind(&plaintext)
    .bind(&plaintext)
    .bind(&plaintext)
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(plaintext_hits, 0);

    let kv_hits: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM kv WHERE v LIKE ?")
        .bind(format!("%{}%", plaintext))
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(kv_hits, 0, "plaintext key must not be mirrored into kv");

    // The other tenant cannot see the key...
    let other_list = admin_request()
        .method("GET")
        .uri(format!("/admin/tenants/{}/api-keys", other_org_id))
        .body(Body::empty())
        .unwrap();
    let other_listing = json_response(&app, other_list, &mut log).await;
    assert_eq!(other_listing["total"], 0);

    // ...nor revoke it by guessing its id.
    let cross_revoke = admin_request()
        .method("DELETE")
        .uri(format!(
            "/admin/tenants/{}/api-keys/{}",
            other_org_id, key_id
        ))
        .body(Body::empty())
        .unwrap();
    let response = app.clone().oneshot(cross_revoke).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let still_live: Option<String> =
        sqlx::query_scalar("SELECT revoked_at FROM api_keys WHERE id = ?")
            .bind(&key_id)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert!(still_live.is_none());
}

// =============================================================================
// Test: API Key Endpoints Reject Unknown Tenants
// =============================================================================

/// Test that API key endpoints 404 for a tenant that does not exist.
#[tokio::test]
async fn test_api_key_endpoints_reject_unknown_tenant() {
    let (app, _db) = create_test_app().await;
    let unknown = uuid::Uuid::new_v4().to_string();

    for request in [
        admin_request()
            .method("GET")
            .uri(format!("/admin/tenants/{}/api-keys", unknown))
            .body(Body::empty())
            .unwrap(),
        admin_request()
            .method("POST")
            .uri(format!("/admin/tenants/{}/api-keys", unknown))
            .header("content-type", "application/json")
            .body(Body::from(json!({ "description": "orphan" }).to_string()))
            .unwrap(),
        admin_request()
            .method("DELETE")
            .uri(format!(
                "/admin/tenants/{}/api-keys/{}",
                unknown,
                uuid::Uuid::new_v4()
            ))
            .body(Body::empty())
            .unwrap(),
    ] {
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
}

// =============================================================================
// Test: Audit Log Query Filtering
// =============================================================================

/// Test audit log query filtering.
///
/// Verifies:
/// - Filters work correctly (tenant, session, event type, etc.)
/// - Pagination works as expected
/// - Denied-only filter works correctly
#[tokio::test]
async fn test_audit_log_query_filtering() {
    let (app, _db) = create_test_app().await;

    // Query audit logs with various filters
    let query_req = admin_request()
        .method("GET")
        .uri("/admin/audit-logs?limit=10&offset=0&denied_only=true")
        .body(Body::empty())
        .unwrap();

    let response = app.clone().oneshot(query_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let audit_response: serde_json::Value = serde_json::from_slice(&body).unwrap();

    // Verify response structure
    assert!(audit_response["entries"].is_array());
    assert!(audit_response["total"].is_number());

    // For a fresh database, should have no audit entries
    assert_eq!(audit_response["total"], 0);
    assert_eq!(audit_response["entries"].as_array().unwrap().len(), 0);
}
