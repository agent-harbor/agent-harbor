// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mandatory real-PostgreSQL proof for the hosted admin and tenant portal.

use ah_admin_api::{
    AdminApiState, AdminAuthConfig, PortalAuthConfig, create_admin_router_with_auth,
    create_portal_router_with_auth,
};
use ah_local_db::{Database, PoolConfig, migrate_postgres_to_current};
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use std::sync::Arc;
use tower::ServiceExt as _;

const ADMIN_TOKEN: &str = "hosted-pg-admin-token";
const SESSION_A: &str = "hosted-pg-session-a";
const SESSION_B: &str = "hosted-pg-session-b";

fn required_postgres_url() -> String {
    std::env::var("DATABASE_URL")
        .ok()
        .filter(|url| url.starts_with("postgres://") || url.starts_with("postgresql://"))
        .unwrap_or_else(|| {
            panic!(
                "DATABASE_URL must name the real ephemeral PostgreSQL used by the canonical \
                 hosted-admin target; refusing a skipped or SQLite-only pass"
            )
        })
}

fn database_url(admin_url: &str, database: &str) -> String {
    let mut url = url::Url::parse(admin_url).expect("valid PostgreSQL admin URL");
    url.set_path(&format!("/{database}"));
    url.set_query(None);
    url.to_string()
}

fn unique_database() -> String {
    format!("ahadmin_{}", uuid::Uuid::new_v4().simple())
}

fn admin_request() -> axum::http::request::Builder {
    Request::builder().header("authorization", format!("Bearer {ADMIN_TOKEN}"))
}

fn portal_request(token: &str) -> axum::http::request::Builder {
    Request::builder().header("authorization", format!("Bearer {token}"))
}

async fn response(app: &Router, request: Request<Body>) -> (StatusCode, String) {
    let response = app.clone().oneshot(request).await.expect("router response");
    let status = response.status();
    let body = response.into_body().collect().await.expect("response body").to_bytes();
    (status, String::from_utf8_lossy(&body).to_string())
}

async fn json_success(app: &Router, request: Request<Body>) -> Value {
    let (status, body) = response(app, request).await;
    assert!(
        status.is_success(),
        "expected success, got {status}: {body}"
    );
    serde_json::from_str(&body).expect("JSON response")
}

async fn create_org(app: &Router, slug: &str) -> Value {
    json_success(
        app,
        admin_request()
            .method("POST")
            .uri("/admin/tenants")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "name": format!("Hosted {slug}"),
                    "slug": slug,
                    "settings": {"source": "real-postgres"}
                })
                .to_string(),
            ))
            .expect("create-org request"),
    )
    .await
}

async fn mint_key(app: &Router, org_id: &str, description: &str) -> (String, String) {
    let created = json_success(
        app,
        admin_request()
            .method("POST")
            .uri(format!("/admin/tenants/{org_id}/api-keys"))
            .header("content-type", "application/json")
            .body(Body::from(json!({"description": description}).to_string()))
            .expect("create-key request"),
    )
    .await;
    (
        created["id"].as_str().expect("key id").to_string(),
        created["key"].as_str().expect("one-time key").to_string(),
    )
}

