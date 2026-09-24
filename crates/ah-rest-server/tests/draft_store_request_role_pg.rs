// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mandatory PostgreSQL proof for durable draft CRUD and Org-Team OT4 scope.
//!
//! This fixture connects through the platform-created non-owner request login.
//! Every store operation must therefore establish the same signed tenant
//! transaction context used by the production REST server. It deliberately
//! panics without the canonical ephemeral PostgreSQL instead of turning the
//! production-constructor proof into an optional test.

use ah_local_db::{
    CreateLoginRequestParams, Database, DraftRecord, DraftStore, LoginRequestFilter,
    LoginRequestStore, LoginStatus, NewSessionSuggestion, NewShareGrant, PoolConfig,
    ResolvedShareGrant, SessionSuggestionStore, ShareGrantStore, TeamId, TenantContext, TenantId,
    TenantTransactionContext,
};
use ah_migrate::{MigrationConfig, MigrationPhase, run_migration};
use ah_platform_api::schema::PgNames;
use ah_platform_api::security::OrgContextSigner;
use async_trait::async_trait;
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
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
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
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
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
        org_context_signer: ah_platform_api::test_support::org_context_signer_for_tests(),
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
        "DROP ROLE IF EXISTS {delivery_worker}, {}, {}, {}, {}",
        names.request, names.worker, names.maintenance, names.owner
    ))
    .execute(&cluster_admin)
    .await
    .expect("drop isolated platform roles");
    cluster_admin.close().await;
}
