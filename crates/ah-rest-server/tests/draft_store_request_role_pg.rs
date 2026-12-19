// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mandatory PostgreSQL proof for durable draft CRUD and Org-Team OT4 scope.
//!
//! This fixture connects through the platform-created non-owner request login.
//! Every store operation must therefore establish the same signed tenant
//! transaction context used by the production REST server. It deliberately
//! panics without the canonical ephemeral PostgreSQL instead of turning the
//! production-constructor proof into an optional test.

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::policy_decision_log::GENESIS_PREV_HASH;
use ah_local_db::{
    CloudImageIntentStatusStore, CreateLoginRequestParams, Database, DraftRecord, DraftStore,
    FleetRemedies, FsSnapshotRecord, FsSnapshotStore, ImageGcReconciliationSource,
    ImageGcReconciliationStatus, ImageGcReconciliationStore, LoginRequestFilter, LoginRequestStore,
    LoginStatus, NewSessionSuggestion, NewShareGrant, OrgExecutorPolicy, OrgExecutorPolicyStore,
    PolicyDecision, PolicyDecisionLogStore, PolicyDecisionOutcome, PoolConfig, ResolvedShareGrant,
    ResourceIntentPlan, ResourceIntentStore, ResourceProvider, SessionSuggestionStore,
    ShareGrantStore, TeamId, TenantContext, TenantId, TenantResourceIntentStore,
    TenantTransactionContext, hash_actor,
};
use ah_migrate::{MigrationConfig, MigrationPhase, run_migration};
use ah_platform_api::schema::PgNames;
use ah_platform_api::security::OrgContextSigner;
use ah_rest_api_contract::{
    CreateAgentHarborFsBranchRequest, CreateSessionFsSnapshotRequest, CreateTaskRequest,
    OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType, SessionEvent,
    SessionStartedEvent,
};
use ah_rest_server::agentharborfs_snapshots::CreateAgentHarborFsSnapshot;
use ah_rest_server::config::{DeploymentMode, ServerConfig};
use ah_rest_server::handlers::branches::{create_branch, delete_branch};
use ah_rest_server::handlers::executor_enrollment::{
    SelfEnrollPlatform, SelfEnrollRequest, self_enroll,
};
use ah_rest_server::handlers::sessions::{create_session_fs_snapshot, get_session_timeline};
use ah_rest_server::handlers::starting_points::image_gc_status;
use ah_rest_server::middleware::tenant::AuthenticatedTenantPrincipal;
use ah_rest_server::mock_dependencies::MockServerDependencies;
use ah_rest_server::models::{DatabaseSessionStore, SessionStore};
use ah_rest_server::state::AppState;
use ah_starting_point::{
    CloudImageCreateRequest, CloudImageIntent, CloudImageIntentStatus, CloudImageSource,
};
use async_trait::async_trait;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::{Extension, Json};
use sqlx::any::AnyPoolOptions;
use sqlx::postgres::PgPoolOptions;
use std::sync::Arc;

#[path = "common/failure_log.rs"]
mod failure_log;

use failure_log::FailureLog;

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
                 hosted REST target; refusing a skipped request-role draft proof"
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
        sec_schema: format!("draft_sec_{suffix}"),
        crypto_schema: "ah_crypto".to_string(),
        crypto_executor: "ah_crypto_executor".to_string(),
        owner: format!("draft_owner_{suffix}"),
        request: format!("draft_request_{suffix}"),
        worker: format!("draft_worker_{suffix}"),
        maintenance: format!("draft_maint_{suffix}"),
    }
}

async fn seed_org(pool: &sqlx::AnyPool, org_id: &str, slug: &str) {
    sqlx::query(
        "INSERT INTO orgs (id, name, slug, status, plan) \
         VALUES ($1::uuid, $2, $3, 'active', 'team')",
    )
    .bind(org_id)
    .bind(format!("Draft request role {slug}"))
    .bind(slug)
    .execute(pool)
    .await
    .expect("seed organization through migration identity");
}

fn record(id: &str, description: &str) -> DraftRecord {
    DraftRecord {
        id: id.to_string(),
        description: description.to_string(),
        repository: String::new(),
        branch: None,
        models: r#"{"format":"agent-harbor-rest-draft-v1","draft":{"prompt":"","repo":{"mode":"none"},"agents":[],"runtime":{"type":"local"},"delivery":{"mode":"patch"}}}"#.to_string(),
        created_at: "2026-08-25T09:00:00.123456Z".to_string(),
        updated_at: "2026-08-25T09:00:00.123456Z".to_string(),
        repository_id: None,
    }
}

#[tokio::test]
async fn draft_crud_and_ot4_scope_use_signed_request_role_transactions() {
    let mut log = FailureLog::new(
        "draft-store-request-role-pg",
        "draft-and-suggestion-signed-transactions",
    );
    sqlx::any::install_default_drivers();
    let admin_url = required_postgres_url();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let database_name = format!("ahdraft_request_{suffix}");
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
        org_context_key: ah_platform_api::test_support::org_context_key_for_tests(),
        hosted_migrator: ah_platform_api::test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("prepare product catalog and exact platform security layer");

    let owner = AnyPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .expect("connect migration identity for test seeding");
    let repository_id_columns: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.columns \
         WHERE table_schema = 'public' AND table_name = 'drafts' \
           AND column_name = 'repository_id'",
    )
    .fetch_one(&owner)
    .await
    .expect("inspect authoritative PostgreSQL draft catalog");
    assert_eq!(
        repository_id_columns, 0,
        "hosted compatibility proof must exercise the catalog without the SQLite-only column"
    );
    let org_a_id = uuid::Uuid::new_v4().to_string();
    let org_b_id = uuid::Uuid::new_v4().to_string();
    seed_org(&owner, &org_a_id, &format!("draft-a-{suffix}")).await;
    seed_org(&owner, &org_b_id, &format!("draft-b-{suffix}")).await;

    let request_url =
        ah_platform_api::test_support::prepare_request_login(&owner, &url, &names).await;
    let signer = ah_platform_api::test_support::org_context_signer_for_names(&names);
    let request_db = Database::connect_existing_postgres(&request_url, &PoolConfig::default())
        .await
        .expect("connect as prepared request login")
        .with_tenant_transaction_context(Arc::new(PlatformTenantTransactionContext { signer }));
    log.record(format_args!(
        "connected isolated database {database_name} through request role {}",
        names.request
    ));

    let identity: String = sqlx::query_scalar("SELECT session_user::text")
        .fetch_one(request_db.pool())
        .await
        .expect("read serving identity");
    assert_eq!(identity, names.request);
    assert_ne!(identity, names.owner);

    let org_a = TenantContext::new(TenantId::new(org_a_id.clone()).expect("valid org A"));
    let org_b = TenantContext::new(TenantId::new(org_b_id.clone()).expect("valid org B"));
    let team_a = TeamId::new(uuid::Uuid::new_v4().to_string()).expect("valid team A");
    let team_b = TeamId::new(uuid::Uuid::new_v4().to_string()).expect("valid team B");
    let org_store = DraftStore::for_database(&request_db, &org_a);
    let team_a_store =
        DraftStore::for_database(&request_db, &org_a).with_team(Some(team_a.clone()));
    let team_b_store =
        DraftStore::for_database(&request_db, &org_a).with_team(Some(team_b.clone()));
    let foreign_store = DraftStore::for_database(&request_db, &org_b);

    let org_id = uuid::Uuid::new_v4().to_string();
    let team_a_id = uuid::Uuid::new_v4().to_string();
    let team_b_id = uuid::Uuid::new_v4().to_string();
    let foreign_id = uuid::Uuid::new_v4().to_string();
    org_store.insert(&record(&org_id, "org-level")).await.expect("create org draft");
    team_a_store
        .insert(&record(&team_a_id, "team-a"))
        .await
        .expect("create team A draft");
    team_b_store
        .insert(&record(&team_b_id, "team-b"))
        .await
        .expect("create team B draft");
    foreign_store
        .insert(&record(&foreign_id, "foreign"))
        .await
        .expect("create foreign draft");

    let own = team_a_store.get_by_id(&team_a_id).await.expect("get own").expect("own draft");
    assert_eq!(own.repository_id, None);
    assert_eq!(own.created_at, "2026-08-25T09:00:00.123456Z");
    assert_eq!(own.updated_at, "2026-08-25T09:00:00.123456Z");
    assert!(team_a_store.get_by_id(&org_id).await.expect("get org-level").is_some());
    assert!(team_b_store.get_by_id(&team_a_id).await.expect("hide other team").is_none());
    assert!(foreign_store.get_by_id(&team_a_id).await.expect("hide other org").is_none());

    let team_a_ids = team_a_store
        .list()
        .await
        .expect("list team A")
        .into_iter()
        .map(|draft| draft.id)
        .collect::<Vec<_>>();
    assert!(team_a_ids.contains(&org_id));
    assert!(team_a_ids.contains(&team_a_id));
    assert!(!team_a_ids.contains(&team_b_id));
    assert!(!team_a_ids.contains(&foreign_id));

    let org_ids = org_store
        .list()
        .await
        .expect("list org")
        .into_iter()
        .map(|draft| draft.id)
        .collect::<Vec<_>>();
    assert!(org_ids.contains(&org_id));
    assert!(org_ids.contains(&team_a_id));
    assert!(org_ids.contains(&team_b_id));
    assert!(!org_ids.contains(&foreign_id));

    let updated = team_a_store
        .update_with(&team_a_id, |mut draft| {
            assert_eq!(draft.created_at, "2026-08-25T09:00:00.123456Z");
            draft.description = "team-a-updated".to_string();
            draft.updated_at = "2026-08-25T09:01:00.654321Z".to_string();
            Ok(draft)
        })
        .await
        .expect("update own")
        .expect("visible draft");
    assert_eq!(updated.description, "team-a-updated");
    assert_eq!(updated.created_at, "2026-08-25T09:00:00.123456Z");
    assert_eq!(updated.updated_at, "2026-08-25T09:01:00.654321Z");
    assert!(team_b_store.update_with(&team_a_id, Ok).await.expect("hide update").is_none());
    assert!(!team_b_store.delete_existing(&team_a_id).await.expect("hide delete"));
    assert!(team_a_store.delete_existing(&team_a_id).await.expect("delete own"));
    assert!(team_a_store.get_by_id(&team_a_id).await.expect("get deleted").is_none());

    // The org/team denials above are also enforced by the store's own WHERE
    // clause. Prove the database isolates drafts by itself: `drafts` is
    // FORCE RLS, and the same request login without a signed org context
    // sees and changes nothing and cannot plant a draft in any organization.
    let (rls_enabled, rls_forced): (bool, bool) = sqlx::query_as(
        "SELECT relrowsecurity, relforcerowsecurity FROM pg_catalog.pg_class \
         WHERE oid = 'public.drafts'::regclass",
    )
    .fetch_one(&owner)
    .await
    .expect("inspect drafts RLS posture");
    assert!(
        rls_enabled && rls_forced,
        "drafts must be ENABLE+FORCE row-level security"
    );
    let unsigned_visible: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM drafts")
        .fetch_one(request_db.pool())
        .await
        .expect("unsigned request-login draft count");
    let unsigned_updated = sqlx::query("UPDATE drafts SET description = 'unsigned-probe'")
        .execute(request_db.pool())
        .await
        .expect("unsigned request-login draft update")
        .rows_affected();
    let unsigned_deleted = sqlx::query("DELETE FROM drafts")
        .execute(request_db.pool())
        .await
        .expect("unsigned request-login draft delete")
        .rows_affected();
    let unsigned_insert = sqlx::query(
        "INSERT INTO drafts (id, description, repository, models, org_id) \
         VALUES ($1, 'unsigned-probe', '', '{}', CAST($2 AS UUID))",
    )
    .bind(format!("unsigned-probe-{suffix}"))
    .bind(&org_a_id)
    .execute(request_db.pool())
    .await;
    let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM drafts")
        .fetch_one(&owner)
        .await
        .expect("count drafts through the migration identity");
    log.record(format_args!(
        "unsigned request login: visible={unsigned_visible} updated={unsigned_updated} \
         deleted={unsigned_deleted} insert={unsigned_insert:?}; stored={stored}"
    ));
    assert_eq!(
        (unsigned_visible, unsigned_updated, unsigned_deleted),
        (0, 0, 0),
        "an unsigned request-login transaction must see and change no draft"
    );
    let insert_error = unsigned_insert
        .expect_err("an unsigned request-login transaction must not insert a draft")
        .to_string();
    assert!(
        insert_error.contains("row-level security"),
        "the unsigned draft insert must be refused by the tenant policy: {insert_error}"
    );
    assert_eq!(
        stored, 3,
        "the org-level, team-B and foreign drafts must survive the unsigned probes"
    );

    assert!(org_store.delete_existing(&org_id).await.expect("cleanup org"));
    assert!(org_store.delete_existing(&team_b_id).await.expect("cleanup team B"));
    assert!(foreign_store.delete_existing(&foreign_id).await.expect("cleanup foreign"));

    // `session_suggestions` is FORCE RLS in the durable-delivery migration.
    // Exercise every request-facing store shape through the actual non-owner
    // request login: a raw pool query would either fail or become invisible
    // here because only the signed transaction installs the policy context.
    let suggestion_id = format!("request-role-suggestion-{suffix}");
    let suggestion = NewSessionSuggestion {
        id: suggestion_id.clone(),
        session_id: format!("request-role-session-{suffix}"),
        org_id: org_a_id.clone(),
        grant_id: Some(format!("request-role-grant-{suffix}")),
        suggester_id: format!("request-role-user-{suffix}"),
        suggester_kind: "collaborator".to_string(),
        suggester_display: "Request Role User".to_string(),
        suggester_trust: "untrusted".to_string(),
        category: Some("verification".to_string()),
        body: "verify signed suggestion transactions".to_string(),
        hold_reason: Some("always_human".to_string()),
        correlated_notification_id: Some(format!("request-role-notification-{suffix}")),
        created_at: 1_788_800_000,
    };
    let suggestion_store = SessionSuggestionStore::for_database(&request_db, &org_a_id);
    let foreign_suggestion_store = SessionSuggestionStore::for_database(&request_db, &org_b_id);
    let created = suggestion_store
        .create(&suggestion)
        .await
        .expect("create suggestion through signed request transaction");
    assert_eq!(created.id, suggestion_id);
    assert_eq!(created.status, "pending");
    assert_eq!(
        suggestion_store
            .count_pending(&suggestion.session_id, &org_a_id)
            .await
            .expect("count signed request suggestions"),
        1
    );
    assert_eq!(
        suggestion_store
            .list_for_session(&suggestion.session_id, &org_a_id, Some("pending"))
            .await
            .expect("list signed request suggestions")
            .len(),
        1
    );
    assert!(
        foreign_suggestion_store
            .get(&suggestion_id, &org_b_id)
            .await
            .expect("foreign signed request lookup")
            .is_none(),
        "FORCE RLS must hide another organization's suggestion"
    );
    let dismissed = suggestion_store
        .resolve(
            &suggestion_id,
            &org_a_id,
            "dismissed",
            "request-role-approver",
            None,
            Some("verified"),
            1_788_800_001,
        )
        .await
        .expect("resolve suggestion through signed request transaction");
    assert_eq!(dismissed.status, "dismissed");
    assert_eq!(dismissed.reason.as_deref(), Some("verified"));
    log.record(format_args!(
        "created, isolated, listed, counted, and resolved suggestion {suggestion_id}"
    ));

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
}

fn share_grant(
    id: &str,
    session_id: &str,
    org_id: &str,
    token: &str,
    expires_at: Option<i64>,
) -> NewShareGrant {
    NewShareGrant {
        id: id.to_string(),
        session_id: session_id.to_string(),
        org_id: org_id.to_string(),
        created_by: Some("share-owner".to_string()),
        mode: "suggest".to_string(),
        scope: "signed_in".to_string(),
        token: token.to_string(),
        expires_at,
        max_drivers: Some(2),
        approval_policy: Some("always_human".to_string()),
        created_at: 1_788_800_000,
    }
}

/// `ShareGrantStore` through the actual non-owner request login: the owner's
/// mint/list/revoke run in the owning org's signed transaction under forced
/// RLS, and permalink resolution goes through the SECURITY DEFINER resolver
/// with no org context, reaching another org's grant only by its exact
/// `(session_id, token)` pair and only while it is live.
#[tokio::test]
async fn share_grant_store_uses_signed_transactions_and_the_definer_resolver() {
    let mut log = FailureLog::new(
        "draft-store-request-role-pg",
        "share-grant-signed-transactions-and-resolver",
    );
    sqlx::any::install_default_drivers();
    let admin_url = required_postgres_url();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let database_name = format!("ahshare_request_{suffix}");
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
    // A failing assertion must not leave this fixture's owner in the shared
    // crypto executor (every later hosted test in the cluster would fail).
    let mut fixture = RequestRoleFixtureGuard {
        admin_url: admin_url.clone(),
        database: database_name.clone(),
        names: names.clone(),
        released: false,
    };
    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: ah_platform_api::test_support::org_context_key_for_tests(),
        hosted_migrator: ah_platform_api::test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("prepare product catalog and exact platform security layer");

    let owner = AnyPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .expect("connect migration identity for test seeding");
    let org_a_id = uuid::Uuid::new_v4().to_string();
    let org_b_id = uuid::Uuid::new_v4().to_string();
    seed_org(&owner, &org_a_id, &format!("share-a-{suffix}")).await;
    seed_org(&owner, &org_b_id, &format!("share-b-{suffix}")).await;
    let request_url =
        ah_platform_api::test_support::prepare_request_login(&owner, &url, &names).await;
    let signer = ah_platform_api::test_support::org_context_signer_for_names(&names);
    let request_db = Database::connect_existing_postgres(&request_url, &PoolConfig::default())
        .await
        .expect("connect as prepared request login")
        .with_tenant_transaction_context(Arc::new(PlatformTenantTransactionContext { signer }));
    let identity: String = sqlx::query_scalar("SELECT session_user::text")
        .fetch_one(request_db.pool())
        .await
        .expect("read serving identity");
    assert_eq!(identity, names.request);

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock after epoch")
        .as_secs() as i64;
    let session_a = format!("share-session-a-{suffix}");
    let session_b = format!("share-session-b-{suffix}");
    let token_a = format!("share-token-a-{suffix}");
    let token_b = format!("share-token-b-{suffix}");
    let token_expired = format!("share-token-expired-{suffix}");
    let token_future = format!("share-token-future-{suffix}");
    let store = ShareGrantStore::new(&request_db);
    for grant in [
        share_grant("grant-a", &session_a, &org_a_id, &token_a, None),
        share_grant("grant-b", &session_b, &org_b_id, &token_b, None),
        share_grant(
            "grant-a-expired",
            &session_a,
            &org_a_id,
            &token_expired,
            Some(now - 60),
        ),
        share_grant(
            "grant-a-future",
            &session_a,
            &org_a_id,
            &token_future,
            Some(now + 3600),
        ),
    ] {
        store
            .create(&grant)
            .await
            .unwrap_or_else(|error| panic!("mint {} in a signed transaction: {error}", grant.id));
    }

    // Owner-side operations are org-scoped by the database.
    let listed_a = store
        .list_for_session(&session_a, &org_a_id)
        .await
        .expect("list org A grants")
        .into_iter()
        .map(|grant| grant.id)
        .collect::<Vec<_>>();
    let listed_a_as_b = store
        .list_for_session(&session_a, &org_b_id)
        .await
        .expect("list the org A session as org B");
    let foreign_get = store
        .get_for_tenant("grant-a", &org_b_id)
        .await
        .expect("get the org A grant as org B");
    let foreign_revoke = store
        .revoke("grant-a", &org_b_id, now)
        .await
        .expect("revoke the org A grant as org B");
    log.record(format_args!(
        "listed_a={listed_a:?} listed_a_as_b={listed_a_as_b:?} foreign_get={foreign_get:?} \
         foreign_revoke={foreign_revoke}"
    ));
    assert_eq!(
        listed_a,
        vec!["grant-a-future", "grant-a-expired", "grant-a"],
        "org A lists exactly its own grants for the session"
    );
    assert!(
        listed_a_as_b.is_empty(),
        "org B must not list the org A grants"
    );
    assert!(foreign_get.is_none(), "org B must not read the org A grant");
    assert!(!foreign_revoke, "org B must not revoke the org A grant");

    // Resolution crosses orgs, but only for the exact pair of a live grant.
    let resolved = store
        .resolve_for_session(&session_a, &token_a)
        .await
        .expect("resolve the org A grant without org context");
    assert_eq!(
        resolved,
        Some(ResolvedShareGrant {
            id: "grant-a".to_string(),
            session_id: session_a.clone(),
            org_id: org_a_id.clone(),
            mode: "suggest".to_string(),
            scope: "signed_in".to_string(),
            expires_at: None,
            max_drivers: Some(2),
            approval_policy: Some("always_human".to_string()),
        })
    );
    let mut misses = Vec::new();
    for (label, session_id, token) in [
        ("wrong session", &session_b, &token_a),
        ("token of another org", &session_a, &token_b),
        ("expired", &session_a, &token_expired),
    ] {
        let resolved = store
            .resolve_for_session(session_id, token)
            .await
            .unwrap_or_else(|error| panic!("resolve {label}: {error}"));
        misses.push((label, resolved.map(|grant| grant.id)));
    }
    assert_eq!(
        misses,
        vec![
            ("wrong session", None),
            ("token of another org", None),
            ("expired", None)
        ]
    );
    assert_eq!(
        store
            .resolve_for_session(&session_a, &token_future)
            .await
            .expect("resolve an unexpired grant")
            .map(|grant| grant.id),
        Some("grant-a-future".to_string())
    );

    // Revocation is the owner's signed UPDATE and ends resolution at once.
    assert!(store.revoke("grant-a", &org_a_id, now).await.expect("revoke own grant"));
    assert!(!store.revoke("grant-a", &org_a_id, now + 1).await.expect("revoke twice"));
    assert_eq!(
        store
            .get_for_tenant("grant-a", &org_a_id)
            .await
            .expect("read the revoked grant")
            .and_then(|grant| grant.revoked_at),
        Some(now)
    );
    assert!(
        store
            .resolve_for_session(&session_a, &token_a)
            .await
            .expect("resolve the revoked grant")
            .is_none(),
        "a revoked grant must not resolve"
    );

    // The request login without a signed org context reads no token at all:
    // the database, not the store's WHERE clause, isolates the table.
    let unsigned_tokens: Vec<String> = sqlx::query_scalar("SELECT token FROM share_grants")
        .fetch_all(request_db.pool())
        .await
        .expect("unsigned request-login token read");
    let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM share_grants")
        .fetch_one(&owner)
        .await
        .expect("count share grants through the migration identity");
    log.record(format_args!(
        "unsigned_tokens={unsigned_tokens:?} stored={stored}"
    ));
    assert!(
        unsigned_tokens.is_empty(),
        "an unsigned request must read no share token"
    );
    assert_eq!(stored, 4, "every minted grant must be persisted");

    request_db.pool().close().await;
    owner.close().await;
    cluster_admin.close().await;
    fixture.release().await;
}

fn login_request(
    provider: &str,
    task_id: &str,
    expires_at: Option<&str>,
) -> CreateLoginRequestParams {
    CreateLoginRequestParams {
        provider: provider.to_string(),
        task_id: Some(task_id.to_string()),
        session_id: None,
        owner: None,
        surface: None,
        profile_path: format!("/managed/profiles/{provider}"),
        expires_at: expires_at.map(str::to_string),
    }
}

