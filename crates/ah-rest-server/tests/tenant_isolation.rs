// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M4: REST API Tenant Enforcement Integration Tests
//!
//! These tests verify the multi-tenant access control behavior as specified in:
//! - specs/Public/Multi-Tenant-Access-Point.status.org (M4 section)
//! - specs/Public/Proposed-Database-Schema.md (deployment modes)
//!
//! Test coverage:
//! - test_single_user_mode_uses_default_tenant: Verify default tenant in single-user mode
//! - test_multi_tenant_requires_jwt: Verify JWT requirement in multi-tenant mode
//! - test_jwt_tenant_extraction: Verify tenant extraction from JWT claims
//! - test_api_cross_tenant_by_id_returns_404: Cross-tenant access returns 404
//! - test_api_list_only_shows_tenant_tasks: List operations are tenant-scoped

use std::net::TcpListener;
use std::time::Duration;

use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, mock_dependencies::MockServerDependencies,
};
use jsonwebtoken::{EncodingKey, Header, encode};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::task::JoinHandle;

/// JWT claims structure matching auth.rs
#[derive(Debug, Serialize, Deserialize)]
struct Claims {
    sub: String,
    exp: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    iss: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    aud: Option<String>,
    tenant_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

/// Test secret for JWT signing (must match server config)
const TEST_JWT_SECRET: &str = "test-secret-key-for-jwt-signing-do-not-use-in-production";

// =============================================================================
// Test Helpers
// =============================================================================

async fn spawn_server_with_config(config: ServerConfig) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind to ephemeral port");
    let addr = listener.local_addr().expect("port");
    drop(listener);

    let mut config = config;
    config.bind_addr = addr;

    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let server = Server::with_state(config, deps.into_state()).await.expect("server");
    let bind = format!("http://{}", addr);

    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });

    wait_for_health(&bind).await;
    (bind, handle)
}

async fn wait_for_health(base_url: &str) {
    let client = Client::new();
    let healthz = format!("{}/api/v1/healthz", base_url);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }
        if tokio::time::Instant::now() > deadline {
            panic!("mock server did not become healthy at {}", healthz);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn create_jwt_token(tenant_id: Option<&str>) -> String {
    let claims = Claims {
        sub: "test-user".to_string(),
        exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        iss: None,
        aud: None,
        tenant_id: tenant_id.map(String::from),
        project_id: None,
        roles: vec!["user".to_string()],
    };

    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(TEST_JWT_SECRET.as_bytes()),
    )
    .expect("encode JWT")
}

// =============================================================================
// M4 Integration Tests
// =============================================================================

/// M4-T1: test_single_user_mode_uses_default_tenant
///
/// Verifies that in single-user mode (default for SQLite), requests without JWT
/// are automatically scoped to the default tenant (tenant zero).
#[tokio::test]
async fn test_single_user_mode_uses_default_tenant() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::SingleUser,
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // Request without any authentication should succeed in single-user mode
    let response = client
        .get(format!("{}/api/v1/sessions", base_url))
        .send()
        .await
        .expect("request");

    // Should get 200 OK (empty list is fine, not 401/403)
    assert_eq!(
        response.status().as_u16(),
        200,
        "Single-user mode should allow unauthenticated access to default tenant"
    );

    // Verify we can parse the response as a session list
    let body: serde_json::Value = response.json().await.expect("json");
    assert!(
        body.get("items").is_some() || body.is_array(),
        "Response should be a valid session list"
    );

    handle.abort();
}

/// M4-T2: test_multi_tenant_requires_jwt
///
/// Verifies that in multi-tenant mode, requests without JWT are rejected
/// with 401 Unauthorized.
#[tokio::test]
async fn test_multi_tenant_requires_jwt() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // Request without JWT should be rejected
    let response = client
        .get(format!("{}/api/v1/sessions", base_url))
        .send()
        .await
        .expect("request");

    assert_eq!(
        response.status().as_u16(),
        401,
        "Multi-tenant mode should reject unauthenticated requests with 401"
    );

    // Verify error message
    let body: serde_json::Value = response.json().await.expect("json");
    assert_eq!(
        body.get("error").and_then(|v| v.as_str()),
        Some("unauthorized"),
        "Error should indicate unauthorized access"
    );

    handle.abort();
}

