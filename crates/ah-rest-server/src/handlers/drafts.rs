// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Persisted task-draft management endpoints.

use crate::ServerResult;
use crate::error::ServerError;
use crate::middleware::tenant::HostedRequestPool;
use crate::state::AppState;
use ah_local_db::{DraftRecord, DraftStore, DraftTenantTransactionContext, TenantContext};
use ah_rest_api_contract::{
    DeliveryMode, DraftAgentConfig, DraftCreate, DraftDeliveryConfig, DraftRepoConfig,
    DraftRuntimeConfig, DraftTask, DraftUpdate, PersistedDraftModels, RepoMode, RuntimeType,
    decode_persisted_draft, encode_persisted_draft,
};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::Serialize;

/// Response wrapper matching the latest JavaScript REST client contract.
#[derive(Debug, Serialize)]
pub struct DraftsListResponse {
    pub items: Vec<DraftTask>,
}

/// Adapter for platform revision 50027373's transaction-local org context.
///
/// That compatibility platform does not yet carry the later cryptographic
/// `OrgContextSigner`. Its exact serving primitive is `begin_org_tx`: the
/// request-role pool opens a transaction and pins `ah.org_id` with `SET LOCAL`.
/// This adapter intentionally records that legacy boundary rather than making a
/// stronger security claim than the pinned platform can support.
#[derive(Debug)]
struct LegacyPlatformDraftTransactionContext;

impl DraftTenantTransactionContext for LegacyPlatformDraftTransactionContext {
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
        Box::pin(ah_platform_api::security::begin_org_tx(pool, tenant_id))
    }
}

fn requires_hosted_request_pool(state: &AppState) -> bool {
    state.config.deployment_mode == crate::config::DeploymentMode::MultiTenant
        && state.config.platform.enabled
        && !state.config.platform.local_identity_fixtures_enabled
        && crate::config::is_postgres(&state.config.database_path)
}

fn store<'a>(
    state: &'a AppState,
    tenant: &'a TenantContext,
    hosted_pool: Option<&'a HostedRequestPool>,
    transaction_context: &'a LegacyPlatformDraftTransactionContext,
) -> ServerResult<DraftStore<'a>> {
    if let Some(hosted_pool) = hosted_pool {
        return Ok(DraftStore::for_tenant_transactions(
            &hosted_pool.0,
            tenant,
            transaction_context,
        ));
    }

    if requires_hosted_request_pool(state) {
        return Err(ServerError::Internal(
            "hosted draft persistence refused: non-owner request-role pool/context is absent"
                .to_string(),
        ));
    }

    Ok(DraftStore::new(state.db.pool(), tenant))
}

fn internal_decode_error(id: &str, error: impl std::fmt::Display) -> ServerError {
    tracing::error!(draft_id = %id, error = %error, "failed to decode persisted draft");
    ServerError::Internal(format!("persisted draft {id} is invalid"))
}

fn draft_now() -> String {
    // PostgreSQL stores these legacy columns as TIMESTAMPTZ (microsecond
    // precision). Emit that exact canonical UTC precision so create/get/update
    // preserve byte-identical timestamps across both supported backends.
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.6fZ").to_string()
}

fn legacy_draft(
    record: &DraftRecord,
    agents: Vec<ah_domain_types::AgentChoice>,
) -> ServerResult<DraftCreate> {
    let repo = if record.repository.is_empty() {
        DraftRepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
        }
    } else {
        let url = url::Url::parse(&record.repository).map_err(|error| {
            internal_decode_error(
                &record.id,
                format!("invalid legacy repository URL: {error}"),
            )
        })?;
        DraftRepoConfig {
            mode: RepoMode::Git,
            url: Some(url),
            branch: record.branch.clone(),
        }
    };

    Ok(DraftCreate {
        prompt: record.description.clone(),
        repo,
        agents: agents
            .into_iter()
            .map(|agent| DraftAgentConfig {
                agent_type: agent.agent.software.to_string(),
                version: agent.agent.version,
                instances: agent.count,
            })
            .collect(),
        runtime: DraftRuntimeConfig {
            runtime_type: if record.repository.is_empty() {
                RuntimeType::Local
            } else {
                RuntimeType::Devcontainer
            },
        },
        delivery: DraftDeliveryConfig {
            mode: if record.repository.is_empty() {
                DeliveryMode::Patch
            } else {
                DeliveryMode::Pr
            },
        },
    })
}