/// `LoginRequestStore` through the actual non-owner request login: every
/// operation runs in the owning org's signed transaction under forced RLS, so
/// another org can neither read, list, transition nor expire a login request,
/// and the request login without a signed org context reads nothing.
#[tokio::test]
async fn login_request_store_uses_signed_request_role_transactions() {
    let mut log = FailureLog::new(
        "draft-store-request-role-pg",
        "login-request-signed-transactions",
    );
    sqlx::any::install_default_drivers();
    let admin_url = required_postgres_url();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let database_name = format!("ahlogin_request_{suffix}");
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
    // A failing assertion must not leave this fixture's owner in the shared
    // crypto executor (every later hosted test in the cluster would fail).
    let mut fixture = RequestRoleFixtureGuard {
        admin_url: admin_url.clone(),
        database: database_name.clone(),
        names: names.clone(),
        released: false,
    };
    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: ah_platform_api::test_support::org_context_key_for_tests(),
        hosted_migrator: ah_platform_api::test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    })
    .await
    .expect("prepare product catalog and exact platform security layer");

    let owner = AnyPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .expect("connect migration identity for test seeding");
    let org_a_id = uuid::Uuid::new_v4().to_string();
    let org_b_id = uuid::Uuid::new_v4().to_string();
    seed_org(&owner, &org_a_id, &format!("login-a-{suffix}")).await;
    seed_org(&owner, &org_b_id, &format!("login-b-{suffix}")).await;
    let request_url =
        ah_platform_api::test_support::prepare_request_login(&owner, &url, &names).await;
    let signer = ah_platform_api::test_support::org_context_signer_for_names(&names);
    let request_db = Database::connect_existing_postgres(&request_url, &PoolConfig::default())
        .await
        .expect("connect as prepared request login")
        .with_tenant_transaction_context(Arc::new(PlatformTenantTransactionContext { signer }));
    let identity: String = sqlx::query_scalar("SELECT session_user::text")
        .fetch_one(request_db.pool())
        .await
        .expect("read serving identity");
    assert_eq!(identity, names.request);

    let org_a = TenantContext::new(TenantId::new(org_a_id.clone()).expect("valid org A"));
    let org_b = TenantContext::new(TenantId::new(org_b_id.clone()).expect("valid org B"));
    let store_a = LoginRequestStore::new(&request_db, &org_a);
    let store_b = LoginRequestStore::new(&request_db, &org_b);

    // Create: each org's insert draws its id from the owned sequence and
    // passes WITH CHECK only for its own org.
    let a_live = store_a
        .create(&login_request("gemini", "task-a", None))
        .await
        .expect("create org A login request in a signed transaction");
    let a_overdue = store_a
        .create(&login_request(
            "chatgpt",
            "task-a",
            Some("2020-01-01T00:00:00.000Z"),
        ))
        .await
        .expect("create overdue org A login request");
    let b_live = store_b
        .create(&login_request("claude", "task-b", None))
        .await
        .expect("create org B login request in a signed transaction");
    log.record(format_args!(
        "a_live={a_live:?} a_overdue={a_overdue:?} b_live={b_live:?}"
    ));
    assert_eq!(a_live.status, LoginStatus::Pending);
    assert_eq!(a_live.task_id.as_deref(), Some("task-a"));
    assert!(
        a_live.created_at.ends_with('Z') && a_live.created_at.len() == 24,
        "created_at must be the ISO-8601 millisecond UTC form: {}",
        a_live.created_at
    );
    assert_eq!(
        a_overdue.expires_at.as_deref(),
        Some("2020-01-01T00:00:00.000Z")
    );

    // Own-org reads round-trip; the other org sees nothing of org A.
    let fetched = store_a
        .get(a_live.id)
        .await
        .expect("get own login request")
        .expect("own login request is visible");
    assert_eq!(fetched.provider, "gemini");
    assert_eq!(fetched.created_at, a_live.created_at);
    let listed_a: Vec<String> = store_a
        .list(&LoginRequestFilter::default())
        .await
        .expect("list org A login requests")
        .into_iter()
        .map(|record| record.provider)
        .collect();
    let listed_a_task: Vec<String> = store_a
        .list(&LoginRequestFilter {
            task_id: Some("task-a".to_string()),
            status: Some(LoginStatus::Pending),
            limit: Some(1),
            ..Default::default()
        })
        .await
        .expect("filter org A login requests")
        .into_iter()
        .map(|record| record.provider)
        .collect();
    let listed_b: Vec<String> = store_b
        .list(&LoginRequestFilter::default())
        .await
        .expect("list org B login requests")
        .into_iter()
        .map(|record| record.provider)
        .collect();
    let foreign_get = store_b.get(a_live.id).await.expect("get org A request as org B");
    let foreign_transition = store_b
        .complete(a_live.id)
        .await
        .map(|record| record.status)
        .map_err(|error| error.to_string());
    let foreign_expired = store_b.expire_overdue().await.expect("expire as org B");
    log.record(format_args!(
        "listed_a={listed_a:?} listed_a_task={listed_a_task:?} listed_b={listed_b:?} \
         foreign_get={foreign_get:?} foreign_transition={foreign_transition:?} \
         foreign_expired={foreign_expired}"
    ));
    assert_eq!(
        listed_a.len(),
        2,
        "org A lists exactly its own two requests"
    );
    assert!(listed_a.contains(&"gemini".to_string()) && listed_a.contains(&"chatgpt".to_string()));
    assert_eq!(
        listed_a_task.len(),
        1,
        "filters and LIMIT apply within org A"
    );
    assert_eq!(listed_b, vec!["claude".to_string()]);
    assert!(
        foreign_get.is_none(),
        "org B must not read the org A request"
    );
    let not_found = format!("Login request {} not found", a_live.id);
    assert!(
        foreign_transition.as_ref().is_err_and(|error| error.contains(&not_found)),
        "org B must not transition the org A request: {foreign_transition:?}"
    );
    assert_eq!(
        foreign_expired, 0,
        "org B must not expire the org A request"
    );

    // Own-org transitions: the status guard and the completion stamp hold.
    let completed = store_a.complete(a_live.id).await.expect("complete own request");
    assert_eq!(completed.status, LoginStatus::Completed);
    assert!(
        completed.completed_at.as_deref().is_some_and(|stamp| stamp.ends_with('Z')),
        "completion stamps completed_at: {completed:?}"
    );
    let again = store_a.withdraw(a_live.id).await.map_err(|error| error.to_string());
    assert!(
        again.as_ref().is_err_and(|error| error.contains("Cannot transition")),
        "a terminal request must not transition again: {again:?}"
    );
    assert_eq!(
        store_a.expire_overdue().await.expect("expire own overdue"),
        1
    );
    assert_eq!(
        store_a
            .get(a_overdue.id)
            .await
            .expect("read expired request")
            .map(|record| record.status),
        Some(LoginStatus::Expired)
    );
    assert_eq!(
        store_b
            .get(b_live.id)
            .await
            .expect("read org B request")
            .map(|record| record.status),
        Some(LoginStatus::Pending),
        "org A's transitions must leave org B untouched"
    );

    // The request login without a signed org context reads nothing: the
    // database, not the store's WHERE clause, isolates the table.
    let unsigned: Vec<String> = sqlx::query_scalar("SELECT provider FROM login_requests")
        .fetch_all(request_db.pool())
        .await
        .expect("unsigned request-login read");
    let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM login_requests")
        .fetch_one(&owner)
        .await
        .expect("count login requests through the migration identity");
    log.record(format_args!("unsigned={unsigned:?} stored={stored}"));
    assert!(
        unsigned.is_empty(),
        "an unsigned request must read no login request"
    );
    assert_eq!(stored, 3, "every created login request must be persisted");

    request_db.pool().close().await;
    owner.close().await;
    cluster_admin.close().await;
    fixture.release().await;
}

/// One isolated full-current database whose product request `Database`
/// connects through the actual non-owner request login with the platform's
/// signed org context, plus the migration identity for seeding and the two
/// organizations the executor-policy proofs use.
struct ExecutorPolicyFixture {
    guard: RequestRoleFixtureGuard,
    cluster_admin: sqlx::PgPool,
    owner: sqlx::AnyPool,
    request_db: Database,
    org_a: String,
    org_b: String,
}

