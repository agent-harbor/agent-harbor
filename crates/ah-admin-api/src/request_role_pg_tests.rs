// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mandatory production-constructor and real-router proof for hosted Admin API
//! and WebUI portal authority.
//!
//! The test logs in as the platform's restricted request role, passes the exact
//! in-memory signer to [`AdminApiState::for_database`], and drives the same Axum
//! handlers the hosted binary mounts. It proves tenant, quota, usage, API-key,
//! support, and audit SQL stays inside signed organization transactions. Raw,
//! unsigned, forged, and cross-org access all fail closed. Cross-org admin
//! operations remain explicitly unavailable until a separately typed global
//! maintenance/write authority is provisioned.

use crate::{
    AdminApiError, AdminApiState, AdminAuthConfig, PortalAuthConfig,
    audit::insert_audit_event_on,
    create_admin_router_with_auth, create_portal_router_with_auth,
    portal::{
        models::{CreateSupportTicketRequest, SupportTicketCategory, SupportTicketPriority},
        support::persist_support_ticket_on_with_candidates,
    },
};
use ah_local_db::{AuditEventType, CreateAuditEventParams, Database, FsOperation, PoolConfig};
use ah_migrate::{MigrationConfig, MigrationPhase, run_migration};
use ah_platform_api::schema::PgNames;
use ah_platform_api::security::OrgContextSigner;
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::any::AnyPoolOptions;
use sqlx::postgres::PgPoolOptions;
use sqlx::{AnyPool, Row};
use std::{
    fs::{File, metadata},
    io::Write,
    path::PathBuf,
    sync::Arc,
};
use tower::ServiceExt as _;

const ADMIN_TOKEN: &str = "request-role-admin-token";
const SESSION_A: &str = "request-role-session-a";
const SESSION_B: &str = "request-role-session-b";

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

    fn record(&mut self, message: &str) {
        writeln!(self.file, "{message}").expect("write test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            if let Ok(meta) = metadata(&self.path) {
                tracing::info!(
                    "test log available at {} ({} bytes)",
                    self.path.display(),
                    meta.len()
                );
            } else {
                tracing::info!("test log available at {}", self.path.display());
            }
        }
    }
}