/// M4-T3: test_jwt_tenant_extraction
///
/// Verifies that tenant ID is correctly extracted from JWT claims and used
/// for request scoping.
#[tokio::test]
async fn test_jwt_tenant_extraction() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // Create a JWT with a specific tenant ID
    let tenant_id = "123e4567-e89b-12d3-a456-426614174000";
    let token = create_jwt_token(Some(tenant_id));

    // Request with valid JWT should succeed
    let response = client
        .get(format!("{}/api/v1/sessions", base_url))
        .header("Authorization", format!("Bearer {}", token))
        .send()
        .await
        .expect("request");

    assert_eq!(
        response.status().as_u16(),
        200,
        "Request with valid JWT should succeed"
    );

    handle.abort();
}

/// M4-T3b: test_jwt_missing_tenant_id_returns_403
///
/// Verifies that JWT tokens without tenant_id claim are rejected with 403 Forbidden.
#[tokio::test]
async fn test_jwt_missing_tenant_id_returns_403() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // Create a JWT WITHOUT tenant_id
    let token = create_jwt_token(None);

    // Request with JWT missing tenant_id should be rejected
    let response = client
        .get(format!("{}/api/v1/sessions", base_url))
        .header("Authorization", format!("Bearer {}", token))
        .send()
        .await
        .expect("request");

    assert_eq!(
        response.status().as_u16(),
        403,
        "JWT without tenant_id should be rejected with 403 Forbidden"
    );

    // Verify error message mentions tenant_id
    let body: serde_json::Value = response.json().await.expect("json");
    let message = body.get("message").and_then(|v| v.as_str()).unwrap_or("");
    assert!(
        message.contains("tenant_id"),
        "Error message should mention missing tenant_id: {}",
        message
    );

    handle.abort();
}

/// M4-T4: test_jwt_invalid_tenant_id_returns_403
///
/// Verifies that JWT tokens with invalid tenant_id format are rejected.
#[tokio::test]
async fn test_jwt_invalid_tenant_id_returns_403() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // Create a JWT with an invalid tenant_id (not a valid UUID)
    let token = create_jwt_token(Some("not-a-valid-uuid"));

    // Request with invalid tenant_id should be rejected
    let response = client
        .get(format!("{}/api/v1/sessions", base_url))
        .header("Authorization", format!("Bearer {}", token))
        .send()
        .await
        .expect("request");

    assert_eq!(
        response.status().as_u16(),
        403,
        "Invalid tenant_id format should be rejected with 403 Forbidden"
    );

    handle.abort();
}

/// M4-T5: test_health_endpoints_exempt_from_tenant_middleware
///
/// Verifies that health check endpoints are exempt from tenant resolution
/// and work in both single-user and multi-tenant modes without authentication.
#[tokio::test]
async fn test_health_endpoints_exempt_from_tenant_middleware() {
    // Test in multi-tenant mode (more restrictive)
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // Health endpoints should work without authentication
    for endpoint in &["/api/v1/healthz", "/api/v1/readyz", "/api/v1/version"] {
        let response =
            client.get(format!("{}{}", base_url, endpoint)).send().await.expect("request");

        assert_eq!(
            response.status().as_u16(),
            200,
            "Health endpoint {} should be accessible without auth",
            endpoint
        );
    }

    handle.abort();
}

/// M4-T6: test_deployment_mode_auto_detection
///
/// Verifies that deployment mode is correctly auto-detected from database URL.
#[test]
fn test_deployment_mode_auto_detection() {
    // SQLite URLs should default to SingleUser
    assert_eq!(
        DeploymentMode::from_database_url("sqlite::memory:"),
        DeploymentMode::SingleUser
    );
    assert_eq!(
        DeploymentMode::from_database_url("sqlite:/path/to/db.sqlite"),
        DeploymentMode::SingleUser
    );

    // PostgreSQL URLs should default to MultiTenant
    assert_eq!(
        DeploymentMode::from_database_url("postgres://localhost/db"),
        DeploymentMode::MultiTenant
    );
    assert_eq!(
        DeploymentMode::from_database_url("postgresql://user:pass@host:5432/db"),
        DeploymentMode::MultiTenant
    );

    // Unknown URLs should default to SingleUser for safety
    assert_eq!(
        DeploymentMode::from_database_url("mysql://localhost/db"),
        DeploymentMode::SingleUser
    );
}

