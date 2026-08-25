// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mandatory PostgreSQL proof for the deployment-compatible draft store.
//!
//! This fixture connects directly as platform revision 50027373's non-owner
//! request login. Every logical store operation must enter the exact legacy
//! `begin_org_tx` primitive, which pins transaction-local `ah.org_id`. The old
//! `drafts` catalog predates signed org contexts, team scope, and a forced-RLS
//! policy, so tenant predicates remain a compatibility defense-in-depth layer;
//! the signed/RLS product-table cutover is intentionally not claimed here.

use ah_local_db::{
    Database, DraftRecord, DraftStore, DraftTenantTransactionContext, PoolConfig, TenantContext,
    TenantId,
};
use ah_platform_api::schema::PgNames;
use ah_rest_api_contract::{
    DraftAgentConfig, PersistedDraftModels, decode_persisted_draft, encode_persisted_draft,
};
use ah_rest_server::handlers::drafts::{
    create_draft, delete_draft, get_draft, list_drafts, update_draft,
};
use ah_rest_server::middleware::tenant::HostedRequestPool;
use ah_rest_server::mock_dependencies::MockServerDependencies;
use ah_rest_server::{DeploymentMode, ServerConfig};
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::Extension;
use axum::http::{Request, StatusCode};
use axum::routing::{delete, get, post, put};
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use std::sync::atomic::{AtomicUsize, Ordering};
use tower::ServiceExt;

#[derive(Debug, Default)]
struct LegacyPlatformTenantTransactionContext {
    begins: AtomicUsize,
}

impl DraftTenantTransactionContext for LegacyPlatformTenantTransactionContext {
    fn begin<'a>(
        &'a self,
        pool: &'a sqlx::AnyPool,
        tenant_id: &'a str,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<sqlx::Transaction<'a, sqlx::Any>, sqlx::Error>>
                + Send
                + 'a,
        >,
    > {
        self.begins.fetch_add(1, Ordering::SeqCst);
        Box::pin(ah_platform_api::security::begin_org_tx(pool, tenant_id))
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
        owner: format!("draft_owner_{suffix}"),
        request: format!("draft_request_{suffix}"),
        worker: format!("draft_worker_{suffix}"),
        maintenance: format!("draft_maint_{suffix}"),
    }
}

async fn seed_tenant(pool: &sqlx::AnyPool, tenant_id: &str, slug: &str) {
    sqlx::query(
        "INSERT INTO tenants (id, name, slug, status, plan) \
         VALUES ($1::uuid, $2, $3, 'active', 'team')",
    )
    .bind(tenant_id)
    .bind(format!("Draft request role {slug}"))
    .bind(slug)
    .execute(pool)
    .await
    .expect("seed tenant through migration identity");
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

fn json_request(method: &str, uri: &str, value: Value) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&value).expect("serialize request body"),
        ))
        .expect("draft request")
}

async fn json_body(response: axum::response::Response) -> Value {
    let body = to_bytes(response.into_body(), usize::MAX).await.expect("read response body");
    serde_json::from_slice(&body).expect("JSON response body")
}

async fn hosted_draft_router(
    request_pool: sqlx::AnyPool,
    tenant: TenantContext,
) -> (Router, sqlx::AnyPool) {
    let mut state = MockServerDependencies::new(ServerConfig::default())
        .await
        .expect("build independent local AppState")
        .into_state();
    let local_pool = state.db.pool().clone();
    state.config.deployment_mode = DeploymentMode::MultiTenant;
    state.config.platform.enabled = true;
    state.config.platform.local_identity_fixtures_enabled = false;
    state.config.database_path = "postgresql://migration-owner.invalid/agent_harbor".to_string();

    let router = Router::new()
        .route("/api/v1/drafts", get(list_drafts))
        .route("/api/v1/drafts", post(create_draft))
        .route("/api/v1/drafts/:id", get(get_draft))
        .route("/api/v1/drafts/:id", put(update_draft))
        .route("/api/v1/drafts/:id", delete(delete_draft))
        .with_state(state)
        .layer(Extension(tenant))
        .layer(Extension(HostedRequestPool(request_pool)));
    (router, local_pool)
}