async fn executor_policy_fixture(label: &str) -> ExecutorPolicyFixture {
    sqlx::any::install_default_drivers();
    let admin_url = required_postgres_url();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let database_name = format!("ah{label}_{suffix}");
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
    // A failing assertion must not leave this fixture's owner in the shared
    // crypto executor (every later hosted test in the cluster would fail).
    let guard = RequestRoleFixtureGuard {
        admin_url: admin_url.clone(),
        database: database_name.clone(),
        names: names.clone(),
        released: false,
    };
    run_migration(MigrationConfig {
        migration_database_url: url.clone(),
        org_context_key: ah_platform_api::test_support::org_context_key_for_tests(),
        hosted_migrator: ah_platform_api::test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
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
    seed_org(&owner, &org_a, &format!("{label}-a-{suffix}")).await;
    seed_org(&owner, &org_b, &format!("{label}-b-{suffix}")).await;
    let request_url =
        ah_platform_api::test_support::prepare_request_login(&owner, &url, &names).await;
    let signer = ah_platform_api::test_support::org_context_signer_for_names(&names);
    let request_db = Database::connect_existing_postgres(&request_url, &PoolConfig::default())
        .await
        .expect("connect as prepared request login")
        .with_tenant_transaction_context(Arc::new(PlatformTenantTransactionContext { signer }));
    let identity: String = sqlx::query_scalar("SELECT session_user::text")
        .fetch_one(request_db.pool())
        .await
        .expect("read serving identity");
    assert_eq!(identity, names.request);
    ExecutorPolicyFixture {
        guard,
        cluster_admin,
        owner,
        request_db,
        org_a,
        org_b,
    }
}

impl ExecutorPolicyFixture {
    /// Write an org's executor policy through the migration identity: no
    /// hosted request path writes the table, and the request role cannot.
    async fn set_policy(&self, org_id: &str, allowed: bool, name: &str, version: &str, epoch: i64) {
        sqlx::query(
            "INSERT INTO org_executor_policies \
               (org_id, self_enroll_allowed, policy_name, policy_version, access_epoch) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (org_id) DO UPDATE SET \
               self_enroll_allowed = excluded.self_enroll_allowed, \
               policy_name = excluded.policy_name, \
               policy_version = excluded.policy_version, \
               access_epoch = excluded.access_epoch",
        )
        .bind(org_id)
        .bind(i32::from(allowed))
        .bind(name)
        .bind(version)
        .bind(epoch)
        .execute(&self.owner)
        .await
        .expect("write the org executor policy through the migration identity");
    }

    /// The hosted background database exactly as `real_hosted` dependency
    /// construction opens it from `AH_WORKER_DATABASE_URL`: the product
    /// session delivery worker login that `ah-migrate` created (inheriting
    /// the platform worker's audited cross-organization policies), with no
    /// tenant transaction context. Only the credential is provisioned here,
    /// as a deployment does out of band; no grant or policy is touched.
    async fn worker_database(&self) -> Database {
        let delivery_worker =
            ah_local_db::hosted_session_delivery_worker_role(&self.guard.names.worker)
                .expect("derive the delivery worker role");
        let password = "delivery-worker-test-password";
        sqlx::raw_sql(&format!(
            "ALTER ROLE {delivery_worker} LOGIN PASSWORD '{password}'; \
             ALTER ROLE {delivery_worker} SET search_path = public"
        ))
        .execute(&self.owner)
        .await
        .expect("give the delivery worker role a login credential");
        let mut url = url::Url::parse(&database_url(&self.guard.admin_url, &self.guard.database))
            .expect("worker URL");
        url.set_username(&delivery_worker).expect("worker user");
        url.set_password(Some(password)).expect("worker password");
        let worker = Database::connect_existing_postgres(url.as_str(), &PoolConfig::default())
            .await
            .expect("connect as the delivery worker login");
        let identity: String = sqlx::query_scalar("SELECT session_user::text")
            .fetch_one(worker.pool())
            .await
            .expect("read the worker identity");
        assert_eq!(identity, delivery_worker);
        assert!(
            !worker.has_tenant_transaction_context(),
            "the background database has no tenant transaction context"
        );
        worker
    }

    async fn stored_decisions(&self) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM policy_decision_log")
            .fetch_one(&self.owner)
            .await
            .expect("count decisions through the migration identity")
    }

    async fn release(mut self) {
        self.request_db.pool().close().await;
        self.owner.close().await;
        self.cluster_admin.close().await;
        self.guard.release().await;
    }
}

/// A Fleet Balance remedy record `n` of `action` (FBAL-M4), offered.
fn fleet_remedy(n: u8, action: &str) -> ah_rest_api_contract::fleet_remedies::Remedy {
    use ah_rest_api_contract::fleet_remedies::{
        Remedy, RemedyAutonomy, RemedyCategory, RemedyId, RemedyOption, RemedyStatus,
    };
    let created = chrono::Utc::now();
    Remedy {
        id: RemedyId::from_parts(created.timestamp_millis(), [n; 10]),
        kind: RemedyCategory::of_action(action).expect("catalogue name"),
        action: action.to_string(),
        pool: "any".to_string(),
        condition: "balance:deficit:any:compute".to_string(),
        options: vec![RemedyOption {
            effect_sessions: 4.0,
            time_to_effect_seconds: 600,
            price: None,
            detail: serde_json::json!({}),
        }],
        autonomy: RemedyAutonomy::Prepare,
        status: RemedyStatus::Offered,
        accepted_by: None,
        accepted_option: None,
        accepted_at: None,
        evidence: Vec::new(),
        created_at: created,
        updated_at: created,
        summary: "Get more throughput by testing".to_string(),
        runs_inline: false,
        href: None,
    }
}

/// FBAL-M4 (Hosted-Tenant-Isolation.md, "a cross-tenant negative test
/// through the real request login"): the Fleet Balance remedies, their
/// snoozes and rules (`fleet_remedies`, `fleet_remedy_snoozes`,
/// `fleet_remedy_rules`) are under the forced tenant floor, and the
/// server's remedy store (`ah_rest_server::fleet_remedies`) reaches them
/// through the request login in the organization's signed transaction:
/// organization A inserts, lists, reads and dismisses its remedy (a snooze
/// and a rule, then the rule removed), organization B sees and changes none
/// of it, and an unsigned request reads nothing of any of the three tables.
#[tokio::test]
async fn fleet_remedies_use_signed_request_role_transactions() {
    use ah_rest_api_contract::fleet_remedies::{RemedyQuery, RemedyStatus};
    use ah_rest_server::fleet_remedies::{self, Dismissal, RemedyError, RemedyEvents};

    let mut log = FailureLog::new("draft-store-request-role-pg", "fleet-remedies");
    let fixture = executor_policy_fixture("fleetremedies").await;
    let db = &fixture.request_db;
    let events = RemedyEvents::default();
    let (org_a, org_b) = (fixture.org_a.clone(), fixture.org_b.clone());

    // The three relations carry the forced floor.
    for table in [
        "fleet_remedies",
        "fleet_remedy_snoozes",
        "fleet_remedy_rules",
    ] {
        let (enabled, forced): (bool, bool) = sqlx::query_as(&format!(
            "SELECT relrowsecurity, relforcerowsecurity FROM pg_catalog.pg_class \
             WHERE oid = 'public.{table}'::regclass"
        ))
        .fetch_one(&fixture.owner)
        .await
        .expect("inspect the RLS posture");
        log.record(format_args!("{table}: enabled={enabled} forced={forced}"));
        assert!(enabled && forced, "{table} must be ENABLE+FORCE RLS");
    }

    let of_a = fleet_remedy(1, "compute.rent_managed");
    let of_b = fleet_remedy(2, "backlog.hunt");
    fleet_remedies::insert(db, &events, &org_a, &of_a, Some(0))
        .await
        .expect("org A inserts its remedy through the request login");
    fleet_remedies::insert(db, &events, &org_b, &of_b, Some(0))
        .await
        .expect("org B inserts its remedy");

    let listed_a = fleet_remedies::list(db, &org_a, &RemedyQuery::default()).await.expect("list A");
    let listed_b = fleet_remedies::list(db, &org_b, &RemedyQuery::default()).await.expect("list B");
    log.record(format_args!("listed_a={listed_a:?} listed_b={listed_b:?}"));
    assert_eq!(
        listed_a,
        vec![of_a.clone()],
        "A lists exactly its own remedy"
    );
    assert_eq!(
        listed_b,
        vec![of_b.clone()],
        "B lists exactly its own remedy"
    );
    assert_eq!(
        fleet_remedies::get(db, &org_b, of_a.id.as_str()).await.expect("get as B"),
        None,
        "B must not read A's remedy"
    );
    let dismissal = Dismissal {
        snooze: chrono::Duration::hours(24),
        rule: true,
        by: "alice".to_string(),
    };
    let foreign = fleet_remedies::dismiss(
        db,
        &events,
        &org_b,
        of_a.id.as_str(),
        &dismissal,
        chrono::Utc::now(),
    )
    .await;
    assert!(
        matches!(foreign, Err(RemedyError::NotFound(_))),
        "B must not dismiss A's remedy: {foreign:?}"
    );

    let dismissed = fleet_remedies::dismiss(
        db,
        &events,
        &org_a,
        of_a.id.as_str(),
        &dismissal,
        chrono::Utc::now(),
    )
    .await
    .expect("A dismisses its remedy through the request login");
    assert_eq!(dismissed.status, RemedyStatus::Dismissed);

    {
        let mut tx = db.begin_tenant_tx(&org_a).await.expect("A's signed transaction");
        assert!(
            FleetRemedies::snoozed_until(tx.as_mut(), &org_a, "any", "compute.rent_managed")
                .await
                .expect("A reads its snooze")
                .is_some()
        );
        assert!(
            FleetRemedies::remove_rule(tx.as_mut(), &org_a, "any", "compute.rent_managed")
                .await
                .expect("A removes its rule (DELETE through the request login)")
        );
        tx.commit().await.expect("commit A");
    }
    {
        let mut tx = db.begin_tenant_tx(&org_b).await.expect("B's signed transaction");
        assert_eq!(
            FleetRemedies::snoozed_until(tx.as_mut(), &org_b, "any", "compute.rent_managed")
                .await
                .expect("B reads"),
            None,
            "B must not read A's snooze"
        );
        // Even naming A's organization, B's signed transaction reaches no
        // row of it: the database, not the WHERE clause, isolates.
        assert_eq!(
            FleetRemedies::find(tx.as_mut(), &org_a, of_a.id.as_str()).await.expect("find"),
            None,
            "B's transaction must not read A's row by naming A"
        );
        assert!(
            FleetRemedies::list(tx.as_mut(), &org_a, &Default::default())
                .await
                .expect("list")
                .is_empty()
        );
        tx.commit().await.expect("commit B");
    }

    // Unsigned, the request login reads nothing of the three tables.
    for table in [
        "fleet_remedies",
        "fleet_remedy_snoozes",
        "fleet_remedy_rules",
    ] {
        let unsigned: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
            .fetch_one(db.pool())
            .await
            .expect("unsigned request-login read");
        log.record(format_args!("unsigned {table}: {unsigned}"));
        assert_eq!(
            unsigned, 0,
            "an unsigned request must read no row of {table}"
        );
    }
    let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM fleet_remedies")
        .fetch_one(&fixture.owner)
        .await
        .expect("count through the migration identity");
    assert_eq!(stored, 2, "both remedies are persisted");

    fixture.release().await;
}

/// FBAL-M4 (Hosted-Tenant-Isolation.md, "a cross-tenant negative test
/// through the real request login"): the fleet balance history
/// (`fleet_balance_samples`, `fleet_balance_rollups`, `fleet_balance_waste`)
/// is under the forced tenant floor, and its store reaches it through the
/// request login in the organization's signed transaction: organization A
/// records and reads its samples, rollups and waste, prunes them, organization
/// B sees and removes none of them, even naming A, and an unsigned request
/// reads nothing of any of the three tables.
#[tokio::test]
async fn fleet_balance_history_uses_signed_request_role_transactions() {
    use ah_local_db::{BalanceRollupRow, BalanceSampleRow, FleetBalanceHistory, WasteRow};

    let mut log = FailureLog::new("draft-store-request-role-pg", "fleet-balance-history");
    let fixture = executor_policy_fixture("fleethistory").await;
    let db = &fixture.request_db;
    let (org_a, org_b) = (fixture.org_a.clone(), fixture.org_b.clone());
    const TABLES: [&str; 3] = [
        "fleet_balance_rollups",
        "fleet_balance_samples",
        "fleet_balance_waste",
    ];
    for table in TABLES {
        let (enabled, forced): (bool, bool) = sqlx::query_as(&format!(
            "SELECT relrowsecurity, relforcerowsecurity FROM pg_catalog.pg_class \
             WHERE oid = 'public.{table}'::regclass"
        ))
        .fetch_one(&fixture.owner)
        .await
        .expect("inspect the RLS posture");
        log.record(format_args!("{table}: enabled={enabled} forced={forced}"));
        assert!(enabled && forced, "{table} must be ENABLE+FORCE RLS");
    }

    let at = "2026-12-11T10:00:00.000000Z";
    let sample = BalanceSampleRow {
        pool: "any".to_string(),
        at: at.to_string(),
        document: "{}".to_string(),
    };
    let rollup = BalanceRollupRow {
        pool: "any".to_string(),
        hour: at.to_string(),
        samples: 12,
        document: "{}".to_string(),
    };
    let waste = WasteRow {
        kind: "quota_expired".to_string(),
        dedupe_key: "claude:a|rolling_5h|1".to_string(),
        at: at.to_string(),
        subject: "claude:a".to_string(),
        amount: 6.0,
        tag: None,
    };
    for org in [&org_a, &org_b] {
        let mut tx = db.begin_tenant_tx(org).await.expect("signed transaction");
        assert!(
            FleetBalanceHistory::insert_sample(tx.as_mut(), org, &sample)
                .await
                .expect("insert a sample through the request login")
        );
        FleetBalanceHistory::upsert_rollup(tx.as_mut(), org, &rollup)
            .await
            .expect("upsert a rollup through the request login");
        FleetBalanceHistory::upsert_rollup(tx.as_mut(), org, &rollup)
            .await
            .expect("replace it (UPDATE through the request login)");
        assert!(
            FleetBalanceHistory::record_waste(tx.as_mut(), org, &waste)
                .await
                .expect("record waste through the request login")
        );
        tx.commit().await.expect("commit");
    }

    {
        // B's signed transaction, naming A: nothing of A's is read or removed.
        let mut tx = db.begin_tenant_tx(&org_b).await.expect("B's signed transaction");
        let (from, to) = ("0000", "9999");
        assert!(
            FleetBalanceHistory::samples(tx.as_mut(), &org_a, "any", from, to)
                .await
                .expect("read")
                .is_empty()
        );
        assert!(
            FleetBalanceHistory::rollups(tx.as_mut(), &org_a, "any", "", to)
                .await
                .expect("read")
                .is_empty()
        );
        assert!(
            FleetBalanceHistory::waste(tx.as_mut(), &org_a, from, to)
                .await
                .expect("read")
                .is_empty()
        );
        assert_eq!(
            FleetBalanceHistory::delete_samples_before(tx.as_mut(), &org_a, to)
                .await
                .expect("delete"),
            0
        );
        assert_eq!(
            FleetBalanceHistory::prune_before(tx.as_mut(), &org_a, to).await.expect("prune"),
            (0, 0)
        );
        tx.commit().await.expect("commit B");
    }
    {
        // A reads its own and prunes it (DELETE through the request login).
        let mut tx = db.begin_tenant_tx(&org_a).await.expect("A's signed transaction");
        assert_eq!(
            FleetBalanceHistory::samples(tx.as_mut(), &org_a, "any", "0000", "9999")
                .await
                .expect("read")
                .len(),
            1
        );
        assert_eq!(
            FleetBalanceHistory::delete_samples_before(tx.as_mut(), &org_a, "9999")
                .await
                .expect("delete own samples"),
            1
        );
        assert_eq!(
            FleetBalanceHistory::prune_before(tx.as_mut(), &org_a, "9999")
                .await
                .expect("prune own"),
            (1, 1)
        );
        tx.commit().await.expect("commit A");
    }

    for table in TABLES {
        let unsigned: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
            .fetch_one(db.pool())
            .await
            .expect("unsigned request-login read");
        log.record(format_args!("unsigned {table}: {unsigned}"));
        assert_eq!(
            unsigned, 0,
            "an unsigned request must read no row of {table}"
        );
        let stored: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
            .fetch_one(&fixture.owner)
            .await
            .expect("count through the migration identity");
        assert_eq!(stored, 1, "B's {table} row is untouched");
    }

    fixture.release().await;
}

fn decision_for(org_id: &str, actor: &str, allow: bool, decided_at: i64) -> PolicyDecision {
    PolicyDecision {
        org_id: org_id.to_string(),
        decision_id: uuid::Uuid::new_v4().to_string(),
        request_id: format!("request-{decided_at}"),
        actor_id_hash: hash_actor(org_id, actor),
        executor_id: Some("byo-device".to_string()),
        verb: "executor.self_enroll".to_string(),
        decision: if allow {
            PolicyDecisionOutcome::Allow
        } else {
            PolicyDecisionOutcome::Deny
        },
        reason_code: if allow { "granted" } else { "refused" }.to_string(),
        policy_version: "v1".to_string(),
        access_epoch: 3,
        trace_id: "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01".to_string(),
        decided_at,
        detail: None,
    }
}

/// `OrgExecutorPolicyStore` and `PolicyDecisionLogStore` through the actual
/// non-owner request login under forced RLS. Each operation runs in the named
/// org's signed transaction: org A's revocation is read back exactly (an
/// unsigned read would see no row and fall back to the permissive default);
/// the policy writers are refused because hosted serving grants the request
/// role no write on the policy; appends interleaved across two orgs and
/// concurrent appends within one org each keep one contiguous, verifiable
/// per-org chain; and neither another org's signed transaction nor an
/// unsigned one can read, forge into, rewrite or delete org A's decisions.
#[tokio::test]
async fn executor_policy_and_decision_log_stores_use_signed_request_role_transactions() {
    let mut log = FailureLog::new(
        "draft-store-request-role-pg",
        "executor-policy-decision-log-signed-transactions",
    );
    let fixture = executor_policy_fixture("executor_policy").await;
    let (org_a, org_b) = (fixture.org_a.clone(), fixture.org_b.clone());
    let db = &fixture.request_db;
    fixture.set_policy(&org_a, false, "acme-no-personal-laptops", "v4", 7).await;

    // The revocation and the pinned epoch are read back exactly; an org with
    // no row gets the default.
    let policies = OrgExecutorPolicyStore::new(db);
    let a_policy = policies.get_or_default(&org_a).await.expect("read org A policy");
    let b_policy = policies.get_or_default(&org_b).await.expect("read org B policy");
    let refused_set = policies
        .set_self_enroll_allowed(&org_a, true, "lifted", "v5", 1)
        .await
        .map_err(|error| error.to_string());
    let refused_bump =
        policies.bump_access_epoch(&org_a, 1).await.map_err(|error| error.to_string());
    let unsigned_policies: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM org_executor_policies")
        .fetch_one(db.pool())
        .await
        .expect("unsigned request-login policy read");
    log.record(format_args!(
        "a_policy={a_policy:?} b_policy={b_policy:?} refused_set={refused_set:?} \
         refused_bump={refused_bump:?} unsigned_policies={unsigned_policies}"
    ));
    assert_eq!(
        a_policy,
        OrgExecutorPolicy {
            org_id: org_a.clone(),
            self_enroll_allowed: false,
            policy_name: "acme-no-personal-laptops".to_string(),
            policy_version: "v4".to_string(),
            access_epoch: 7,
        },
        "org A's revocation and epoch must be read through the signed transaction"
    );
    assert_eq!(b_policy, OrgExecutorPolicy::defaults_for(&org_b));
    for refused in [&refused_set.map(|_| ()), &refused_bump.map(|_| ())] {
        assert!(
            refused.as_ref().is_err_and(|error| error.contains("permission denied")),
            "hosted serving must not let a request write the executor policy: {refused:?}"
        );
    }
    assert_eq!(
        policies.get_or_default(&org_a).await.expect("re-read org A policy"),
        a_policy,
        "the refused writes must leave org A's policy untouched"
    );
    assert_eq!(
        unsigned_policies, 0,
        "an unsigned request must read no executor policy"
    );

    // Interleaved appends: each org's chain starts at its own genesis and
    // links only its own rows.
    let decisions = PolicyDecisionLogStore::new(db);
    let mut appended = Vec::new();
    for (index, org_id) in [&org_a, &org_b, &org_a, &org_b, &org_a].into_iter().enumerate() {
        let decision = decision_for(org_id, "user-alice", index != 2, 1_000 + index as i64);
        let row = decisions.append(&decision).await.expect("append in a signed transaction");
        appended.push((org_id.clone(), row.seq, row.prev_hash, row.event_hash));
    }
    let a_rows = decisions.list_for_tenant(&org_a).await.expect("list org A chain");
    let b_rows = decisions.list_for_tenant(&org_b).await.expect("list org B chain");
    log.record(format_args!(
        "appended seqs={:?} a_seqs={:?} b_seqs={:?}",
        appended
            .iter()
            .map(|(org, seq, _, _)| (org == &org_a, *seq))
            .collect::<Vec<_>>(),
        a_rows.iter().map(|row| row.seq).collect::<Vec<_>>(),
        b_rows.iter().map(|row| row.seq).collect::<Vec<_>>(),
    ));
    assert_eq!(
        appended
            .iter()
            .map(|(org, seq, _, _)| (org == &org_a, *seq))
            .collect::<Vec<_>>(),
        vec![(true, 1), (false, 1), (true, 2), (false, 2), (true, 3)],
        "each org allocates its own contiguous seq"
    );
    assert_eq!(appended[0].2, GENESIS_PREV_HASH.to_vec());
    assert_eq!(appended[1].2, GENESIS_PREV_HASH.to_vec());
    assert_eq!(appended[2].2, appended[0].3, "org A links to its own head");
    assert_eq!(appended[3].2, appended[1].3, "org B links to its own head");
    assert_eq!(appended[4].2, appended[2].3);
    assert!(a_rows.iter().all(|row| row.org_id == org_a) && a_rows.len() == 3);
    assert!(b_rows.iter().all(|row| row.org_id == org_b) && b_rows.len() == 2);
    assert_eq!(
        decisions.verify_chain(&org_a).await.expect("verify A"),
        Ok(())
    );
    assert_eq!(
        decisions.verify_chain(&org_b).await.expect("verify B"),
        Ok(())
    );
    let alice_a = hash_actor(&org_a, "user-alice");
    assert_eq!(
        decisions
            .count_allows_since(&org_a, &alice_a, "executor.self_enroll", 0)
            .await
            .expect("count org A allows"),
        2,
        "the rate-limit count sees org A's own allows"
    );

    // Concurrent appends for one org serialize on the per-org append lock:
    // every one succeeds and the chain stays contiguous and verifiable. The
    // pool is warmed first so the appends really overlap instead of queueing
    // behind connection setup; each round's eight appends then read the head
    // at the same time unless the lock serializes them.
    let warm = futures::future::join_all((0..8).map(|_| db.pool().acquire())).await;
    for connection in warm {
        drop(connection.expect("warm a request-login connection"));
    }
    let mut concurrent_seqs = Vec::new();
    for round in 0..3 {
        let concurrent = futures::future::join_all((0..8).map(|index| {
            let decision = decision_for(&org_a, "user-bob", true, 2_000 + round * 8 + index);
            let decisions = PolicyDecisionLogStore::new(db);
            async move { decisions.append(&decision).await.map(|row| row.seq) }
        }))
        .await;
        for result in &concurrent {
            match result {
                Ok(seq) => concurrent_seqs.push(*seq),
                Err(error) => panic!("a concurrent append must wait, not fail: {error}"),
            }
        }
    }
    concurrent_seqs.sort_unstable();
    log.record(format_args!("concurrent seqs={concurrent_seqs:?}"));
    assert_eq!(concurrent_seqs, (4..=27).collect::<Vec<i64>>());
    assert_eq!(
        decisions.verify_chain(&org_a).await.expect("verify A after concurrency"),
        Ok(())
    );

    // Another org's signed transaction and an unsigned one see nothing of
    // org A, cannot forge into its chain, and nobody can rewrite or delete a
    // recorded decision, not even for its own org.
    let mut signed_b = db.begin_tenant_tx(&org_b).await.expect("begin signed org B tx");
    let foreign_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM policy_decision_log WHERE org_id = $1")
            .bind(&org_a)
            .fetch_one(signed_b.as_mut())
            .await
            .expect("count org A decisions as org B");
    signed_b.rollback().await.expect("rollback org B read");
    let mut probes = Vec::new();
    for (label, org, statement) in [
        (
            "b forges into a",
            Some(&org_b),
            "INSERT INTO policy_decision_log (org_id, seq, decision_id, request_id, \
             actor_id_hash, verb, decision, reason_code, policy_version, access_epoch, \
             trace_id, decided_at, prev_hash, event_hash) \
             SELECT $1, 99, 'forged', 'forged', 'forged', 'executor.self_enroll', 'allow', \
                    'forged', 'v1', 0, 'forged', 0, event_hash, event_hash \
             FROM policy_decision_log LIMIT 1",
        ),
        (
            "b rewrites own",
            Some(&org_b),
            "UPDATE policy_decision_log SET decision = 'deny' WHERE org_id <> $1",
        ),
        (
            "b deletes own",
            Some(&org_b),
            "DELETE FROM policy_decision_log WHERE org_id <> $1",
        ),
        (
            "a rewrites own",
            Some(&org_a),
            "UPDATE policy_decision_log SET decision = 'deny' WHERE org_id = $1",
        ),
        (
            "a deletes own",
            Some(&org_a),
            "DELETE FROM policy_decision_log WHERE org_id = $1",
        ),
        (
            "unsigned forges into a",
            None,
            "INSERT INTO policy_decision_log (org_id, seq, decision_id, request_id, \
             actor_id_hash, verb, decision, reason_code, policy_version, access_epoch, \
             trace_id, decided_at, prev_hash, event_hash) \
             VALUES ($1, 99, 'forged', 'forged', 'forged', 'executor.self_enroll', 'allow', \
                     'forged', 'v1', 0, 'forged', 0, '\\x00', '\\x00')",
        ),
    ] {
        let mut tx = match org {
            Some(org) => db.begin_tenant_tx(org).await.expect("begin signed probe tx"),
            None => db.pool().begin().await.expect("begin unsigned probe tx"),
        };
        let outcome = sqlx::query(statement)
            .bind(&org_a)
            .execute(tx.as_mut())
            .await
            .map(|done| done.rows_affected())
            .map_err(|error| error.to_string());
        tx.rollback().await.expect("rollback probe");
        probes.push((label, outcome));
    }
    let unsigned_decisions: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM policy_decision_log")
        .fetch_one(db.pool())
        .await
        .expect("unsigned request-login decision read");
    let stored = fixture.stored_decisions().await;
    log.record(format_args!(
        "foreign_count={foreign_count} probes={probes:?} unsigned={unsigned_decisions} \
         stored={stored}"
    ));
    assert_eq!(foreign_count, 0, "org B must not count org A's decisions");
    for (label, outcome) in &probes {
        let expected = if label.contains("forges") {
            "row-level security"
        } else {
            "permission denied"
        };
        assert!(
            outcome.as_ref().is_err_and(|error| error.contains(expected)),
            "`{label}` must be refused with `{expected}`: {outcome:?}"
        );
    }
    assert_eq!(
        unsigned_decisions, 0,
        "an unsigned request must read no decision"
    );
    assert_eq!(stored, 29, "every appended decision must be persisted");
    assert_eq!(
        decisions.verify_chain(&org_a).await.expect("verify A"),
        Ok(())
    );
    assert_eq!(
        decisions.verify_chain(&org_b).await.expect("verify B"),
        Ok(())
    );

    fixture.release().await;
}

fn self_enroll_request(device_id: &str) -> SelfEnrollRequest {
    SelfEnrollRequest {
        device_id: device_id.to_string(),
        device_name: Some("alice-laptop".to_string()),
        platform: Some(SelfEnrollPlatform {
            os: Some("linux".to_string()),
            arch: Some("x86_64".to_string()),
            version: Some("6.8".to_string()),
        }),
    }
}

/// Call the production `POST /executors/self-enroll` handler for `org_id`.
async fn hosted_self_enroll(
    state: &AppState,
    org_id: &str,
    user_id: &str,
    device_id: &str,
) -> (StatusCode, serde_json::Value) {
    let response = self_enroll(
        Extension(TenantContext::new(
            TenantId::new(org_id.to_string()).expect("valid org id"),
        )),
        Extension(AuthenticatedTenantPrincipal {
            user_id: Some(user_id.to_string()),
            role: Some("viewer".to_string()),
        }),
        State(state.clone()),
        HeaderMap::new(),
        Json(self_enroll_request(device_id)),
    )
    .await;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read self-enroll response body");
    let body = serde_json::from_slice(&bytes).unwrap_or_else(|error| {
        panic!(
            "decode self-enroll body {}: {error}",
            String::from_utf8_lossy(&bytes)
        )
    });
    (status, body)
}

/// Fail-open regressions for the hosted self-enroll decision path, driven
/// through the production handler with `AppState::db` on the actual
/// non-owner request login under forced RLS.
///
/// 1. Org A has revoked `executor.self_enroll` at `access_epoch` 7. The
///    handler must refuse with the policy's name, and the denial must pin
///    epoch 7. An unsigned policy read would see no row, fall back to the
///    default policy (self-enroll allowed, epoch 0) and mint.
/// 2. Org A then allows self-enrollment with a budget of two mints per user
///    per minute. The rate-limit count must see org A's own ALLOW decisions
///    and refuse the third mint. An unsigned count would read 0 and mint
///    without limit.
///
/// Every decision lands in org A's own chain, which stays verifiable, and
/// org B's chain is untouched.
#[tokio::test]
async fn hosted_self_enroll_fails_closed_on_revocation_and_rate_limit_through_request_role() {
    let mut log = FailureLog::new(
        "draft-store-request-role-pg",
        "hosted-self-enroll-revocation-and-rate-limit",
    );
    let fixture = executor_policy_fixture("self_enroll").await;
    let (org_a, org_b) = (fixture.org_a.clone(), fixture.org_b.clone());

    let mut config = ServerConfig::default();
    config.platform.byo_executor_enabled = true;
    config.platform.executor_gateway_url = Some("https://exec.agent-harbor.test:443".to_string());
    config.platform.self_enroll_mints_per_minute = Some(2);
    let mut state = MockServerDependencies::new(config)
        .await
        .expect("mock dependencies")
        .into_state();
    // The decision path's database is the hosted request login: every policy
    // read, rate-limit count and decision append goes through it.
    state.db = Arc::new(fixture.request_db.clone());

    // (1) Revocation.
    fixture.set_policy(&org_a, false, "acme-no-personal-laptops", "v4", 7).await;
    let (revoked_status, revoked_body) = hosted_self_enroll(
        &state,
        &org_a,
        "user-alice",
        "0123456789abcdef0123456789abcdef",
    )
    .await;
    log.record(format_args!(
        "revoked: status={revoked_status} body={revoked_body}"
    ));
    assert_eq!(
        (revoked_status, revoked_body["error"].as_str()),
        (StatusCode::FORBIDDEN, Some("self_enroll_forbidden")),
        "org A's revocation must refuse self-enrollment: {revoked_body}"
    );
    assert!(
        revoked_body["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("acme-no-personal-laptops")),
        "the refusal must name the revoking policy: {revoked_body}"
    );

    // (2) Rate limit, after an administrator lifts the revocation.
    fixture.set_policy(&org_a, true, "acme-personal-laptops-ok", "v5", 8).await;
    let mut minted = Vec::new();
    for device in [
        "11111111111111111111111111111111",
        "22222222222222222222222222222222",
        "33333333333333333333333333333333",
    ] {
        let (status, body) = hosted_self_enroll(&state, &org_a, "user-alice", device).await;
        log.record(format_args!("mint {device}: status={status} body={body}"));
        minted.push((status, body["error"].as_str().map(str::to_string)));
    }
    assert_eq!(
        minted,
        vec![
            (StatusCode::OK, None),
            (StatusCode::OK, None),
            (
                StatusCode::TOO_MANY_REQUESTS,
                Some("self_enroll_rate_limited".to_string())
            ),
        ],
        "org A's own ALLOW decisions must count toward its rate limit"
    );

    let decisions = PolicyDecisionLogStore::new(&fixture.request_db);
    let a_rows = decisions.list_for_tenant(&org_a).await.expect("list org A decisions");
    let recorded: Vec<(i64, String, String, String, i64)> = a_rows
        .iter()
        .map(|row| {
            (
                row.seq,
                row.decision.as_str().to_string(),
                row.reason_code.clone(),
                row.policy_version.clone(),
                row.access_epoch,
            )
        })
        .collect();
    let b_rows = decisions.list_for_tenant(&org_b).await.expect("list org B decisions");
    log.record(format_args!(
        "org A decisions={recorded:?} org B rows={}",
        b_rows.len()
    ));
    assert_eq!(
        recorded,
        vec![
            (
                1,
                "deny".to_string(),
                "self_enroll_forbidden".to_string(),
                "v4".to_string(),
                7
            ),
            (
                2,
                "allow".to_string(),
                "self_enroll_granted".to_string(),
                "v5".to_string(),
                8
            ),
            (
                3,
                "allow".to_string(),
                "self_enroll_granted".to_string(),
                "v5".to_string(),
                8
            ),
            (
                4,
                "deny".to_string(),
                "self_enroll_rate_limited".to_string(),
                "v5".to_string(),
                8
            ),
        ],
        "every decision must be recorded in org A's chain with the policy actually in force"
    );
    assert!(
        a_rows.iter().all(|row| row.actor_id_hash == hash_actor(&org_a, "user-alice")),
        "every row must carry the tenant-scoped actor pseudonym"
    );
    assert_eq!(
        decisions.verify_chain(&org_a).await.expect("verify A"),
        Ok(())
    );
    assert!(b_rows.is_empty(), "org B's chain must be untouched");

    fixture.release().await;
}

/// Read `issued_svids` through the migration identity (the superuser here),
/// which sees every organization's rows, sorted.
async fn stored_svids(owner: &sqlx::AnyPool) -> Vec<String> {
    let mut rows: Vec<String> = sqlx::query_scalar(
        "SELECT vm_id || ':' || tenant || ':' || COALESCE(owner_user_id, '-') || ':' \
                || CASE WHEN revoked_at IS NULL THEN 'live' ELSE 'revoked' END \
         FROM issued_svids",
    )
    .fetch_all(owner)
    .await
    .expect("read issued SVIDs through the migration identity");
    rows.sort();
    rows
}

/// Decode one production handler response.
async fn handler_json(response: axum::response::Response) -> (StatusCode, serde_json::Value) {
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read handler response body");
    let body = serde_json::from_slice(&bytes).unwrap_or_else(|error| {
        panic!(
            "decode handler body {}: {error}",
            String::from_utf8_lossy(&bytes)
        )
    });
    (status, body)
}

/// Batch 11: every `issued_svids` writer and reader of the enrollment service
/// runs in the owning organization's signed transaction, through the actual
/// non-owner request login under forced row-level security keyed on
/// `tenant`:
///
/// 1. operator mint + `jwt_token` redemption issues org A's SVID
///    (`record_issued` in org A's signed transaction);
/// 2. self-enroll mint, redemption, and the idempotency check that refuses a
///    second mint for the same device (`409 enrollment_already_active`). An
///    unsigned lookup would see no outstanding SVID and mint again;
/// 3. rotation by serial is tenant-qualified: org A rotates its own SVID, and
///    org B cannot rotate org A's serial (it reads as unknown);
/// 4. operator revocation: org B cannot revoke org A's executor (`404`), org A
///    revokes its own;
/// 5. the unsigned request pool sees no SVID at all, and org B's signed
///    transaction sees none of org A's.
#[tokio::test]
async fn hosted_enrollment_issues_rotates_and_revokes_svids_in_the_signed_org_context() {
    use ah_rest_server::handlers::executor_enrollment::{
        EnrollRequest, MintBootstrapTokenRequest, RotationError, enroll, mint_bootstrap_token,
        revoke_executor, rotate_svid_by_serial,
    };

    let mut log = FailureLog::new(
        "draft-store-request-role-pg",
        "hosted-enrollment-signed-svid-lifecycle",
    );
    let fixture = executor_policy_fixture("svid_life").await;
    let (org_a, org_b) = (fixture.org_a.clone(), fixture.org_b.clone());
    fixture.set_policy(&org_a, true, "acme-self-enroll", "v1", 1).await;

    let mut config = ServerConfig::default();
    config.platform.byo_executor_enabled = true;
    config.platform.executor_gateway_url = Some("https://exec.agent-harbor.test:443".to_string());
    let mut state = MockServerDependencies::new(config)
        .await
        .expect("mock dependencies")
        .into_state();
    let request_db = Arc::new(fixture.request_db.clone());
    state.db = Arc::clone(&request_db);
    let service =
        ah_rest_server::enrollment::EnrollmentService::new_for_tests(Arc::clone(&request_db));
    state.enrollment_service = Some(service.clone());
    let operator = |org: &str| {
        (
            Extension(TenantContext::new(
                TenantId::new(org.to_string()).expect("valid org id"),
            )),
            Extension(AuthenticatedTenantPrincipal {
                user_id: Some("user-operator".to_string()),
                role: Some("owner".to_string()),
            }),
        )
    };
    let redeem = |token: String| {
        let state = state.clone();
        async move {
            handler_json(
                enroll(
                    State(state),
                    Json(EnrollRequest {
                        method: "jwt_token".to_string(),
                        proof: serde_json::json!({ "token": token }),
                        vm_id_hint: None,
                    }),
                )
                .await,
            )
            .await
        }
    };

    // (1) Operator mint + redemption for org A.
    let (tenant, principal) = operator(&org_a);
    let (mint_status, minted) = handler_json(
        mint_bootstrap_token(
            tenant,
            principal,
            State(state.clone()),
            Json(MintBootstrapTokenRequest {
                executor_id: "build-box".to_string(),
                project_id: None,
                expires_in_seconds: None,
                team_id: None,
            }),
        )
        .await,
    )
    .await;
    assert_eq!(mint_status, StatusCode::CREATED, "operator mint: {minted}");
    let operator_executor = minted["executor_id"].as_str().expect("executor id").to_string();
    let (redeem_status, issued) =
        redeem(minted["bootstrap_token"].as_str().expect("token").to_string()).await;
    log.record(format_args!(
        "operator redemption: {redeem_status} {issued}"
    ));
    assert_eq!(redeem_status, StatusCode::OK, "redemption: {issued}");
    let operator_serial = issued["serial_hex"].as_str().expect("serial").to_string();

    // (2) Self-enroll mint, redemption and idempotency.
    let device = "44444444444444444444444444444444";
    let (first_status, first) = hosted_self_enroll(&state, &org_a, "user-alice", device).await;
    assert_eq!(first_status, StatusCode::OK, "self-enroll mint: {first}");
    let (self_redeem_status, self_issued) =
        redeem(first["bootstrap_token"].as_str().expect("token").to_string()).await;
    assert_eq!(
        self_redeem_status,
        StatusCode::OK,
        "self redemption: {self_issued}"
    );
    let (again_status, again) = hosted_self_enroll(&state, &org_a, "user-alice", device).await;
    log.record(format_args!("self-enroll again: {again_status} {again}"));
    assert_eq!(
        (again_status, again["error"].as_str()),
        (StatusCode::CONFLICT, Some("enrollment_already_active")),
        "the idempotency check must see org A's outstanding SVID: {again}"
    );

    // (3) Tenant-qualified rotation.
    let rotated = rotate_svid_by_serial(&service, &org_a, &operator_serial)
        .await
        .expect("org A rotates its own SVID");
    let foreign_rotation = rotate_svid_by_serial(&service, &org_b, &operator_serial).await;
    log.record(format_args!(
        "rotated={} foreign={foreign_rotation:?}",
        rotated.serial_hex
    ));
    assert!(
        matches!(foreign_rotation, Err(RotationError::UnknownSerial)),
        "org B must not rotate org A's serial: {foreign_rotation:?}"
    );

    // (4) Revocation.
    let revoke = |org: String, executor: String| {
        let state = state.clone();
        async move {
            let (tenant, principal) = (
                Extension(TenantContext::new(
                    TenantId::new(org).expect("valid org id"),
                )),
                Extension(AuthenticatedTenantPrincipal {
                    user_id: Some("user-operator".to_string()),
                    role: Some("owner".to_string()),
                }),
            );
            handler_json(revoke_executor(tenant, principal, State(state), Path(executor)).await)
                .await
        }
    };
    let (foreign_revoke, foreign_body) = revoke(org_b.clone(), operator_executor.clone()).await;
    let (own_revoke, own_body) = revoke(org_a.clone(), operator_executor.clone()).await;
    log.record(format_args!(
        "revoke foreign={foreign_revoke} {foreign_body} own={own_revoke} {own_body}"
    ));
    assert_eq!(foreign_revoke, StatusCode::NOT_FOUND, "{foreign_body}");
    assert_eq!(own_revoke, StatusCode::OK, "{own_body}");
    assert_eq!(
        own_body["revoked_svids"], 2,
        "the issued and the rotated SVID: {own_body}"
    );

    // (5) Visibility.
    let unsigned: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM issued_svids")
        .fetch_one(request_db.pool())
        .await
        .expect("unsigned count");
    let mut signed_b = request_db.begin_tenant_tx(&org_b).await.expect("org B transaction");
    let org_b_visible: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM issued_svids")
        .fetch_one(&mut *signed_b)
        .await
        .expect("org B count");
    signed_b.rollback().await.expect("rollback org B");
    let stored = stored_svids(&fixture.owner).await;
    log.record(format_args!(
        "unsigned={unsigned} org_b={org_b_visible} stored={stored:?}"
    ));
    assert_eq!((unsigned, org_b_visible), (0, 0));
    let self_executor = first["executor_id"].as_str().expect("self executor id");
    let mut expected_stored = vec![
        format!("{operator_executor}:{org_a}:-:revoked"),
        format!("{operator_executor}:{org_a}:-:revoked"),
        format!("{self_executor}:{org_a}:user-alice:live"),
    ];
    expected_stored.sort();
    assert_eq!(
        stored, expected_stored,
        "every SVID row must belong to org A, with the operator identity (issued and rotated)          revoked"
    );

    fixture.release().await;
}

/// Seed one queued session row for `org_id` through the migration identity.
async fn seed_session(owner: &sqlx::AnyPool, session_id: &str, org_id: &str) {
    sqlx::query(
        "INSERT INTO sessions (id, status, started_at, org_id) \
         VALUES ($1, 'queued', '2026-09-24T09:00:00Z', $2::uuid)",
    )
    .bind(session_id)
    .bind(org_id)
    .execute(owner)
    .await
    .expect("seed a session through the migration identity");
}

fn fs_snapshot_record(session_id: &str, ts: &str, reference: &str) -> FsSnapshotRecord {
    FsSnapshotRecord {
        id: 0,
        session_id: session_id.to_string(),
        ts: ts.to_string(),
        provider: "agentharborfs".to_string(),
        ref_: Some(reference.to_string()),
        path: Some(format!("/workspaces/{session_id}")),
        parent_id: None,
        metadata: Some(format!(r#"{{"label":"{reference}","kind":"snapshot"}}"#)),
    }
}

/// An unfinished cloud image intent for `provider`, as the daemon's
/// `SqliteCloudImageIntentStore` persists it.
fn cloud_image_intent_json(artifact: &str, provider: &str) -> String {
    let mut intent = CloudImageIntent::new(
        CloudImageCreateRequest {
            logical_artifact_id: artifact.to_string(),
            provider: provider.to_string(),
            source: CloudImageSource::ExistingReference {
                reference: ah_domain_types::starting_point::ProviderNativeArtifactRef {
                    provider: "oci".to_string(),
                    reference: format!("registry.example/{artifact}:main"),
                    metadata: std::collections::BTreeMap::new(),
                },
            },
            target_name: format!("ah-{artifact}"),
            primary_region: "us-east-1".to_string(),
            replica_regions: Vec::new(),
            architecture: "x86_64".to_string(),
            idempotency_token: format!("token-{artifact}"),
            tags: std::collections::BTreeMap::new(),
            retention_class: ah_domain_types::starting_point::StartingPointRetentionClass::Cache,
        },
        chrono::Utc::now(),
    );
    intent.status = CloudImageIntentStatus::RemoteCreateInFlight;
    serde_json::to_string(&intent).expect("serialize cloud image intent")
}

/// Seed an image-GC reconciliation run for `org_id` through the migration
/// identity: its only writer is the local daemon's startup pass.
async fn seed_reconciliation_run(
    owner: &sqlx::AnyPool,
    org_id: &str,
    run_id: &str,
    status: &str,
    finished_at: &str,
    stale_locks_removed: i64,
) {
    sqlx::query(
        "INSERT INTO image_gc_reconciliation_runs \
           (org_id, run_id, source, status, started_at, finished_at, dry_run, \
            adopted_in_flight_builds, deleted_orphaned_cloud_images, stale_locks_removed, \
            partial_finalizations_removed, stale_create_intents_removed, \
            reclaimed_cloud_storage_cost_micros, error_message) \
         VALUES ($1::uuid, $2, 'daemon-startup', $3, '2026-09-24T10:00:00+00:00', $4, 0, \
                 1, 2, $5, 4, 5, 6, NULL)",
    )
    .bind(org_id)
    .bind(run_id)
    .bind(status)
    .bind(finished_at)
    .bind(stale_locks_removed)
    .execute(owner)
    .await
    .expect("seed an image-GC reconciliation run through the migration identity");
}

async fn seed_cloud_image_intent(
    owner: &sqlx::AnyPool,
    org_id: &str,
    artifact: &str,
    provider: &str,
    updated_at: &str,
) {
    sqlx::query(
        "INSERT INTO cloud_image_intents (org_id, logical_artifact_id, intent_json, updated_at) \
         VALUES ($1::uuid, $2, $3, $4)",
    )
    .bind(org_id)
    .bind(artifact)
    .bind(cloud_image_intent_json(artifact, provider))
    .bind(updated_at)
    .execute(owner)
    .await
    .expect("seed a cloud image intent through the migration identity");
}

/// Batch E2: the registry of executor-held snapshots through the actual
/// non-owner request login under forced RLS. `list_by_provider` lists only the
/// signed organization's entries of that provider, and `delete_by_ref` (the
/// request role's `DELETE` on `fs_snapshots`, granted for this) removes only
/// the signed organization's entries: naming another organization's snapshot
/// deletes nothing, and an unsigned request deletes nothing either.
#[tokio::test]
async fn executor_snapshot_registry_entries_are_listed_and_deleted_per_org() {
    let mut log = FailureLog::new(
        "draft-store-request-role-pg",
        "executor-snapshot-registry-entries",
    );
    let fixture = executor_policy_fixture("fs_reg").await;
    let (org_a, org_b) = (fixture.org_a.clone(), fixture.org_b.clone());
    let tenant_a = TenantContext::new(TenantId::new(org_a.clone()).expect("org A id"));
    let tenant_b = TenantContext::new(TenantId::new(org_b.clone()).expect("org B id"));
    seed_session(&fixture.owner, "session-a", &org_a).await;
    seed_session(&fixture.owner, "session-b", &org_b).await;
    let held = |session_id: &str, reference: &str| FsSnapshotRecord {
        provider: "agentharborfs-executor".to_string(),
        ..fs_snapshot_record(session_id, "2026-10-20T10:00:00Z", reference)
    };
    let store_a = FsSnapshotStore::new(&fixture.request_db, &tenant_a);
    let store_b = FsSnapshotStore::new(&fixture.request_db, &tenant_b);
    for reference in ["a-one", "a-two"] {
        store_a
            .insert(&held("session-a", reference))
            .await
            .expect("org A records an entry");
    }
    store_a
        .insert(&fs_snapshot_record(
            "session-a",
            "2026-10-20T10:00:00Z",
            "a-local",
        ))
        .await
        .expect("org A records a server-held snapshot");
    store_b
        .insert(&held("session-b", "b-one"))
        .await
        .expect("org B records an entry");

    let refs = |records: Vec<FsSnapshotRecord>| -> Vec<String> {
        records.into_iter().filter_map(|record| record.ref_).collect()
    };
    let listed_a = refs(store_a.list_by_provider("agentharborfs-executor").await.unwrap());
    let listed_b = refs(store_b.list_by_provider("agentharborfs-executor").await.unwrap());
    let b_deletes_a = store_b
        .delete_by_ref("agentharborfs-executor", "a-one")
        .await
        .expect("org B's delete runs");
    let unsigned = sqlx::query("DELETE FROM fs_snapshots WHERE ref = 'a-one'")
        .execute(fixture.request_db.pool())
        .await
        .map(|done| done.rows_affected());
    let a_deletes_own = store_a
        .delete_by_ref("agentharborfs-executor", "a-one")
        .await
        .expect("org A deletes its own entry");
    let after_a = refs(store_a.list_by_provider("agentharborfs-executor").await.unwrap());
    let after_b = refs(store_b.list_by_provider("agentharborfs-executor").await.unwrap());
    let local_kept = store_a.find_by_ref("agentharborfs", "a-local").await.unwrap().is_some();
    log.record(format_args!(
        "listed_a={listed_a:?} listed_b={listed_b:?} b_deletes_a={b_deletes_a} \
         unsigned={unsigned:?} a_deletes_own={a_deletes_own} after_a={after_a:?} \
         after_b={after_b:?} local_kept={local_kept}"
    ));
    assert_eq!(
        listed_a,
        ["a-one", "a-two"],
        "org A lists exactly its executor entries"
    );
    assert_eq!(listed_b, ["b-one"], "org B lists exactly its own");
    assert_eq!(b_deletes_a, 0, "org B cannot delete org A's entry");
    assert_eq!(
        unsigned.ok(),
        Some(0),
        "an unsigned request deletes nothing"
    );
    assert_eq!(a_deletes_own, 1, "org A deletes its own entry");
    assert_eq!(after_a, ["a-two"]);
    assert_eq!(after_b, ["b-one"]);
    assert!(local_kept, "an entry of another provider is untouched");
    fixture.release().await;
}

/// Count every row of `table` on the request login with no org context.
async fn unsigned_request_row_count(request_db: &Database, table: &str) -> i64 {
    sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
        .fetch_one(request_db.pool())
        .await
        .unwrap_or_else(|error| panic!("unsigned count of {table}: {error}"))
}

/// `FsSnapshotStore`, `ImageGcReconciliationStore` and
/// `CloudImageIntentStatusStore` through the actual non-owner request login
/// under forced RLS. Before this port all three were unusable on PostgreSQL
/// (raw `?` placeholders, TEXT binds into UUID/TIMESTAMPTZ/JSONB columns, and
/// row decoding the `Any` driver cannot do), so the first proof is that each
/// works at all for its own org. Each operation runs in the named org's signed
/// transaction: org B never sees org A's snapshots, runs or intents, a
/// snapshot row cannot be written for another org, the daemon-only run writer
/// is refused, and an unsigned request sees nothing.
#[tokio::test]
async fn fs_snapshot_and_image_gc_stores_use_signed_request_role_transactions() {
    let mut log = FailureLog::new(
        "draft-store-request-role-pg",
        "fs-snapshot-and-image-gc-stores",
    );
    let fixture = executor_policy_fixture("fs_gc").await;
    let (org_a, org_b) = (fixture.org_a.clone(), fixture.org_b.clone());
    let tenant_a = TenantContext::new(TenantId::new(org_a.clone()).expect("org A id"));
    let tenant_b = TenantContext::new(TenantId::new(org_b.clone()).expect("org B id"));
    seed_session(&fixture.owner, "session-a", &org_a).await;
    seed_session(&fixture.owner, "session-b", &org_b).await;

    // fs_snapshots: insert and list, each in its own org's signed transaction.
    let store_a = FsSnapshotStore::new(&fixture.request_db, &tenant_a);
    let store_b = FsSnapshotStore::new(&fixture.request_db, &tenant_b);
    let later = store_a
        .insert(&fs_snapshot_record(
            "session-a",
            "2026-09-24T10:00:05.5+00:00",
            "head",
        ))
        .await
        .expect("org A inserts its later snapshot");
    let earlier = store_a
        .insert(&fs_snapshot_record(
            "session-a",
            "2026-09-24T12:00:01.123456+02:00",
            "base",
        ))
        .await
        .expect("org A inserts its earlier snapshot");
    let own_b = store_b
        .insert(&fs_snapshot_record(
            "session-b",
            "2026-09-24T10:00:00Z",
            "b-base",
        ))
        .await
        .expect("org B inserts its own snapshot");
    let listed_a: Vec<(i64, String, Option<String>, serde_json::Value)> = store_a
        .list_by_session("session-a")
        .await
        .expect("org A lists its session snapshots")
        .into_iter()
        .map(|record| {
            (
                record.id,
                record.ts,
                record.ref_,
                serde_json::from_str(record.metadata.as_deref().expect("metadata"))
                    .expect("metadata is JSON"),
            )
        })
        .collect();
    let b_reads_a = store_b.list_by_session("session-a").await.expect("org B lists session-a");
    let a_reads_b = store_a.list_by_session("session-b").await.expect("org A lists session-b");
    log.record(format_args!(
        "ids later={later} earlier={earlier} own_b={own_b} listed_a={listed_a:?} \
         b_reads_a={} a_reads_b={}",
        b_reads_a.len(),
        a_reads_b.len()
    ));
    assert_eq!(
        listed_a,
        vec![
            (
                earlier,
                "2026-09-24T10:00:01.123456Z".to_string(),
                Some("base".to_string()),
                serde_json::json!({"label": "base", "kind": "snapshot"}),
            ),
            (
                later,
                "2026-09-24T10:00:05.500000Z".to_string(),
                Some("head".to_string()),
                serde_json::json!({"label": "head", "kind": "snapshot"}),
            ),
        ],
        "org A must read back exactly its own snapshots in timestamp order"
    );
    assert!(b_reads_a.is_empty(), "org B must not see org A's snapshots");
    assert!(a_reads_b.is_empty(), "org A must not see org B's snapshots");

    // A row for another org is refused by the policy's WITH CHECK, signed or
    // not.
    let forge = "INSERT INTO fs_snapshots (org_id, session_id, provider) \
                 VALUES (CAST($1 AS UUID), 'session-a', 'forged')";
    let mut signed_b = fixture
        .request_db
        .begin_tenant_tx(&org_b)
        .await
        .expect("begin signed org B transaction");
    let forged = sqlx::query(forge)
        .bind(&org_a)
        .execute(&mut *signed_b)
        .await
        .map(|done| done.rows_affected());
    signed_b.rollback().await.expect("rollback forged insert");
    let unsigned_forged = sqlx::query(forge)
        .bind(&org_a)
        .execute(fixture.request_db.pool())
        .await
        .map(|done| done.rows_affected());
    log.record(format_args!(
        "forged signed-b={forged:?} unsigned={unsigned_forged:?}"
    ));
    for (label, result) in [("signed org B", forged), ("unsigned", unsigned_forged)] {
        let error = result.expect_err("a snapshot row for another org must be refused");
        assert!(
            error.to_string().contains("row-level security"),
            "{label} insert for org A must fail on the tenant policy: {error}"
        );
    }

    // image_gc_reconciliation_runs: the latest run per org, signed.
    for (org_id, run_id, status, finished_at, stale_locks_removed) in [
        (&org_a, "a-old", "succeeded", "2026-09-24T10:00:01+00:00", 3),
        (&org_a, "a-new", "failed", "2026-09-24T10:05:01+00:00", 7),
        (
            &org_b,
            "b-newest",
            "unavailable",
            "2026-09-24T11:00:01+00:00",
            9,
        ),
    ] {
        seed_reconciliation_run(
            &fixture.owner,
            org_id,
            run_id,
            status,
            finished_at,
            stale_locks_removed,
        )
        .await;
    }
    let runs_a = ImageGcReconciliationStore::new(&fixture.request_db, &tenant_a);
    let runs_b = ImageGcReconciliationStore::new(&fixture.request_db, &tenant_b);
    let latest_a = runs_a.latest().await.expect("org A latest run").expect("org A has runs");
    let latest_b = runs_b.latest().await.expect("org B latest run").expect("org B has runs");
    // The daemon's startup pass is the only writer; hosted serving may not.
    let hosted_write = runs_a
        .record_unavailable(
            ImageGcReconciliationSource::DaemonStartup,
            chrono::Utc::now(),
            chrono::Utc::now(),
            false,
            "hosted request must not record runs",
        )
        .await;
    log.record(format_args!(
        "latest_a={latest_a:?} latest_b={latest_b:?} hosted_write={hosted_write:?}"
    ));
    assert_eq!(
        (
            latest_a.org_id.as_str(),
            latest_a.run_id.as_str(),
            latest_a.status,
            latest_a.counters.stale_locks_removed,
            latest_a.counters.reclaimed_cloud_storage_cost_micros,
        ),
        (
            org_a.as_str(),
            "a-new",
            ImageGcReconciliationStatus::Failed,
            7,
            Some(6)
        ),
        "org A's latest run is its own newest, not org B's newer one"
    );
    assert_eq!(
        (latest_b.org_id.as_str(), latest_b.run_id.as_str()),
        (org_b.as_str(), "b-newest")
    );
    let hosted_write = hosted_write.expect_err("the request login may only read runs");
    assert!(
        hosted_write.to_string().contains("permission denied"),
        "a hosted run write must be refused by the privilege floor: {hosted_write}"
    );

    // cloud_image_intents: the org's own intents, in updated_at order.
    for (org_id, artifact, provider, updated_at) in [
        (&org_a, "a-second", "aws-ec2", "2026-09-24T10:00:02Z"),
        (&org_a, "a-first", "gcp-compute", "2026-09-24T10:00:01Z"),
        (&org_b, "b-only", "aws-ec2", "2026-09-24T10:00:00Z"),
    ] {
        seed_cloud_image_intent(&fixture.owner, org_id, artifact, provider, updated_at).await;
    }
    let intents_of = |json: Vec<String>| -> Vec<String> {
        json.iter()
            .map(|json| {
                serde_json::from_str::<CloudImageIntent>(json)
                    .expect("decode cloud image intent")
                    .logical_artifact_id
            })
            .collect()
    };
    let intents_a = intents_of(
        CloudImageIntentStatusStore::new(&fixture.request_db, &tenant_a)
            .list_intent_json()
            .await
            .expect("org A lists its intents"),
    );
    let intents_b = intents_of(
        CloudImageIntentStatusStore::new(&fixture.request_db, &tenant_b)
            .list_intent_json()
            .await
            .expect("org B lists its intents"),
    );

    let mut unsigned = Vec::new();
    for table in [
        "fs_snapshots",
        "image_gc_reconciliation_runs",
        "cloud_image_intents",
    ] {
        unsigned.push((
            table,
            unsigned_request_row_count(&fixture.request_db, table).await,
        ));
    }
    let stored: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT COUNT(*) FROM fs_snapshots), \
                (SELECT COUNT(*) FROM image_gc_reconciliation_runs), \
                (SELECT COUNT(*) FROM cloud_image_intents)",
    )
    .fetch_one(&fixture.owner)
    .await
    .expect("count stored rows through the migration identity");
    log.record(format_args!(
        "intents_a={intents_a:?} intents_b={intents_b:?} unsigned={unsigned:?} stored={stored:?}"
    ));
    assert_eq!(
        intents_a,
        vec!["a-first".to_string(), "a-second".to_string()]
    );
    assert_eq!(intents_b, vec!["b-only".to_string()]);
    assert_eq!(
        unsigned,
        vec![
            ("fs_snapshots", 0),
            ("image_gc_reconciliation_runs", 0),
            ("cloud_image_intents", 0)
        ],
        "an unsigned request must see no row of any organization"
    );
    assert_eq!(
        stored,
        (3, 3, 3),
        "the probes must not have changed stored rows"
    );

    fixture.release().await;
}

fn timeline_task_request(org_id: &str, workspace: &std::path::Path) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: Some(org_id.to_string()),
        project_id: None,
        prompt: "hosted timeline snapshot proof".to_string(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: Some(workspace.to_string_lossy().to_string()),
        working_copy_mode: Some("in_place".to_string()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: std::collections::HashMap::new(),
            display_name: None,
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: std::collections::HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

fn tenant_of(org_id: &str) -> TenantContext {
    TenantContext::new(TenantId::new(org_id.to_string()).expect("valid org id"))
}

/// The hosted REST timeline and starting-point GC status read their tenant
/// tables through the production handlers with `AppState::db` on the actual
/// non-owner request login under forced RLS.
///
/// 1. `POST /sessions/{id}/fs-snapshots` persists the snapshot's timeline
///    metadata in `fs_snapshots` and `GET /sessions/{id}/timeline` reads it
///    back for the owning org. Before the store port the insert failed on
///    PostgreSQL (the handler answered 500); an unsigned list would silently
///    drop the description and kind, which only that row carries.
/// 2. `GET /starting-points/gc/status` reports each org's own unfinished cloud
///    image intents and latest startup reconciliation. Before the port both
///    reads failed on PostgreSQL ("unavailable"); unsigned, they would
///    silently report no intents and "not-run".
#[tokio::test]
async fn hosted_timeline_snapshots_and_image_gc_status_read_their_own_org_through_request_role() {
    let mut log = FailureLog::new(
        "draft-store-request-role-pg",
        "hosted-timeline-and-image-gc-status",
    );
    let fixture = executor_policy_fixture("timeline_gc").await;
    let (org_a, org_b) = (fixture.org_a.clone(), fixture.org_b.clone());

    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        ..ServerConfig::default()
    };
    let mut state = MockServerDependencies::new(config)
        .await
        .expect("mock dependencies")
        .into_state();
    state.starting_point_provider = None;
    state.db = Arc::new(fixture.request_db.clone());
    let session_store: Arc<dyn SessionStore> =
        Arc::new(DatabaseSessionStore::new_request(Arc::clone(&state.db)));
    state.session_store = Arc::clone(&session_store);
    state.background_session_store = session_store;

    // (1) Timeline snapshot for an org A session.
    let workspace = tempfile::tempdir().expect("session workspace");
    std::fs::write(workspace.path().join("story.txt"), "base\n").expect("seed workspace");
    let session_id = state
        .session_store
        .create_session(&timeline_task_request(&org_a, workspace.path()))
        .await
        .expect("create an org A session through the request login")
        .into_iter()
        .next()
        .expect("one session");
    let created = create_session_fs_snapshot(
        Extension(tenant_of(&org_a)),
        State(state.clone()),
        Path(session_id.clone()),
        Json(CreateSessionFsSnapshotRequest {
            label: Some("base".to_string()),
            description: Some("before the scripted edit".to_string()),
        }),
    )
    .await;
    let created = match created {
        Ok((status, Json(snapshot))) => (status, snapshot),
        Err(error) => panic!("org A snapshot creation must succeed: {error:?}"),
    };
    let Json(timeline) = get_session_timeline(
        Extension(tenant_of(&org_a)),
        State(state.clone()),
        Path(session_id.clone()),
    )
    .await
    .unwrap_or_else(|error| panic!("org A timeline must load: {error:?}"));
    let timeline_entries: Vec<(String, Option<String>, Option<String>)> = timeline
        .fs_snapshots
        .iter()
        .map(|entry| {
            (
                entry.id.clone(),
                entry.description.clone(),
                entry.kind.clone(),
            )
        })
        .collect();
    let b_timeline = get_session_timeline(
        Extension(tenant_of(&org_b)),
        State(state.clone()),
        Path(session_id.clone()),
    )
    .await
    .map(|Json(timeline)| timeline.fs_snapshots.len());
    let stored: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT CAST(org_id AS TEXT), session_id, CAST(metadata AS TEXT) FROM fs_snapshots",
    )
    .fetch_all(&fixture.owner)
    .await
    .expect("inspect stored timeline rows through the migration identity");
    let unsigned_snapshots = unsigned_request_row_count(&fixture.request_db, "fs_snapshots").await;
    log.record(format_args!(
        "created={created:?} timeline={timeline_entries:?} b_timeline={b_timeline:?} \
         stored={stored:?} unsigned={unsigned_snapshots}"
    ));
    assert_eq!(created.0, StatusCode::CREATED);
    assert_eq!(
        (created.1.description.as_deref(), created.1.kind.as_deref()),
        (Some("before the scripted edit"), Some("snapshot")),
        "the created entry must carry the metadata read back from fs_snapshots"
    );
    assert_eq!(
        timeline_entries,
        vec![(
            created.1.id.clone(),
            Some("before the scripted edit".to_string()),
            Some("snapshot".to_string())
        )],
        "org A's timeline must read its own fs_snapshots row"
    );
    assert!(
        b_timeline.is_err(),
        "org B must not load org A's session timeline: {b_timeline:?}"
    );
    assert_eq!(stored.len(), 1, "exactly one timeline row: {stored:?}");
    assert_eq!(
        (stored[0].0.as_str(), stored[0].1.as_str()),
        (org_a.as_str(), session_id.as_str())
    );
    assert_eq!(
        unsigned_snapshots, 0,
        "an unsigned request must see no snapshot row"
    );

    // (2) Starting-point image GC status per org.
    seed_cloud_image_intent(
        &fixture.owner,
        &org_a,
        "a-image",
        "aws-ec2",
        "2026-09-24T10:00:01Z",
    )
    .await;
    for (artifact, updated_at) in [
        ("b-image-1", "2026-09-24T10:00:02Z"),
        ("b-image-2", "2026-09-24T10:00:03Z"),
    ] {
        seed_cloud_image_intent(&fixture.owner, &org_b, artifact, "gcp-compute", updated_at).await;
    }
    seed_reconciliation_run(
        &fixture.owner,
        &org_a,
        "a-run",
        "succeeded",
        "2026-09-24T10:00:03+00:00",
        3,
    )
    .await;
    seed_reconciliation_run(
        &fixture.owner,
        &org_b,
        "b-run",
        "failed",
        "2026-09-24T11:00:03+00:00",
        8,
    )
    .await;
    let mut observed = Vec::new();
    for (label, org_id) in [("org A", &org_a), ("org B", &org_b)] {
        let Json(status) = image_gc_status(State(state.clone()), Extension(tenant_of(org_id)))
            .await
            .unwrap_or_else(|error| panic!("{label} image GC status: {error:?}"));
        observed.push(format!(
            "{label}: intents={} count={} providers={:?} reconciliation={} run={:?} \
             stale_locks={:?}",
            status.intent_tracking.status,
            status.intent_tracking.unfinished_count,
            status
                .intent_tracking
                .unfinished_by_provider
                .iter()
                .map(|provider| (provider.provider.clone(), provider.count))
                .collect::<Vec<_>>(),
            status.last_reconciliation.status,
            status.last_reconciliation.run_id,
            status.last_reconciliation.stale_locks_removed,
        ));
    }
    log.record(format_args!("gc status={observed:#?}"));
    assert_eq!(
        observed,
        vec![
            "org A: intents=available count=1 providers=[(\"aws-ec2\", 1)] \
             reconciliation=succeeded run=Some(\"a-run\") stale_locks=Some(3)"
                .to_string(),
            "org B: intents=available count=2 providers=[(\"gcp-compute\", 2)] \
             reconciliation=failed run=Some(\"b-run\") stale_locks=Some(8)"
                .to_string(),
        ],
        "each org's GC status must read exactly its own intents and latest run"
    );

    drop(state);
    fixture.release().await;
}

fn branch_plan(branch_id: &str, token: &str) -> ResourceIntentPlan {
    ResourceIntentPlan {
        branch_id: branch_id.to_string(),
        provider: ResourceProvider::AgentHarborFsBranch,
        resource_kind: "branch".to_string(),
        planned_name: format!("agentharborfs-branch-{branch_id}"),
        idempotency_token: token.to_string(),
    }
}

/// Every `resource_intents` row as `id:state:owner`, read through the
/// migration identity.
async fn stored_resource_intents(owner: &sqlx::AnyPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT id || ':' || state || ':' || COALESCE(CAST(owner_org_id AS TEXT), 'NULL') \
         FROM resource_intents ORDER BY created_at, id",
    )
    .fetch_all(owner)
    .await
    .expect("inspect stored resource intents through the migration identity")
}

/// Seed one NULL-owner intent (a local daemon or pre-port hosted row) through
/// the migration identity.
async fn seed_null_owner_intent(owner: &sqlx::AnyPool) {
    sqlx::raw_sql(
        "INSERT INTO resource_branches (id, created_at, last_seen) \
           VALUES ('legacy-branch', '2026-09-26T00:00:00.000Z', '2026-09-26T00:00:00.000Z'); \
         INSERT INTO resource_intents (id, branch_id, provider, resource_kind, planned_name, \
             idempotency_token, state, resource_identity, created_at, last_seen) \
           VALUES ('legacy-null', 'legacy-branch', 'agentharborfs-branch', 'branch', \
                   'agentharborfs-branch-legacy', 'legacy-token', 'running', 'legacy-agfs', \
                   '2000-01-01T00:00:00.000Z', '2000-01-01T00:00:00.000Z')",
    )
    .execute(owner)
    .await
    .expect("seed a NULL-owner intent through the migration identity");
}

/// `TenantResourceIntentStore` through the actual non-owner request login
/// under forced, owner-keyed RLS. Each operation runs in the named org's
/// signed transaction and writes that org as `owner_org_id`: org A provisions
/// and terminates its own intent, org B can neither see, advance nor re-bind
/// it, and neither org nor an unsigned request can see or modify a NULL-owner
/// row. The plain-pool `ResourceIntentStore` the hosted handlers used before
/// this port is refused (its insert writes a NULL owner) and sees nothing, so
/// a hosted delete through it would have missed its obligation.
#[tokio::test]
async fn tenant_resource_intent_store_uses_signed_request_role_transactions() {
    let mut log = FailureLog::new("draft-store-request-role-pg", "tenant-resource-intents");
    let fixture = executor_policy_fixture("res_intents").await;
    let (org_a, org_b) = (fixture.org_a.clone(), fixture.org_b.clone());
    let store_a = TenantResourceIntentStore::new(&fixture.request_db, &tenant_of(&org_a));
    let store_b = TenantResourceIntentStore::new(&fixture.request_db, &tenant_of(&org_b));
    seed_null_owner_intent(&fixture.owner).await;

    store_a.ensure_branch("branch-a").await.expect("org A branch root");
    let intent = store_a
        .provision(&branch_plan("branch-a", "token-a"), |_intent| async {
            Ok("agfs-a".to_string())
        })
        .await
        .expect("org A provisions its own obligation");
    let replayed = store_a
        .provision(&branch_plan("branch-a", "token-a"), |_intent| async {
            panic!("an idempotent re-issue must not allocate again")
        })
        .await
        .expect("org A replays its own obligation");
    let mut observed = vec![
        format!(
            "a provision: state={:?} identity={:?} replay_same={}",
            intent.state,
            intent.resource_identity,
            replayed.id == intent.id
        ),
        format!(
            "a list={:?}",
            store_a
                .list_active(ResourceProvider::AgentHarborFsBranch)
                .await
                .expect("A list")
                .iter()
                .map(|intent| intent.resource_identity.clone())
                .collect::<Vec<_>>()
        ),
        format!(
            "b get={:?} b list={:?}",
            store_b.get(&intent.id).await.expect("B get").map(|intent| intent.id),
            store_b
                .list_active(ResourceProvider::AgentHarborFsBranch)
                .await
                .expect("B list")
                .len()
        ),
        format!(
            "b record={} b terminating={} b terminated={}",
            store_b.record_identity(&intent.id, "agfs-a").await.is_err(),
            store_b.mark_terminating(&intent.id).await.is_err(),
            store_b.mark_terminated(&intent.id, true).await.is_err()
        ),
    ];
    store_b.ensure_branch("branch-b").await.expect("org B branch root");
    for token in ["token-a", "legacy-token"] {
        let rebound = store_b.commit_intent(&branch_plan("branch-b", token)).await;
        observed.push(format!(
            "b rebind {token}={}",
            match rebound {
                Ok(intent) => format!("ok:{}", intent.id),
                Err(error) if error.to_string().contains("another owner") => {
                    "another-owner".to_string()
                }
                Err(error) => format!("error:{error}"),
            }
        ));
    }
    observed.push(format!(
        "a legacy get={:?} a legacy terminating_refused={}",
        store_a.get("legacy-null").await.expect("A get legacy"),
        store_a.mark_terminating("legacy-null").await.is_err()
    ));

    // The pre-port hosted path: the plain-pool store on the request login,
    // with no signed org context. Its insert writes no owner, and its active
    // scan is what the delete handler used to find the obligation. Forced
    // row security on `resource_branches` now hides every branch from an
    // unsigned transaction, so it is refused at its branch-before-resource
    // check, before its NULL-owner intent insert could reach the intents'
    // own row security.
    let unsigned_store = ResourceIntentStore::new(fixture.request_db.pool());
    let unsigned_insert = unsigned_store.commit_intent(&branch_plan("branch-a", "token-old")).await;
    observed.push(format!(
        "old unsigned insert refused={} old unsigned list={}",
        match &unsigned_insert {
            Ok(intent) => format!("no:{}", intent.id),
            Err(error) if error.to_string().contains("row-level security") => "rls".to_string(),
            Err(error) if error.to_string().contains("does not exist") => {
                "branch-hidden".to_string()
            }
            Err(error) => format!("error:{error}"),
        },
        unsigned_store
            .list_active(ResourceProvider::AgentHarborFsBranch)
            .await
            .expect("old unsigned list")
            .len()
    ));
    log.record(format_args!("unsigned insert={unsigned_insert:?}"));

    // Raw request statements inside org A's own signed transaction.
    let mut probes = Vec::new();
    for (label, statement) in [
        (
            "delete own",
            "DELETE FROM resource_intents WHERE resource_identity = 'agfs-a'",
        ),
        (
            "update NULL owner",
            "UPDATE resource_intents SET state = 'terminating' WHERE id = 'legacy-null'",
        ),
        (
            "claim NULL owner",
            "UPDATE resource_intents SET owner_org_id = owner_org_id WHERE id = 'legacy-null'",
        ),
    ] {
        let mut tx = fixture.request_db.begin_tenant_tx(&org_a).await.expect("signed tx");
        let result =
            sqlx::query(statement).execute(&mut *tx).await.map(|done| done.rows_affected());
        tx.rollback().await.expect("rollback probe");
        probes.push(format!(
            "{label}={}",
            match result {
                Ok(rows) => format!("ok:{rows}"),
                Err(error) if error.to_string().contains("permission denied") => {
                    "permission-denied".to_string()
                }
                Err(error) => format!("error:{error}"),
            }
        ));
    }
    observed.push(format!("signed-a probes={probes:?}"));
    observed.push(format!(
        "unsigned count={}",
        unsigned_request_row_count(&fixture.request_db, "resource_intents").await
    ));

    let terminating = store_a.mark_terminating(&intent.id).await.expect("A terminating");
    let unconfirmed = store_a.mark_terminated(&intent.id, false).await.is_err();
    let terminated = store_a.mark_terminated(&intent.id, true).await.expect("A terminated");
    observed.push(format!(
        "a terminate: {:?} unconfirmed_refused={unconfirmed} {:?}",
        terminating.state, terminated.state
    ));
    let stored = stored_resource_intents(&fixture.owner).await;
    log.record(format_args!("observed={observed:#?} stored={stored:?}"));

    assert_eq!(
        observed,
        vec![
            "a provision: state=Running identity=Some(\"agfs-a\") replay_same=true".to_string(),
            "a list=[Some(\"agfs-a\")]".to_string(),
            "b get=None b list=0".to_string(),
            "b record=true b terminating=true b terminated=true".to_string(),
            "b rebind token-a=another-owner".to_string(),
            "b rebind legacy-token=another-owner".to_string(),
            "a legacy get=None a legacy terminating_refused=true".to_string(),
            "old unsigned insert refused=branch-hidden old unsigned list=0".to_string(),
            "signed-a probes=[\"delete own=permission-denied\", \"update NULL owner=ok:0\", \
             \"claim NULL owner=ok:0\"]"
                .to_string(),
            "unsigned count=0".to_string(),
            "a terminate: Terminating unconfirmed_refused=true Terminated".to_string(),
        ],
        "the tenant ledger must isolate organizations and NULL-owner rows at the database"
    );
    assert_eq!(
        stored,
        vec![
            "legacy-null:running:NULL".to_string(),
            format!("{}:terminated:{org_a}", intent.id),
        ],
        "org A's intent must carry its owner and the NULL-owner row must be untouched"
    );

    fixture.release().await;
}

/// Every `resource_branches` row as `id:owner`, read through the migration
/// identity.
async fn stored_resource_branches(owner: &sqlx::AnyPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT id || ':' || COALESCE(CAST(owner_org_id AS TEXT), 'NULL') \
         FROM resource_branches ORDER BY id",
    )
    .fetch_all(owner)
    .await
    .expect("inspect stored resource branches through the migration identity")
}

