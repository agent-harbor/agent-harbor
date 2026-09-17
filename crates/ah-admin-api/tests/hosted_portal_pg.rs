// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mandatory real-PostgreSQL proof for the hosted admin and tenant portal.

use ah_admin_api::{
    AdminApiState, AdminAuthConfig, HostedApiKeyCredentialResolver, PortalAuthConfig,
    create_admin_router_with_auth, create_portal_router_with_auth,
};
use ah_local_db::{Database, PoolConfig};
use ah_migrate::{MigrationConfig, MigrationPhase, run_migration};
use ah_platform_api::schema::PgNames;
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::AnyPool;
use sqlx::any::AnyPoolOptions;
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

fn shared_public_names(suffix: &str) -> PgNames {
    PgNames {
        schema: "public".to_string(),
        sec_schema: format!("hosted_admin_sec_{suffix}"),
        crypto_schema: "ah_crypto".to_string(),
        crypto_executor: "ah_crypto_executor".to_string(),
        owner: format!("hosted_admin_owner_{suffix}"),
        request: format!("hosted_admin_request_{suffix}"),
        worker: format!("hosted_admin_worker_{suffix}"),
        maintenance: format!("hosted_admin_maint_{suffix}"),
    }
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

async fn seed_org(pool: &AnyPool, org_id: &str, slug: &str) {
    sqlx::query(
        "INSERT INTO orgs (id, name, slug, status, plan) \
         VALUES ($1::uuid, $2, $3, 'active', 'team')",
    )
    .bind(org_id)
    .bind(format!("Hosted {slug}"))
    .bind(slug)
    .execute(pool)
    .await
    .expect("seed organization through migration identity");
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
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let database_name = format!("ahadmin_{suffix}");
    let names = shared_public_names(&suffix);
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

    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        legacy_bridge_rollout: None,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("prepare product catalog and platform security layer");

    let owner = AnyPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .expect("connect migration identity for fixture seeding");
    let org_a = uuid::Uuid::new_v4().to_string();
    let org_b = uuid::Uuid::new_v4().to_string();
    seed_org(&owner, &org_a, "hosted-pg-org-a").await;
    seed_org(&owner, &org_b, "hosted-pg-org-b").await;

    let request_url =
        ah_platform_api::test_support::prepare_request_login(&owner, &url, &names).await;
    let maintenance_url =
        ah_platform_api::test_support::prepare_maintenance_login(&owner, &url, &names).await;
    let db = Database::connect_existing_postgres(&request_url, &PoolConfig::default())
        .await
        .expect("connect directly as the restricted request login");
    let local_error = match AdminApiState::new(db.clone()) {
        Ok(_) => panic!("local compatibility constructor accepted PostgreSQL"),
        Err(error) => error,
    };
    assert!(local_error.to_string().contains("requires a SQLite database"));
    let signer = ah_platform_api::test_support::org_context_signer_for_names(&names);
    let resolver = HostedApiKeyCredentialResolver::connect(&maintenance_url, names.clone())
        .await
        .expect("validate dedicated hosted credential resolver");
    let state = Arc::new(
        AdminApiState::for_database(db.clone(), signer, names.clone())
            .await
            .expect("validate restricted hosted Admin API state")
            .with_api_key_credential_resolver(resolver, &names)
            .await
            .expect("bind disjoint maintenance resolver to request state"),
    );
    let admin_router = create_admin_router_with_auth(
        state.clone(),
        AdminAuthConfig::new([ADMIN_TOKEN]).expect("admin auth config"),
    );

    let (list_status, list_body) = response(
        &admin_router,
        admin_request()
            .method("GET")
            .uri("/admin/tenants?limit=20")
            .body(Body::empty())
            .expect("list request"),
    )
    .await;
    assert_eq!(list_status, StatusCode::SERVICE_UNAVAILABLE, "{list_body}");
    let list_error: Value = serde_json::from_str(&list_body).expect("global-list JSON error");
    assert_eq!(list_error["error"], "operation_unavailable");

    let (create_status, create_body) = response(
        &admin_router,
        admin_request()
            .method("POST")
            .uri("/admin/tenants")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"name": "Forbidden hosted org", "slug": "forbidden-hosted-org"}).to_string(),
            ))
            .expect("global create request"),
    )
    .await;
    assert_eq!(
        create_status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{create_body}"
    );
    let forbidden_orgs: i64 =
        sqlx::query_scalar("SELECT count(*) FROM orgs WHERE slug = 'forbidden-hosted-org'")
            .fetch_one(&owner)
            .await
            .expect("verify unavailable global create made no row");
    assert_eq!(forbidden_orgs, 0);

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
    let (expired_key_id, expired_key) = mint_key(&admin_router, &org_a, "expired portal key").await;
    sqlx::query(
        "UPDATE api_keys SET expires_at = CURRENT_TIMESTAMP - interval '1 minute' WHERE id = $1",
    )
    .bind(&expired_key_id)
    .execute(&owner)
    .await
    .expect("expire one hosted API key");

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
        portal_request(SESSION_A)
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

    let key_tenant = json_success(
        &app,
        portal_request(&key_b)
            .method("GET")
            .uri("/portal/tenant")
            .body(Body::empty())
            .expect("org B key request"),
    )
    .await;
    assert_eq!(key_tenant["id"], org_b);
    let key_b_stamped: bool = sqlx::query_scalar(
        "SELECT last_used_at IS NOT NULL FROM api_keys WHERE id = $1 AND org_id = $2::uuid",
    )
    .bind(&key_b_id)
    .bind(&org_b)
    .fetch_one(&owner)
    .await
    .expect("inspect request-role API-key stamp");
    assert!(key_b_stamped);

    let mut wrong_key = key_a.clone();
    let replacement = if wrong_key.ends_with('0') { "1" } else { "0" };
    wrong_key.replace_range(wrong_key.len() - 1.., replacement);
    for rejected in [&wrong_key, &expired_key] {
        let (status, _) = response(
            &app,
            portal_request(rejected)
                .method("GET")
                .uri("/portal/tenant")
                .body(Body::empty())
                .expect("rejected API-key request"),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    sqlx::query("UPDATE api_keys SET revoked_at = CURRENT_TIMESTAMP WHERE id = $1")
        .bind(&key_b_id)
        .execute(&owner)
        .await
        .expect("revoke hosted API key");
    let (revoked_status, _) = response(
        &app,
        portal_request(&key_b)
            .method("GET")
            .uri("/portal/tenant")
            .body(Body::empty())
            .expect("revoked API-key request"),
    )
    .await;
    assert_eq!(revoked_status, StatusCode::UNAUTHORIZED);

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

    let ticket_org: String =
        sqlx::query_scalar("SELECT org_id::text FROM support_tickets WHERE id = $1")
            .bind(ticket["id"].as_str().expect("ticket id"))
            .fetch_one(&owner)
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

    drop(app);
    state.close().await;
    drop(state);
    db.pool().close().await;
    owner.close().await;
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
    sqlx::raw_sql(&format!(
        "DROP ROLE IF EXISTS {}, {}, {}, {}, {}",
        ah_platform_api::test_support::maintenance_login_name(&names),
        names.request,
        names.worker,
        names.maintenance,
        names.owner
    ))
    .execute(&admin)
    .await
    .expect("drop isolated platform roles");
    admin.close().await;
}
