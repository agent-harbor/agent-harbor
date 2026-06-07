// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GitHub-Channel M2 — REST handler for the per-workspace project
//! (repo) binding flow.
//!
//! Endpoint:
//! - `POST /api/v1/chat/project-tokens` — mint a project-bind JWT
//!   (Flow A); the WebUI hands the token to a workspace admin who then
//!   runs `/connect <token>` on any issue/PR/discussion comment in the
//!   target repo to establish the binding.
//!
//! Mirrors `chat_rooms::create_room_token` but the resulting binding
//! lands in `chat_project_bindings` instead of `chat_room_bindings`,
//! and the scope claim is [`ah_bot_manager::CHAT_PROJECT_BIND_SCOPE`]
//! (`"project-bind"`) so the consumer-side scope check distinguishes
//! the two flows.

use crate::channel_inbound::WorkspaceAccessCheck;
use crate::error::ServerError;
use crate::state::AppState;
use ah_bot_manager::{CHAT_PROJECT_BIND_SCOPE, StartTokenClaims};
use ah_local_db::TenantContext;
use axum::{Extension, Json, extract::State};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Networks the project-token endpoint accepts.  GitHub is the first
/// BoundedThread adapter; future entries (GitLab, Linear, JIRA) will
/// land alongside their adapters.
const SUPPORTED_NETWORKS: &[&str] =
    &["github", "gitlab", "linear", "email", "irc", "zulip", "matrix"];

const MAX_TTL_SECS: i64 = 60 * 60;
const DEFAULT_TTL_SECS: i64 = 15 * 60;

/// Request body for `POST /api/v1/chat/project-tokens`.
#[derive(Debug, Clone, Deserialize)]
pub struct CreateProjectTokenRequest {
    /// Network this token is bound to (`"github"`).
    pub network: String,
    /// Workspace the project will be pinned to.  Required.
    pub workspace_id: String,
    /// Optional tenant override.  When `None`, defaults to the authed
    /// [`TenantContext`]'s tenant id.  When `Some` it must equal the
    /// authed tenant id (cross-tenant project-token mints are rejected
    /// 403).
    #[serde(default)]
    pub tenant_id: Option<String>,
    /// Optional platform-side project id (e.g. GitHub repo id).  Not
    /// embedded in the JWT — the comment that consumes the token
    /// identifies the repo by `repository.id` directly.  Kept for
    /// future audit / pre-validation use.
    #[serde(default)]
    pub platform_project_id: Option<String>,
    /// Optional override for the token TTL in seconds.  Capped server-
    /// side at 1 hour to limit replay window.
    #[serde(default)]
    pub ttl_secs: Option<i64>,
}

/// Response from `POST /api/v1/chat/project-tokens`.
#[derive(Debug, Clone, Serialize)]
pub struct CreateProjectTokenResponse {
    /// The raw JWT.
    pub token: String,
    /// Pre-rendered, network-specific instructions the WebUI displays
    /// next to the token.  For GitHub:
    /// `["Add @<bot> as a collaborator with read access (or invite via the @<bot> handle).",
    ///   "Comment on any issue in the repo: /connect <token>"]`.
    pub instructions: Vec<String>,
    /// Unix-seconds expiry.
    pub expires_at: i64,
}