#[tokio::test]
async fn hosted_admin_portal_lifecycle_is_postgres_native_and_cross_org_closed() {
    let admin_url = required_postgres_url();
    let database_name = unique_database();
    let admin = PgPoolOptions::new()
        .max_connections(2)
        .connect(&admin_url)
        .await
        .expect("connect PostgreSQL admin database");
    sqlx::raw_sql(&format!("CREATE DATABASE {database_name}"))
        .execute(&admin)
        .await
        .expect("create isolated hosted-admin database");
    let url = database_url(&admin_url, &database_name);

    let migration_pool = PgPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .expect("connect product migration pool");
    migrate_postgres_to_current(&migration_pool)
        .await
        .expect("apply current PostgreSQL product manifest");
    migration_pool.close().await;

    let db = Database::connect_existing_postgres(&url, &PoolConfig::default())
        .await
        .expect("connect DDL-free hosted admin AnyPool");
    let state = Arc::new(AdminApiState::new(db.clone()));
    let admin_router = create_admin_router_with_auth(
        state.clone(),
        AdminAuthConfig::new([ADMIN_TOKEN]).expect("admin auth config"),
    );

    let org_a = create_org(&admin_router, "hosted-pg-org-a").await;
    let org_b = create_org(&admin_router, "hosted-pg-org-b").await;
    let org_a = org_a["id"].as_str().expect("org A id").to_string();
    let org_b = org_b["id"].as_str().expect("org B id").to_string();

    let list = json_success(
        &admin_router,
        admin_request()
            .method("GET")
            .uri("/admin/tenants?limit=20")
            .body(Body::empty())
            .expect("list request"),
    )
    .await;
    let ids = list["tenants"]
        .as_array()
        .expect("tenant list")
        .iter()
        .filter_map(|tenant| tenant["id"].as_str())
        .collect::<Vec<_>>();
    assert!(ids.contains(&org_a.as_str()) && ids.contains(&org_b.as_str()));

    let detail = json_success(
        &admin_router,
        admin_request()
            .method("GET")
            .uri(format!("/admin/tenants/{org_a}"))
            .body(Body::empty())
            .expect("detail request"),
    )
    .await;
    assert_eq!(detail["id"], org_a);

    let updated = json_success(
        &admin_router,
        admin_request()
            .method("PUT")
            .uri(format!("/admin/tenants/{org_a}"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "name": "Hosted PostgreSQL Org A",
                    "settings": {"updated": true}
                })
                .to_string(),
            ))
            .expect("update request"),
    )
    .await;
    assert_eq!(updated["name"], "Hosted PostgreSQL Org A");
    assert_eq!(updated["settings"]["updated"], true);

    let quotas = json_success(
        &admin_router,
        admin_request()
            .method("PUT")
            .uri(format!("/admin/tenants/{org_a}/quotas"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "max_requests_per_day": 123,
                    "max_storage_bytes": 456789,
                    "max_concurrent_sessions": 7,
                    "max_executors": 8
                })
                .to_string(),
            ))
            .expect("quota update request"),
    )
    .await;
    assert_eq!(quotas["max_requests_per_day"], 123);

    let usage = json_success(
        &admin_router,
        admin_request()
            .method("GET")
            .uri(format!("/admin/tenants/{org_a}/usage"))
            .body(Body::empty())
            .expect("usage request"),
    )
    .await;
    assert_eq!(usage["org_id"], org_a);

    let (key_a_id, key_a) = mint_key(&admin_router, &org_a, "org A portal key").await;
    let (key_b_id, key_b) = mint_key(&admin_router, &org_b, "org B portal key").await;

    let portal_auth = PortalAuthConfig::new([
        (SESSION_A.to_string(), org_a.clone()),
        (SESSION_B.to_string(), org_b.clone()),
    ])
    .expect("portal session auth")
    .with_api_keys();
    let portal_router = create_portal_router_with_auth(state.clone(), portal_auth);
    let app = admin_router.merge(portal_router);

    let own_tenant = json_success(
        &app,
        portal_request(&key_a)
            .method("GET")
            .uri("/portal/tenant")
            .body(Body::empty())
            .expect("portal tenant request"),
    )
    .await;
    assert_eq!(own_tenant["id"], org_a);

    let own_keys = json_success(
        &app,
        portal_request(SESSION_A)
            .method("GET")
            .uri("/portal/api-keys")
            .body(Body::empty())
            .expect("portal key-list request"),
    )
    .await;
    let own_key_ids = own_keys["keys"]
        .as_array()
        .expect("portal key list")
        .iter()
        .filter_map(|key| key["id"].as_str())
        .collect::<Vec<_>>();
    assert!(own_key_ids.contains(&key_a_id.as_str()));
    assert!(!own_key_ids.contains(&key_b_id.as_str()));

    let (status, _) = response(
        &app,
        portal_request(SESSION_A)
            .method("DELETE")
            .uri(format!("/portal/api-keys/{key_b_id}"))
            .body(Body::empty())
            .expect("cross-org revoke request"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let org_b_through_key = json_success(
        &app,
        portal_request(&key_b)
            .method("GET")
            .uri("/portal/tenant")
            .body(Body::empty())
            .expect("org B key request"),
    )
    .await;
    assert_eq!(org_b_through_key["id"], org_b);

    let portal_quotas = json_success(
        &app,
        portal_request(SESSION_A)
            .method("GET")
            .uri("/portal/quotas")
            .body(Body::empty())
            .expect("portal quotas request"),
    )
    .await;
    assert_eq!(portal_quotas["max_executors"], 8);
    let _portal_usage = json_success(
        &app,
        portal_request(SESSION_A)
            .method("GET")
            .uri("/portal/usage")
            .body(Body::empty())
            .expect("portal usage request"),
    )
    .await;

    let ticket = json_success(
        &app,
        portal_request(SESSION_A)
            .method("POST")
            .uri("/portal/support/tickets")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "subject": "Hosted PostgreSQL support proof",
                    "description": "The WebUI portal persists this ticket through AnyPool.",
                    "priority": "medium",
                    "category": "technical"
                })
                .to_string(),
            ))
            .expect("support ticket request"),
    )
    .await;
    assert!(ticket["ticket_number"].as_str().is_some_and(|number| number.starts_with("AH-")));

    let inspect = PgPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .expect("connect PostgreSQL evidence pool");
    let ticket_org: String =
        sqlx::query_scalar("SELECT org_id::text FROM support_tickets WHERE id = $1")
            .bind(ticket["id"].as_str().expect("ticket id"))
            .fetch_one(&inspect)
            .await
            .expect("inspect stored support ticket");
    assert_eq!(ticket_org, org_a);

    let audit = json_success(
        &app,
        admin_request()
            .method("GET")
            .uri(format!(
                "/admin/audit-logs?org_id={org_a}&limit=100&offset=0"
            ))
            .body(Body::empty())
            .expect("audit request"),
    )
    .await;
    assert!(audit["entries"].as_array().is_some_and(|entries| !entries.is_empty()));

    inspect.close().await;
    drop(app);
    drop(state);
    db.pool().close().await;
    sqlx::query(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
         WHERE datname = $1 AND pid <> pg_backend_pid()",
    )
    .bind(&database_name)
    .execute(&admin)
    .await
    .expect("terminate hosted-admin database sessions");
    sqlx::raw_sql(&format!("DROP DATABASE {database_name}"))
        .execute(&admin)
        .await
        .expect("drop isolated hosted-admin database");
    admin.close().await;
}