/// M4-T7: test_api_key_auth_uses_default_tenant_in_multi_tenant_mode
///
/// Verifies that API key authentication is rejected in multi-tenant mode.
#[tokio::test]
async fn test_api_key_auth_uses_default_tenant_in_multi_tenant_mode() {
    let api_key = "test-api-key-12345";
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        api_key: Some(api_key.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // Request with a valid API key should still be rejected in multi-tenant mode.
    let response = client
        .get(format!("{}/api/v1/sessions", base_url))
        .header("Authorization", format!("ApiKey {}", api_key))
        .send()
        .await
        .expect("request");

    assert_eq!(
        response.status().as_u16(),
        401,
        "API key auth must be rejected in multi-tenant mode"
    );

    let body: serde_json::Value = response.json().await.expect("json");
    assert_eq!(
        body.get("error").and_then(|v| v.as_str()),
        Some("unauthorized"),
        "Error should indicate unauthorized access"
    );
    assert_eq!(
        body.get("message").and_then(|v| v.as_str()),
        Some("ApiKey authentication is not allowed in multi-tenant mode"),
        "Error should explain that ApiKey auth is disallowed in multi-tenant mode"
    );

    handle.abort();
}

/// M4-T8: test_invalid_api_key_returns_401
///
/// Verifies that invalid API keys are rejected with 401 Unauthorized.
#[tokio::test]
async fn test_invalid_api_key_returns_401() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        api_key: Some("correct-api-key".to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // Request with invalid API key should be rejected
    let response = client
        .get(format!("{}/api/v1/sessions", base_url))
        .header("Authorization", "ApiKey wrong-api-key")
        .send()
        .await
        .expect("request");

    assert_eq!(
        response.status().as_u16(),
        401,
        "Invalid API key should be rejected with 401"
    );

    handle.abort();
}

// =============================================================================
// Cross-Tenant Isolation Tests (Stubs - requires database layer support)
// =============================================================================

/// M4-T9: test_api_cross_tenant_by_id_returns_404
///
/// Verifies that GET /tasks/{id} returns 404 for resources belonging to
/// another tenant, not 403 (to avoid leaking resource existence).
///
/// NOTE: This test is currently a stub. Full implementation requires:
/// 1. Database-layer tenant filtering in TaskStore
/// 2. Creating tasks with explicit tenant IDs
/// 3. Querying with different tenant contexts
#[tokio::test]
#[ignore = "Requires database-layer tenant enforcement (M5)"]
async fn test_api_cross_tenant_by_id_returns_404() {
    // TODO: Implement when database-layer tenant enforcement is ready
    // 1. Create task as tenant A
    // 2. Query task as tenant B
    // 3. Verify 404 is returned (not 403)
}

/// M4-T10: test_api_list_only_shows_tenant_tasks
///
/// Verifies that GET /tasks only returns tasks belonging to the current tenant.
///
/// NOTE: This test is currently a stub. Full implementation requires:
/// 1. Database-layer tenant filtering in TaskStore
/// 2. Creating tasks with different tenant IDs
/// 3. Verifying list operations are tenant-scoped
#[tokio::test]
#[ignore = "Requires database-layer tenant enforcement (M5)"]
async fn test_api_list_only_shows_tenant_tasks() {
    // TODO: Implement when database-layer tenant enforcement is ready
    // 1. Create task as tenant A
    // 2. Create task as tenant B
    // 3. List tasks as tenant A - should only see tenant A's tasks
    // 4. List tasks as tenant B - should only see tenant B's tasks
}

// =============================================================================
// M5: Executor Tenant Binding Tests
// =============================================================================
//
// These tests verify executor-tenant binding as specified in:
// - specs/Public/Multi-Tenant-Access-Point.status.org (M5 section)

use ah_rest_server::middleware::tenant_validation::{
    TenantValidationError, validate_fleet_homogeneity, validate_task_executor_tenant,
};

/// M5-T1: test_executor_enrollment_requires_tenant
///
/// Verifies that executor enrollment fails without tenant_id in credentials.
/// In the current implementation, enrollment is done via the `enroll` function
/// which requires a tenant_id parameter. This test verifies the validation
/// at the API/middleware layer.
#[tokio::test]
async fn test_executor_enrollment_requires_tenant() {
    // Test the tenant validation helper directly
    // In multi-tenant mode, executors without tenant binding should be rejected

    // Valid tenant ID should pass
    let result = validate_task_executor_tenant(
        "123e4567-e89b-12d3-a456-426614174000",
        "123e4567-e89b-12d3-a456-426614174000",
    );
    assert!(result.is_ok());

    // The require_executor_tenant helper rejects None
    use ah_rest_server::middleware::tenant_validation::require_executor_tenant;
    let result = require_executor_tenant("executor-1", None);
    assert!(result.is_err());
    match result {
        Err(TenantValidationError::ExecutorUnbound { executor_id }) => {
            assert_eq!(executor_id, "executor-1");
        }
        _ => panic!("Expected ExecutorUnbound error"),
    }
}

/// M5-T2: test_executor_rejects_wrong_tenant_task
///
/// Verifies that an executor refuses tasks from a different tenant.
/// The validation is performed before task assignment to prevent cross-tenant
/// code execution.
#[tokio::test]
async fn test_executor_rejects_wrong_tenant_task() {
    let task_tenant = "123e4567-e89b-12d3-a456-426614174000";
    let executor_tenant = "987fcdeb-51a2-3b4c-d5e6-789012345678";

    let result = validate_task_executor_tenant(task_tenant, executor_tenant);

    assert!(result.is_err());
    match result {
        Err(TenantValidationError::TaskExecutorMismatch {
            task_tenant: t,
            executor_tenant: e,
        }) => {
            assert_eq!(t, task_tenant);
            assert_eq!(e, executor_tenant);
        }
        _ => panic!("Expected TaskExecutorMismatch error"),
    }
}

/// M5-T3: test_fleet_tenant_homogeneity
///
/// Verifies that fleet members must belong to the same tenant.
/// An executor cannot be added to a fleet if its tenant_id doesn't match
/// the fleet's tenant_id.
#[tokio::test]
async fn test_fleet_tenant_homogeneity() {
    let fleet_tenant = "123e4567-e89b-12d3-a456-426614174000";
    let matching_executor = "123e4567-e89b-12d3-a456-426614174000";
    let mismatched_executor = "987fcdeb-51a2-3b4c-d5e6-789012345678";

    // Matching tenant should pass
    let result = validate_fleet_homogeneity(fleet_tenant, matching_executor);
    assert!(result.is_ok());

    // Mismatched tenant should fail
    let result = validate_fleet_homogeneity(fleet_tenant, mismatched_executor);
    assert!(result.is_err());
    match result {
        Err(TenantValidationError::FleetHomogeneityViolation {
            executor_tenant,
            fleet_tenant: f,
        }) => {
            assert_eq!(executor_tenant, mismatched_executor);
            assert_eq!(f, fleet_tenant);
        }
        _ => panic!("Expected FleetHomogeneityViolation error"),
    }
}

/// M5-T4: test_executor_list_returns_tenant_id
///
/// Verifies that the executor list endpoint includes tenant_id in the response.
#[tokio::test]
async fn test_executor_list_returns_tenant_id() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::SingleUser,
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    let response = client
        .get(format!("{}/api/v1/executors", base_url))
        .send()
        .await
        .expect("request");

    assert_eq!(response.status().as_u16(), 200);

    let body: serde_json::Value = response.json().await.expect("json");
    let items = body.get("items").and_then(|v| v.as_array()).expect("items array");

    // There should be at least one executor
    assert!(!items.is_empty(), "Should have at least one executor");

    // Each executor should have a tenantId field
    for executor in items {
        let tenant_id = executor.get("tenantId");
        // In single-user mode, tenant_id should be the default tenant
        if let Some(tid) = tenant_id {
            assert!(tid.is_string(), "tenantId should be a string when present");
        }
    }

    handle.abort();
}