/// Classify one raw request statement's outcome.
fn request_probe_outcome(result: Result<u64, sqlx::Error>) -> String {
    match result {
        Ok(rows) => format!("ok:{rows}"),
        Err(error) if error.to_string().contains("permission denied") => {
            "permission-denied".to_string()
        }
        Err(error) if error.to_string().contains("row-level security") => "rls-denied".to_string(),
        Err(error) => format!("error:{error}"),
    }
}

/// `resource_branches` (the ledger's ownership roots) through the actual
/// non-owner request login under forced, owner-keyed RLS.
///
/// Before this change the table had no tenant column and no row security,
/// and the request role held DELETE on it: an unsigned request could list
/// every branch and DELETE another organization's branch, and the
/// `ON DELETE CASCADE` then removed that organization's intent as the table
/// owner, around the intents' own forced RLS. Now org A's branch carries org A
/// as its owner; org B can neither see, refresh, adopt nor attach an intent to
/// it; neither org B, an unsigned request nor org A itself can delete a
/// branch, so org A's intent survives every attempt; and org A's own
/// provision/terminate round-trip still works.
#[tokio::test]
async fn tenant_resource_branches_are_owned_and_undeletable_through_request_role() {
    let mut log = FailureLog::new("draft-store-request-role-pg", "tenant-resource-branches");
    let fixture = executor_policy_fixture("res_branches").await;
    let (org_a, org_b) = (fixture.org_a.clone(), fixture.org_b.clone());
    let store_a = TenantResourceIntentStore::new(&fixture.request_db, &tenant_of(&org_a));
    let store_b = TenantResourceIntentStore::new(&fixture.request_db, &tenant_of(&org_b));
    // A NULL-owner branch and intent: a local daemon row, or a hosted one
    // written before the owner column existed.
    seed_null_owner_intent(&fixture.owner).await;

    store_a.ensure_branch("branch-a").await.expect("org A branch root");
    let intent = store_a
        .provision(&branch_plan("branch-a", "token-a"), |_intent| async {
            Ok("agfs-a".to_string())
        })
        .await
        .expect("org A provisions its own obligation");
    store_a.ensure_branch("branch-a").await.expect("org A refreshes its own branch");
    store_b.ensure_branch("branch-b").await.expect("org B branch root");

    let refused = |result: ah_local_db::Result<()>| match result {
        Ok(()) => "ok".to_string(),
        Err(error) if error.to_string().contains("belongs to another owner") => {
            "another-owner".to_string()
        }
        Err(error) => format!("error:{error}"),
    };
    let mut observed = vec![
        format!(
            "b ensure a={} b ensure legacy={}",
            refused(store_b.ensure_branch("branch-a").await),
            refused(store_b.ensure_branch("legacy-branch").await)
        ),
        format!(
            "b attach to a={}",
            match store_b.commit_intent(&branch_plan("branch-a", "token-b-on-a")).await {
                Ok(intent) => format!("ok:{}", intent.id),
                Err(error) if error.to_string().contains("does not exist") => {
                    "no-such-branch".to_string()
                }
                Err(error) => format!("error:{error}"),
            }
        ),
    ];

    // Raw request statements: org B's and org A's own signed transactions,
    // each rolled back, then the cascade attack autocommitted unsigned.
    let visible = |org: &str| {
        let db = fixture.request_db.clone();
        let org = org.to_string();
        async move {
            let mut tx = db.begin_tenant_tx(&org).await.expect("signed tx");
            let ids: Vec<String> =
                sqlx::query_scalar("SELECT id FROM resource_branches ORDER BY id")
                    .fetch_all(&mut *tx)
                    .await
                    .expect("signed branch read");
            tx.rollback().await.expect("rollback read");
            ids
        }
    };
    observed.push(format!(
        "a sees={:?} b sees={:?} unsigned count={}",
        visible(&org_a).await,
        visible(&org_b).await,
        unsigned_request_row_count(&fixture.request_db, "resource_branches").await
    ));
    for (org, label, statement) in [
        (
            &org_b,
            "b touch a",
            "UPDATE resource_branches SET last_seen = 'forged' WHERE id = 'branch-a'",
        ),
        (
            &org_b,
            "b delete a",
            "DELETE FROM resource_branches WHERE id = 'branch-a'",
        ),
        (
            &org_a,
            "a delete own",
            "DELETE FROM resource_branches WHERE id = 'branch-a'",
        ),
        (
            &org_a,
            "a rename own",
            "UPDATE resource_branches SET id = 'renamed' WHERE id = 'branch-a'",
        ),
        (
            &org_a,
            "a touch own",
            "UPDATE resource_branches SET last_seen = last_seen WHERE id = 'branch-a'",
        ),
    ] {
        let mut tx = fixture.request_db.begin_tenant_tx(org).await.expect("signed tx");
        let result =
            sqlx::query(statement).execute(&mut *tx).await.map(|done| done.rows_affected());
        tx.rollback().await.expect("rollback probe");
        observed.push(format!("{label}={}", request_probe_outcome(result)));
    }
    let cascade = sqlx::query("DELETE FROM resource_branches WHERE id = 'branch-a'")
        .execute(fixture.request_db.pool())
        .await
        .map(|done| done.rows_affected());
    observed.push(format!(
        "unsigned delete a={}",
        request_probe_outcome(cascade)
    ));
    observed.push(format!(
        "a intent survives={}",
        store_a.get(&intent.id).await.expect("A get").is_some()
    ));

    // Org A's own round-trip still works on its owned branch. Recorded, not
    // expected, so a lost intent shows up in the assertion below.
    let terminate = async {
        let terminating = store_a.mark_terminating(&intent.id).await?;
        let terminated = store_a.mark_terminated(&intent.id, true).await?;
        Ok::<_, ah_local_db::Error>(format!("{:?} {:?}", terminating.state, terminated.state))
    }
    .await;
    observed.push(format!(
        "a terminate: {}",
        terminate.unwrap_or_else(|error| format!("error:{error}"))
    ));
    let branches = stored_resource_branches(&fixture.owner).await;
    let intents = stored_resource_intents(&fixture.owner).await;
    log.record(format_args!(
        "observed={observed:#?} branches={branches:?} intents={intents:?}"
    ));

    assert_eq!(
        observed,
        vec![
            "b ensure a=another-owner b ensure legacy=another-owner".to_string(),
            "b attach to a=no-such-branch".to_string(),
            "a sees=[\"branch-a\"] b sees=[\"branch-b\"] unsigned count=0".to_string(),
            "b touch a=ok:0".to_string(),
            "b delete a=permission-denied".to_string(),
            "a delete own=permission-denied".to_string(),
            "a rename own=permission-denied".to_string(),
            "a touch own=ok:1".to_string(),
            "unsigned delete a=permission-denied".to_string(),
            "a intent survives=true".to_string(),
            "a terminate: Terminating Terminated".to_string(),
        ],
        "resource_branches must isolate organizations and refuse every delete at the database"
    );
    assert_eq!(
        branches,
        vec![
            format!("branch-a:{org_a}"),
            format!("branch-b:{org_b}"),
            "legacy-branch:NULL".to_string(),
        ],
        "each tenant branch carries its org and no branch changed owner"
    );
    assert_eq!(
        intents,
        vec![
            "legacy-null:running:NULL".to_string(),
            format!("{}:terminated:{org_a}", intent.id),
        ],
        "org A's intent survived every delete attempt; no intent was attached to its branch"
    );

    fixture.release().await;
}