fn required_postgres_url() -> String {
    std::env::var("DATABASE_URL")
        .ok()
        .filter(|url| url.starts_with("postgres://") || url.starts_with("postgresql://"))
        .unwrap_or_else(|| {
            panic!(
                "DATABASE_URL must name the real ephemeral PostgreSQL used by the canonical \
                 hosted-admin target; refusing a skipped request-role proof"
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
        sec_schema: format!("admin_sec_{suffix}"),
        crypto_schema: "ah_crypto".to_string(),
        crypto_executor: "ah_crypto_executor".to_string(),
        owner: format!("admin_owner_{suffix}"),
        request: format!("admin_request_{suffix}"),
        worker: format!("admin_worker_{suffix}"),
        maintenance: format!("admin_maint_{suffix}"),
    }
}

async fn seed_org(pool: &AnyPool, org_id: &str, slug: &str) {
    sqlx::query(
        "INSERT INTO orgs (id, name, slug, status, plan) \
         VALUES ($1::uuid, $2, $3, 'active', 'team')",
    )
    .bind(org_id)
    .bind(format!("Request role {slug}"))
    .bind(slug)
    .execute(pool)
    .await
    .expect("seed organization through migration identity");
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

async fn json_error(app: &Router, request: Request<Body>, expected: StatusCode) -> Value {
    let (status, body) = response(app, request).await;
    assert_eq!(status, expected, "unexpected error response: {body}");
    serde_json::from_str(&body).expect("JSON error response")
}

async fn mint_admin_key(app: &Router, org_id: &str, description: &str) -> (String, String) {
    let created = json_success(
        app,
        admin_request()
            .method("POST")
            .uri(format!("/admin/tenants/{org_id}/api-keys"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "description": description }).to_string(),
            ))
            .expect("create API key request"),
    )
    .await;
    (
        created["id"].as_str().expect("key id").to_string(),
        created["key"].as_str().expect("one-time key").to_string(),
    )
}

#[tokio::test]
async fn registered_admin_tables_use_signed_request_role_transactions() {
    sqlx::any::install_default_drivers();
    let mut log = TestLog::new("registered_admin_tables_use_signed_request_role_transactions");
    let admin_url = required_postgres_url();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let database_name = format!("ahadmin_request_{suffix}");
    let url = database_url(&admin_url, &database_name);
    let names = shared_public_names(&suffix);

    let cluster_admin = PgPoolOptions::new()
        .max_connections(2)
        .connect(&admin_url)
        .await
        .expect("connect PostgreSQL cluster admin");
    sqlx::raw_sql(&format!("CREATE DATABASE {database_name}"))
        .execute(&cluster_admin)
        .await
        .expect("create isolated request-role database");

    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
        phase: MigrationPhase::FullCurrent,
        legacy_bridge_rollout: None,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("prepare product catalog and exact platform security layer");

    let owner = AnyPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .expect("connect migration identity for test seeding");
    let org_a = uuid::Uuid::new_v4().to_string();
    let org_b = uuid::Uuid::new_v4().to_string();
    let org_c = uuid::Uuid::new_v4().to_string();
    seed_org(&owner, &org_a, &format!("request-a-{suffix}")).await;
    seed_org(&owner, &org_b, &format!("request-b-{suffix}")).await;
    seed_org(&owner, &org_c, &format!("request-c-{suffix}")).await;

    let request_url =
        ah_platform_api::test_support::prepare_request_login(&owner, &url, &names).await;
    let signer = ah_platform_api::test_support::org_context_signer_for_names(&names);
    let request_db = Database::connect_existing_postgres(&request_url, &PoolConfig::default())
        .await
        .expect("connect as prepared request login");

    let identity = sqlx::query("SELECT session_user::text, current_user::text")
        .fetch_one(request_db.pool())
        .await
        .expect("read serving identity");
    let session_user: String = identity.get(0);
    let current_user: String = identity.get(1);
    assert_eq!(session_user, names.request);
    assert_eq!(current_user, names.request);
    assert_ne!(session_user, names.owner);
    let role = sqlx::query(
        "SELECT rolsuper, rolbypassrls, rolcreaterole FROM pg_roles WHERE rolname = $1",
    )
    .bind(&names.request)
    .fetch_one(&cluster_admin)
    .await
    .expect("inspect serving-role flags");
    assert!(!role.get::<bool, _>("rolsuper"));
    assert!(!role.get::<bool, _>("rolbypassrls"));
    assert!(!role.get::<bool, _>("rolcreaterole"));
    log.record(
        "session_user and current_user are the non-owner, non-superuser, non-bypass, non-createrole request role",
    );

    let local = Database::open_in_memory().await.expect("open local compatibility database");
    assert!(matches!(
        AdminApiState::for_database(local, signer.clone(), names.clone()).await,
        Err(AdminApiError::Configuration(_))
    ));
    log.record("the production constructor refuses SQLite; local mode remains explicit");

    let privileged_db = Database::connect_existing_postgres(&url, &PoolConfig::default())
        .await
        .expect("connect a migration-capable identity for constructor rejection");
    let privileged_error =
        match AdminApiState::for_database(privileged_db.clone(), signer.clone(), names.clone())
            .await
        {
            Ok(_) => panic!("production state accepted a migration-capable PostgreSQL identity"),
            Err(error) => error,
        };
    assert!(
        matches!(&privileged_error, AdminApiError::Configuration(message)
            if message.contains("expected") && message.contains(&names.request)),
        "wrong constructor rejection: {privileged_error}"
    );
    privileged_db.pool().close().await;

    sqlx::query("ALTER TABLE audit_events DISABLE ROW LEVEL SECURITY")
        .execute(&owner)
        .await
        .expect("disable one hosted policy for negative startup proof");
    let catalog_error = match AdminApiState::for_database(
        request_db.clone(),
        signer.clone(),
        names.clone(),
    )
    .await
    {
        Ok(_) => panic!("production state accepted a catalog with audit RLS disabled"),
        Err(error) => error,
    };
    assert!(
        matches!(&catalog_error, AdminApiError::Configuration(message)
            if message.contains("audit_events")
                && message.contains("ROW LEVEL SECURITY")),
        "wrong catalog rejection: {catalog_error}"
    );
    sqlx::query("ALTER TABLE audit_events ENABLE ROW LEVEL SECURITY")
        .execute(&owner)
        .await
        .expect("restore hosted audit RLS after negative startup proof");

    let wrong_signer = OrgContextSigner::new(&[0x5a; 32])
        .expect("construct wrong signer")
        .with_security_schema(&names.sec_schema)
        .expect("configure correct security schema for wrong signer");
    let wrong_signer_error =
        match AdminApiState::for_database(request_db.clone(), wrong_signer, names.clone()).await {
            Ok(_) => panic!("production state accepted the wrong organization-context signer"),
            Err(error) => error,
        };
    assert!(
        matches!(&wrong_signer_error, AdminApiError::Configuration(message)
            if message.contains("does not match the prepared database verifier")),
        "wrong signer rejection: {wrong_signer_error}"
    );

    let state = Arc::new(
        AdminApiState::for_database(request_db.clone(), signer.clone(), names.clone())
            .await
            .expect("production state validates the direct request role, catalog, and signer"),
    );
    log.record(
        "production construction rejected SQLite, migration authority, catalog drift, and a wrong signer before router creation",
    );

    let mut unsigned = request_db.pool().begin().await.expect("begin unsigned request tx");
    let error = sqlx::query(
        "INSERT INTO audit_events \
         (org_id, timestamp, event_type, path, operation, pid, allowed) \
         VALUES ($1::uuid, 1, 'unsigned', '/', 'read', 1, true)",
    )
    .bind(&org_a)
    .execute(unsigned.as_mut())
    .await
    .expect_err("unsigned request role must not append an audit event");
    assert_eq!(
        error.as_database_error().and_then(|error| error.code()).as_deref(),
        Some("42501")
    );
    unsigned.rollback().await.expect("roll back unsigned request tx");

    let mut forged = request_db.pool().begin().await.expect("begin forged request tx");
    sqlx::query("SELECT set_config('ah.org_id', $1, true)")
        .bind(&org_a)
        .execute(forged.as_mut())
        .await
        .expect("set raw org GUC");
    sqlx::query("SELECT set_config('ah.org_context_mac', $1, true)")
        .bind("00".repeat(32))
        .execute(forged.as_mut())
        .await
        .expect("set forged MAC GUC");
    let error = sqlx::query(
        "INSERT INTO audit_events \
         (org_id, timestamp, event_type, path, operation, pid, allowed) \
         VALUES ($1::uuid, 2, 'forged', '/', 'read', 2, true)",
    );
    let error = error
        .bind(&org_a)
        .execute(forged.as_mut())
        .await
        .expect_err("raw GUC and forged MAC must not append an audit event");
    assert_eq!(
        error.as_database_error().and_then(|error| error.code()).as_deref(),
        Some("42501")
    );
    forged.rollback().await.expect("roll back forged request tx");
    log.record("unsigned and raw-GUC request-role audit writes were rejected by RLS");

    let admin_router = create_admin_router_with_auth(
        state.clone(),
        AdminAuthConfig::new([ADMIN_TOKEN]).expect("admin auth config"),
    );
    let portal_auth = PortalAuthConfig::new([
        (SESSION_A.to_string(), org_a.clone()),
        (SESSION_B.to_string(), org_b.clone()),
    ])
    .expect("portal session config")
    .with_api_keys();
    let app = admin_router.merge(create_portal_router_with_auth(state.clone(), portal_auth));

    // Force the audit half of a real handler to fail after its root-org update.
    // The response and owner-side postcondition prove the mutation and audit
    // share one transaction; a commit-before-audit implementation would leave
    // the new name behind.
    sqlx::raw_sql(&format!(
        "REVOKE INSERT ON audit_events FROM {}",
        names.request
    ))
    .execute(&owner)
    .await
    .expect("revoke audit INSERT for atomic rollback proof");
    let rollback_error = json_error(
        &app,
        admin_request()
            .method("PUT")
            .uri(format!("/admin/tenants/{org_a}"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "name": "Must roll back with audit failure" }).to_string(),
            ))
            .expect("atomic rollback tenant update request"),
        StatusCode::INTERNAL_SERVER_ERROR,
    )
    .await;
    assert_eq!(rollback_error["error"], "database_error");
    let unchanged_name: String = sqlx::query_scalar("SELECT name FROM orgs WHERE id = $1::uuid")
        .bind(&org_a)
        .fetch_one(&owner)
        .await
        .expect("read root-org state after forced audit failure");
    assert_eq!(unchanged_name, format!("Request role request-a-{suffix}"));
    sqlx::raw_sql(&format!(
        "GRANT INSERT ON audit_events TO {}",
        names.request
    ))
    .execute(&owner)
    .await
    .expect("restore audit INSERT after atomic rollback proof");
    log.record("a real tenant update rolled back when its same-transaction audit append failed");

    let detail = json_success(
        &app,
        admin_request()
            .method("GET")
            .uri(format!("/admin/tenants/{org_a}"))
            .body(Body::empty())
            .expect("admin tenant detail request"),
    )
    .await;
    assert_eq!(detail["id"], org_a);
    let updated = json_success(
        &app,
        admin_request()
            .method("PUT")
            .uri(format!("/admin/tenants/{org_a}"))
            .header("content-type", "application/json")
            .body(Body::from(json!({ "name": "Signed org A" }).to_string()))
            .expect("admin tenant update request"),
    )
    .await;
    assert_eq!(updated["name"], "Signed org A");

    let (delete_status, delete_body) = response(
        &app,
        admin_request()
            .method("DELETE")
            .uri(format!("/admin/tenants/{org_c}"))
            .body(Body::empty())
            .expect("admin tenant delete request"),
    )
    .await;
    assert_eq!(delete_status, StatusCode::NO_CONTENT, "{delete_body}");
    assert!(
        delete_body.is_empty(),
        "204 response carried a body: {delete_body}"
    );
    let deleted_status: String = sqlx::query_scalar("SELECT status FROM orgs WHERE id = $1::uuid")
        .bind(&org_c)
        .fetch_one(&owner)
        .await
        .expect("read deleted root-org status");
    assert_eq!(deleted_status, "deleted");
    let delete_audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events \
         WHERE org_id = $1::uuid AND operation = 'delete_tenant'",
    )
    .bind(&org_c)
    .fetch_one(&owner)
    .await
    .expect("read delete audit postcondition");
    assert_eq!(delete_audits, 1);

    let quotas = json_success(
        &app,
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
            .expect("admin quota update request"),
    )
    .await;
    assert_eq!(quotas["max_requests_per_day"], 123);
    let read_quotas = json_success(
        &app,
        admin_request()
            .method("GET")
            .uri(format!("/admin/tenants/{org_a}/quotas"))
            .body(Body::empty())
            .expect("admin quota read request"),
    )
    .await;
    assert_eq!(read_quotas["max_executors"], 8);
    let usage = json_success(
        &app,
        admin_request()
            .method("GET")
            .uri(format!("/admin/tenants/{org_a}/usage"))
            .body(Body::empty())
            .expect("admin usage request"),
    )
    .await;
    assert_eq!(usage["org_id"], org_a);

    let (key_a_id, key_a) = mint_admin_key(&app, &org_a, "org A request-role key").await;
    let (key_b_id, _) = mint_admin_key(&app, &org_b, "org B request-role key").await;
    let admin_keys = json_success(
        &app,
        admin_request()
            .method("GET")
            .uri(format!("/admin/tenants/{org_a}/api-keys"))
            .body(Body::empty())
            .expect("admin API-key list request"),
    )
    .await;
    let admin_key_ids = admin_keys["keys"]
        .as_array()
        .expect("admin API-key list")
        .iter()
        .filter_map(|key| key["id"].as_str())
        .collect::<Vec<_>>();
    assert!(admin_key_ids.contains(&key_a_id.as_str()));
    assert!(!admin_key_ids.contains(&key_b_id.as_str()));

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
    let portal_quotas = json_success(
        &app,
        portal_request(SESSION_A)
            .method("GET")
            .uri("/portal/quotas")
            .body(Body::empty())
            .expect("portal quota request"),
    )
    .await;
    assert_eq!(portal_quotas["max_executors"], 8);

    let portal_key = json_success(
        &app,
        portal_request(SESSION_A)
            .method("POST")
            .uri("/portal/api-keys")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({ "description": "portal key" }).to_string(),
            ))
            .expect("portal key create request"),
    )
    .await;
    assert!(portal_key["key"].as_str().is_some_and(|key| key.starts_with("ah_")));
    let portal_key_id = portal_key["id"].as_str().expect("portal key id").to_string();
    let own_keys = json_success(
        &app,
        portal_request(SESSION_A)
            .method("GET")
            .uri("/portal/api-keys")
            .body(Body::empty())
            .expect("portal key list request"),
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

    let cross_revoke_error = json_error(
        &app,
        portal_request(SESSION_A)
            .method("DELETE")
            .uri(format!("/portal/api-keys/{key_b_id}"))
            .body(Body::empty())
            .expect("cross-org key revoke request"),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(cross_revoke_error["error"], "not_found");
    assert_eq!(cross_revoke_error["message"], "API key not found");
    assert!(!cross_revoke_error.to_string().contains(&key_b_id));
    assert!(!cross_revoke_error.to_string().contains(&org_b));
    let b_still_active: bool = sqlx::query_scalar(
        "SELECT revoked_at IS NULL FROM api_keys WHERE id = $1 AND org_id = $2::uuid",
    )
    .bind(&key_b_id)
    .bind(&org_b)
    .fetch_one(&owner)
    .await
    .expect("verify org B key remains active");
    assert!(b_still_active);

    let (revoke_status, revoke_body) = response(
        &app,
        portal_request(SESSION_A)
            .method("DELETE")
            .uri(format!("/portal/api-keys/{portal_key_id}"))
            .body(Body::empty())
            .expect("same-org portal key revoke request"),
    )
    .await;
    assert_eq!(revoke_status, StatusCode::NO_CONTENT, "{revoke_body}");
    assert!(
        revoke_body.is_empty(),
        "204 response carried a body: {revoke_body}"
    );
    let portal_key_revoked: bool = sqlx::query_scalar(
        "SELECT revoked_at IS NOT NULL FROM api_keys WHERE id = $1 AND org_id = $2::uuid",
    )
    .bind(&portal_key_id)
    .bind(&org_a)
    .fetch_one(&owner)
    .await
    .expect("verify same-org portal key revocation");
    assert!(portal_key_revoked);

    let ticket = json_success(
        &app,
        portal_request(SESSION_A)
            .method("POST")
            .uri("/portal/support/tickets")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "subject": "Signed request transaction",
                    "description": "Real portal handler proof",
                    "priority": "medium",
                    "category": "technical"
                })
                .to_string(),
            ))
            .expect("portal support request"),
    )
    .await;
    let ticket_id = ticket["id"].as_str().expect("support ticket id");
    let ticket_org: String =
        sqlx::query_scalar("SELECT org_id::text FROM support_tickets WHERE id = $1")
            .bind(ticket_id)
            .fetch_one(&owner)
            .await
            .expect("inspect support ticket ownership");
    assert_eq!(ticket_org, org_a);

    let mut org_b_ticket_tx = state
        .begin_tenant_operation(&org_b)
        .await
        .expect("open signed org B ticket-isolation transaction");
    let cross_ticket = sqlx::query("SELECT id FROM support_tickets WHERE id = $1")
        .bind(ticket_id)
        .fetch_optional(org_b_ticket_tx.as_mut())
        .await
        .expect("cross-org support lookup fails closed without an SQL error");
    assert!(
        cross_ticket.is_none(),
        "org B context observed org A support ticket"
    );
    org_b_ticket_tx
        .commit()
        .await
        .expect("commit org B ticket-isolation transaction");

    let colliding_number = format!("AH-20260911-COLLIDE-{suffix}");
    let retry_number = format!("AH-20260911-RETRY-{suffix}");
    sqlx::query(
        "INSERT INTO support_tickets
             (id, org_id, ticket_number, subject, description, priority, category,
              status, created_at, updated_at)
         VALUES ($1, $2::uuid, $3, 'Foreign collision', 'Must stay invisible',
                 'low', 'technical', 'open', '2026-09-11T00:00:00.000Z',
                 '2026-09-11T00:00:00.000Z')",
    )
    .bind(format!("foreign-collision-{suffix}"))
    .bind(&org_b)
    .bind(&colliding_number)
    .execute(&owner)
    .await
    .expect("seed another org's globally unique ticket handle");

    let mut collision_tx = state
        .begin_tenant_operation(&org_a)
        .await
        .expect("open signed collision-retry transaction");
    let hidden_collision: i64 =
        sqlx::query_scalar("SELECT count(*) FROM support_tickets WHERE ticket_number = $1")
            .bind(&colliding_number)
            .fetch_one(collision_tx.as_mut())
            .await
            .expect("prove foreign colliding handle is hidden by request RLS");
    assert_eq!(hidden_collision, 0);
    let retried_ticket = persist_support_ticket_on_with_candidates(
        &state,
        collision_tx.as_mut(),
        &org_a,
        &CreateSupportTicketRequest {
            subject: "Atomic collision retry".to_string(),
            description: "The first globally unique handle belongs to another org".to_string(),
            priority: SupportTicketPriority::Low,
            category: SupportTicketCategory::Technical,
            contact_email: None,
        },
        [colliding_number.clone(), retry_number.clone()],
    )
    .await
    .expect("atomically retry a cross-org-invisible ticket-number collision");
    assert_eq!(retried_ticket.ticket_number, retry_number);
    insert_audit_event_on(
        &state,
        collision_tx.as_mut(),
        &org_a,
        &CreateAuditEventParams {
            session_id: None,
            timestamp: chrono::Utc::now().timestamp(),
            event_type: AuditEventType::ApiAccess,
            path: format!("portal:support_ticket:{}", retried_ticket.id),
            operation: FsOperation::Other("create_support_ticket".to_string()),
            pid: 0,
            allowed: true,
            reason: None,
            details: Some(json!({ "support_ticket_id": retried_ticket.id })),
        },
    )
    .await
    .expect("append retry ticket audit on the caller-owned transaction");
    collision_tx.commit().await.expect("commit retried ticket and audit atomically");
    let retry_ticket_org: String =
        sqlx::query_scalar("SELECT org_id::text FROM support_tickets WHERE id = $1")
            .bind(&retried_ticket.id)
            .fetch_one(&owner)
            .await
            .expect("inspect retried ticket ownership");
    assert_eq!(retry_ticket_org, org_a);
    let retry_audits: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_events WHERE org_id = $1::uuid AND path = $2",
    )
    .bind(&org_a)
    .bind(format!("portal:support_ticket:{}", retried_ticket.id))
    .fetch_one(&owner)
    .await
    .expect("inspect retried ticket audit postcondition");
    assert_eq!(retry_audits, 1);
    log.record(
        "atomic support insertion retried an RLS-invisible cross-org unique collision and committed ticket plus audit",
    );

    let portal_usage = json_success(
        &app,
        portal_request(SESSION_A)
            .method("GET")
            .uri("/portal/usage")
            .body(Body::empty())
            .expect("portal usage request"),
    )
    .await;
    assert!(portal_usage["requests_today"].as_u64().is_some_and(|count| count >= 2));
    assert!(portal_usage["storage_bytes_used"].as_u64().is_some_and(|bytes| bytes > 0));
    log.record("tenant, quota, usage, API-key, and support handlers passed on signed request SQL");

    let audit_a = json_success(
        &app,
        admin_request()
            .method("GET")
            .uri(format!(
                "/admin/audit-logs?org_id={org_a}&limit=100&offset=0"
            ))
            .body(Body::empty())
            .expect("org A audit request"),
    )
    .await;
    let a_entries = audit_a["entries"].as_array().expect("org A audit entries");
    assert!(
        !a_entries.is_empty(),
        "org A audit evidence must be non-vacuous"
    );
    assert!(a_entries.iter().all(|entry| entry["org_id"] == org_a));
    let audit_b = json_success(
        &app,
        admin_request()
            .method("GET")
            .uri(format!(
                "/admin/audit-logs?org_id={org_b}&limit=100&offset=0"
            ))
            .body(Body::empty())
            .expect("org B audit request"),
    )
    .await;
    let b_entries = audit_b["entries"].as_array().expect("org B audit entries");
    assert!(
        !b_entries.is_empty(),
        "org B audit evidence must be non-vacuous"
    );
    assert!(b_entries.iter().all(|entry| entry["org_id"] == org_b));

    let mut org_a_tx = state
        .begin_tenant_operation(&org_a)
        .await
        .expect("open signed org A verification transaction");
    let own_audit: i64 = sqlx::query_scalar("SELECT count(*) FROM audit_events")
        .fetch_one(org_a_tx.as_mut())
        .await
        .expect("count org A audit under org A context");
    let cross_audit: i64 =
        sqlx::query_scalar("SELECT count(*) FROM audit_events WHERE org_id = $1::uuid")
            .bind(&org_b)
            .fetch_one(org_a_tx.as_mut())
            .await
            .expect("count org B audit under org A context");
    assert!(own_audit > 0);
    assert_eq!(cross_audit, 0);
    org_a_tx.commit().await.expect("commit audit isolation verification");
    log.record("audit handlers returned nonempty isolated A and B histories under signed RLS");

    for (request, operation) in [
        (
            admin_request()
                .method("GET")
                .uri("/admin/tenants?limit=20")
                .body(Body::empty())
                .expect("global tenant-list request"),
            "tenant listing",
        ),
        (
            admin_request()
                .method("POST")
                .uri("/admin/tenants")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({ "name": "Forbidden global org", "slug": "forbidden-global" })
                        .to_string(),
                ))
                .expect("global tenant-create request"),
            "tenant creation",
        ),
        (
            admin_request()
                .method("GET")
                .uri("/admin/audit-logs?limit=100&offset=0")
                .body(Body::empty())
                .expect("global audit request"),
            "audit history query",
        ),
    ] {
        let body = json_error(&app, request, StatusCode::SERVICE_UNAVAILABLE).await;
        assert_eq!(body["error"], "operation_unavailable");
        assert!(
            body["message"].as_str().is_some_and(|message| message.contains(operation)),
            "503 did not identify its unavailable typed authority: {body}"
        );
    }
    let forbidden_orgs: i64 =
        sqlx::query_scalar("SELECT count(*) FROM orgs WHERE slug = 'forbidden-global'")
            .fetch_one(&owner)
            .await
            .expect("verify global create made no row");
    assert_eq!(forbidden_orgs, 0);

    let api_key_auth_error = json_error(
        &app,
        portal_request(&key_a)
            .method("GET")
            .uri("/portal/tenant")
            .body(Body::empty())
            .expect("hosted pre-org API-key auth request"),
        StatusCode::SERVICE_UNAVAILABLE,
    )
    .await;
    assert_eq!(api_key_auth_error["error"], "operation_unavailable");
    assert!(
        api_key_auth_error["message"]
            .as_str()
            .is_some_and(|message| message.contains("pre-org credential resolver"))
    );
    log.record("global admin and pre-org API-key authority gaps fail closed with HTTP 503");

    drop(app);
    drop(state);
    request_db.pool().close().await;
    owner.close().await;
    sqlx::query(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
         WHERE datname = $1 AND pid <> pg_backend_pid()",
    )
    .bind(&database_name)
    .execute(&cluster_admin)
    .await
    .expect("terminate isolated request-role database sessions");
    sqlx::raw_sql(&format!("DROP DATABASE {database_name}"))
        .execute(&cluster_admin)
        .await
        .expect("drop isolated request-role database");
    sqlx::raw_sql(&format!(
        "DROP ROLE IF EXISTS {}, {}, {}, {}",
        names.request, names.worker, names.maintenance, names.owner
    ))
    .execute(&cluster_admin)
    .await
    .expect("drop isolated platform roles");
    cluster_admin.close().await;
    log.record("isolated database and platform roles removed");
}