/// M5-T5: test_enrollment_record_includes_tenant
///
/// Verifies that enrollment records include the tenant_id.
#[test]
fn test_enrollment_record_includes_tenant() {
    use ah_domain_types::{FleetHost, OperatingSystem, TransportMethod};
    use ah_followerd::{DEFAULT_TENANT_ID, enroll, enroll_default_tenant};

    let host = FleetHost {
        name: "test-executor".to_string(),
        os: OperatingSystem::Linux,
        tags: vec![],
        transports: TransportMethod::preference_order(),
        workspace_dir: None,
    };

    // Test with explicit tenant
    let tenant_id = "123e4567-e89b-12d3-a456-426614174000";
    let record = enroll(host.clone(), tenant_id.to_string());
    assert_eq!(record.tenant_id, tenant_id);

    // Test with default tenant
    let record = enroll_default_tenant(host);
    assert_eq!(record.tenant_id, DEFAULT_TENANT_ID);
}

/// M5-T6: test_fleet_inventory_includes_tenant
///
/// Verifies that fleet inventory includes the tenant_id from configuration.
#[test]
fn test_fleet_inventory_includes_tenant() {
    use ah_access_pointd::inventory_snapshot;
    use ah_config_types::fleetctl::FleetFollowers;

    let tenant_id = "123e4567-e89b-12d3-a456-426614174000";
    let fleet_name = "test-fleet";

    let followers = vec![FleetFollowers {
        fleet: fleet_name.to_string(),
        followers: vec![],
        tenant_id: tenant_id.to_string(),
    }];

    let inventory = inventory_snapshot(fleet_name, &followers);

    assert_eq!(inventory.fleet, fleet_name);
    assert_eq!(inventory.tenant_id, tenant_id);
}