/// The hosted REST branch endpoints record and discharge the branch's cleanup
/// obligation through the production handlers with `AppState::db` on the
/// actual non-owner request login under forced RLS. `POST /branches` commits
/// the intent before allocation in org A's signed transaction and stamps org A
/// as its owner (before the port it wrote a NULL owner, which forced RLS now
/// refuses, so the create answered 500); `DELETE /branches/{id}` finds that
/// org's obligation and confirms it terminal (before the port, an unsigned
/// scan found nothing and deleted without a ledger update). Org B can neither
/// delete the branch nor see the obligation, and an unsigned request sees no
/// row.
#[tokio::test]
async fn hosted_branch_create_and_delete_record_the_owning_org_obligation_through_request_role() {
    let mut log = FailureLog::new("draft-store-request-role-pg", "hosted-branch-ledger");
    let fixture = executor_policy_fixture("branch_ledger").await;
    let (org_a, org_b) = (fixture.org_a.clone(), fixture.org_b.clone());

    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        ..ServerConfig::default()
    };
    let mut state = MockServerDependencies::new(config)
        .await
        .expect("mock dependencies")
        .into_state();
    state.db = Arc::new(fixture.request_db.clone());

    let workspace = tempfile::tempdir().expect("branch workspace");
    std::fs::write(workspace.path().join("story.txt"), "base\n").expect("seed workspace");
    let snapshot = state
        .agentharborfs_snapshots
        .create_snapshot(CreateAgentHarborFsSnapshot {
            workspace_path: workspace.path().to_string_lossy().to_string(),
            session_id: None,
            branch_id: None,
            name: Some("base".to_string()),
            org_id: Some(org_a.clone()),
        })
        .unwrap_or_else(|error| panic!("org A snapshot: {error:?}"));
    let (status, Json(branch)) = create_branch(
        Extension(tenant_of(&org_a)),
        // Agentic-UX M9 added the team context (the executor-target authority
        // is team-scoped) and the `?executorId=` query. No executor is named
        // here, so the route behaves exactly as it did.
        Extension(ah_local_db::TeamContext::new(tenant_of(&org_a), None)),
        State(state.clone()),
        axum::extract::Query(Default::default()),
        Json(CreateAgentHarborFsBranchRequest {
            from_snapshot: snapshot.id.clone(),
            name: Some("feature".to_string()),
            session_id: None,
        }),
    )
    .await
    .unwrap_or_else(|error| panic!("org A branch creation must succeed: {error:?}"));
    let created: Vec<(Option<String>, String, String, Option<String>)> = sqlx::query_as(
        "SELECT CAST(owner_org_id AS TEXT), provider, state, resource_identity \
         FROM resource_intents",
    )
    .fetch_all(&fixture.owner)
    .await
    .expect("inspect the recorded obligation");
    let branch_owners: Vec<Option<String>> =
        sqlx::query_scalar("SELECT CAST(owner_org_id AS TEXT) FROM resource_branches")
            .fetch_all(&fixture.owner)
            .await
            .expect("inspect the recorded ownership root");
    let b_ledger = TenantResourceIntentStore::new(&fixture.request_db, &tenant_of(&org_b))
        .list_active(ResourceProvider::AgentHarborFsBranch)
        .await
        .expect("org B ledger")
        .len();
    let b_delete = delete_branch(
        Extension(tenant_of(&org_b)),
        State(state.clone()),
        Path(branch.id.clone()),
    )
    .await
    .map(|Json(response)| response.deleted);
    let unsigned = unsigned_request_row_count(&fixture.request_db, "resource_intents").await;
    let Json(deleted) = delete_branch(
        Extension(tenant_of(&org_a)),
        State(state.clone()),
        Path(branch.id.clone()),
    )
    .await
    .unwrap_or_else(|error| panic!("org A branch delete must succeed: {error:?}"));
    let discharged: Vec<(Option<String>, String)> =
        sqlx::query_as("SELECT CAST(owner_org_id AS TEXT), state FROM resource_intents")
            .fetch_all(&fixture.owner)
            .await
            .expect("inspect the discharged obligation");
    log.record(format_args!(
        "status={status} branch={} created={created:?} branch_owners={branch_owners:?} \
         b_ledger={b_ledger} \
         b_delete={b_delete:?} unsigned={unsigned} deleted={deleted:?} \
         discharged={discharged:?}",
        branch.id
    ));

    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(
        created,
        vec![(
            Some(org_a.clone()),
            "agentharborfs-branch".to_string(),
            "running".to_string(),
            Some(branch.id.clone())
        )],
        "the create must record org A's obligation with a non-NULL owner"
    );
    assert_eq!(
        branch_owners,
        vec![Some(org_a.clone())],
        "the create must commit org A's ownership root with org A as its owner"
    );
    assert_eq!(b_ledger, 0, "org B must not see org A's obligation");
    assert!(
        b_delete.is_err(),
        "org B must not delete org A's branch: {b_delete:?}"
    );
    assert_eq!(unsigned, 0, "an unsigned request must see no intent");
    assert!(deleted.deleted, "org A's delete must remove its branch");
    assert_eq!(
        discharged,
        vec![(Some(org_a.clone()), "terminated".to_string())],
        "org A's delete must confirm its own obligation terminal"
    );

    drop(state);
    fixture.release().await;
}

/// Drop one isolated request-role database and its platform roles on every
/// exit path. A panic between migration and teardown otherwise leaves the
/// fixture owner enrolled in the cluster-global crypto executor, and every
/// later hosted migration in the same cluster then fails, hiding the one real
/// failure among many. The happy path calls
/// [`RequestRoleFixtureGuard::release`]; `Drop` covers the panic path on a
/// dedicated thread and runtime (the test's runtime cannot be re-entered).
struct RequestRoleFixtureGuard {
    admin_url: String,
    database: String,
    names: PgNames,
    released: bool,
}

impl RequestRoleFixtureGuard {
    async fn release(&mut self) {
        self.released = true;
        release_request_role_fixture(&self.admin_url, &self.database, &self.names).await;
    }
}

impl Drop for RequestRoleFixtureGuard {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        let (admin_url, database, names) = (
            self.admin_url.clone(),
            self.database.clone(),
            self.names.clone(),
        );
        // Best effort while already unwinding: a second panic here would
        // abort the process and destroy the original failure.
        let _ = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("build fixture cleanup runtime")
                .block_on(release_request_role_fixture(&admin_url, &database, &names));
        })
        .join();
    }
}

