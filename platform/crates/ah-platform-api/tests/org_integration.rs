// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the platform organization endpoints.

use ah_auth::{JwtConfig, RateLimiter};
use ah_platform_api::PlatformApiState;
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use sqlx::{
    AnyPool,
    any::install_default_drivers,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};
use std::str::FromStr;
use std::sync::{Arc, Mutex, Once};
use tower::ServiceExt;

static INSTALL: Once = Once::new();

fn ensure_drivers() {
    INSTALL.call_once(|| {
        install_default_drivers();
    });
}

/// Set up an in-memory SQLite database with the schema required by the
/// org handlers (tenants, users, invitations, org_members tables).
async fn setup_db(db_name: &str) -> AnyPool {
    ensure_drivers();

    let shared_url = format!("sqlite:file:{}?mode=memory&cache=shared", db_name);
    let sqlite_opts = SqliteConnectOptions::from_str(&shared_url).unwrap().create_if_missing(true);

    let sqlite_pool = SqlitePoolOptions::new()
        .min_connections(1)
        .max_connections(2)
        .connect_with(sqlite_opts)
        .await
        .expect("sqlite connect");

    // Create schema
    sqlx::query(
        r#"
        CREATE TABLE IF NOT EXISTS tenants (
            id TEXT PRIMARY KEY,
            name TEXT NOT NULL,
            slug TEXT NOT NULL UNIQUE,
            status TEXT NOT NULL DEFAULT 'active',
            settings TEXT,
            created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
            updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
        )
        "#,
    )
    .execute(&sqlite_pool)
    .await
    .unwrap();

    sqlx::query(
        r#"
        CREATE TABLE IF NOT EXISTS users (
            id TEXT PRIMARY KEY,
            email TEXT NOT NULL UNIQUE,
            email_verified INTEGER NOT NULL DEFAULT 0,
            password_hash TEXT,
            name TEXT,
            avatar_url TEXT,
            oauth_provider TEXT,
            oauth_provider_id TEXT,
            created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
            updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
        )
        "#,
    )
    .execute(&sqlite_pool)
    .await
    .unwrap();

    sqlx::query(
        r#"
        CREATE TABLE IF NOT EXISTS invitations (
            id TEXT PRIMARY KEY,
            org_id TEXT NOT NULL,
            email TEXT NOT NULL,
            role TEXT NOT NULL DEFAULT 'member',
            token TEXT NOT NULL UNIQUE,
            invited_by TEXT,
            expires_at TEXT NOT NULL,
            accepted_at TEXT,
            created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
        )
        "#,
    )
    .execute(&sqlite_pool)
    .await
    .unwrap();

    sqlx::query(
        r#"
        CREATE TABLE IF NOT EXISTS org_members (
            id TEXT PRIMARY KEY,
            org_id TEXT NOT NULL,
            user_id TEXT NOT NULL,
            role TEXT NOT NULL DEFAULT 'member',
            created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
        )
        "#,
    )
    .execute(&sqlite_pool)
    .await
    .unwrap();

    // Now open AnyPool connected to the same shared-memory DB
    let any_pool = sqlx::any::AnyPoolOptions::new()
        .max_connections(2)
        .connect(&shared_url)
        .await
        .expect("any pool connect");

    // Keep sqlite_pool alive (it holds the shared memory database)
    std::mem::forget(sqlite_pool);

    any_pool
}

fn jwt_config() -> JwtConfig {
    JwtConfig {
        secret: "org-integration-test-secret-long-enough-for-hmac-256".to_string(),
        access_token_ttl_secs: 900,
        refresh_token_ttl_secs: 604_800,
    }
}

fn make_state(pool: AnyPool) -> PlatformApiState {
    PlatformApiState {
        pool,
        jwt_config: jwt_config(),
        rate_limiter: Arc::new(Mutex::new(RateLimiter::new())),
    }
}

fn app(state: PlatformApiState) -> Router {
    ah_platform_api::platform_router().with_state(state)
}

async fn body_json(body: Body) -> serde_json::Value {
    let bytes = body.collect().await.unwrap().to_bytes();
    serde_json::from_slice(&bytes).unwrap()
}

// ============================================================================
// Tests
// ============================================================================

#[tokio::test]
async fn test_create_org() {
    let pool = setup_db("org_create_test").await;
    let state = make_state(pool.clone());
    let app = app(state);

    let req = Request::builder()
        .method("POST")
        .uri("/api/v1/orgs")
        .header("content-type", "application/json")
        .body(Body::from(
            r#"{"name":"Acme Corp","slug":"acme-corp","plan":"team"}"#,
        ))
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);

    let json = body_json(resp.into_body()).await;
    assert!(json["id"].is_string());
    assert_eq!(json["name"], "Acme Corp");
    assert_eq!(json["slug"], "acme-corp");
    assert_eq!(json["plan"], "team");
    assert!(json["createdAt"].is_string());

    // Verify tenant row exists in DB
    let tenant_row = sqlx::query("SELECT name, slug, settings FROM tenants WHERE slug = $1")
        .bind("acme-corp")
        .fetch_one(&pool)
        .await
        .unwrap();

    let name: String = sqlx::Row::get(&tenant_row, "name");
    assert_eq!(name, "Acme Corp");

    let slug: String = sqlx::Row::get(&tenant_row, "slug");
    assert_eq!(slug, "acme-corp");

    // Verify org_members row with admin role
    let org_id = json["id"].as_str().unwrap();
    let member_row = sqlx::query("SELECT role FROM org_members WHERE org_id = $1")
        .bind(org_id)
        .fetch_one(&pool)
        .await
        .unwrap();

    let role: String = sqlx::Row::get(&member_row, "role");
    assert_eq!(role, "admin");
}

#[tokio::test]
async fn test_create_org_duplicate_slug() {
    let pool = setup_db("org_dup_slug_test").await;
    let state = make_state(pool.clone());

    // First org
    let app1 = app(state.clone());
    let req1 = Request::builder()
        .method("POST")
        .uri("/api/v1/orgs")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"name":"Acme Corp","slug":"acme-corp"}"#))
        .unwrap();
    let resp1 = app1.oneshot(req1).await.unwrap();
    assert_eq!(resp1.status(), StatusCode::CREATED);

    // Second org with same slug
    let app2 = app(state);
    let req2 = Request::builder()
        .method("POST")
        .uri("/api/v1/orgs")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"name":"Another Acme","slug":"acme-corp"}"#))
        .unwrap();
    let resp2 = app2.oneshot(req2).await.unwrap();
    assert_eq!(resp2.status(), StatusCode::CONFLICT);
}

#[tokio::test]
async fn test_create_org_invalid_slug() {
    let pool = setup_db("org_invalid_slug_test").await;
    let state = make_state(pool.clone());
    let app = app(state);

    let req = Request::builder()
        .method("POST")
        .uri("/api/v1/orgs")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"name":"Test","slug":"A"}"#))
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn test_create_org_empty_name() {
    let pool = setup_db("org_empty_name_test").await;
    let state = make_state(pool.clone());
    let app = app(state);

    let req = Request::builder()
        .method("POST")
        .uri("/api/v1/orgs")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"name":"","slug":"test-org"}"#))
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
}
