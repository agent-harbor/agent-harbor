// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Delegated Agent Layer REST surface (Phase F.2).
//!
//! Exposes the F.1 persistence store at `/api/v1/delegated-agents` and
//! `/api/v1/delegated-agents/workspace-templates`. Each endpoint
//! corresponds 1:1 with a method on
//! [`ah_local_db::DelegatedAgentsStore`].
//!
//! # Tenant scoping
//!
//! Every handler reads the request's `TenantContext` (injected by the
//! rest-server's tenant middleware) and passes its tenant id to the
//! store. Cross-tenant operations return `404 Not Found`, never `403
//! Forbidden`, so the existence of cross-tenant rows is not disclosed.
//!
//! # Status codes
//!
//! * `POST /delegated-agents` → `201 Created` with the persisted shape.
//! * `GET  /delegated-agents` → `200 OK` with `{"items": [...]}`.
//! * `GET  /delegated-agents/{id}` → `200 OK` / `404 Not Found`.
//! * `PATCH /delegated-agents/{id}` → `200 OK` / `404 Not Found`.
//! * `DELETE /delegated-agents/{id}` → `204 No Content` / `404 Not Found`
//!   (soft delete: the row stays in the table with `status = revoked`).
//! * `400 Bad Request` on validation errors (invalid enum value,
//!   missing required field, etc.). Surfaced via the standard serde
//!   path: an invalid POST body fails at `Json` extraction time and
//!   axum translates that into 400 automatically.
//!
//! Same shape mirrored for workspace templates.

use ah_local_db::{
    DelegatedAgentPatch, DelegatedAgentsStore, ListAgentsFilter, NewDelegatedAgent,
    NewWorkspaceTemplate, TenantContext, WorkspaceTemplatePatch,
};
use axum::{
    Json,
    extract::{Extension, Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::state::AppState;

// ---------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------

fn store(state: &AppState) -> DelegatedAgentsStore<'_> {
    DelegatedAgentsStore::new(state.db.pool())
}

fn db_error(err: ah_local_db::Error) -> axum::response::Response {
    tracing::warn!(error = %err, "delegated-agent store error");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({
            "error": "store_error",
            "detail": err.to_string(),
        })),
    )
        .into_response()
}

fn not_found_for(kind: &str, id: &str) -> axum::response::Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({
            "error": format!("{kind}_not_found"),
            "id": id,
        })),
    )
        .into_response()
}

// ---------------------------------------------------------------------
// Delegated-agents CRUD
// ---------------------------------------------------------------------

/// Body shape for `POST /api/v1/delegated-agents`. The `tenant_id` is
/// always overwritten with the calling tenant's id — anything the
/// client sends is ignored.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateDelegatedAgentBody {
    pub workspace_id: String,
    pub name: String,
    pub purpose: String,
    pub created_by_ah_user_id: String,
    #[serde(default)]
    pub status: Option<ah_domain_types::delegated_agent::DelegatedAgentStatus>,
    pub sandbox_profile_id: String,
    pub workspace_template_id: String,
    pub session_scope: ah_domain_types::delegated_agent::SessionScope,
    pub session_ttl_secs: u32,
    pub session_max_messages: u32,
    pub session_max_concurrent: u32,
    pub ampa_adapter_installs: Vec<String>,
    #[serde(default)]
    pub custom_tools_per_adapter: std::collections::BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub network_agnostic_tools: Vec<String>,
    #[serde(default)]
    pub external_mcp_tools: Vec<String>,
    pub self_reflection_tool_enabled: bool,
    pub self_reflection_scope: ah_domain_types::delegated_agent::SelfReflectionScope,
    pub self_reflection_max_lookback_days: u32,
    #[serde(default)]
    pub feeds: Vec<ah_domain_types::delegated_agent::MonitorFeed>,
    #[serde(default)]
    pub mention_triggers: Vec<ah_domain_types::delegated_agent::MentionTrigger>,
    #[serde(default)]
    pub follow_list: Vec<ah_domain_types::delegated_agent::FollowTarget>,
    pub rate_inbound_per_hour: u32,
    pub engagement_filter: ah_domain_types::delegated_agent::EngagementFilter,
    pub outbound_policy: ah_domain_types::delegated_agent::OutboundPolicy,
    #[serde(default)]
    pub output_filters: Vec<ah_domain_types::delegated_agent::OutputFilter>,
    pub rate_outbound_per_hour: u32,
    pub rate_outbound_per_day: u32,
    pub rate_outbound_per_target_per_day: u32,
    pub cost_budget_per_month_usd: f64,
    pub display_name: String,
    #[serde(default)]
    pub avatar_url: Option<String>,
    #[serde(default)]
    pub bio: Option<String>,
    #[serde(default)]
    pub cannot_impersonate: Vec<String>,
    pub audit_log_level: ah_domain_types::delegated_agent::AuditLogLevel,
    pub audit_retention_days: u32,
    #[serde(default)]
    pub allow_lower_tier_sandbox: bool,
    #[serde(default)]
    pub allow_wildcard_egress: bool,
}