async fn release_request_role_fixture(admin_url: &str, database: &str, names: &PgNames) {
    let delivery_worker = ah_local_db::hosted_session_delivery_worker_role(&names.worker)
        .expect("derive the delivery worker role");
    let executor_gateway = ah_local_db::hosted_executor_gateway_role(&names.worker)
        .expect("derive the executor gateway role");
    let cluster_admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(admin_url)
        .await
        .expect("connect PostgreSQL cluster admin for fixture release");
    sqlx::query(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
         WHERE datname = $1 AND pid <> pg_backend_pid()",
    )
    .bind(database)
    .execute(&cluster_admin)
    .await
    .expect("terminate isolated request-role database sessions");
    sqlx::raw_sql(&format!("DROP DATABASE IF EXISTS {database}"))
        .execute(&cluster_admin)
        .await
        .expect("drop isolated request-role database");
    sqlx::raw_sql(&format!(
        "DROP ROLE IF EXISTS {delivery_worker}, {executor_gateway}, {}, {}, {}, {}",
        names.request, names.worker, names.maintenance, names.owner
    ))
    .execute(&cluster_admin)
    .await
    .expect("drop isolated platform roles");
    cluster_admin.close().await;
}

/// The delivery state of feedback request `id`, read in `org`'s signed
/// transaction: `(delivery_state, delivery_lease_until)`.
async fn signed_feedback_delivery_state(
    request_db: &Database,
    org: &str,
    id: ah_local_db::FeedbackRequestId,
) -> (String, Option<String>) {
    let mut tx = request_db.begin_tenant_tx(org).await.expect("open signed transaction");
    let row: (String, Option<String>) = sqlx::query_as(
        "SELECT delivery_state, delivery_lease_until FROM feedback_requests WHERE id = $1",
    )
    .bind(id.0)
    .fetch_one(tx.as_mut())
    .await
    .expect("read the request's delivery state in its own org");
    tx.commit().await.expect("commit signed read");
    row
}

/// `FeedbackRequestStore`'s channel-delivery state machine through the actual
/// non-owner request login under forced RLS, in signed org transactions --
/// the PostgreSQL SQL the withdrawal-during-send and channel-store-blip
/// fixes added. A withdrawal that read the request before its send was
/// recorded re-arms the recorded delivery as an owed retraction (the JSONB
/// predicate `channel_delivery ->> 'state'`), for a delivered message and
/// for a send of unknown outcome, but not for a definite failure; a
/// withdrawal whose retraction failed transiently records the attempt and
/// leaves it owed with a retry time; an interrupted send on a withdrawn
/// request is not closed as a failure; a deferral keeps a pending row
/// pending with a retry time; and another org's signed transaction can
/// neither withdraw, claim, retry nor read any of it.
#[tokio::test]
async fn feedback_delivery_store_uses_signed_request_role_transactions() {
    use ah_local_db::{
        CreateFeedbackRequestParams, FeedbackDeliveryPrecondition, FeedbackRequestStore,
        FeedbackStatus, FeedbackType,
    };
    let mut log = FailureLog::new(
        "draft-store-request-role-pg",
        "feedback-delivery-signed-transactions",
    );
    let fixture = executor_policy_fixture("feedback").await;
    let request_db = &fixture.request_db;
    let org_a = TenantContext::new(TenantId::new(fixture.org_a.clone()).expect("valid org A"));
    let org_b = TenantContext::new(TenantId::new(fixture.org_b.clone()).expect("valid org B"));
    ah_local_db::TaskStore::for_database(request_db, &org_a)
        .create(&ah_local_db::CreateTaskParams {
            id: Some(ah_local_db::TaskId("feedback-task-a".to_string())),
            prompt: "ask over Telegram".to_string(),
            workspace_path: None,
            created_by_user_id: None,
        })
        .await
        .expect("create org A task in a signed transaction");
    let store_a = FeedbackRequestStore::for_database(request_db, &org_a);
    let store_b = FeedbackRequestStore::for_database(request_db, &org_b);
    let params = |question: &str| CreateFeedbackRequestParams {
        questions: None,
        task_id: "feedback-task-a".to_string(),
        feedback_type: FeedbackType::Question,
        question: question.to_string(),
        options: None,
        attachments: None,
        context: None,
        session_id: None,
        content_dir: None,
        timeout: None,
        expires_at: None,
        origin: Some(serde_json::json!({ "channel": "telegram" })),
    };
    let unclaimed = FeedbackDeliveryPrecondition::Unclaimed;
    let expired = FeedbackDeliveryPrecondition::ClaimExpired;
    let state_of = |id| signed_feedback_delivery_state(request_db, &fixture.org_a, id);
    let owed_lease = Some("1970-01-01T00:00:00.000Z".to_string());

    // Recorded live, then withdrawn by a caller that read the row before:
    // re-armed for retraction; a delivery of unknown outcome likewise; a
    // definite failure owes nothing.
    let mut stale = Vec::new();
    for (question, outcome) in [
        (
            "Delivered?",
            serde_json::json!({ "channel": "telegram", "state": "delivered", "platformMessageId": "1" }),
        ),
        (
            "Unknown outcome?",
            serde_json::json!({ "channel": "telegram", "state": "failed", "outcomeUnknown": true }),
        ),
        (
            "Definitely failed?",
            serde_json::json!({ "channel": "telegram", "state": "failed" }),
        ),
    ] {
        let record = store_a.create(&params(question)).await.expect("create request");
        let lease = store_a
            .claim_channel_delivery(record.id, &unclaimed, 600)
            .await
            .expect("claim")
            .expect("claimed");
        store_a
            .record_channel_delivery(
                record.id,
                &FeedbackDeliveryPrecondition::Claimed(lease),
                &outcome,
            )
            .await
            .expect("record")
            .expect("recorded");
        stale.push(record);
    }
    let foreign_withdrawal = store_b
        .withdraw_with_channel_delivery(stale[0].id, None)
        .await
        .map(|record| record.status)
        .map_err(|error| error.to_string());
    for record in &stale {
        let withdrawn = store_a
            .withdraw_with_channel_delivery(record.id, None)
            .await
            .expect("withdraw own request");
        assert_eq!(withdrawn.status, FeedbackStatus::Withdrawn);
    }
    let rearmed = (
        state_of(stale[0].id).await,
        state_of(stale[1].id).await,
        state_of(stale[2].id).await,
    );

    // A withdrawal whose retraction failed transiently: recorded, owed, with
    // a retry time.
    let unreachable = store_a.create(&params("Telegram down?")).await.expect("create");
    let lease = store_a
        .claim_channel_delivery(unreachable.id, &unclaimed, 600)
        .await
        .expect("claim")
        .expect("claimed");
    store_a
        .record_channel_delivery(
            unreachable.id,
            &FeedbackDeliveryPrecondition::Claimed(lease),
            &serde_json::json!({ "channel": "telegram", "state": "delivered", "platformMessageId": "2" }),
        )
        .await
        .expect("record")
        .expect("recorded");
    let failing = serde_json::json!({
        "channel": "telegram", "state": "delivered", "platformMessageId": "2",
        "error": "retraction failed (attempt 1; it is retried)", "retractionAttempts": 1
    });
    let retrying = store_a
        .withdraw_with_retraction_retry(unreachable.id, &failing, 3_600)
        .await
        .expect("withdraw with a retraction retry");
    let (retry_state, retry_at) = state_of(unreachable.id).await;
    let foreign_claim = store_b
        .claim_channel_delivery(
            unreachable.id,
            &FeedbackDeliveryPrecondition::ClaimExpired,
            600,
        )
        .await
        .expect("org B claim attempt");
    let foreign_retry = store_b
        .retry_channel_retraction(
            unreachable.id,
            retry_at.as_deref().unwrap_or_default(),
            &failing,
            60,
        )
        .await
        .expect("org B retry attempt");

    // An interrupted send on a withdrawn request is an owed retraction.
    let raced = store_a.create(&params("Raced?")).await.expect("create");
    store_a
        .claim_channel_delivery(raced.id, &unclaimed, -1)
        .await
        .expect("claim")
        .expect("claimed");
    store_a.withdraw_with_channel_delivery(raced.id, None).await.expect("withdraw");
    let closed = store_a
        .record_channel_delivery_unless_withdrawn(
            raced.id,
            &expired,
            &serde_json::json!({ "channel": "telegram", "state": "failed", "outcomeUnknown": true }),
        )
        .await
        .expect("record attempt");

    // A deferred delivery stays pending with a retry time.
    let deferred = store_a.create(&params("Deferred?")).await.expect("create");
    let deferral = store_a
        .defer_channel_delivery(deferred.id, &unclaimed, 3_600)
        .await
        .expect("defer");
    let foreign_deferral = store_b
        .defer_channel_delivery(deferred.id, &unclaimed, 3_600)
        .await
        .expect("org B deferral attempt");
    let foreign_read = store_b.get(deferred.id).await.expect("org B read");

    log.record(format_args!(
        "foreign_withdrawal={foreign_withdrawal:?} rearmed={rearmed:?} \
         retrying={:?} retry_state={retry_state} retry_at={retry_at:?} \
         foreign_claim={foreign_claim:?} foreign_retry={foreign_retry:?} closed={closed:?} \
         deferral={deferral} foreign_deferral={foreign_deferral} foreign_read={foreign_read:?}",
        retrying.channel_delivery
    ));
    assert!(
        foreign_withdrawal.is_err(),
        "org B must not withdraw org A's request: {foreign_withdrawal:?}"
    );
    assert_eq!(
        rearmed,
        (
            ("in_flight".to_string(), owed_lease.clone()),
            ("in_flight".to_string(), owed_lease),
            ("done".to_string(), None),
        ),
        "a delivery that may be on the channel is re-armed; a definite failure is not"
    );
    assert_eq!(retrying.status, FeedbackStatus::Withdrawn);
    assert_eq!(retrying.channel_delivery.as_ref(), Some(&failing));
    assert_eq!(retry_state, "in_flight", "the failed retraction stays owed");
    assert!(
        retry_at.as_deref().is_some_and(|retry_at| retry_at > "2026"),
        "with a retry time ahead: {retry_at:?}"
    );
    assert_eq!(foreign_claim, None, "org B must not claim org A's delivery");
    assert!(
        foreign_retry.is_none(),
        "org B must not schedule org A's retraction"
    );
    assert!(
        closed.is_none(),
        "an interrupted send on a withdrawn request is not closed"
    );
    assert_eq!(state_of(raced.id).await.0, "in_flight");
    assert!(deferral, "org A defers its own delivery");
    assert!(!foreign_deferral, "org B must not defer org A's delivery");
    assert!(
        foreign_read.is_none(),
        "org B must not read org A's request"
    );
    let (deferred_state, deferred_until) = state_of(deferred.id).await;
    assert_eq!(deferred_state, "pending");
    assert!(
        deferred_until.is_some(),
        "a deferred delivery carries its retry time"
    );
    assert!(
        store_a
            .get(deferred.id)
            .await
            .expect("read")
            .expect("own")
            .channel_delivery
            .is_none(),
        "a deferral records nothing"
    );

    fixture.release().await;
}

/// Workspace event feed (EP17) on the hosted request login: a session
/// lifecycle event pushed through the hosted request-side session store
/// (`DatabaseSessionStore::new_request`, what `AppState::session_store` is on a
/// real hosted server) reaches `workspace_feed_events`.
///
/// The feed's session producer runs inside the `session_events` append and
/// reads the session's row, which forced row-level security on `sessions`
/// hides from an unsigned request transaction. The request store used to
/// append unsigned, so the mirror found no row and silently appended nothing;
/// it now appends in the session organization's signed tenant transaction.
/// The test also proves the remaining failure is explicit: an unsigned append
/// still records the session's own event, and the mirror reports the session
/// as not visible instead of returning as if the session had no workspace.
/// Organization B never sees organization A's feed. No mocks: the real
/// request login, the real migrated catalog and the production store.
#[tokio::test]
async fn hosted_request_store_mirrors_session_lifecycle_into_workspace_feed() {
    let mut log = FailureLog::new(
        "draft-store-request-role-pg",
        "hosted-request-store-workspace-feed",
    );
    let fixture = executor_policy_fixture("feed_mirror").await;
    let (org_a, org_b) = (fixture.org_a.clone(), fixture.org_b.clone());
    let request_db = Arc::new(fixture.request_db.clone());
    let store = DatabaseSessionStore::new_request(Arc::clone(&request_db));

    let workspace = tempfile::tempdir().expect("session workspace");
    let session_id = store
        .create_session(&timeline_task_request(&org_a, workspace.path()))
        .await
        .expect("create an org A session through the request login")
        .into_iter()
        .next()
        .expect("one session");
    // The session belongs to an enrolled workspace. Recorded through the
    // request login in org A's signed transaction, as task creation does.
    let workspace_uid = "ws_01J9Z3K7Q8M2N4P6R8S0T2V4W6";
    let mut signed = request_db.begin_tenant_tx(&org_a).await.expect("sign org A");
    let tagged = sqlx::query("UPDATE sessions SET workspace_uid = $1 WHERE id = $2")
        .bind(workspace_uid)
        .bind(&session_id)
        .execute(signed.as_mut())
        .await
        .expect("record the session's workspace")
        .rows_affected();
    signed.commit().await.expect("commit the session's workspace");
    assert_eq!(tagged, 1, "org A's signed transaction must see its session");

    store
        .add_session_event(
            &session_id,
            SessionEvent::SessionStarted(SessionStartedEvent {
                associated_account: None,
                associated_provider: None,
                llm_policy: None,
                timestamp: 1,
            }),
        )
        .await
        .expect("push the lifecycle event through the request store");

    let feed = |org: String| {
        let request_db = Arc::clone(&request_db);
        async move {
            let mut signed = request_db.begin_tenant_tx(&org).await.expect("sign org");
            let rows: Vec<(String, Option<String>)> = sqlx::query_as(
                "SELECT kind, session_id FROM workspace_feed_events \
                 WHERE workspace_uid = $1 ORDER BY seq",
            )
            .bind(workspace_uid)
            .fetch_all(signed.as_mut())
            .await
            .expect("read the workspace feed");
            signed.rollback().await.expect("end the feed read");
            rows
        }
    };
    let org_a_feed = feed(org_a.clone()).await;
    let org_b_feed = feed(org_b.clone()).await;

    // The remaining unsigned path fails explicitly and keeps its event.
    let unsigned_seq = ah_local_db::SessionEventStore::new(request_db.pool())
        .append(&session_id, "session_ended", Some("{}"))
        .await
        .expect("an unsigned append still records the session's own event");
    let mut unsigned = request_db.pool().begin().await.expect("begin unsigned");
    let unsigned_mirror = ah_local_db::workspace_feed::mirror_session_event(
        &mut unsigned,
        &session_id,
        unsigned_seq + 1,
        "session_ended",
        Some("{}"),
        "2026-10-14T00:00:00Z",
    )
    .await
    .expect("the mirror's savepoint protects the caller's transaction");
    unsigned.rollback().await.expect("end the unsigned probe");
    let recorded_kinds: Vec<String> =
        sqlx::query_scalar("SELECT kind FROM session_events WHERE session_id = $1 ORDER BY seq")
            .bind(&session_id)
            .fetch_all(request_db.pool())
            .await
            .expect("read the session's own events");
    let org_a_feed_after = feed(org_a.clone()).await;
    log.record(format_args!(
        "org_a_feed={org_a_feed:?} org_b_feed={org_b_feed:?} \
         unsigned_mirror={unsigned_mirror:?} recorded_kinds={recorded_kinds:?} \
         org_a_feed_after={org_a_feed_after:?}"
    ));

    assert_eq!(
        org_a_feed,
        vec![("session.started".to_string(), Some(session_id.clone()))],
        "the lifecycle event pushed through the hosted request store must reach the feed"
    );
    assert!(org_b_feed.is_empty(), "org B must not see org A's feed");
    match &unsigned_mirror {
        ah_local_db::SessionMirrorOutcome::Failed(error) => assert!(
            error.contains("not visible"),
            "the unsigned mirror must name the invisible session: {error}"
        ),
        other => panic!("an unsigned mirror must fail explicitly, not report {other:?}"),
    }
    assert!(
        recorded_kinds.iter().any(|kind| kind == "session_started")
            && recorded_kinds.iter().any(|kind| kind == "session_ended"),
        "both session events must be recorded in the session's own stream: {recorded_kinds:?}"
    );
    assert_eq!(
        org_a_feed_after, org_a_feed,
        "the unsigned append must not reach the feed"
    );

    drop(store);
    drop(request_db);
    fixture.release().await;
}

/// One `POST /api/v1/sessions/import` through the production handler, as the
/// executor `executor` of `org` holding a `session_import` token for
/// `owner`.
async fn hosted_session_import(
    state: &AppState,
    org: &str,
    executor: &str,
    owner: &str,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    use ah_rest_server::handlers::session_import::import_session;
    use ah_rest_server::recording_upload_auth::RecordingUploadAuthorization;
    use axum::response::IntoResponse;
    let request: ah_rest_api_contract::SessionImportRequest =
        serde_json::from_value(body).expect("a well-formed registration");
    let response = match import_session(
        Extension(TenantContext::new(
            TenantId::new(org.to_string()).expect("valid org id"),
        )),
        Extension(AuthenticatedTenantPrincipal {
            user_id: Some(owner.to_string()),
            role: Some("owner".to_string()),
        }),
        State(state.clone()),
        Some(Extension(RecordingUploadAuthorization(
            session_import_claims(org, executor, owner),
        ))),
        Json(request),
    )
    .await
    {
        Ok(json) => json.into_response(),
        Err(response) => response,
    };
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read import response body");
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

/// The validated claims of a `session_import` token, minted by the hub's own
/// signer (the gateway's issuing path is proven in `recording_upload_auth`).
fn session_import_claims(
    org: &str,
    executor: &str,
    owner: &str,
) -> ah_rest_server::recording_upload_auth::RecordingUploadClaims {
    use ah_rest_server::recording_upload_auth::{
        RECORDING_UPLOAD_TOKEN_TTL, RecordingUploadTokens, SessionImportGrant,
    };
    let tokens = RecordingUploadTokens::from_session_secret("hosted-session-import");
    let token = tokens
        .mint_session_import(
            SessionImportGrant {
                executor_id: executor,
                org_id: org,
                owner_user_id: Some(owner),
            },
            RECORDING_UPLOAD_TOKEN_TTL,
        )
        .expect("mint a session_import token");
    tokens.validate(&token).expect("the token validates")
}

/// The registration body of a synthetic native session whose covered bytes
/// hash to `sha` (`native_len` bytes), optionally with a prefix check.
fn import_body(
    native_session_id: &str,
    converter_version: u32,
    native_len: u64,
    sha: &str,
    prefix: Option<(u64, &str)>,
) -> serde_json::Value {
    let mut body = serde_json::json!({
        "agent": "codex",
        "native_session_id": native_session_id,
        "origin_host": "hosted-test-host",
        "cwd": "/home/u/project",
        "vcs": {"repo_url": null, "branch": "main", "commit": null},
        "converter_version": converter_version,
        "native_len": native_len,
        "native_sha256": sha,
    });
    if let Some((len, sha256)) = prefix {
        body["native_prefix"] = serde_json::json!({"len": len, "sha256": sha256});
    }
    body
}

/// The `AppState` of a multi-tenant server whose database is the fixture's
/// request login, with the session index on upload, `.ahr` recordings under
/// `recordings` and the fixed history key ([`FixedIndexKeys`]).
/// `MockServerDependencies` only supplies the unrelated services.
async fn hosted_index_state(
    fixture: &ExecutorPolicyFixture,
    recordings: &std::path::Path,
) -> AppState {
    use ah_core::EventStoragePolicy;
    use ah_rest_server::ahr_events::AhrEventWriterRegistry;

    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        recordings_dir: Some(recordings.to_path_buf()),
        index_recordings_on_upload: true,
        ..ServerConfig::default()
    };
    let mut state = MockServerDependencies::new(config)
        .await
        .expect("mock dependencies")
        .into_state();
    let request_db = Arc::new(fixture.request_db.clone());
    state.db = Arc::clone(&request_db);
    let writers = Arc::new(AhrEventWriterRegistry::new(
        recordings.to_path_buf(),
        EventStoragePolicy::AhrOnly,
    ));
    state.ahr_event_writers = Some(Arc::clone(&writers));
    state.session_store = Arc::new(DatabaseSessionStore::with_ahr_writers_request(
        request_db, writers,
    ));
    state.chat_history_keys = Arc::new(FixedIndexKeys);
    state
}