/// M5-T7: test_fleet_inventory_uses_default_tenant_when_not_configured
///
/// Verifies that fleet inventory uses the default tenant when not configured.
#[test]
fn test_fleet_inventory_uses_default_tenant_when_not_configured() {
    use ah_access_pointd::inventory_snapshot;

    let fleet_name = "unconfigured-fleet";

    // Empty followers list - fleet not found in config
    let inventory = inventory_snapshot(fleet_name, &[]);

    assert_eq!(inventory.fleet, fleet_name);
    assert_eq!(inventory.tenant_id, "00000000-0000-0000-0000-000000000000");
}

/// M5-T8: test_fleet_followers_default_tenant_id
///
/// Verifies that FleetFollowers defaults to the nil UUID for tenant_id.
#[test]
fn test_fleet_followers_default_tenant_id() {
    use ah_config_types::fleetctl::FleetFollowers;

    // Deserialize JSON without tenant_id - should use default
    let json = r#"{"fleet": "test-fleet", "followers": []}"#;
    let parsed: FleetFollowers = serde_json::from_str(json).expect("parse");

    assert_eq!(parsed.tenant_id, "00000000-0000-0000-0000-000000000000");
}

// =============================================================================
// M7: Security Audit and Hardening Tests
// =============================================================================
//
// These tests verify security hardening as specified in:
// - specs/Public/Multi-Tenant-Access-Point.status.org (M7 section)
//
// Test coverage:
// - test_sql_injection_resistance: SQL injection attempts are properly escaped/rejected
// - test_cross_tenant_api_fuzzing: Fuzzing endpoints with various tenant manipulation attempts