impl CreateDelegatedAgentBody {
    fn into_new(self, tenant_id: String) -> NewDelegatedAgent {
        NewDelegatedAgent {
            tenant_id,
            workspace_id: self.workspace_id,
            name: self.name,
            purpose: self.purpose,
            created_by_ah_user_id: self.created_by_ah_user_id,
            status: self
                .status
                .unwrap_or(ah_domain_types::delegated_agent::DelegatedAgentStatus::Active),
            sandbox_profile_id: self.sandbox_profile_id,
            workspace_template_id: self.workspace_template_id,
            session_scope: self.session_scope,
            session_ttl_secs: self.session_ttl_secs,
            session_max_messages: self.session_max_messages,
            session_max_concurrent: self.session_max_concurrent,
            ampa_adapter_installs: self.ampa_adapter_installs,
            custom_tools_per_adapter: self.custom_tools_per_adapter,
            network_agnostic_tools: self.network_agnostic_tools,
            external_mcp_tools: self.external_mcp_tools,
            self_reflection_tool_enabled: self.self_reflection_tool_enabled,
            self_reflection_scope: self.self_reflection_scope,
            self_reflection_max_lookback_days: self.self_reflection_max_lookback_days,
            feeds: self.feeds,
            mention_triggers: self.mention_triggers,
            follow_list: self.follow_list,
            rate_inbound_per_hour: self.rate_inbound_per_hour,
            engagement_filter: self.engagement_filter,
            outbound_policy: self.outbound_policy,
            output_filters: self.output_filters,
            rate_outbound_per_hour: self.rate_outbound_per_hour,
            rate_outbound_per_day: self.rate_outbound_per_day,
            rate_outbound_per_target_per_day: self.rate_outbound_per_target_per_day,
            cost_budget_per_month_usd: self.cost_budget_per_month_usd,
            display_name: self.display_name,
            avatar_url: self.avatar_url,
            bio: self.bio,
            cannot_impersonate: self.cannot_impersonate,
            audit_log_level: self.audit_log_level,
            audit_retention_days: self.audit_retention_days,
            allow_lower_tier_sandbox: self.allow_lower_tier_sandbox,
            allow_wildcard_egress: self.allow_wildcard_egress,
        }
    }
}

/// Query parameters for `GET /api/v1/delegated-agents`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ListDelegatedAgentsQuery {
    #[serde(default)]
    pub workspace_id: Option<String>,
    #[serde(default)]
    pub status: Option<ah_domain_types::delegated_agent::DelegatedAgentStatus>,
    #[serde(default)]
    pub include_revoked: Option<bool>,
}

/// `POST /api/v1/delegated-agents`
pub async fn create_delegated_agent(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Json(body): Json<CreateDelegatedAgentBody>,
) -> impl IntoResponse {
    let new_agent = body.into_new(tenant_ctx.tenant_id().as_str().to_string());
    match store(&state).create_agent(&new_agent).await {
        Ok(agent) => (
            StatusCode::CREATED,
            Json(serde_json::to_value(agent).unwrap()),
        )
            .into_response(),
        Err(e) => db_error(e),
    }
}

/// `GET /api/v1/delegated-agents`
pub async fn list_delegated_agents(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Query(query): Query<ListDelegatedAgentsQuery>,
) -> impl IntoResponse {
    let filter = ListAgentsFilter {
        tenant_id: tenant_ctx.tenant_id().as_str().to_string(),
        workspace_id: query.workspace_id,
        status: query.status,
        include_revoked: query.include_revoked.unwrap_or(false),
    };
    match store(&state).list_agents(&filter).await {
        Ok(items) => {
            #[derive(Serialize)]
            struct Body {
                items: Vec<ah_domain_types::delegated_agent::DelegatedAgent>,
            }
            (
                StatusCode::OK,
                Json(serde_json::to_value(Body { items }).unwrap()),
            )
                .into_response()
        }
        Err(e) => db_error(e),
    }
}

/// `GET /api/v1/delegated-agents/{id}`
pub async fn get_delegated_agent(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match store(&state).get_agent(&id, tenant_ctx.tenant_id().as_str()).await {
        Ok(Some(agent)) => {
            (StatusCode::OK, Json(serde_json::to_value(agent).unwrap())).into_response()
        }
        Ok(None) => not_found_for("delegated_agent", &id),
        Err(e) => db_error(e),
    }
}