/// Import one synthetic session into `org` through the production
/// registration route, as `executor` holding a `session_import` token for
/// `alice`, and upload one log event whose text is `text` through the
/// production recording routes (append, then finalize), which index it.
/// Returns the session id.
async fn hosted_recorded_session(
    state: &AppState,
    org: &str,
    executor: &str,
    native_session_id: &str,
    text: &str,
) -> String {
    use ah_recorder::format::{RecAgentEvent, Record};
    use ah_rest_api_contract::{RECORDING_GENERATION_HEADER, RecordingFinalizeRequest};
    use ah_rest_server::handlers::recording::{append_recording, finalize_recording};
    use ah_rest_server::recording_upload_auth::RecordingUploadAuthorization;

    let tenant = TenantContext::new(TenantId::new(org.to_string()).expect("org"));
    let (status, created) = hosted_session_import(
        state,
        org,
        executor,
        "alice",
        import_body(native_session_id, 1, 10, &"e".repeat(64), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let session = created["session_id"].as_str().expect("session id").to_string();
    let generation = created["recording_generation"].as_u64().expect("generation");
    let event = SessionEvent::log(
        ah_rest_api_contract::SessionLogLevel::Info,
        text.to_string(),
        None,
        1_760_000_000_000,
    );
    let record = Record::AgentEvent(RecAgentEvent::new(
        1_760_000_000_000_000_000,
        1,
        ah_recorder::format::session_event_kind_tag(&event),
        serde_json::to_vec(&event).expect("payload"),
    ));
    let mut bytes = Vec::new();
    record.write_to(&mut bytes).expect("encode");
    let mut body = (bytes.len() as u32).to_le_bytes().to_vec();
    body.extend_from_slice(&bytes);
    let mut headers = HeaderMap::new();
    headers.insert(
        "content-type",
        "application/vnd.ah.ahr-frames".parse().expect("header"),
    );
    headers.insert("x-ah-last-event-seq", "1".parse().expect("header"));
    headers.insert("x-ah-frame-count", "1".parse().expect("header"));
    headers.insert(
        RECORDING_GENERATION_HEADER,
        generation.to_string().parse().expect("header"),
    );
    let upload = || {
        Some(Extension(RecordingUploadAuthorization(
            session_import_claims(org, executor, "alice"),
        )))
    };
    let appended = append_recording(
        Extension(tenant.clone()),
        State(state.clone()),
        Path(session.clone()),
        upload(),
        headers.clone(),
        body.into(),
    )
    .await;
    assert!(
        appended.is_ok(),
        "append: {:?}",
        appended.err().map(|r| r.status())
    );
    let finalized = finalize_recording(
        Extension(tenant.clone()),
        State(state.clone()),
        Path(session.clone()),
        upload(),
        headers,
        Json(RecordingFinalizeRequest { final_event_seq: 1 }),
    )
    .await;
    assert!(
        finalized.is_ok(),
        "finalize: {:?}",
        finalized.err().map(|r| r.status())
    );
    session
}

/// Fleet-Session-Archive FSA4 on the hosted request login: the import
/// registration route writes and reads `imported_sessions`, `sessions`,
/// `task_launch_params` and `recordings_index` through the actual non-owner
/// request login, in the organization's signed tenant transaction, under
/// forced row-level security.
///
/// * Create, verify, append (reopening a finalized recording), re-import on a
///   converter bump (claim, truncate, store in one signed transaction) and
///   the older converter's `409` all succeed with the request role's grants
///   (`SELECT, INSERT, UPDATE` on `imported_sessions`; the append and the
///   re-import also raise the recording generation, under the session's
///   events lock), and a sub-agent links
///   to its parent (an UPDATE of the parent's `sessions` row in the tenant).
/// * The key is unique within a tenant only: org B's executor with the same
///   key creates org B's own session.
/// * The recording routes' check admits the token only for its executor's
///   import in its own tenant.
/// * The table is ENABLE+FORCE RLS: an unsigned request transaction sees,
///   changes and inserts nothing, and the request role cannot DELETE even
///   when signed (only the session's deletion cascades).
///
/// No mocks on the path under test: the real request login, the real
/// migrated catalog and the production handler. `MockServerDependencies`
/// only supplies the unrelated `AppState` services, whose database is
/// replaced by the request login.
#[tokio::test]
async fn hosted_session_import_uses_signed_request_role_transactions() {
    let mut log = FailureLog::new(
        "draft-store-request-role-pg",
        "hosted-session-import-request-role",
    );
    let fixture = executor_policy_fixture("session_import").await;
    let (org_a, org_b) = (fixture.org_a.clone(), fixture.org_b.clone());
    let recordings = tempfile::tempdir().expect("recordings directory");
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        recordings_dir: Some(recordings.path().to_path_buf()),
        ..ServerConfig::default()
    };
    let mut state = MockServerDependencies::new(config)
        .await
        .expect("mock dependencies")
        .into_state();
    let request_db = Arc::new(fixture.request_db.clone());
    state.db = Arc::clone(&request_db);
    let (sha_v1, sha_v2) = ("a".repeat(64), "b".repeat(64));

    // Created in org A, with its session and launch-parameter rows.
    let (status, created) = hosted_session_import(
        &state,
        &org_a,
        "exec-a",
        "alice",
        import_body("parent", 1, 10, &sha_v1, None),
    )
    .await;
    log.record(format_args!("created: {status} {created}"));
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["action"], "created");
    assert_eq!(created["recording_generation"], 1);
    let parent = created["session_id"].as_str().expect("session id").to_string();
    let (row_org, owner_user, session_org, session_status, branch): (
        String,
        Option<String>,
        String,
        String,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT i.org_id, i.owner_user_id, s.org_id::text, s.status, p.branch \
         FROM imported_sessions i JOIN sessions s ON s.id = i.session_id \
         JOIN task_launch_params p ON p.session_id = i.session_id WHERE i.session_id = $1",
    )
    .bind(&parent)
    .fetch_one(&fixture.owner)
    .await
    .expect("the registration's three rows, through the migration identity");
    assert_eq!(
        (
            row_org.as_str(),
            owner_user.as_deref(),
            session_org.as_str(),
            session_status.as_str(),
            branch.as_deref()
        ),
        (
            org_a.as_str(),
            Some("alice"),
            org_a.as_str(),
            "completed",
            Some("main")
        )
    );

    // A sub-agent registered second links to its parent.
    let mut child_body = import_body("child", 1, 10, &sha_v1, None);
    child_body["parent_native_session_id"] = serde_json::json!("parent");
    child_body["parent_relation"] = serde_json::json!("sub_agent");
    let (status, child) =
        hosted_session_import(&state, &org_a, "exec-a", "alice", child_body).await;
    assert_eq!(status, StatusCode::OK, "{child}");
    let parents: Option<String> =
        sqlx::query_scalar("SELECT parent_session_ids FROM sessions WHERE id = $1")
            .bind(child["session_id"].as_str().expect("child id"))
            .fetch_one(&fixture.owner)
            .await
            .expect("the child's parentage");
    assert_eq!(
        ah_local_db::SpawnParentage::decode(parents.as_deref()).ids(),
        std::slice::from_ref(&parent)
    );

    // The parent's recording, uploaded and finalized through the request
    // login, then the native file grew: append reopens it.
    let index = ah_local_db::RecordingsIndexStore::new(request_db.pool());
    index.ensure_row(&parent, "events.ahr").await.expect("index row");
    index.bump_acknowledged_seq(&parent, 5).await.expect("ack");
    index
        .mark_finalized(&parent, 5, "2026-10-24T00:00:00Z")
        .await
        .expect("finalize");
    let (status, verify) = hosted_session_import(
        &state,
        &org_a,
        "exec-a",
        "alice",
        import_body("parent", 1, 10, &sha_v1, None),
    )
    .await;
    assert_eq!(
        (
            status,
            verify["action"].clone(),
            verify["acknowledged_seq"].clone()
        ),
        (
            StatusCode::OK,
            serde_json::json!("verify"),
            serde_json::json!(5)
        )
    );
    let (status, grown) = hosted_session_import(
        &state,
        &org_a,
        "exec-a",
        "alice",
        import_body("parent", 1, 20, &sha_v2, Some((10, &sha_v1))),
    )
    .await;
    log.record(format_args!("grown: {status} {grown}"));
    assert_eq!(
        (
            status,
            grown["action"].clone(),
            grown["native_len"].clone(),
            grown["recording_generation"].clone()
        ),
        (
            StatusCode::OK,
            serde_json::json!("append"),
            serde_json::json!(20),
            serde_json::json!(2)
        )
    );
    let row = index.get(&parent).await.expect("index").expect("row");
    assert!(
        !row.finalized && row.acknowledged_seq == 5,
        "reopened, keeping its ack"
    );

    // A converter bump re-imports: the recording is truncated.
    let (status, bumped) = hosted_session_import(
        &state,
        &org_a,
        "exec-a",
        "alice",
        import_body("parent", 2, 20, &sha_v2, Some((20, &sha_v2))),
    )
    .await;
    log.record(format_args!("bumped: {status} {bumped}"));
    assert_eq!(status, StatusCode::OK, "{bumped}");
    assert_eq!(
        (
            bumped["action"].clone(),
            bumped["acknowledged_seq"].clone(),
            bumped["converter_version"].clone(),
            bumped["native_sha256"].clone(),
            bumped["recording_generation"].clone()
        ),
        (
            serde_json::json!("reimport"),
            serde_json::json!(0),
            serde_json::json!(2),
            serde_json::json!(sha_v2),
            serde_json::json!(3)
        )
    );
    assert_eq!(
        index.get(&parent).await.expect("index").expect("row").acknowledged_seq,
        0
    );
    let (status, refused) = hosted_session_import(
        &state,
        &org_a,
        "exec-a",
        "alice",
        import_body("parent", 1, 20, &sha_v2, Some((20, &sha_v2))),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");

    // Org B: the same executor id and key are org B's own session.
    let (status, foreign) = hosted_session_import(
        &state,
        &org_b,
        "exec-a",
        "bob",
        import_body("parent", 1, 10, &sha_v1, None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{foreign}");
    assert_eq!(foreign["action"], "created");
    assert_ne!(foreign["session_id"], parent.as_str());

    // The recording routes admit the token for its executor's import in its
    // tenant only.
    use ah_rest_server::recording_upload_auth::{
        RecordingUploadAuthorization, authorize_recording_upload,
    };
    let tenant = |org: &str| TenantContext::new(TenantId::new(org.to_string()).expect("org"));
    let own = RecordingUploadAuthorization(session_import_claims(&org_a, "exec-a", "alice"));
    authorize_recording_upload(&request_db, &tenant(&org_a), Some(&own), &parent)
        .await
        .expect("its own import");
    let other_executor =
        RecordingUploadAuthorization(session_import_claims(&org_a, "exec-b", "alice"));
    for (org, auth) in [(&org_a, &other_executor), (&org_b, &own)] {
        assert!(
            authorize_recording_upload(&request_db, &tenant(org), Some(auth), &parent)
                .await
                .is_err(),
            "{} in {org} must not reach org A's import",
            auth.0.executor_id
        );
    }

    // Forced RLS, and no DELETE for the request role.
    let (rls_enabled, rls_forced): (bool, bool) = sqlx::query_as(
        "SELECT relrowsecurity, relforcerowsecurity FROM pg_catalog.pg_class \
         WHERE oid = 'public.imported_sessions'::regclass",
    )
    .fetch_one(&fixture.owner)
    .await
    .expect("inspect imported_sessions RLS posture");
    assert!(
        rls_enabled && rls_forced,
        "imported_sessions must be ENABLE+FORCE RLS"
    );
    let unsigned_visible: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM imported_sessions")
        .fetch_one(request_db.pool())
        .await
        .expect("unsigned count");
    let unsigned_updated = sqlx::query("UPDATE imported_sessions SET model = 'unsigned-probe'")
        .execute(request_db.pool())
        .await
        .expect("unsigned update")
        .rows_affected();
    let unsigned_insert = sqlx::query(
        "INSERT INTO imported_sessions (session_id, org_id, origin_node, agent, \
         native_session_id, converter_version, native_len, native_sha256, imported_at, \
         updated_at) VALUES ($1, $2, 'exec-x', 'codex', 'probe', 1, 0, $3, 'now', 'now')",
    )
    .bind(&parent)
    .bind(&org_a)
    .bind(&sha_v1)
    .execute(request_db.pool())
    .await;
    log.record(format_args!(
        "unsigned: visible={unsigned_visible} updated={unsigned_updated} \
         insert={unsigned_insert:?}"
    ));
    assert_eq!((unsigned_visible, unsigned_updated), (0, 0));
    let insert_error = unsigned_insert.expect_err("an unsigned insert is refused").to_string();
    assert!(
        insert_error.contains("row-level security"),
        "refused by the tenant policy: {insert_error}"
    );
    let mut signed = request_db.begin_tenant_tx(&org_a).await.expect("sign org A");
    let delete = sqlx::query("DELETE FROM imported_sessions WHERE session_id = $1")
        .bind(&parent)
        .execute(signed.as_mut())
        .await;
    drop(signed);
    let delete_error = delete.expect_err("the request role has no DELETE").to_string();
    assert!(
        delete_error.contains("permission denied"),
        "refused by the grants: {delete_error}"
    );
    let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM imported_sessions")
        .fetch_one(&fixture.owner)
        .await
        .expect("count through the migration identity");
    assert_eq!(stored, 3, "parent and child in org A, parent in org B");

    drop(state);
    drop(request_db);
    fixture.release().await;
}

/// Fleet-Session-Archive §3 "Sub-agents and forks" on the hosted platform's
/// background store: no sub-agent's events are projected into a recording its
/// origin uploads under recording generations (an imported session's), also
/// when the projection is made by the store that connects as the worker
/// login.
///
/// That store (`with_shared_runtime_state_background` over the delivery
/// worker login, exactly as `real_hosted` dependency construction builds it)
/// has no tenant transaction context and no grant on the request-signed
/// `imported_sessions`, which the test first proves. Before a property on
/// `sessions` (the FSA4 `imported` marker, replaced in FSA10 by
/// `sessions.recording_generation`) it therefore saw every parent as live,
/// and a live child of an imported parent wrote `SubAgent` frames into the
/// imported recording.
///
/// * The parent is registered through the production import route on the
///   request login, which puts it under recording generation 1 in the
///   registration's signed transaction; the worker reads the generation
///   through its policy on `sessions`.
/// * A live child registered under the imported parent pushes an event
///   through the background store: the parent's `events.ahr` stays
///   byte-identical and its high-water mark is unchanged.
/// * Positive control: a live child of a live parent, pushed through the
///   same background store, still projects its `SubAgent` event into the
///   live parent's recording.
///
/// No mocks on the path under test: the real request and worker logins, the
/// real migrated catalog under forced RLS, the production import handler and
/// the production session stores. `MockServerDependencies` only supplies the
/// unrelated `AppState` services the import handler needs.
#[tokio::test]
async fn hosted_worker_projection_skips_an_imported_parent() {
    use ah_core::EventStoragePolicy;
    use ah_rest_server::ahr_events::{
        AhrEventWriterRegistry, events_ahr_path, reconstruct_session_events,
    };

    let mut log = FailureLog::new(
        "draft-store-request-role-pg",
        "hosted-worker-projection-imported-parent",
    );
    let fixture = executor_policy_fixture("import_projection").await;
    let org_a = fixture.org_a.clone();
    let worker_db = Arc::new(fixture.worker_database().await);

    // The worker cannot read imported_sessions at all: the check must not
    // depend on it.
    let worker_import_read = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM imported_sessions")
        .fetch_one(worker_db.pool())
        .await;
    log.record(format_args!(
        "worker imported_sessions read: {worker_import_read:?}"
    ));
    let denied = worker_import_read.expect_err("the worker holds no grant on imported_sessions");
    assert!(
        denied.to_string().contains("permission denied"),
        "refused by the grants: {denied}"
    );

    let recordings = tempfile::tempdir().expect("recordings directory");
    let config = ServerConfig {
        deployment_mode: DeploymentMode::MultiTenant,
        recordings_dir: Some(recordings.path().to_path_buf()),
        ..ServerConfig::default()
    };
    let mut state = MockServerDependencies::new(config)
        .await
        .expect("mock dependencies")
        .into_state();
    let request_db = Arc::new(fixture.request_db.clone());
    state.db = Arc::clone(&request_db);
    let writers = Arc::new(AhrEventWriterRegistry::new(
        recordings.path().to_path_buf(),
        EventStoragePolicy::AhrOnly,
    ));
    let request_store =
        DatabaseSessionStore::with_ahr_writers_request(Arc::clone(&request_db), writers);
    let background = request_store.with_shared_runtime_state_background(Arc::clone(&worker_db));

    // The imported parent, registered through the production route.
    let (status, created) = hosted_session_import(
        &state,
        &org_a,
        "exec-a",
        "alice",
        import_body("imported-parent", 1, 10, &"a".repeat(64), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let imported_parent = created["session_id"].as_str().expect("session id").to_string();

    // Its recording, written as its own (an upload's stand-in: the bytes
    // only need to exist and stay unchanged).
    let event = |timestamp: u64| {
        SessionEvent::SessionStarted(SessionStartedEvent {
            associated_account: None,
            associated_provider: None,
            llm_policy: None,
            timestamp,
        })
    };
    background
        .add_session_event(&imported_parent, event(1))
        .await
        .expect("seed the imported parent's recording");
    let parent_path = events_ahr_path(recordings.path(), &imported_parent);
    let parent_bytes = std::fs::read(&parent_path).expect("the imported recording exists");
    let index = ah_local_db::RecordingsIndexStore::new(worker_db.pool());
    let parent_ack = index
        .get(&imported_parent)
        .await
        .expect("index")
        .map(|row| row.acknowledged_seq);

    // The property, as the worker reads it.
    let generations: Vec<(String, Option<i64>)> =
        sqlx::query_as("SELECT id, recording_generation FROM sessions WHERE id = $1")
            .bind(&imported_parent)
            .fetch_all(worker_db.pool())
            .await
            .expect("the worker reads the generation through its sessions policy");
    assert_eq!(generations, vec![(imported_parent.clone(), Some(1))]);

    // A live child of the imported parent and a live child of a live parent.
    let workspace = tempfile::tempdir().expect("session workspace");
    let create_live = || {
        let request_store = &request_store;
        let request = timeline_task_request(&org_a, workspace.path());
        async move {
            request_store
                .create_session(&request)
                .await
                .expect("create a live org A session through the request login")
                .into_iter()
                .next()
                .expect("one session")
        }
    };
    let live_child = create_live().await;
    let live_parent = create_live().await;
    let live_parent_child = create_live().await;
    request_store
        .register_parent_session(&live_child, &imported_parent)
        .await
        .expect("register the imported parent");
    request_store
        .register_parent_session(&live_parent_child, &live_parent)
        .await
        .expect("register the live parent");
    let live_generation: Option<i64> =
        sqlx::query_scalar("SELECT recording_generation FROM sessions WHERE id = $1")
            .bind(&live_child)
            .fetch_one(worker_db.pool())
            .await
            .expect("a live session's generation");
    assert_eq!(
        live_generation, None,
        "a live session is not under recording generations"
    );

    // Projected through the background store on the worker login.
    let pushed = background.add_session_event(&live_child, event(2)).await;
    let after = std::fs::read(&parent_path).expect("the imported recording");
    let after_ack = index
        .get(&imported_parent)
        .await
        .expect("index")
        .map(|row| row.acknowledged_seq);
    log.record(format_args!(
        "live child of imported parent: pushed={pushed:?} bytes {} -> {} ack {parent_ack:?} -> \
         {after_ack:?} events={:?}",
        parent_bytes.len(),
        after.len(),
        reconstruct_session_events(&parent_path)
    ));
    pushed.expect("the live child's event is recorded");
    assert!(
        after == parent_bytes,
        "a live sub-session's event was projected into an imported recording through the worker \
         store"
    );
    assert_eq!(after_ack, parent_ack, "the imported high-water mark moved");

    // Positive control: the same store still projects into a live parent.
    background
        .add_session_event(&live_parent_child, event(3))
        .await
        .expect("the live parent's child records its event");
    let projected = reconstruct_session_events(&events_ahr_path(recordings.path(), &live_parent))
        .expect("the live parent's recording");
    log.record(format_args!("live parent: {projected:?}"));
    assert!(
        projected.iter().any(|event| matches!(
            event,
            SessionEvent::SubAgent(sub_agent)
                if sub_agent.sub_agent_id == live_parent_child.as_bytes()
                    && sub_agent.parent_session_id == live_parent.as_bytes()
        )),
        "a live parent receives its sub-session's events through the worker store: {projected:?}"
    );

    drop(background);
    drop(request_store);
    drop(state);
    worker_db.pool().close().await;
    drop(request_db);
    fixture.release().await;
}

/// The chat history master key of the session-index test: fixed, so the test
/// neither reads nor provisions a key in an OS credential store (the loader
/// has its own tests in `ah_local_db::chat_history_keys`).
#[derive(Debug)]
struct FixedIndexKeys;

impl ah_local_db::ChatHistoryKeySource for FixedIndexKeys {
    fn load_master_key(&self) -> ah_local_db::ChatHistoryResult<ah_local_db::SymmetricKey> {
        Ok(ah_local_db::SymmetricKey::from_bytes([0x3c; 32]))
    }
}

/// Fleet-Session-Archive FSA5 on the hosted request login: the session index
/// (the tenant's `session-history` rows of the history content store's
/// `conversations`, FSA12) is written, searched and reset through the actual
/// non-owner request login, in the organization's signed tenant
/// transaction, under forced row-level security.
///
/// * An imported session's upload, finalized through the production
///   recording routes, is indexed (the finalize rebuilds its entry), and the
///   production search route finds it for its own organization only: the
///   other organization's search for the same text finds nothing.
/// * The relation is ENABLE+FORCE RLS: an unsigned request transaction sees
///   no entry and cannot insert one; the sealed index's tables no longer
///   exist.
/// * A re-import deletes the entry in the re-import's signed transaction (the
///   request role's DELETE), so the truncated recording's text is gone.
///
/// No mocks on the path under test but the fixed history key
/// ([`FixedIndexKeys`]): the real request login, the real migrated catalog,
/// the production handlers and a request-role session store.
/// `MockServerDependencies` only supplies the unrelated `AppState` services.
#[tokio::test]
async fn hosted_session_index_is_tenant_scoped_under_the_request_role() {
    use ah_local_db::TeamContext;
    use ah_rest_server::handlers::session_search::{SessionSearchParams, search_sessions};
    use axum::extract::Query;
    use axum::response::IntoResponse;

    let mut log = FailureLog::new(
        "draft-store-request-role-pg",
        "hosted-session-index-request-role",
    );
    let fixture = executor_policy_fixture("session_index").await;
    let (org_a, org_b) = (fixture.org_a.clone(), fixture.org_b.clone());
    let recordings = tempfile::tempdir().expect("recordings directory");
    let state = hosted_index_state(&fixture, recordings.path()).await;
    let request_db = Arc::clone(&state.db);
    let tenant = |org: &str| TenantContext::new(TenantId::new(org.to_string()).expect("org"));
    let sha = "e".repeat(64);

    // One imported session per organization, each with one marker.
    let mut sessions = Vec::new();
    for (org, executor, marker) in [
        (&org_a, "exec-a", "HOSTED-INDEX-MARKER-ORCA"),
        (&org_b, "exec-b", "HOSTED-INDEX-MARKER-LYNX"),
    ] {
        let session = hosted_recorded_session(
            &state,
            org,
            executor,
            &format!("index-{executor}"),
            &format!("the agent mentioned {marker} here"),
        )
        .await;
        sessions.push((org.clone(), executor, session, marker));
    }

    // The search route, as each organization.
    let search = |org: String, query: &'static str| {
        let state = state.clone();
        async move {
            let response = search_sessions(
                Extension(tenant(&org)),
                Extension(TeamContext::new(tenant(&org), None)),
                State(state),
                // What the data-auth layer inserts on a multi-tenant server,
                // and the user the tenant middleware authenticated.
                Some(Extension(
                    ah_rest_server::data_auth::DataPrincipal::RestCredential,
                )),
                Some(Extension(AuthenticatedTenantPrincipal {
                    user_id: Some("alice".to_string()),
                    role: Some("owner".to_string()),
                })),
                HeaderMap::new(),
                Query(SessionSearchParams {
                    q: Some(query.to_string()),
                    ..SessionSearchParams::default()
                }),
            )
            .await
            .map(IntoResponse::into_response)
            .unwrap_or_else(IntoResponse::into_response);
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("search body");
            let body: serde_json::Value =
                serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
            (status, body)
        }
    };
    let ids = |body: &serde_json::Value| -> Vec<String> {
        body["hits"]
            .as_array()
            .map(|hits| {
                hits.iter()
                    .map(|hit| hit["session_id"].as_str().unwrap_or_default().to_string())
                    .collect()
            })
            .unwrap_or_default()
    };
    let (session_a, session_b) = (sessions[0].2.clone(), sessions[1].2.clone());
    let (status, own) = search(org_a.clone(), "HOSTED-INDEX-MARKER-ORCA").await;
    log.record(format_args!("org A, its marker: {status} {own}"));
    assert_eq!(status, StatusCode::OK, "{own}");
    assert_eq!(ids(&own), vec![session_a.clone()], "{own}");
    assert!(own["hits"][0].get("imported").is_none(), "{own}");
    assert_eq!(own["hits"][0]["has_filesystem_snapshots"], false, "{own}");
    assert_eq!(own["hits"][0]["origin_node"], "exec-a");
    let (status, foreign) = search(org_b.clone(), "HOSTED-INDEX-MARKER-ORCA").await;
    log.record(format_args!("org B, org A's marker: {status} {foreign}"));
    assert_eq!(status, StatusCode::OK, "{foreign}");
    assert!(
        ids(&foreign).is_empty(),
        "org B finds org A's session: {foreign}"
    );
    let (_, b_own) = search(org_b.clone(), "HOSTED-INDEX-MARKER-LYNX").await;
    assert_eq!(ids(&b_own), vec![session_b.clone()], "{b_own}");

    // Forced RLS on the relation; an unsigned request transaction sees and
    // inserts nothing.
    let (enabled, forced): (bool, bool) = sqlx::query_as(
        "SELECT relrowsecurity, relforcerowsecurity FROM pg_catalog.pg_class \
         WHERE oid = 'public.conversations'::regclass",
    )
    .fetch_one(&fixture.owner)
    .await
    .expect("inspect RLS posture");
    assert!(enabled && forced, "conversations must be ENABLE+FORCE RLS");
    let unsigned: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM conversations")
        .fetch_one(request_db.pool())
        .await
        .expect("unsigned count");
    assert_eq!(unsigned, 0, "an unsigned request reads conversations");
    // The sealed index of migration 20261028000100 stays for earlier
    // releases (docs/Database-Migrations.md rule 8); this build provisions
    // no salt for it (its entries and tokens are counted, signed, by
    // `chat_history_tenant_scope_pg`).
    let salts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM public.chat_history_meta")
        .fetch_one(&fixture.owner)
        .await
        .expect("count the sealed index's salt");
    assert_eq!(salts, 0, "this build provisioned the sealed index's salt");
    let unsigned_insert = sqlx::query(
        "INSERT INTO conversations (org_id, owner_user_id, id, source, platform, unit, title, \
         participants, activity, message_count, body, payload) \
         VALUES ($1, '', $2, 'session-history', 'x', 'bounded-thread', 't', '[]', '0', 0, \
         'b', '\\x00'::bytea)",
    )
    .bind(&org_a)
    .bind(&session_a)
    .execute(request_db.pool())
    .await;
    let insert_error = unsigned_insert.expect_err("an unsigned insert is refused").to_string();
    assert!(
        insert_error.contains("row-level security"),
        "refused by the tenant policy: {insert_error}"
    );
    let stored: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM conversations WHERE index_source_seq IS NOT NULL")
            .fetch_one(&fixture.owner)
            .await
            .expect("entries through the migration identity");
    assert_eq!(stored, 2, "one entry per imported session");

    // A re-import (converter bump) deletes org A's entry with its recording.
    let (status, reimported) = hosted_session_import(
        &state,
        &org_a,
        "exec-a",
        "alice",
        import_body("index-exec-a", 2, 10, &sha, None),
    )
    .await;
    assert_eq!(
        (status, reimported["action"].clone()),
        (StatusCode::OK, serde_json::json!("reimport")),
        "{reimported}"
    );
    let kept: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM conversations WHERE id = $1")
        .bind(&session_a)
        .fetch_one(&fixture.owner)
        .await
        .expect("org A's entry after the re-import");
    assert_eq!(kept, 0, "the re-import deletes the entry");
    let (_, after) = search(org_a.clone(), "HOSTED-INDEX-MARKER-ORCA").await;
    log.record(format_args!("org A after the re-import: {after}"));
    assert!(
        ids(&after).is_empty(),
        "the truncated recording's text: {after}"
    );

    drop(state);
    drop(request_db);
    fixture.release().await;
}

/// A synthetic GitHub token the masking detectors recognise, and its
/// placeholder (`crate::data_access::masking`).
const HOSTED_FIXTURE_SECRET: &str = "ghp_F5a5Z9y8X7w6V5u4T3s2R1q0P9o8N7m6L5k4";
const HOSTED_MASKED_SECRET: &str = "[masked: github-token …L5k4]";

/// Fleet-Session-Archive FSA11 on the hosted request login: a multi-tenant
/// server's session search and excerpt get the Sensitive-Data-Sources
/// defenses (`specs/Sensitive-Data-Sources.md` § "Read budgets on a
/// multi-tenant server").
///
/// * A hit and an excerpt are masked: hosted has no step-up, so a REST
///   caller is always masked.
/// * Each read appends a `data-source.read` record to the caller's
///   organization's `policy_decision_log` chain, through the request login in
///   the organization's signed transaction, under the user's tenant-scoped
///   actor pseudonym; the other organization's chain gains only its own
///   caller's record, both chains verify, and no record names the user, the
///   query or the secret.
/// * The budget is per (organization, user): with one transcript per hour,
///   alice's second excerpt in org A is `429 read-budget-exhausted` (and
///   audited as a refusal), while bob in org A, alice in org B and org A's
///   unattributed (SDK-token) callers each still read.
///
/// * The budget alert the refusal raises names org A and alice, so it is
///   written to the server log and never reaches the alert sink, which
///   addresses tenant zero's owners.
///
/// No mocks on the path under test but the fixed history key and the alert
/// sink, which records what reaches it so the test can see that nothing
/// does (production publishes it to tenant zero's notification route): the
/// real request login, the real migrated catalog and the production handlers
/// and data-access layer. The user each request carries is what the tenant
/// middleware attaches after validating a JWT (`AuthenticatedTenantPrincipal`
/// with the token's `sub`), inserted directly as the other hosted handler
/// tests here do, since the middleware's JWT path has its own tests.
#[tokio::test]
async fn hosted_session_search_is_masked_audited_and_budgeted_per_user() {
    use ah_config_types::data_sources::{
        DataAccessPolicy, HumanAccess, ReadBudget, SESSION_HISTORY_SOURCE, SourceAccessPolicy,
    };
    use ah_local_db::TeamContext;
    use ah_rest_server::data_access::{
        DataAccess, DataAccessAlert, DataAccessAlerts, step_up::StepUpFactorStore,
    };
    use ah_rest_server::data_auth::DataPrincipal;
    use ah_rest_server::handlers::session_search::{
        SessionExcerptParams, SessionSearchParams, search_sessions, session_excerpt,
    };
    use axum::extract::Query;
    use axum::response::IntoResponse;

    const MARKER: &str = "HOSTED-SDS-MARKER-KOALA";
    /// The alerts that reach the deployment's alert sink.
    #[derive(Debug, Default)]
    struct SinkAlerts(std::sync::Mutex<Vec<DataAccessAlert>>);
    #[async_trait]
    impl DataAccessAlerts for SinkAlerts {
        async fn alert(&self, alert: DataAccessAlert) {
            self.0.lock().expect("alerts").push(alert);
        }
    }
    let mut log = FailureLog::new(
        "draft-store-request-role-pg",
        "hosted-session-search-sds-defenses",
    );
    let fixture = executor_policy_fixture("session_search_sds").await;
    let (org_a, org_b) = (fixture.org_a.clone(), fixture.org_b.clone());
    let recordings = tempfile::tempdir().expect("recordings directory");
    let mut state = hosted_index_state(&fixture, recordings.path()).await;
    // `session-history` masked, with a budget of one transcript per hour.
    let policy = DataAccessPolicy::default().with_source(
        SESSION_HISTORY_SOURCE,
        SourceAccessPolicy {
            human_access: HumanAccess::Open,
            masking: true,
            read_budget: ReadBudget {
                sessions_per_hour: 1,
                snippets_per_hour: 100,
                bytes_per_hour: 16 * 1024 * 1024,
            },
        },
    );
    let alerts = Arc::new(SinkAlerts::default());
    state.data_access = Arc::new(DataAccess::new(
        policy,
        StepUpFactorStore::in_memory(),
        ah_user_presence::SystemUserPresence::shared(),
        alerts.clone(),
    ));
    let request_db = Arc::clone(&state.db);
    let tenant = |org: &str| TenantContext::new(TenantId::new(org.to_string()).expect("org"));
    let caller = |user: Option<&str>| {
        Some(Extension(AuthenticatedTenantPrincipal {
            user_id: user.map(str::to_string),
            role: Some("owner".to_string()),
        }))
    };
    let text = format!("the agent mentioned {MARKER} with the token {HOSTED_FIXTURE_SECRET}");
    let session_a = hosted_recorded_session(&state, &org_a, "exec-a", "sds-a", &text).await;
    let session_b = hosted_recorded_session(&state, &org_b, "exec-b", "sds-b", &text).await;

    let body_of = |response: axum::response::Response| async move {
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("response body");
        (status, String::from_utf8_lossy(&bytes).into_owned())
    };
    let search = |org: String, user: Option<&'static str>| {
        let state = state.clone();
        async move {
            let response = search_sessions(
                Extension(tenant(&org)),
                Extension(TeamContext::new(tenant(&org), None)),
                State(state),
                Some(Extension(DataPrincipal::RestCredential)),
                caller(user),
                HeaderMap::new(),
                Query(SessionSearchParams {
                    q: Some(MARKER.to_string()),
                    ..SessionSearchParams::default()
                }),
            )
            .await
            .map(IntoResponse::into_response)
            .unwrap_or_else(IntoResponse::into_response);
            body_of(response).await
        }
    };
    let excerpt = |org: String, user: Option<&'static str>, session: String| {
        let state = state.clone();
        async move {
            let response = session_excerpt(
                Extension(tenant(&org)),
                State(state),
                Some(Extension(DataPrincipal::RestCredential)),
                caller(user),
                Path(session),
                Query(SessionExcerptParams {
                    around: Some(MARKER.to_string()),
                    context: Some(1),
                    max: None,
                }),
            )
            .await
            .map(IntoResponse::into_response)
            .unwrap_or_else(IntoResponse::into_response);
            body_of(response).await
        }
    };
    let assert_masked = |label: &str, (status, text): &(StatusCode, String)| {
        assert_eq!(*status, StatusCode::OK, "{label}: {text}");
        assert!(text.contains(MARKER), "{label} found the session: {text}");
        assert!(
            !text.contains(HOSTED_FIXTURE_SECRET),
            "{label} leaked: {text}"
        );
        assert!(
            text.contains(HOSTED_MASKED_SECRET),
            "{label} masked: {text}"
        );
    };

    // Masked hits and excerpts.
    let hits = search(org_a.clone(), Some("alice")).await;
    log.record(format_args!("alice in A, search: {}", hits.0));
    assert_masked("alice's search in A", &hits);
    assert!(hits.1.contains(&session_a), "{}", hits.1);
    let first = excerpt(org_a.clone(), Some("alice"), session_a.clone()).await;
    log.record(format_args!("alice in A, excerpt: {}", first.0));
    assert_masked("alice's excerpt in A", &first);

    // Per-(org, user) budget: alice's second transcript in A is refused.
    let (status, refused) = excerpt(org_a.clone(), Some("alice"), session_a.clone()).await;
    log.record(format_args!("alice in A, second excerpt: {status}"));
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{refused}");
    assert!(refused.contains("read-budget-exhausted"), "{refused}");
    assert!(
        !refused.contains(MARKER),
        "a refusal serves nothing: {refused}"
    );
    for (label, org, user, session) in [
        ("bob in A", &org_a, Some("bob"), &session_a),
        ("alice in B", &org_b, Some("alice"), &session_b),
        ("A's unattributed caller", &org_a, None, &session_a),
    ] {
        let read = excerpt(org.clone(), user, session.clone()).await;
        log.record(format_args!("{label}, excerpt: {}", read.0));
        assert_masked(label, &read);
    }

    // alice's refusal raised the exhaustion alert; the reads since then gave
    // a spawned publication ample turns to run, and none reached the sink.
    tokio::task::yield_now().await;
    assert_eq!(
        *alerts.0.lock().expect("alerts"),
        Vec::<DataAccessAlert>::new(),
        "a tenant caller's alert never reaches tenant zero's alert sink"
    );

    // The audit records, read back through the request login in each
    // organization's signed transaction.
    let decisions = PolicyDecisionLogStore::new(&request_db);
    let reads = |rows: Vec<ah_local_db::PolicyDecisionRow>| -> Vec<_> {
        rows.into_iter().filter(|row| row.verb == "data-source.read").collect()
    };
    let in_a = reads(decisions.list_for_tenant(&org_a).await.expect("org A's chain"));
    let in_b = reads(decisions.list_for_tenant(&org_b).await.expect("org B's chain"));
    log.record(format_args!("records: A {}, B {}", in_a.len(), in_b.len()));
    let actor = |org: &str, user: Option<&str>| match user {
        Some(user) => hash_actor(org, &format!("rest-credential:user:{user}")),
        None => hash_actor(org, "rest-credential"),
    };
    let summary = |rows: &[ah_local_db::PolicyDecisionRow]| -> Vec<(String, String, String)> {
        rows.iter()
            .map(|row| {
                (
                    row.actor_id_hash.clone(),
                    format!("{:?}", row.decision),
                    row.reason_code.clone(),
                )
            })
            .collect()
    };
    let allow = format!("{:?}", PolicyDecisionOutcome::Allow);
    let deny = format!("{:?}", PolicyDecisionOutcome::Deny);
    let (alice_a, bob_a, nobody_a) = (
        actor(&org_a, Some("alice")),
        actor(&org_a, Some("bob")),
        actor(&org_a, None),
    );
    assert_eq!(
        summary(&in_a),
        vec![
            (alice_a.clone(), allow.clone(), "within-budget".to_string()),
            (alice_a.clone(), allow.clone(), "within-budget".to_string()),
            (alice_a.clone(), deny, "read-budget-exhausted".to_string()),
            (bob_a, allow.clone(), "within-budget".to_string()),
            (nobody_a, allow.clone(), "within-budget".to_string()),
        ],
        "org A's chain holds exactly its callers' reads"
    );
    assert_eq!(
        summary(&in_b),
        vec![(
            actor(&org_b, Some("alice")),
            allow,
            "within-budget".to_string()
        )],
        "org B's chain holds only its own caller's read"
    );
    assert_ne!(
        alice_a,
        actor(&org_b, Some("alice")),
        "the pseudonym is tenant-scoped"
    );
    for row in in_a.iter().chain(&in_b) {
        let detail = row.detail.as_deref().unwrap_or_default();
        for absent in ["alice", "bob", MARKER, HOSTED_FIXTURE_SECRET] {
            assert!(
                !detail.contains(absent),
                "a record names {absent}: {detail}"
            );
        }
        assert!(detail.contains("\"kind\":\"rest-credential\""), "{detail}");
    }
    assert!(in_a[0].detail.as_deref().unwrap_or_default().contains("\"search\":true"));
    for org in [&org_a, &org_b] {
        decisions
            .verify_chain(org)
            .await
            .expect("verify the chain")
            .expect("the organization's chain is intact");
    }

    drop(state);
    drop(request_db);
    fixture.release().await;
}

/// Drops the restricted migration login of
/// [`ah_migrate_converts_marked_sessions_under_the_restricted_migration_login`]
/// after the hosted fixture (declared after this guard, so dropped before it)
/// has dropped the database the login owns. Best effort while unwinding.
struct MigrationLoginGuard {
    admin_url: String,
    role: String,
    released: bool,
}

impl MigrationLoginGuard {
    async fn release(&mut self) {
        self.released = true;
        drop_migration_login(&self.admin_url, &self.role).await;
    }
}

impl Drop for MigrationLoginGuard {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        let (admin_url, role) = (self.admin_url.clone(), self.role.clone());
        let _ = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("build migration login cleanup runtime")
                .block_on(drop_migration_login(&admin_url, &role));
        })
        .join();
    }
}