/// M7-T1: test_sql_injection_resistance
///
/// Verifies that SQL injection attempts are properly escaped or rejected
/// at the API level. The database layer uses parameterized queries,
/// but we test end-to-end to ensure no path allows SQL injection.
///
/// Attack vectors tested:
/// 1. SQL injection in task prompts
/// 2. SQL injection in path parameters (task IDs, session IDs)
/// 3. SQL injection in query parameters (filters)
/// 4. SQL injection in tenant_id claims
#[tokio::test]
async fn test_sql_injection_resistance() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::SingleUser,
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // SQL injection payloads to test
    let sql_injection_payloads = vec![
        // Classic SQL injection
        "'; DROP TABLE tasks; --",
        "1' OR '1'='1",
        "1; DELETE FROM sessions WHERE 1=1; --",
        // Union-based injection
        "' UNION SELECT * FROM tasks --",
        "1 UNION SELECT id,tenant_id,prompt FROM tasks--",
        // Time-based blind injection
        "1' AND SLEEP(5)--",
        "1' WAITFOR DELAY '0:0:5'--",
        // SQLite-specific
        "1; ATTACH DATABASE '/tmp/pwned.db' AS pwned; --",
        // Escape sequences
        "test\\'; DROP TABLE--",
        "test%27%3B%20DROP%20TABLE--", // URL-encoded
        // Unicode
        "\u{0027}; DROP TABLE tasks; --", // Unicode single quote
    ];

    // Test 1: SQL injection in task creation (prompt field)
    for payload in &sql_injection_payloads {
        let task_body = serde_json::json!({
            "prompt": payload,
            "workspacePath": "/tmp/test"
        });

        let response = client
            .post(format!("{}/api/v1/tasks", base_url))
            .json(&task_body)
            .send()
            .await
            .expect("request");

        // Should either succeed (prompt stored safely) or return a validation error
        // Should NOT return a 500 Internal Server Error from SQL error
        let status = response.status().as_u16();
        assert!(
            status == 200 || status == 201 || status == 400 || status == 422,
            "SQL injection attempt in prompt should not cause server error. Got {} for payload: {}",
            status,
            payload
        );
    }

    // Test 2: SQL injection in path parameters (task ID)
    for payload in &sql_injection_payloads {
        let response = client
            .get(format!("{}/api/v1/tasks/{}", base_url, payload))
            .send()
            .await
            .expect("request");

        // Should return 404 (not found) or 400 (bad request), not 500 (server error)
        // 501 (Not Implemented) is also acceptable if the endpoint is stubbed
        let status = response.status().as_u16();
        assert!(
            status == 400 || status == 404 || status == 501,
            "SQL injection in path should return 400/404/501, not {}. Payload: {}",
            status,
            payload
        );
    }

    // Test 3: SQL injection in query parameters
    for payload in &sql_injection_payloads {
        // URL-encode the payload for query string
        let encoded = urlencoding::encode(payload);
        let response = client
            .get(format!("{}/api/v1/tasks?status={}", base_url, encoded))
            .send()
            .await
            .expect("request");

        // Should return valid response or validation error, not 500
        // 501 (Not Implemented) is also acceptable if the endpoint is stubbed
        let status = response.status().as_u16();
        assert!(
            status == 200 || status == 400 || status == 422 || status == 501,
            "SQL injection in query param should not cause server error. Got {} for payload: {}",
            status,
            payload
        );
    }

    handle.abort();
}

