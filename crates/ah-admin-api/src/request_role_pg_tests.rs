// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mandatory request-role PostgreSQL proof for the two Admin API relations in
//! the platform's audited optional product registry.
//!
//! The larger hosted portal integration still runs with an owner connection and
//! must not be cited as production-constructor evidence. This test connects as
//! the prepared `ah_request` login and establishes every transaction through the
//! same typed platform signer used by the binary. It deliberately stops before
//! the HTTP handler's required `audit_events` write: that table and the global
//! admin authority model are the next catalog milestone, not a grant to smuggle
//! into this fixture.

use crate::api_keys::{insert_api_key, load_api_keys_for_org, revoke_api_key_scoped};
use crate::models::CreateApiKeyRequest;
use crate::portal::models::{
    CreateSupportTicketRequest, SupportTicketCategory, SupportTicketPriority,
};
use crate::portal::support::persist_support_ticket;
use crate::tenants::AdminApiState;
use ah_local_db::{Database, PoolConfig, TenantTransactionContext};
use ah_migrate::{MigrationConfig, MigrationPhase, run_migration};
use ah_platform_api::schema::PgNames;
use ah_platform_api::security::OrgContextSigner;
use async_trait::async_trait;
use sqlx::any::AnyPoolOptions;
use sqlx::postgres::PgPoolOptions;
use sqlx::{AnyPool, Row};
use std::{
    fs::{File, metadata},
    io::Write,
    path::PathBuf,
    sync::Arc,
};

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

#[derive(Debug)]
struct PlatformTenantTransactionContext {
    signer: OrgContextSigner,
}

#[async_trait]
impl TenantTransactionContext for PlatformTenantTransactionContext {
    async fn establish(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Any>,
        org_id: &str,
    ) -> Result<(), sqlx::Error> {
        ah_platform_api::security::set_org_context(tx, &self.signer, org_id).await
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
    seed_org(&owner, &org_a, &format!("request-a-{suffix}")).await;
    seed_org(&owner, &org_b, &format!("request-b-{suffix}")).await;

    let request_url =
        ah_platform_api::test_support::prepare_request_login(&owner, &url, &names).await;
    let signer = ah_platform_api::test_support::org_context_signer_for_names(&names);
    let request_db = Database::connect_existing_postgres(&request_url, &PoolConfig::default())
        .await
        .expect("connect as prepared request login")
        .with_tenant_transaction_context(Arc::new(PlatformTenantTransactionContext { signer }));
    let state = Arc::new(AdminApiState::for_database(request_db.clone()));

    let identity: String = sqlx::query_scalar("SELECT session_user::text")
        .fetch_one(request_db.pool())
        .await
        .expect("read serving identity");
    assert_eq!(identity, names.request);
    assert_ne!(identity, names.owner);
    log.record("connected with the prepared non-owner request identity");

    let created_key = insert_api_key(
        &state,
        &org_a,
        CreateApiKeyRequest {
            description: Some("signed request-role proof".to_string()),
            expires_at: None,
        },
    )
    .await
    .expect("insert org A API key through signed request transaction");
    let org_a_keys = load_api_keys_for_org(&state, &org_a)
        .await
        .expect("list org A API keys through signed request transaction");
    assert_eq!(org_a_keys.len(), 1);
    assert_eq!(org_a_keys[0].id, created_key.id);
    assert!(
        load_api_keys_for_org(&state, &org_b)
            .await
            .expect("list org B API keys through signed request transaction")
            .is_empty(),
        "org B context observed org A API key"
    );
    assert!(
        !revoke_api_key_scoped(&state, &org_b, &created_key.id)
            .await
            .expect("cross-org revoke must fail closed"),
        "org B context revoked org A API key"
    );
    assert!(
        revoke_api_key_scoped(&state, &org_a, &created_key.id)
            .await
            .expect("same-org revoke succeeds")
    );
    log.record("API key same-org lifecycle and cross-org invisibility passed");

    let ticket = persist_support_ticket(
        &state,
        &org_a,
        &CreateSupportTicketRequest {
            subject: "Signed request transaction".to_string(),
            description: "Registered support relation proof".to_string(),
            priority: SupportTicketPriority::Medium,
            category: SupportTicketCategory::Technical,
            contact_email: None,
        },
    )
    .await
    .expect("insert support ticket through signed request transaction");

    let mut org_a_tx = state
        .begin_tenant_operation(&org_a)
        .await
        .expect("open signed org A verification transaction");
    let own_ticket =
        sqlx::query("SELECT CAST(org_id AS TEXT) AS org_id FROM support_tickets WHERE id = $1")
            .bind(&ticket.id)
            .fetch_one(org_a_tx.as_mut())
            .await
            .expect("org A sees its support ticket");
    assert_eq!(own_ticket.get::<String, _>("org_id"), org_a);
    org_a_tx.commit().await.expect("commit org A verification transaction");

    let mut org_b_tx = state
        .begin_tenant_operation(&org_b)
        .await
        .expect("open signed org B verification transaction");
    let cross_ticket = sqlx::query("SELECT id FROM support_tickets WHERE id = $1")
        .bind(&ticket.id)
        .fetch_optional(org_b_tx.as_mut())
        .await
        .expect("cross-org ticket lookup fails closed without an SQL error");
    assert!(
        cross_ticket.is_none(),
        "org B context observed org A support ticket"
    );
    org_b_tx.commit().await.expect("commit org B verification transaction");
    log.record("support ticket same-org visibility and cross-org invisibility passed");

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
