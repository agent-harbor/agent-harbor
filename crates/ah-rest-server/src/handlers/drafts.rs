// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Persisted task-draft management endpoints.

use crate::ServerResult;
use crate::error::ServerError;
use crate::state::AppState;
use ah_local_db::{DraftRecord, DraftStore, TeamContext};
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

/// Response wrapper for list endpoints to match the JS REST client contract.
#[derive(Debug, Serialize)]
pub struct DraftsListResponse {
    pub items: Vec<DraftTask>,
}

fn store<'a>(state: &'a AppState, team_ctx: &'a TeamContext) -> DraftStore<'a> {
    DraftStore::for_database(state.db.as_ref(), team_ctx.tenant())
        .with_team(team_ctx.team().cloned())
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

/// Project a legacy flat draft record (`repository` + `branch` columns) onto the
/// current [`DraftCreate`] contract shape (`repo: { mode, url, branch }`).
///
/// `pub(crate)` so the mock-control surface can reuse it when serving
/// `GET /api/v1/drafts` from per-test seeded state — see
/// `crate::mock_control::mock_drafts_response`. Kept shared rather than copied
/// so the two paths cannot drift on how `repository` maps to `repo.mode`.
pub(crate) fn legacy_draft(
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

/// List all drafts visible in the authenticated org/team scope.
pub async fn list_drafts(
    State(state): State<AppState>,
    Extension(team_ctx): Extension<TeamContext>,
) -> ServerResult<Json<DraftsListResponse>> {
    let records = store(&state, &team_ctx).list().await?;
    let items = records.into_iter().map(draft_from_record).collect::<ServerResult<Vec<_>>>()?;
    Ok(Json(DraftsListResponse { items }))
}

/// Create a persisted, potentially incomplete task draft.
pub async fn create_draft(
    State(state): State<AppState>,
    Extension(team_ctx): Extension<TeamContext>,
    Json(draft): Json<DraftCreate>,
) -> ServerResult<Json<DraftTask>> {
    draft.validate_for_persistence().map_err(ServerError::BadRequest)?;

    let id = uuid::Uuid::now_v7().to_string();
    let now = draft_now();
    let record = record_from_draft(id, &draft, now.clone(), now, None)?;
    let draft_store = store(&state, &team_ctx);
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
    Extension(team_ctx): Extension<TeamContext>,
    Path(draft_id): Path<String>,
) -> ServerResult<Json<DraftTask>> {
    let record = store(&state, &team_ctx)
        .get_by_id(&draft_id)
        .await?
        .ok_or_else(|| ServerError::NotFound(format!("draft {draft_id}")))?;
    Ok(Json(draft_from_record(record)?))
}

/// Atomically apply a partial update while preserving the original creation
/// timestamp and repository-catalog link.
pub async fn update_draft(
    State(state): State<AppState>,
    Extension(team_ctx): Extension<TeamContext>,
    Path(draft_id): Path<String>,
    Json(update): Json<DraftUpdate>,
) -> ServerResult<Json<DraftTask>> {
    update.validate_for_persistence().map_err(ServerError::BadRequest)?;
    let updated = store(&state, &team_ctx)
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
    Extension(team_ctx): Extension<TeamContext>,
    Path(draft_id): Path<String>,
) -> ServerResult<StatusCode> {
    if !store(&state, &team_ctx).delete_existing(&draft_id).await? {
        return Err(ServerError::NotFound(format!("draft {draft_id}")));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock_dependencies::MockServerDependencies;
    use crate::{DeploymentMode, ServerConfig};
    use ah_local_db::TenantContext;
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
            .layer(Extension(TeamContext::new(TenantContext::default(), None)))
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
    #[serial_test::parallel(env)]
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
            .oneshot(json_request("POST", "/api/v1/drafts", footer_body.clone()))
            .await
            .expect("create response");
        assert_eq!(response.status(), StatusCode::OK);
        let created = json_body(response).await;
        let id = created["id"].as_str().expect("draft id").to_string();
        let created_at = created["createdAt"].as_str().expect("createdAt").to_string();
        let updated_at = created["updatedAt"].as_str().expect("updatedAt").to_string();
        assert_canonical_draft_timestamp(&created_at);
        assert_canonical_draft_timestamp(&updated_at);
        assert_eq!(
            created_at, updated_at,
            "creation timestamps must be identical"
        );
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

        // A brand-new router over the same database models a browser reload;
        // no client-local object participates in this list/read assertion.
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
        let listed = json_body(response).await;
        assert_eq!(listed, json!({ "items": [created.clone()] }));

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

        // A sparse autosave must not erase fields that this browser did not
        // edit. The store's PostgreSQL path takes a row lock before applying
        // this read/modify/write operation, so concurrent sparse updates are
        // serialized around the complete persisted envelope.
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
            .expect("update response");
        assert_eq!(response.status(), StatusCode::OK);
        let updated = json_body(response).await;
        let updated_at = updated["updatedAt"].as_str().expect("updatedAt").to_string();
        assert_canonical_draft_timestamp(&updated_at);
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
                "updatedAt": updated_at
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

        let response = reloaded_app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/v1/drafts/{id}"))
                    .body(Body::empty())
                    .expect("deleted get request"),
            )
            .await
            .expect("deleted get response");
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let response = reloaded_app
            .clone()
            .oneshot(json_request(
                "PUT",
                &format!("/api/v1/drafts/{id}"),
                json!({ "prompt": "cannot resurrect" }),
            ))
            .await
            .expect("deleted update response");
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        let response = reloaded_app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/v1/drafts/{id}"))
                    .body(Body::empty())
                    .expect("repeat delete request"),
            )
            .await
            .expect("repeat delete response");
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn draft_create_rejects_url_less_git_instead_of_persisting_an_invalid_draft() {
        let app = router(state().await);
        let response = app
            .oneshot(json_request(
                "POST",
                "/api/v1/drafts",
                json!({
                    "prompt": "",
                    "repo": { "mode": "git" },
                    "agents": [],
                    "runtime": { "type": "local" },
                    "delivery": { "mode": "patch" }
                }),
            ))
            .await
            .expect("invalid create response");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn legacy_git_draft_remains_readable_through_the_complete_wire_shape() {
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
            tier: None,
        }];
        let record = DraftRecord {
            id: "legacy-git-draft".to_string(),
            description: "Preserve the existing Git draft".to_string(),
            repository: "https://github.com/agent-harbor/main.git".to_string(),
            branch: Some("main".to_string()),
            models: serde_json::to_string(&legacy_agents).expect("serialize legacy agents"),
            created_at: "2026-08-25T09:00:00.000000Z".to_string(),
            updated_at: "2026-08-25T09:01:00.000000Z".to_string(),
            repository_id: None,
        };
        DraftStore::for_database(state.db.as_ref(), &tenant)
            .insert(&record)
            .await
            .expect("seed legacy Git draft");

        let response = router(state)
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
        assert_eq!(draft["runtime"]["type"], "devcontainer");
        assert_eq!(draft["delivery"]["mode"], "pr");
        assert_eq!(draft["createdAt"], "2026-08-25T09:00:00.000000Z");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn malformed_persisted_envelope_fails_closed() {
        let state = state().await;
        let tenant = TenantContext::default();
        let record = DraftRecord {
            id: "malformed-draft".to_string(),
            description: String::new(),
            repository: String::new(),
            branch: None,
            models: r#"{"format":"agent-harbor-rest-draft-v1","draft":{"prompt":""}}"#.to_string(),
            created_at: "2026-08-25T09:00:00.000000Z".to_string(),
            updated_at: "2026-08-25T09:00:00.000000Z".to_string(),
            repository_id: None,
        };
        DraftStore::for_database(state.db.as_ref(), &tenant)
            .insert(&record)
            .await
            .expect("seed malformed row");

        let response = router(state)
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
}