/// `PATCH /api/v1/delegated-agents/{id}`
pub async fn update_delegated_agent(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(patch): Json<DelegatedAgentPatch>,
) -> impl IntoResponse {
    // Look up first so we can return a clean 404 instead of the store's
    // "not found in tenant" generic error.
    match store(&state).get_agent(&id, tenant_ctx.tenant_id().as_str()).await {
        Ok(Some(_)) => {}
        Ok(None) => return not_found_for("delegated_agent", &id),
        Err(e) => return db_error(e),
    }
    match store(&state).update_agent(&id, tenant_ctx.tenant_id().as_str(), &patch).await {
        Ok(agent) => (StatusCode::OK, Json(serde_json::to_value(agent).unwrap())).into_response(),
        Err(e) => db_error(e),
    }
}

/// `DELETE /api/v1/delegated-agents/{id}` — soft delete (status flips
/// to `Revoked`, row remains in the table).
pub async fn delete_delegated_agent(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    // Look up first so an unknown id returns 404 rather than the
    // store's generic "not found in tenant" 500.
    match store(&state).get_agent(&id, tenant_ctx.tenant_id().as_str()).await {
        Ok(Some(_)) => {}
        Ok(None) => return not_found_for("delegated_agent", &id),
        Err(e) => return db_error(e),
    }
    match store(&state).delete_agent(&id, tenant_ctx.tenant_id().as_str()).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => db_error(e),
    }
}

// ---------------------------------------------------------------------
// Workspace-templates CRUD
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateWorkspaceTemplateBody {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub components: Vec<ah_domain_types::delegated_agent::WorkspaceTemplateComponent>,
    #[serde(default)]
    pub ephemeral_dirs: Vec<String>,
    pub created_by_ah_user_id: String,
}

impl CreateWorkspaceTemplateBody {
    fn into_new(self, tenant_id: String) -> NewWorkspaceTemplate {
        NewWorkspaceTemplate {
            tenant_id,
            name: self.name,
            description: self.description,
            components: self.components,
            ephemeral_dirs: self.ephemeral_dirs,
            created_by_ah_user_id: self.created_by_ah_user_id,
        }
    }
}

/// `POST /api/v1/delegated-agents/workspace-templates`
pub async fn create_workspace_template(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Json(body): Json<CreateWorkspaceTemplateBody>,
) -> impl IntoResponse {
    let new_template = body.into_new(tenant_ctx.tenant_id().as_str().to_string());
    match store(&state).create_template(&new_template).await {
        Ok(template) => (
            StatusCode::CREATED,
            Json(serde_json::to_value(template).unwrap()),
        )
            .into_response(),
        Err(e) => db_error(e),
    }
}

/// `GET /api/v1/delegated-agents/workspace-templates`
pub async fn list_workspace_templates(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
) -> impl IntoResponse {
    match store(&state).list_templates(tenant_ctx.tenant_id().as_str()).await {
        Ok(items) => {
            #[derive(Serialize)]
            struct Body {
                items: Vec<ah_domain_types::delegated_agent::WorkspaceTemplate>,
            }
            (
                StatusCode::OK,
                Json(serde_json::to_value(Body { items }).unwrap()),
            )
                .into_response()
        }
        Err(e) => db_error(e),
    }
}

/// `GET /api/v1/delegated-agents/workspace-templates/{id}`
pub async fn get_workspace_template(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match store(&state).get_template(&id, tenant_ctx.tenant_id().as_str()).await {
        Ok(Some(template)) => (
            StatusCode::OK,
            Json(serde_json::to_value(template).unwrap()),
        )
            .into_response(),
        Ok(None) => not_found_for("workspace_template", &id),
        Err(e) => db_error(e),
    }
}

/// `PATCH /api/v1/delegated-agents/workspace-templates/{id}`
pub async fn update_workspace_template(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(patch): Json<WorkspaceTemplatePatch>,
) -> impl IntoResponse {
    match store(&state).get_template(&id, tenant_ctx.tenant_id().as_str()).await {
        Ok(Some(_)) => {}
        Ok(None) => return not_found_for("workspace_template", &id),
        Err(e) => return db_error(e),
    }
    match store(&state)
        .update_template(&id, tenant_ctx.tenant_id().as_str(), &patch)
        .await
    {
        Ok(template) => (
            StatusCode::OK,
            Json(serde_json::to_value(template).unwrap()),
        )
            .into_response(),
        Err(e) => db_error(e),
    }
}

/// `DELETE /api/v1/delegated-agents/workspace-templates/{id}` — hard
/// delete. The store does not enforce the foreign-key relationship to
/// `delegated_agents.workspace_template_id`; the REST layer
/// deliberately allows the operator to delete a template a revoked
/// agent might still reference.
pub async fn delete_workspace_template(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match store(&state).get_template(&id, tenant_ctx.tenant_id().as_str()).await {
        Ok(Some(_)) => {}
        Ok(None) => return not_found_for("workspace_template", &id),
        Err(e) => return db_error(e),
    }
    match store(&state).delete_template(&id, tenant_ctx.tenant_id().as_str()).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => db_error(e),
    }
}