async fn drop_migration_login(admin_url: &str, role: &str) {
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(admin_url)
        .await
        .expect("connect PostgreSQL cluster admin to drop the migration login");
    sqlx::raw_sql(&format!("DROP ROLE IF EXISTS {role}"))
        .execute(&admin)
        .await
        .expect("drop the restricted migration login");
    admin.close().await;
}

/// Every session's `(id, imported, recording_generation)`, by id, read by the
/// cluster administrator (which row security does not bind).
async fn recording_generation_properties(admin: &sqlx::PgPool) -> Vec<(String, i64, Option<i64>)> {
    sqlx::query_as("SELECT id, imported::bigint, recording_generation FROM sessions ORDER BY id")
        .fetch_all(admin)
        .await
        .expect("read the session properties")
}

/// `relforcerowsecurity` of `sessions` and `imported_sessions`, by name.
async fn sessions_force_flags(admin: &sqlx::PgPool) -> Vec<(String, bool)> {
    sqlx::query_as(
        "SELECT relname::text, relforcerowsecurity FROM pg_catalog.pg_class \
         WHERE oid IN ('public.sessions'::regclass, 'public.imported_sessions'::regclass) \
         ORDER BY relname",
    )
    .fetch_all(admin)
    .await
    .expect("read the FORCE flags")
}

/// FSA10b (`specs/Fleet-Session-Archive.md` §3 "Session properties"):
/// `ah-migrate`'s product phase runs the data step
/// `RecordingGenerations::backfill_postgres`, the forward path for converting
/// sessions marked `imported` to `sessions.recording_generation`. The
/// released migration `20261107000100_sessions_recording_generation`
/// converts the rows it finds, and its compatibility trigger converts rows
/// marked later; the step converts what neither saw.
///
/// The one-shot runs as a production-shaped migration login (CREATEROLE, not
/// a superuser, no BYPASSRLS), the shape of the restricted-principal fixture
/// of `ah-migrate-hosted`'s `migration_pg.rs`, so forced row-level security
/// binds it: a negative control shows it reads no session while FORCE is
/// set, so the conversion can only come from the step lifting FORCE.
///
/// * The database is converged first (the migration ran on it), then given
///   sessions marked `imported` with the property `NULL`, written with
///   triggers suppressed (`session_replication_role = replica`), as logical
///   replication's apply and `pg_restore --disable-triggers` write rows: the
///   compatibility trigger never runs for them, so only the step converts
///   them.
/// * The second run converts every marked session in both organizations
///   with its import's generation, leaves the live session `NULL`, leaves a
///   session already under generations at its own generation, and leaves
///   FORCE set on both tables.
/// * A third run changes nothing, even after an import row's generation
///   moves: a converted session is never converted again.
///
/// No mocks: the real one-shot (`run_migration`) with the commercial hosted
/// migrator, on a private database of the recipe's ephemeral PostgreSQL.
#[tokio::test]
async fn ah_migrate_converts_marked_sessions_under_the_restricted_migration_login() {
    let mut log = FailureLog::new(
        "draft-store-request-role-pg",
        "fsa10b-recording-generation-data-step",
    );
    sqlx::any::install_default_drivers();
    let admin_url = required_postgres_url();
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let database_name = format!("ahfsa10b_{suffix}");
    let migration_role = format!("ahfsa10b_migrate_{suffix}");
    // `PgNames::with_suffix` names, so the shared fixture release accepts
    // them, with the product catalog in `public` as production has it.
    let mut names = PgNames::with_suffix(&suffix);
    names.schema = "public".to_string();

    let cluster_admin = PgPoolOptions::new()
        .max_connections(1)
        .connect(&admin_url)
        .await
        .expect("connect PostgreSQL cluster admin");
    sqlx::raw_sql(&format!(
        "CREATE ROLE {migration_role} LOGIN PASSWORD 'migrationpw' \
           CREATEROLE NOSUPERUSER NOCREATEDB NOREPLICATION NOBYPASSRLS"
    ))
    .execute(&cluster_admin)
    .await
    .expect("create the production-shaped migration login");
    let mut login_guard = MigrationLoginGuard {
        admin_url: admin_url.clone(),
        role: migration_role.clone(),
        released: false,
    };
    sqlx::raw_sql(&format!(
        "CREATE DATABASE {database_name} OWNER {migration_role}"
    ))
    .execute(&cluster_admin)
    .await
    .expect("create the migration-owned database");
    cluster_admin.close().await;
    let mut fixture = ah_platform_api::test_support::HostedFixture::with_database(
        &std::env::temp_dir().join("ah-rest-server-test-logs"),
        &admin_url,
        &database_name,
        &names,
    );

    // What the deployment provisions before the first `ah-migrate`: the
    // platform roles, held by the migration login with SET but without
    // INHERIT, and the crypto foundation.
    let url = database_url(&admin_url, &database_name);
    let admin = PgPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .expect("connect the cluster administrator to the fixture database");
    sqlx::raw_sql(&format!(
        "DO $bootstrap$ \
         BEGIN \
           IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '{crypto_executor}') THEN \
             CREATE ROLE {crypto_executor} NOLOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB \
               NOCREATEROLE NOREPLICATION; \
           END IF; \
         END $bootstrap$; \
         CREATE ROLE {owner} NOLOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOREPLICATION; \
         CREATE ROLE {request} LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOREPLICATION; \
         CREATE ROLE {worker} LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOREPLICATION; \
         CREATE ROLE {maintenance} NOLOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE \
           NOREPLICATION; \
         GRANT {owner} TO {migration_role} WITH ADMIN TRUE, SET TRUE, INHERIT FALSE; \
         GRANT {request} TO {migration_role} WITH ADMIN TRUE, SET TRUE, INHERIT FALSE; \
         GRANT {worker} TO {migration_role} WITH ADMIN TRUE, SET TRUE, INHERIT FALSE; \
         GRANT {maintenance} TO {migration_role} WITH ADMIN TRUE, SET TRUE, INHERIT FALSE; \
         GRANT {crypto_executor} TO {owner} WITH ADMIN FALSE, SET TRUE, INHERIT TRUE; \
         CREATE SCHEMA IF NOT EXISTS {crypto_schema}; \
         CREATE EXTENSION IF NOT EXISTS pgcrypto WITH SCHEMA {crypto_schema}; \
         REVOKE ALL ON SCHEMA {crypto_schema} FROM PUBLIC; \
         GRANT USAGE ON SCHEMA {crypto_schema} TO {crypto_executor}; \
         REVOKE ALL ON FUNCTION {crypto_schema}.hmac(BYTEA, BYTEA, TEXT) FROM PUBLIC; \
         GRANT EXECUTE ON FUNCTION {crypto_schema}.hmac(BYTEA, BYTEA, TEXT) TO {crypto_executor}",
        crypto_executor = names.crypto_executor,
        crypto_schema = names.crypto_schema,
        owner = names.owner,
        request = names.request,
        worker = names.worker,
        maintenance = names.maintenance,
    ))
    .execute(&admin)
    .await
    .expect("bootstrap the platform roles and the crypto foundation");

    let restricted_url = {
        let mut restricted = url::Url::parse(&url).expect("parse the fixture database URL");
        restricted.set_username(&migration_role).expect("set the migration login");
        restricted.set_password(Some("migrationpw")).expect("set its password");
        restricted.to_string()
    };
    let config = || MigrationConfig {
        migration_database_url: restricted_url.clone(),
        org_context_key: ah_platform_api::test_support::org_context_key_for_tests(),
        hosted_migrator: ah_platform_api::test_support::hosted_migrator_for_tests(),
        phase: MigrationPhase::FullCurrent,
        platform_names: Some(names.clone()),
    };
    run_migration(config())
        .await
        .expect("the restricted migration login migrates and converges a fresh database");

    let login: (bool, bool) =
        sqlx::query_as("SELECT rolsuper, rolbypassrls FROM pg_catalog.pg_roles WHERE rolname = $1")
            .bind(&migration_role)
            .fetch_one(&admin)
            .await
            .expect("read the migration login's attributes");
    assert_eq!(
        login,
        (false, false),
        "the one-shot runs as a login row security binds"
    );
    let forced = vec![
        ("imported_sessions".to_string(), true),
        ("sessions".to_string(), true),
    ];
    assert_eq!(
        sessions_force_flags(&admin).await,
        forced,
        "a converged hosted database forces row security on both tables"
    );

    // Marked sessions that neither the migration's backfill nor the
    // compatibility trigger saw.
    let org_a = uuid::Uuid::new_v4().to_string();
    let org_b = uuid::Uuid::new_v4().to_string();
    {
        let mut seed = admin.begin().await.expect("begin the seed transaction");
        sqlx::query("SET LOCAL session_replication_role = replica")
            .execute(&mut *seed)
            .await
            .expect("suppress triggers for the seed");
        for (org, slug) in [(&org_a, "fsa10b-a"), (&org_b, "fsa10b-b")] {
            sqlx::query(
                "INSERT INTO orgs (id, name, slug, status, plan) \
                 VALUES ($1::uuid, $2, $3, 'active', 'team')",
            )
            .bind(org)
            .bind(format!("FSA10b {slug}"))
            .bind(format!("{slug}-{suffix}"))
            .execute(&mut *seed)
            .await
            .expect("seed an organization");
        }
        // (session, org, imported, its property, its import's generation)
        let sessions = [
            ("a-imported", &org_a, 1_i64, None, Some(3_i64)),
            ("b-live", &org_a, 0, None, None),
            ("c-imported-other-org", &org_b, 1, None, Some(2)),
            ("d-already-converted", &org_a, 1, Some(5_i64), Some(1)),
        ];
        for (id, org, imported, generation, import_generation) in sessions {
            sqlx::query(
                "INSERT INTO sessions (id, org_id, status, started_at, imported, \
                 recording_generation) \
                 VALUES ($1, $2::uuid, 'completed', '2026-11-07T00:00:00Z', $3, $4)",
            )
            .bind(id)
            .bind(org)
            .bind(imported)
            .bind(generation)
            .execute(&mut *seed)
            .await
            .unwrap_or_else(|error| panic!("seed session {id}: {error}"));
            if let Some(import_generation) = import_generation {
                sqlx::query(
                    "INSERT INTO imported_sessions (session_id, org_id, origin_node, agent, \
                     native_session_id, converter_version, native_len, native_sha256, \
                     imported_at, updated_at, recording_generation) \
                     VALUES ($1, $2, 'exec-1', 'codex', $1, 1, 10, $3, 'now', 'now', $4)",
                )
                .bind(id)
                .bind(org)
                .bind("ab".repeat(32))
                .bind(import_generation)
                .execute(&mut *seed)
                .await
                .unwrap_or_else(|error| panic!("seed the import of {id}: {error}"));
            }
        }
        seed.commit().await.expect("commit the seed");
    }
    let before = recording_generation_properties(&admin).await;
    log.record(format_args!("before the step: {before:?}"));
    assert_eq!(
        before,
        vec![
            ("a-imported".to_string(), 1, None),
            ("b-live".to_string(), 0, None),
            ("c-imported-other-org".to_string(), 1, None),
            ("d-already-converted".to_string(), 1, Some(5)),
        ],
        "negative control: no trigger converted the rows written as a replica"
    );

    // Negative control: under FORCE the migration login sees no session (or
    // may not even evaluate the tenant policy), so only lifting FORCE lets
    // the step convert anything.
    let restricted = PgPoolOptions::new()
        .max_connections(1)
        .connect(&restricted_url)
        .await
        .expect("connect as the migration login");
    let visible = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM sessions")
        .fetch_one(&restricted)
        .await;
    log.record(format_args!(
        "migration login reads sessions under FORCE: {visible:?}"
    ));
    assert!(
        !matches!(visible, Ok(count) if count > 0),
        "FORCE binds the migration login: {visible:?}"
    );
    restricted.close().await;

    run_migration(config())
        .await
        .expect("ah-migrate's product phase runs the data step as the migration login");
    let converted = recording_generation_properties(&admin).await;
    log.record(format_args!("after the step: {converted:?}"));
    let expected = vec![
        ("a-imported".to_string(), 1, Some(3)),
        ("b-live".to_string(), 0, None),
        ("c-imported-other-org".to_string(), 1, Some(2)),
        ("d-already-converted".to_string(), 1, Some(5)),
    ];
    assert_eq!(
        converted, expected,
        "every marked session converts once, in every organization"
    );
    assert_eq!(
        sessions_force_flags(&admin).await,
        forced,
        "the step sets FORCE again"
    );

    // Idempotence: a converted session is not recomputed from its import,
    // even when the import's (retired) generation column moves.
    sqlx::query("UPDATE imported_sessions SET recording_generation = 9 WHERE session_id = $1")
        .bind("a-imported")
        .execute(&admin)
        .await
        .expect("move the retired generation of an import");
    run_migration(config()).await.expect("a third run of the one-shot");
    assert_eq!(
        recording_generation_properties(&admin).await,
        expected,
        "a second run of the step changes nothing"
    );
    assert_eq!(
        sessions_force_flags(&admin).await,
        forced,
        "FORCE stays set"
    );

    admin.close().await;
    fixture.release().await;
    login_guard.release().await;
}