#[tokio::test]
async fn draft_crud_uses_exact_legacy_request_role_context_and_tenant_predicates() {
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

    let owner_db = Database::open(&url, &PoolConfig::default())
        .await
        .expect("apply exact legacy product migrations");
    ah_platform_api::schema::run_postgres_migrations_in(owner_db.pool(), &names)
        .await
        .expect("apply exact pinned platform tables and security layer");

    let catalog_columns: Vec<String> = sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns \
         WHERE table_schema = 'public' AND table_name = 'drafts' ORDER BY ordinal_position",
    )
    .fetch_all(owner_db.pool())
    .await
    .expect("inspect authoritative draft catalog");
    assert_eq!(
        catalog_columns,
        vec![
            "id",
            "description",
            "repository",
            "branch",
            "models",
            "created_at",
            "updated_at",
            "tenant_id",
        ],
        "compatibility proof must exercise the authoritative old catalog with no team_id or repository_id"
    );
    let rls_enabled: bool = sqlx::query_scalar(
        "SELECT relrowsecurity FROM pg_class c \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'public' AND c.relname = 'drafts'",
    )
    .fetch_one(owner_db.pool())
    .await
    .expect("inspect drafts RLS flag");
    let policy_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pg_policies \
         WHERE schemaname = 'public' AND tablename = 'drafts'",
    )
    .fetch_one(owner_db.pool())
    .await
    .expect("inspect drafts policies");
    assert!(
        !rls_enabled,
        "legacy drafts table must not be misreported as RLS-protected"
    );
    assert_eq!(policy_count, 0, "legacy drafts table has no policy");

    let tenant_a_id = uuid::Uuid::new_v4().to_string();
    let tenant_b_id = uuid::Uuid::new_v4().to_string();
    seed_tenant(owner_db.pool(), &tenant_a_id, &format!("draft-a-{suffix}")).await;
    seed_tenant(owner_db.pool(), &tenant_b_id, &format!("draft-b-{suffix}")).await;

    let request_url =
        ah_platform_api::test_support::prepare_request_login(owner_db.pool(), &url, &names).await;
    let request_db = Database::connect_existing_postgres(&request_url, &PoolConfig::default())
        .await
        .expect("connect directly as request login");
    let identity: String = sqlx::query_scalar("SELECT session_user::text")
        .fetch_one(request_db.pool())
        .await
        .expect("read serving identity");
    assert_eq!(identity, names.request);
    assert_ne!(identity, names.owner);
    let owns_drafts: bool = sqlx::query_scalar(
        "SELECT pg_get_userbyid(relowner) = current_user FROM pg_class c \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'public' AND c.relname = 'drafts'",
    )
    .fetch_one(request_db.pool())
    .await
    .expect("inspect table ownership");
    assert!(!owns_drafts, "request identity must not own drafts");
    let can_create_in_public: bool =
        sqlx::query_scalar("SELECT has_schema_privilege(current_user, 'public', 'CREATE')")
            .fetch_one(request_db.pool())
            .await
            .expect("inspect request DDL privilege");
    assert!(
        !can_create_in_public,
        "serving identity must not have schema DDL privilege"
    );

    // A test-only trigger makes the transaction-local org context observable
    // on every write. The authoritative production table still has no RLS
    // policy; this guard exists only in the isolated test database so changing
    // the concrete REST adapter from platform500's `begin_org_tx` to a plain
    // request-pool transaction makes the mandatory proof fail.
    sqlx::raw_sql(
        r#"
        CREATE FUNCTION assert_draft_org_context() RETURNS trigger
        LANGUAGE plpgsql AS $$
        DECLARE row_org text;
        BEGIN
            IF TG_OP = 'DELETE' THEN
                row_org := OLD.tenant_id::text;
            ELSE
                row_org := NEW.tenant_id::text;
            END IF;
            IF NULLIF(current_setting('ah.org_id', true), '') IS DISTINCT FROM row_org THEN
                RAISE EXCEPTION 'missing or mismatched draft org context';
            END IF;
            IF TG_OP = 'DELETE' THEN
                RETURN OLD;
            END IF;
            RETURN NEW;
        END
        $$;
        CREATE TRIGGER draft_org_context_guard
        BEFORE INSERT OR UPDATE OR DELETE ON drafts
        FOR EACH ROW EXECUTE FUNCTION assert_draft_org_context();
        "#,
    )
    .execute(owner_db.pool())
    .await
    .expect("install test-only draft org-context guard");
    let trigger_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pg_trigger t \
         JOIN pg_class c ON c.oid = t.tgrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'public' AND c.relname = 'drafts' AND NOT t.tgisinternal",
    )
    .fetch_one(owner_db.pool())
    .await
    .expect("inspect test-only draft trigger");
    assert_eq!(trigger_count, 1);

    let unscoped_id = uuid::Uuid::new_v4().to_string();
    let unscoped_write = sqlx::query(
        "INSERT INTO drafts \
         (tenant_id, id, description, repository, branch, models) \
         VALUES ($1::uuid, $2, '', '', NULL, '[]')",
    )
    .bind(&tenant_a_id)
    .bind(&unscoped_id)
    .execute(request_db.pool())
    .await
    .expect_err("plain request-pool write must fail the test-only org-context guard");
    assert!(
        unscoped_write.to_string().contains("missing or mismatched draft org context"),
        "unexpected unscoped-write error: {unscoped_write}"
    );

    let context = LegacyPlatformTenantTransactionContext::default();
    let mut context_probe = context
        .begin(request_db.pool(), &tenant_a_id)
        .await
        .expect("begin exact legacy org transaction");
    let active_org: String = sqlx::query_scalar("SELECT current_setting('ah.org_id', true)")
        .fetch_one(context_probe.as_mut())
        .await
        .expect("read transaction-local org context");
    assert_eq!(active_org, tenant_a_id);
    context_probe.commit().await.expect("commit context probe");
    let leaked_org: Option<String> =
        sqlx::query_scalar("SELECT NULLIF(current_setting('ah.org_id', true), '')")
            .fetch_one(request_db.pool())
            .await
            .expect("probe context reset");
    assert!(
        leaked_org.is_none(),
        "transaction-local org context must reset on commit"
    );

    let tenant_a = TenantContext::new(TenantId::new(tenant_a_id.clone()).expect("valid tenant A"));
    let tenant_b = TenantContext::new(TenantId::new(tenant_b_id.clone()).expect("valid tenant B"));

    // Drive the real REST handlers over the typed request-pool extension while
    // AppState deliberately retains an unrelated local database and is marked
    // as real hosted. Success therefore proves the handlers neither use the
    // migration-capable AppState pool nor take their owner/plain fallback.
    let (app_a, local_pool) =
        hosted_draft_router(request_db.pool().clone(), tenant_a.clone()).await;
    let create_body = json!({
        "prompt": "",
        "repo": { "mode": "none" },
        "agents": [],
        "runtime": { "type": "local" },
        "delivery": { "mode": "patch" }
    });
    let response = app_a
        .clone()
        .oneshot(json_request("POST", "/api/v1/drafts", create_body))
        .await
        .expect("hosted REST create response");
    assert_eq!(response.status(), StatusCode::OK);
    let created = json_body(response).await;
    let rest_id = created["id"].as_str().expect("REST draft id").to_string();
    assert_eq!(created["prompt"], "");
    assert_eq!(created["repo"], json!({ "mode": "none" }));
    assert_eq!(created["agents"], json!([]));
    assert_eq!(created["runtime"], json!({ "type": "local" }));
    assert_eq!(created["delivery"], json!({ "mode": "patch" }));
    assert!(created["createdAt"].is_string());
    assert_eq!(created["createdAt"], created["updatedAt"]);

    let local_copy_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM drafts WHERE id = ?")
        .bind(&rest_id)
        .fetch_one(&local_pool)
        .await
        .expect("inspect unrelated AppState database");
    assert_eq!(
        local_copy_count, 0,
        "hosted REST must not write through AppState's local/owner pool"
    );
    let stored_rest_tenant: String =
        sqlx::query_scalar("SELECT tenant_id::text FROM drafts WHERE id = $1")
            .bind(&rest_id)
            .fetch_one(owner_db.pool())
            .await
            .expect("inspect hosted REST tenant projection");
    assert_eq!(stored_rest_tenant, tenant_a_id);

    let response = app_a
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/v1/drafts")
                .body(Body::empty())
                .expect("hosted REST list request"),
        )
        .await
        .expect("hosted REST list response");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        json_body(response).await,
        json!({ "items": [created.clone()] })
    );

    let (app_b, _) = hosted_draft_router(request_db.pool().clone(), tenant_b.clone()).await;
    let response = app_b
        .oneshot(
            Request::builder()
                .uri(format!("/api/v1/drafts/{rest_id}"))
                .body(Body::empty())
                .expect("cross-tenant hosted REST get request"),
        )
        .await
        .expect("cross-tenant hosted REST get response");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let response = app_a
        .clone()
        .oneshot(json_request(
            "PUT",
            &format!("/api/v1/drafts/{rest_id}"),
            json!({ "prompt": "hosted sparse update" }),
        ))
        .await
        .expect("hosted REST update response");
    assert_eq!(response.status(), StatusCode::OK);
    let updated = json_body(response).await;
    assert_eq!(updated["prompt"], "hosted sparse update");
    assert_eq!(updated["repo"], json!({ "mode": "none" }));
    assert_eq!(updated["createdAt"], created["createdAt"]);

    let response = app_a
        .clone()
        .oneshot(
            Request::builder()
                .method("DELETE")
                .uri(format!("/api/v1/drafts/{rest_id}"))
                .body(Body::empty())
                .expect("hosted REST delete request"),
        )
        .await
        .expect("hosted REST delete response");
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    for method in ["GET", "DELETE"] {
        let response = app_a
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(format!("/api/v1/drafts/{rest_id}"))
                    .body(Body::empty())
                    .expect("deleted hosted REST request"),
            )
            .await
            .expect("deleted hosted REST response");
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    let store_a = DraftStore::for_tenant_transactions(request_db.pool(), &tenant_a, &context);
    let store_b = DraftStore::for_tenant_transactions(request_db.pool(), &tenant_b, &context);

    let draft_a = uuid::Uuid::new_v4().to_string();
    let draft_b = uuid::Uuid::new_v4().to_string();
    store_a
        .insert(&record(&draft_a, "tenant-a"))
        .await
        .expect("create tenant A draft");
    store_b
        .insert(&record(&draft_b, "tenant-b"))
        .await
        .expect("create tenant B draft");
    let stored_tenant: String =
        sqlx::query_scalar("SELECT tenant_id::text FROM drafts WHERE id = $1")
            .bind(&draft_a)
            .fetch_one(owner_db.pool())
            .await
            .expect("inspect inserted tenant projection");
    assert_eq!(stored_tenant, tenant_a_id);

    let own = store_a.get_by_id(&draft_a).await.expect("get own").expect("own draft");
    assert_eq!(own.repository_id, None);
    assert_eq!(own.created_at, "2026-08-25T09:00:00.123456Z");
    assert!(store_b.get_by_id(&draft_a).await.expect("cross-tenant get").is_none());
    assert_eq!(
        store_a
            .list()
            .await
            .expect("list tenant A")
            .into_iter()
            .map(|draft| draft.id)
            .collect::<Vec<_>>(),
        vec![draft_a.clone()]
    );
    assert_eq!(
        store_b
            .list()
            .await
            .expect("list tenant B")
            .into_iter()
            .map(|draft| draft.id)
            .collect::<Vec<_>>(),
        vec![draft_b.clone()]
    );

    let updated = store_a
        .update_with(&draft_a, |mut draft| {
            draft.description = "tenant-a-updated".to_string();
            draft.updated_at = "2026-08-25T09:01:00.654321Z".to_string();
            Ok(draft)
        })
        .await
        .expect("update own")
        .expect("visible own draft");
    assert_eq!(updated.description, "tenant-a-updated");
    assert_eq!(updated.created_at, "2026-08-25T09:00:00.123456Z");
    assert_eq!(updated.updated_at, "2026-08-25T09:01:00.654321Z");
    assert!(store_b.update_with(&draft_a, Ok).await.expect("cross-tenant update").is_none());
    assert!(!store_b.delete_existing(&draft_a).await.expect("cross-tenant delete"));

    // Competing sparse transformations must serialize around the row and each
    // observe the preceding complete envelope rather than overwrite it.
    let first = store_a.update_with(&draft_a, |mut record| {
        let PersistedDraftModels::Draft(mut draft) =
            decode_persisted_draft(&record.models).map_err(ah_local_db::Error::generic)?
        else {
            return Err(ah_local_db::Error::generic("expected versioned draft"));
        };
        draft.prompt = "concurrent prompt".to_string();
        record.description = draft.prompt.clone();
        record.models = encode_persisted_draft(&draft)?;
        record.updated_at = "2026-08-25T09:02:00.000001Z".to_string();
        Ok(record)
    });
    let second = store_a.update_with(&draft_a, |mut record| {
        let PersistedDraftModels::Draft(mut draft) =
            decode_persisted_draft(&record.models).map_err(ah_local_db::Error::generic)?
        else {
            return Err(ah_local_db::Error::generic("expected versioned draft"));
        };
        draft.agents.push(DraftAgentConfig {
            agent_type: "codex".to_string(),
            version: "latest".to_string(),
            instances: 1,
        });
        record.models = encode_persisted_draft(&draft)?;
        record.updated_at = "2026-08-25T09:02:00.000002Z".to_string();
        Ok(record)
    });
    let (first_result, second_result) = tokio::join!(first, second);
    first_result.expect("first concurrent update").expect("first visible draft");
    second_result.expect("second concurrent update").expect("second visible draft");
    let final_record = store_a
        .get_by_id(&draft_a)
        .await
        .expect("get concurrent result")
        .expect("concurrent result exists");
    let PersistedDraftModels::Draft(final_draft) =
        decode_persisted_draft(&final_record.models).expect("decode concurrent result")
    else {
        panic!("expected versioned draft")
    };
    assert_eq!(final_draft.prompt, "concurrent prompt");
    assert_eq!(final_draft.agents.len(), 1);

    assert!(store_a.delete_existing(&draft_a).await.expect("delete own"));
    assert!(store_a.get_by_id(&draft_a).await.expect("get deleted").is_none());
    assert!(store_b.delete_existing(&draft_b).await.expect("delete tenant B"));

    // One context probe plus every CRUD/read/lock/delete operation above must
    // enter the context seam. This catches a future direct-pool shortcut.
    assert_eq!(context.begins.load(Ordering::SeqCst), 16);
    let columns_after: Vec<String> = sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns \
         WHERE table_schema = 'public' AND table_name = 'drafts' ORDER BY ordinal_position",
    )
    .fetch_all(owner_db.pool())
    .await
    .expect("reinspect catalog after serving CRUD");
    assert_eq!(
        columns_after, catalog_columns,
        "serving CRUD must perform no DDL"
    );
    let policies_after: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pg_policies \
         WHERE schemaname = 'public' AND tablename = 'drafts'",
    )
    .fetch_one(owner_db.pool())
    .await
    .expect("reinspect policy catalog");
    assert_eq!(
        policies_after, policy_count,
        "serving CRUD must not create policies"
    );
    let triggers_after: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM pg_trigger t \
         JOIN pg_class c ON c.oid = t.tgrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'public' AND c.relname = 'drafts' AND NOT t.tgisinternal",
    )
    .fetch_one(owner_db.pool())
    .await
    .expect("reinspect draft triggers");
    assert_eq!(
        triggers_after, trigger_count,
        "serving CRUD must not mutate trigger/catalog state"
    );

    request_db.pool().close().await;
    owner_db.pool().close().await;
    sqlx::query(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
         WHERE datname = $1 AND pid <> pg_backend_pid()",
    )
    .bind(&database_name)
    .execute(&cluster_admin)
    .await
    .expect("terminate isolated database sessions");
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
