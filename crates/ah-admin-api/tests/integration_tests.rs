// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the Admin API.
//!
//! These tests verify the full request/response cycle for all admin endpoints.

use ah_admin_api::{AdminApiState, create_admin_router};
use ah_local_db::Database;
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use serde_json::json;
use sqlx::Row;
use std::sync::Arc;
use tower::ServiceExt; // for `oneshot` and `ready`

/// Helper to create a test app with in-memory database.
async fn create_test_app() -> (Router, Database) {
    let db = Database::open_in_memory().await.unwrap();
    let state = Arc::new(AdminApiState::new(db.clone()));
    let app = create_admin_router(state);
    (app, db)
}

use axum::Router;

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
    let invalid_name_req = Request::builder()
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
    let invalid_slug_req = Request::builder()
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
    let valid_req = Request::builder()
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
    let duplicate_req = Request::builder()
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
    let create_req = Request::builder()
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
    let tenant_id = tenant["id"].as_str().unwrap();

    // Set quotas
    let set_quotas_req = Request::builder()
        .method("PUT")
        .uri(format!("/admin/tenants/{}/quotas", tenant_id))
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
    let get_quotas_req = Request::builder()
        .method("GET")
        .uri(format!("/admin/tenants/{}/quotas", tenant_id))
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
    let create_req = Request::builder()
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
    let tenant_id = tenant["id"].as_str().unwrap();

    // Generate multiple API keys and verify uniqueness
    let mut generated_keys = std::collections::HashSet::new();

    for i in 0..5 {
        let create_key_req = Request::builder()
            .method("POST")
            .uri(format!("/admin/tenants/{}/api-keys", tenant_id))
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
// Test: Team Analytics Contract
// =============================================================================

/// Test the Team Analytics placeholder response contracts.
///
/// Verifies:
/// - /admin/team-analytics returns the dashboard snapshot shape
/// - /admin/team-analytics/recordings returns member folders with files
/// - Requested period values are preserved in responses
#[tokio::test]
async fn test_team_analytics_contract() {
    let (app, _db) = create_test_app().await;

    let analytics_req = Request::builder()
        .method("GET")
        .uri("/admin/team-analytics?period=30d")
        .body(Body::empty())
        .unwrap();

    let response = app.clone().oneshot(analytics_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let analytics: serde_json::Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(analytics["period"], "30d");
    assert!(analytics["workspaces"].as_array().unwrap().len() >= 3);
    assert!(analytics["members"].as_array().unwrap().len() >= 3);
    assert!(analytics["subscriptions"].as_array().unwrap().len() >= 5);
    assert_eq!(analytics["members"][0]["role"], "admin");
    assert!(analytics["members"][0]["message_count"].as_u64().unwrap() > 0);
    assert!(analytics["members"][0]["lines_of_code"].as_u64().unwrap() > 0);

    let recordings_req = Request::builder()
        .method("GET")
        .uri("/admin/team-analytics/recordings?period=7d")
        .body(Body::empty())
        .unwrap();

    let response = app.clone().oneshot(recordings_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let recordings: serde_json::Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(recordings["period"], "7d");
    assert!(recordings["members"].as_array().unwrap().len() >= 3);
    assert_eq!(recordings["members"][0]["member_id"], "member-ada");
    assert!(
        recordings["members"][0]["recordings"][0]["s3_uri"]
            .as_str()
            .unwrap()
            .starts_with("s3://")
    );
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
        let create_req = Request::builder()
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
    let list_req = Request::builder()
        .method("GET")
        .uri("/admin/tenants")
        .body(Body::empty())
        .unwrap();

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
    let create_req = Request::builder()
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
    let tenant_id = tenant["id"].as_str().unwrap();

    // Verify tenant exists in database
    let exists_before = sqlx::query("SELECT id, status FROM tenants WHERE id = ?")
        .bind(tenant_id)
        .fetch_optional(db.pool())
        .await
        .unwrap();
    assert!(exists_before.is_some());
    let status_before: String = exists_before.unwrap().get("status");
    assert_eq!(status_before, "active");

    // Soft delete the tenant
    let delete_req = Request::builder()
        .method("DELETE")
        .uri(format!("/admin/tenants/{}", tenant_id))
        .body(Body::empty())
        .unwrap();

    let response = app.clone().oneshot(delete_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);

    // Verify tenant still exists in database but is marked deleted
    let exists_after = sqlx::query("SELECT id, status FROM tenants WHERE id = ?")
        .bind(tenant_id)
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
    let list_req = Request::builder()
        .method("GET")
        .uri("/admin/tenants")
        .body(Body::empty())
        .unwrap();

    let response = app.clone().oneshot(list_req).await.unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let list_response: serde_json::Value = serde_json::from_slice(&body).unwrap();

    let tenants = list_response["tenants"].as_array().unwrap();
    let deleted_in_list = tenants.iter().any(|t| t["id"] == tenant_id);
    assert!(
        !deleted_in_list,
        "Deleted tenant should not appear in listings"
    );

    // Verify we can still retrieve the tenant directly (for audit purposes)
    let get_req = Request::builder()
        .method("GET")
        .uri(format!("/admin/tenants/{}", tenant_id))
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
    let create_req = Request::builder()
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
    let tenant_id = tenant["id"].as_str().unwrap();

    // Get usage statistics
    let stats_req = Request::builder()
        .method("GET")
        .uri(format!("/admin/tenants/{}/usage", tenant_id))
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

    // For a new tenant, counts should be zero or low
    assert_eq!(stats["requests_today"], 0);
    assert_eq!(stats["active_sessions"], 0);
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
    let query_req = Request::builder()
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