/// `POST /api/v1/chat/project-tokens` — Flow A: mint a project-bind JWT.
pub async fn create_project_token(
    State(state): State<AppState>,
    Extension(tenant): Extension<TenantContext>,
    Json(req): Json<CreateProjectTokenRequest>,
) -> Result<Json<CreateProjectTokenResponse>, ServerError> {
    if !SUPPORTED_NETWORKS.contains(&req.network.as_str()) {
        return Err(ServerError::BadRequest(format!(
            "unsupported chat network '{}'; supported: {:?}",
            req.network, SUPPORTED_NETWORKS
        )));
    }

    if req.workspace_id.trim().is_empty() {
        return Err(ServerError::BadRequest(
            "workspace_id cannot be empty".to_string(),
        ));
    }

    let authed_tenant_id = tenant.tenant_id().as_str().to_string();
    let tenant_id = req.tenant_id.unwrap_or_else(|| authed_tenant_id.clone());
    if tenant_id != authed_tenant_id {
        return Err(ServerError::Forbidden(format!(
            "cannot mint a project-token for tenant '{tenant_id}' from authed tenant '{authed_tenant_id}'"
        )));
    }

    let ah_user_id = authed_tenant_id.clone();

    // Access check: gate on tenant membership (any tenant member can
    // mint a project-token for any workspace in that tenant).  The
    // dispatcher-side re-check at `/connect` consume time is the
    // authoritative gate.
    let access_checker: Arc<dyn WorkspaceAccessCheck> = state
        .chat_workspace_access
        .clone()
        .unwrap_or_else(|| Arc::new(crate::channel_inbound::AllowAllAccess));
    let allowed = access_checker
        .has_access(&tenant_id, &req.workspace_id, &ah_user_id)
        .await
        .map_err(|e| ServerError::Internal(format!("workspace access check: {e}")))?;
    if !allowed {
        return Err(ServerError::Forbidden(format!(
            "ah_user '{ah_user_id}' does not have access to workspace '{}'",
            req.workspace_id
        )));
    }

    let ttl = req.ttl_secs.unwrap_or(DEFAULT_TTL_SECS).clamp(60, MAX_TTL_SECS);
    let now = chrono::Utc::now().timestamp();
    let claims = StartTokenClaims {
        network: req.network.clone(),
        tenant_id: tenant_id.clone(),
        ah_user_id: ah_user_id.clone(),
        scope: CHAT_PROJECT_BIND_SCOPE.to_string(),
        exp: now + ttl,
        iat: now,
        jti: ah_bot_manager::fresh_jti(),
        bot_channel_id: None,
        workspace_id: Some(req.workspace_id.clone()),
    };
    let token = state
        .start_token_signer
        .sign(&claims)
        .map_err(|e| ServerError::Internal(format!("project-token sign failed: {e}")))?;

    let instructions = match req.network.as_str() {
        "github" => vec![
            String::from(
                "Add @agent-harbor[bot] as a collaborator with read access (or invite via the @agent-harbor[bot] handle).",
            ),
            format!("Comment on any issue in the repo: /connect {token}"),
        ],
        "gitlab" => vec![
            String::from(
                "Add @ah-bot as a Reporter (or higher) on the project (or invite via the @ah-bot handle).",
            ),
            format!("Comment on any issue or MR in the project: /connect {token}"),
        ],
        "linear" => vec![
            String::from("@-mention the AH bot in any issue in the team you want to bind."),
            format!("Comment body: /connect {token}"),
        ],
        "email" => vec![
            String::from(
                "Email the bot from the distribution list you want to bind (e.g. team-eng@acme.com).",
            ),
            format!("Subject (or body): /bind-project {token}"),
        ],
        "irc" => vec![
            String::from(
                "Invite the bot to your IRC channel (`/invite <bot_nick>`).",
            ),
            format!("Then say in the channel: <bot_nick>: /connect {token}"),
        ],
        "zulip" => vec![
            String::from(
                "Subscribe the AH bot to the target stream (Zulip → stream settings → Add subscribers).",
            ),
            format!("Then post in the stream: @**<bot>** /connect {token}"),
        ],
        "matrix" => vec![
            String::from(
                "Invite the AH bot (`@<bot>:<homeserver>`) to your target Matrix room and let it accept.",
            ),
            format!("Then post in the room: @<bot> /connect {token}"),
        ],
        _ => unreachable!("network already validated"),
    };

    Ok(Json(CreateProjectTokenResponse {
        token,
        instructions,
        expires_at: claims.exp,
    }))
}