fn draft_from_record(record: DraftRecord) -> ServerResult<DraftTask> {
    let draft = match decode_persisted_draft(&record.models)
        .map_err(|error| internal_decode_error(&record.id, error))?
    {
        PersistedDraftModels::Draft(draft) => draft,
        PersistedDraftModels::Legacy(agents) => legacy_draft(&record, agents)?,
    };
    draft
        .validate_for_persistence()
        .map_err(|error| internal_decode_error(&record.id, error))?;

    Ok(DraftTask {
        draft,
        id: record.id,
        created_at: record.created_at,
        updated_at: record.updated_at,
    })
}

fn record_from_draft(
    id: String,
    draft: &DraftCreate,
    created_at: String,
    updated_at: String,
    repository_id: Option<String>,
) -> Result<DraftRecord, ah_local_db::Error> {
    Ok(DraftRecord {
        id,
        description: draft.prompt.clone(),
        repository: draft.repo.url.as_ref().map(ToString::to_string).unwrap_or_default(),
        branch: draft.repo.branch.clone(),
        models: encode_persisted_draft(draft)?,
        created_at,
        updated_at,
        repository_id,
    })
}

/// List all drafts visible in the authenticated legacy tenant scope.
pub async fn list_drafts(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    hosted_pool: Option<Extension<HostedRequestPool>>,
) -> ServerResult<Json<DraftsListResponse>> {
    let transaction_context = LegacyPlatformDraftTransactionContext;
    let records = store(
        &state,
        &tenant,
        hosted_pool.as_ref().map(|extension| &extension.0),
        &transaction_context,
    )?
    .list()
    .await?;
    let items = records.into_iter().map(draft_from_record).collect::<ServerResult<Vec<_>>>()?;
    Ok(Json(DraftsListResponse { items }))
}

/// Create a persisted, potentially incomplete task draft.
pub async fn create_draft(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    hosted_pool: Option<Extension<HostedRequestPool>>,
    Json(draft): Json<DraftCreate>,
) -> ServerResult<Json<DraftTask>> {
    draft.validate_for_persistence().map_err(ServerError::BadRequest)?;

    let id = uuid::Uuid::now_v7().to_string();
    let now = draft_now();
    let record = record_from_draft(id, &draft, now.clone(), now, None)?;
    let transaction_context = LegacyPlatformDraftTransactionContext;
    let draft_store = store(
        &state,
        &tenant,
        hosted_pool.as_ref().map(|extension| &extension.0),
        &transaction_context,
    )?;
    draft_store.insert(&record).await?;
    let persisted = draft_store
        .get_by_id(&record.id)
        .await?
        .ok_or_else(|| ServerError::Internal("created draft could not be reloaded".to_string()))?;
    Ok(Json(draft_from_record(persisted)?))
}

/// Get a specific visible draft.
pub async fn get_draft(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    hosted_pool: Option<Extension<HostedRequestPool>>,
    Path(draft_id): Path<String>,
) -> ServerResult<Json<DraftTask>> {
    let transaction_context = LegacyPlatformDraftTransactionContext;
    let record = store(
        &state,
        &tenant,
        hosted_pool.as_ref().map(|extension| &extension.0),
        &transaction_context,
    )?
    .get_by_id(&draft_id)
    .await?
    .ok_or_else(|| ServerError::NotFound(format!("draft {draft_id}")))?;
    Ok(Json(draft_from_record(record)?))
}

/// Atomically apply a sparse update while preserving untouched fields and the
/// original creation timestamp.
pub async fn update_draft(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    hosted_pool: Option<Extension<HostedRequestPool>>,
    Path(draft_id): Path<String>,
    Json(update): Json<DraftUpdate>,
) -> ServerResult<Json<DraftTask>> {
    update.validate_for_persistence().map_err(ServerError::BadRequest)?;
    let transaction_context = LegacyPlatformDraftTransactionContext;
    let updated = store(
        &state,
        &tenant,
        hosted_pool.as_ref().map(|extension| &extension.0),
        &transaction_context,
    )?
    .update_with(&draft_id, move |record| {
        let mut task = draft_from_record(record.clone())
            .map_err(|error| ah_local_db::Error::generic(error.to_string()))?;
        update.apply_to(&mut task.draft);
        task.draft.validate_for_persistence().map_err(ah_local_db::Error::generic)?;
        record_from_draft(
            record.id,
            &task.draft,
            record.created_at,
            draft_now(),
            record.repository_id,
        )
    })
    .await?
    .ok_or_else(|| ServerError::NotFound(format!("draft {draft_id}")))?;

    Ok(Json(draft_from_record(updated)?))
}