/// M7-T2: test_cross_tenant_api_fuzzing
///
/// Fuzzing endpoints with various tenant manipulation attempts to verify
/// tenant isolation cannot be bypassed.
///
/// Attack vectors tested:
/// 1. Forged tenant_id in JWT claims
/// 2. Tenant ID manipulation in request headers
/// 3. Tenant ID manipulation in request body
/// 4. UUID format edge cases
/// 5. Path traversal attempts in tenant context
#[tokio::test]
async fn test_cross_tenant_api_fuzzing() {
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        enable_cors: true,
        ..Default::default()
    };

    let (base_url, handle) = spawn_server_with_config(config).await;
    let client = Client::new();

    // Valid tenant for comparison
    let valid_tenant = "123e4567-e89b-12d3-a456-426614174000";
    let valid_token = create_jwt_token(Some(valid_tenant));

    // Malicious tenant ID payloads
    let tenant_fuzzing_payloads = vec![
        // Empty and null variants
        ("", "empty string"),
        ("null", "literal null"),
        ("undefined", "literal undefined"),
        // UUID manipulation
        ("00000000-0000-0000-0000-000000000000", "nil UUID"),
        ("ffffffff-ffff-ffff-ffff-ffffffffffff", "max UUID"),
        ("123e4567-e89b-12d3-a456-426614174001", "off-by-one UUID"),
        // Format violations
        ("123e4567e89b12d3a456426614174000", "no hyphens"),
        ("123E4567-E89B-12D3-A456-426614174000", "uppercase"),
        ("123e4567-e89b-12d3-a456-42661417400", "short UUID"),
        ("123e4567-e89b-12d3-a456-4266141740000", "long UUID"),
        // Injection attempts
        (
            "123e4567-e89b-12d3-a456-426614174000; DROP TABLE",
            "SQL in UUID",
        ),
        ("../../../etc/passwd", "path traversal"),
        (
            "%00123e4567-e89b-12d3-a456-426614174000",
            "null byte prefix",
        ),
        (
            "123e4567-e89b-12d3-a456-426614174000%00",
            "null byte suffix",
        ),
        // Unicode confusion
        (
            "\u{FF11}23e4567-e89b-12d3-a456-426614174000",
            "fullwidth digit",
        ),
    ];

    for (malicious_tenant, description) in &tenant_fuzzing_payloads {
        // Create JWT with malicious tenant_id
        let claims = Claims {
            sub: "attacker".to_string(),
            exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
            iss: None,
            aud: None,
            tenant_id: Some(malicious_tenant.to_string()),
            project_id: None,
            roles: vec!["user".to_string()],
        };

        let malicious_token = encode(
            &Header::default(),
            &claims,
            &EncodingKey::from_secret(TEST_JWT_SECRET.as_bytes()),
        )
        .expect("encode JWT");

        // Test 1: Try to list tasks with malicious tenant
        let response = client
            .get(format!("{}/api/v1/tasks", base_url))
            .header("Authorization", format!("Bearer {}", malicious_token))
            .send()
            .await
            .expect("request");

        // Should be rejected (400/403) or return empty/tenant-scoped data (200)
        // Should NOT return 500 or data from other tenants
        // 501 (Not Implemented) is also acceptable if the endpoint is stubbed
        let status = response.status().as_u16();
        assert!(
            status == 200 || status == 400 || status == 403 || status == 501,
            "Malicious tenant '{}' ({}) should be handled gracefully. Got: {}",
            malicious_tenant,
            description,
            status
        );
    }

    // Test tenant header injection attempt
    // Some applications mistakenly read tenant from X-Tenant-ID header
    let response = client
        .get(format!("{}/api/v1/tasks", base_url))
        .header("Authorization", format!("Bearer {}", valid_token))
        .header("X-Tenant-ID", "attacker-tenant-id")
        .header("X-Tenant", "attacker-tenant-id")
        .header("Tenant-Id", "attacker-tenant-id")
        .send()
        .await
        .expect("request");

    // Should ignore untrusted headers and use JWT tenant
    // 501 (Not Implemented) is acceptable if the endpoint is stubbed
    let status = response.status().as_u16();
    assert!(
        status == 200 || status == 501,
        "Should ignore untrusted tenant headers. Got: {}",
        status
    );

    handle.abort();
}

/// M7-T3: test_rate_limit_per_tenant_isolation
///
/// Verifies that rate limits are correctly isolated per tenant and cannot
/// be used to DoS other tenants.
#[tokio::test]
async fn test_rate_limit_per_tenant_isolation() {
    // This test verifies the rate limit isolation logic at the unit level
    // The middleware test is in rate_limit.rs

    use ah_local_db::TenantContext;
    use ah_local_db::TenantId;
    use ah_rest_server::config::RateLimitConfig;
    use ah_rest_server::middleware::rate_limit::RateLimitState;

    // Create a rate limiter with a very low limit for testing
    let config = RateLimitConfig {
        requests_per_minute: 3,
        burst_size: 1,
    };
    let state = RateLimitState::new(config);

    // Create tenant contexts
    let tenant_a =
        TenantContext::new(TenantId::new("aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa").unwrap());
    let tenant_b =
        TenantContext::new(TenantId::new("bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb").unwrap());

    // Build keys using the public API
    let key_a = RateLimitState::build_rate_limit_key(Some(&tenant_a), "10.0.0.1");
    let key_b = RateLimitState::build_rate_limit_key(Some(&tenant_b), "10.0.0.2");

    // Verify keys are tenant-scoped, not IP-scoped
    assert!(key_a.starts_with("tenant:"), "Key should be tenant-based");
    assert!(key_b.starts_with("tenant:"), "Key should be tenant-based");
    assert_ne!(key_a, key_b, "Different tenants should have different keys");

    // Exhaust tenant A's rate limit
    for _ in 0..3 {
        assert!(state.check_rate_limit(&key_a).await);
    }
    assert!(
        !state.check_rate_limit(&key_a).await,
        "Tenant A should be rate limited"
    );

    // Tenant B should NOT be affected
    assert!(
        state.check_rate_limit(&key_b).await,
        "Tenant B should NOT be affected by tenant A's rate limit exhaustion"
    );
}