/// Delete a visible draft.
pub async fn delete_draft(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    hosted_pool: Option<Extension<HostedRequestPool>>,
    Path(draft_id): Path<String>,
) -> ServerResult<StatusCode> {
    let transaction_context = LegacyPlatformDraftTransactionContext;
    if !store(
        &state,
        &tenant,
        hosted_pool.as_ref().map(|extension| &extension.0),
        &transaction_context,
    )?
    .delete_existing(&draft_id)
    .await?
    {
        return Err(ServerError::NotFound(format!("draft {draft_id}")));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock_dependencies::MockServerDependencies;
    use crate::{DeploymentMode, ServerConfig};
    use axum::Router;
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use axum::routing::{delete, get, post, put};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    async fn state() -> AppState {
        let config = ServerConfig {
            deployment_mode: DeploymentMode::SingleUser,
            ..ServerConfig::default()
        };
        MockServerDependencies::new(config)
            .await
            .expect("mock dependencies")
            .into_state()
    }

    fn router(state: AppState) -> Router {
        Router::new()
            .route("/api/v1/drafts", get(list_drafts))
            .route("/api/v1/drafts", post(create_draft))
            .route("/api/v1/drafts/:id", get(get_draft))
            .route("/api/v1/drafts/:id", put(update_draft))
            .route("/api/v1/drafts/:id", delete(delete_draft))
            .with_state(state)
            .layer(Extension(TenantContext::default()))
    }

    fn json_request(method: &str, uri: &str, value: Value) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(
                serde_json::to_vec(&value).expect("serialize request"),
            ))
            .expect("request")
    }

    async fn json_body(response: axum::response::Response) -> Value {
        let body = to_bytes(response.into_body(), usize::MAX).await.expect("read body");
        serde_json::from_slice(&body).expect("JSON body")
    }

    fn assert_canonical_draft_timestamp(timestamp: &str) {
        chrono::DateTime::parse_from_rfc3339(timestamp).expect("valid RFC 3339 timestamp");
        let fractional = timestamp
            .strip_suffix('Z')
            .and_then(|without_z| without_z.rsplit_once('.'))
            .map(|(_, fractional)| fractional)
            .expect("UTC timestamp with fractional seconds");
        assert_eq!(
            fractional.len(),
            6,
            "timestamp must have microsecond precision"
        );
        assert!(
            fractional.bytes().all(|byte| byte.is_ascii_digit()),
            "timestamp fraction must contain only digits"
        );
    }

    #[tokio::test]
    async fn exact_footer_draft_round_trips_crud_and_fresh_router_reload() {
        let state = state().await;
        let app = router(state.clone());
        let footer_body = json!({
            "prompt": "",
            "repo": { "mode": "none" },
            "agents": [],
            "runtime": { "type": "local" },
            "delivery": { "mode": "patch" }
        });

        let response = app
            .clone()
            .oneshot(json_request("POST", "/api/v1/drafts", footer_body))
            .await
            .expect("create response");
        assert_eq!(response.status(), StatusCode::OK);
        let created = json_body(response).await;
        let id = created["id"].as_str().expect("draft id").to_string();
        let created_at = created["createdAt"].as_str().expect("createdAt").to_string();
        let updated_at = created["updatedAt"].as_str().expect("updatedAt").to_string();
        assert_canonical_draft_timestamp(&created_at);
        assert_canonical_draft_timestamp(&updated_at);
        assert_eq!(created_at, updated_at);
        assert_eq!(
            created,
            json!({
                "id": id,
                "prompt": "",
                "repo": { "mode": "none" },
                "agents": [],
                "runtime": { "type": "local" },
                "delivery": { "mode": "patch" },
                "createdAt": created_at,
                "updatedAt": updated_at
            })
        );

        // A fresh router over the same database models a WebUI reload; no
        // browser-local state participates in these reads.
        let reloaded_app = router(state);
        let response = reloaded_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/drafts")
                    .body(Body::empty())
                    .expect("list request"),
            )
            .await
            .expect("list response");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            json_body(response).await,
            json!({ "items": [created.clone()] })
        );

        let response = reloaded_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v1/drafts/{id}"))
                    .body(Body::empty())
                    .expect("get request"),
            )
            .await
            .expect("get response");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(json_body(response).await, created);

        let response = reloaded_app
            .clone()
            .oneshot(json_request(
                "PUT",
                &format!("/api/v1/drafts/{id}"),
                json!({ "prompt": "Incremental autosave" }),
            ))
            .await
            .expect("partial update response");
        assert_eq!(response.status(), StatusCode::OK);
        let partially_updated = json_body(response).await;
        assert_eq!(partially_updated["prompt"], "Incremental autosave");
        assert_eq!(partially_updated["repo"], json!({ "mode": "none" }));
        assert_eq!(partially_updated["agents"], json!([]));
        assert_eq!(partially_updated["runtime"], json!({ "type": "local" }));
        assert_eq!(partially_updated["delivery"], json!({ "mode": "patch" }));
        assert_eq!(partially_updated["createdAt"], created_at);

        let response = reloaded_app
            .clone()
            .oneshot(json_request(
                "PUT",
                &format!("/api/v1/drafts/{id}"),
                json!({
                    "prompt": "Implement the production launch",
                    "repo": {
                        "mode": "git",
                        "url": "https://github.com/agent-harbor/main.git",
                        "branch": "main"
                    },
                    "runtime": { "type": "devcontainer" },
                    "delivery": { "mode": "pr" },
                    "agents": [{ "type": "codex", "version": "latest", "instances": 1 }]
                }),
            ))
            .await
            .expect("complete update response");
        assert_eq!(response.status(), StatusCode::OK);
        let updated = json_body(response).await;
        let final_updated_at = updated["updatedAt"].as_str().expect("updatedAt").to_string();
        assert_canonical_draft_timestamp(&final_updated_at);
        assert_eq!(
            updated,
            json!({
                "id": id,
                "prompt": "Implement the production launch",
                "repo": {
                    "mode": "git",
                    "url": "https://github.com/agent-harbor/main.git",
                    "branch": "main"
                },
                "agents": [{ "type": "codex", "version": "latest", "instances": 1 }],
                "runtime": { "type": "devcontainer" },
                "delivery": { "mode": "pr" },
                "createdAt": created_at,
                "updatedAt": final_updated_at
            })
        );

        let response = reloaded_app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/v1/drafts/{id}"))
                    .body(Body::empty())
                    .expect("delete request"),
            )
            .await
            .expect("delete response");
        assert_eq!(response.status(), StatusCode::NO_CONTENT);

        for (method, body) in [
            ("GET", None),
            ("PUT", Some(json!({ "prompt": "cannot resurrect" }))),
            ("DELETE", None),
        ] {
            let request = match body {
                Some(body) => json_request(method, &format!("/api/v1/drafts/{id}"), body),
                None => Request::builder()
                    .method(method)
                    .uri(format!("/api/v1/drafts/{id}"))
                    .body(Body::empty())
                    .expect("not-found request"),
            };
            let response = reloaded_app.clone().oneshot(request).await.expect("not-found response");
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
        }
    }

    #[tokio::test]
    async fn invalid_wire_and_url_less_git_are_rejected_without_persistence() {
        let app = router(state().await);
        for invalid in [
            json!({
                "prompt": "", "repo": { "mode": "git" }, "agents": [],
                "runtime": { "type": "local" }, "delivery": { "mode": "patch" }
            }),
            json!({
                "prompt": "", "repo": { "mode": "none" },
                "agents": [{ "type": "codex", "version": "latest", "instances": 0 }],
                "runtime": { "type": "local" }, "delivery": { "mode": "patch" }
            }),
        ] {
            let response = app
                .clone()
                .oneshot(json_request("POST", "/api/v1/drafts", invalid))
                .await
                .expect("invalid create response");
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        }
        let listed = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/drafts")
                    .body(Body::empty())
                    .expect("list request"),
            )
            .await
            .expect("list response");
        assert_eq!(json_body(listed).await, json!({ "items": [] }));
    }

    #[tokio::test]
    async fn legacy_git_is_readable_and_malformed_envelopes_fail_closed() {
        let state = state().await;
        let tenant = TenantContext::default();
        let legacy_agents = vec![ah_domain_types::AgentChoice {
            agent: ah_domain_types::AgentSoftwareBuild {
                software: ah_domain_types::AgentSoftware::Codex,
                version: "legacy-version".to_string(),
            },
            model: "legacy-model".to_string(),
            count: 2,
            settings: Default::default(),
            display_name: None,
            acp_stdio_launch_command: None,
        }];
        let draft_store = DraftStore::new(state.db.pool(), &tenant);
        draft_store
            .insert(&DraftRecord {
                id: "legacy-git-draft".to_string(),
                description: "Preserve the existing Git draft".to_string(),
                repository: "https://github.com/agent-harbor/main.git".to_string(),
                branch: Some("main".to_string()),
                models: serde_json::to_string(&legacy_agents).expect("serialize legacy agents"),
                created_at: "2026-08-25T09:00:00.000000Z".to_string(),
                updated_at: "2026-08-25T09:01:00.000000Z".to_string(),
                repository_id: None,
            })
            .await
            .expect("seed legacy Git draft");
        draft_store
            .insert(&DraftRecord {
                id: "malformed-draft".to_string(),
                description: String::new(),
                repository: String::new(),
                branch: None,
                models: r#"{"format":"agent-harbor-rest-draft-v1","draft":{"prompt":""}}"#
                    .to_string(),
                created_at: "2026-08-25T09:00:00.000000Z".to_string(),
                updated_at: "2026-08-25T09:00:00.000000Z".to_string(),
                repository_id: None,
            })
            .await
            .expect("seed malformed row");

        let app = router(state);
        let response = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/v1/drafts/legacy-git-draft")
                    .body(Body::empty())
                    .expect("get legacy request"),
            )
            .await
            .expect("get legacy response");
        assert_eq!(response.status(), StatusCode::OK);
        let draft = json_body(response).await;
        assert_eq!(draft["prompt"], "Preserve the existing Git draft");
        assert_eq!(draft["repo"]["mode"], "git");
        assert_eq!(
            draft["repo"]["url"],
            "https://github.com/agent-harbor/main.git"
        );
        assert_eq!(draft["repo"]["branch"], "main");
        assert_eq!(
            draft["agents"],
            json!([{ "type": "codex", "version": "legacy-version", "instances": 2 }])
        );
        assert_eq!(draft["runtime"], json!({ "type": "devcontainer" }));
        assert_eq!(draft["delivery"], json!({ "mode": "pr" }));

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/api/v1/drafts/malformed-draft")
                    .body(Body::empty())
                    .expect("get malformed request"),
            )
            .await
            .expect("get malformed response");
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn real_hosted_drafts_refuse_owner_pool_fallback() {
        let mut state = state().await;
        state.config.deployment_mode = DeploymentMode::MultiTenant;
        state.config.platform.enabled = true;
        state.config.platform.local_identity_fixtures_enabled = false;
        state.config.database_path =
            "postgresql://migration-owner.invalid/agent_harbor".to_string();

        let tenant = TenantContext::default();
        let transaction_context = LegacyPlatformDraftTransactionContext;
        let refusal = match store(&state, &tenant, None, &transaction_context) {
            Ok(_) => panic!("real hosted draft store must refuse an owner-pool fallback"),
            Err(error) => error,
        };
        assert!(
            matches!(
                refusal,
                ServerError::Internal(ref detail)
                    if detail.contains("request-role pool/context is absent")
            ),
            "unexpected hosted-pool refusal: {refusal}"
        );

        let response = router(state)
            .oneshot(json_request(
                "POST",
                "/api/v1/drafts",
                json!({
                    "prompt": "",
                    "repo": { "mode": "none" },
                    "agents": [],
                    "runtime": { "type": "local" },
                    "delivery": { "mode": "patch" }
                }),
            ))
            .await
            .expect("fail-closed response");
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        let problem = json_body(response).await;
        assert_eq!(problem["title"], "Internal Server Error");
        assert_eq!(problem["detail"], "Internal server error");
    }
}
