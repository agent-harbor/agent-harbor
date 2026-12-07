// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `POST /api/v1/manager/baseline`: a baseline seeded by `ah manager tui` is
//! adopted by this server's Manager, which then forks it at events
//! (`specs/Manager-Agent.md` § "The seed script"; `FM-AREQ33`, `FM-AREQ36`).
//!
//! The route is the local daemon's, and a human UI credential's only
//! (`data_auth::is_human_ui_route`): a GUI token or the WebUI cookie is
//! admitted, an agent's session token (`AH_SESSION_TOKEN`), an SDK token and
//! the no-credential single-user path are refused, on a single-user daemon
//! too. `ah manager tui` calls it with a GUI token bound to its control-socket
//! connection, which the daemon mints only for a peer that attests
//! unsandboxed. Only an owner or admin of the default organization of a
//! server that runs a Manager for the same workspace adopts one. The request chooses the directory, the environment (`PATH` included)
//! and the system prompt file the Manager's forks run with, under the
//! Manager's account, so no other principal may (FM14 review, 2026-11-26). A
//! daemon without `AH_MANAGER_WORKSPACE_ROOT`, or for another workspace,
//! refuses rather than installing a Manager on registration (agreed with
//! FM14, 2026-11-26). A launch configuration that pins an executor is
//! refused: forks of an adopted baseline run through this server's own
//! launcher, where the baseline's conversation is.

use std::path::PathBuf;

use ah_domain_types::manager_feed_launch::{ManagerFeedLaunch, ManagerLaunchConfig};
use ah_local_db::TenantContext;
use axum::Extension;
use axum::Json;
use axum::extract::State;
use serde::{Deserialize, Serialize};

use crate::ServerResult;
use crate::error::ServerError;
use crate::manager_proxy_fed::AdoptedBaseline;
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;

/// The roles that may hand the Manager a launch configuration.
const ADOPTING_ROLES: &[&str] = &["owner", "admin"];

/// Refuse a principal that is not an owner or admin.
fn require_adopting_role(principal: &AuthenticatedTenantPrincipal) -> Result<(), ServerError> {
    match principal.role.as_deref() {
        Some(role) if ADOPTING_ROLES.contains(&role) => Ok(()),
        _ => Err(ServerError::Forbidden(
            "registering a Manager baseline requires the owner or admin role: its launch \
             configuration chooses what the Manager's forks run"
                .into(),
        )),
    }
}

/// The baseline to adopt.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RegisterBaselineRequest {
    /// S, a UUID.
    pub conversation: String,
    /// S's feed-stage state directory, absolute.
    pub state_dir: PathBuf,
    /// The workspace S was seeded from; must be this server's Manager's.
    pub workspace_root: PathBuf,
    /// The launch configuration S runs with (`managerFeed.launchConfig`).
    pub launch_config: serde_json::Value,
}

/// What was adopted.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterBaselineResponse {
    /// S.
    pub adopted: String,
    /// The baseline it replaced, if one was adopted before.
    pub replaced: Option<String>,
}

/// `POST /api/v1/manager/baseline`
pub async fn register_baseline(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Json(request): Json<RegisterBaselineRequest>,
) -> ServerResult<Json<RegisterBaselineResponse>> {
    require_adopting_role(&principal)?;
    if tenant_ctx.org_id().as_str() != ah_local_db::DEFAULT_TENANT_ID {
        return Err(ServerError::Forbidden(
            "a Manager baseline is adopted only by the server's own organization".into(),
        ));
    }
    let Some(spawn) = &state.config.manager_spawn else {
        return Err(ServerError::Conflict(
            "this server runs no Manager (AH_MANAGER_WORKSPACE_ROOT is unset), so nothing would \
             fork the baseline"
                .into(),
        ));
    };
    let ours = dunce::canonicalize(&spawn.seed.root).unwrap_or_else(|_| spawn.seed.root.clone());
    let theirs = dunce::canonicalize(&request.workspace_root)
        .unwrap_or_else(|_| request.workspace_root.clone());
    if ours != theirs {
        return Err(ServerError::Conflict(format!(
            "this server's Manager is for the workspace {}, not {}",
            ours.display(),
            theirs.display()
        )));
    }
    let adopted = adopted_baseline(&request)?;
    if !adopted.state_dir.is_dir() {
        return Err(ServerError::BadRequest(format!(
            "stateDir {} is not a directory on this host",
            adopted.state_dir.display()
        )));
    }
    refuse_a_failed_seed(&adopted)?;
    let conversation = adopted.conversation.clone();
    let replaced = state
        .config
        .manager_adopted
        .adopt(adopted)
        .map(|previous| previous.conversation);
    tracing::info!(%conversation, ?replaced, "adopted a Manager baseline launched by ah manager tui");
    Ok(Json(RegisterBaselineResponse {
        adopted: conversation,
        replaced,
    }))
}

/// Refuse a baseline whose seed failed, as the proxy kept it in S's state
/// directory (`ah_domain_types::manager_seed::read_state`): S was never handed
/// off, and a fork of it would start from a session that believes something
/// false (FM20 follow-up 3B, approved 2026-12-06).
fn refuse_a_failed_seed(adopted: &AdoptedBaseline) -> Result<(), ServerError> {
    if ah_domain_types::manager_seed::read_state(&adopted.state_dir, &adopted.conversation).failed {
        return Err(ServerError::Conflict(format!(
            "the seed of the baseline {} failed (or its kept state in {} cannot be read): it was \
             never handed off, and no fork of it is made",
            adopted.conversation,
            adopted.state_dir.display()
        )));
    }
    Ok(())
}

/// The request as an adopted baseline, validated as a `managerFeed` setting
/// is: S a UUID, the state directory absolute, the launch configuration
/// usable and naming its directory.
fn adopted_baseline(request: &RegisterBaselineRequest) -> Result<AdoptedBaseline, ServerError> {
    let launch_config = ManagerLaunchConfig::from_value(&request.launch_config)
        .map_err(|error| ServerError::BadRequest(error.to_string()))?;
    if launch_config.pinned_executor.is_some() {
        return Err(ServerError::BadRequest(
            "launchConfig.pinnedExecutor must be unset: forks of an adopted baseline run \
             through this server's own launcher"
                .into(),
        ));
    }
    if launch_config.workdir.is_none() {
        return Err(ServerError::BadRequest(
            "launchConfig.workdir is required: forks of the baseline must run where it does".into(),
        ));
    }
    // The setting's own checks for the conversation and the state directory.
    let setting = std::collections::HashMap::from([(
        ah_domain_types::manager_feed_launch::SETTING_MANAGER_FEED.to_string(),
        serde_json::json!({
            "conversation": request.conversation,
            "launch": "fork",
            "stateDir": request.state_dir,
        }),
    )]);
    let launch = ManagerFeedLaunch::from_settings(&setting)
        .map_err(|error| ServerError::BadRequest(error.to_string()))?
        .ok_or_else(|| ServerError::BadRequest("no baseline named".into()))?;
    Ok(AdoptedBaseline {
        conversation: launch.conversation,
        state_dir: launch.state_dir,
        launch_config,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(config: serde_json::Value) -> RegisterBaselineRequest {
        RegisterBaselineRequest {
            conversation: "4B8D6C3E-2F1A-4C5D-9E7F-0A1B2C3D4E5F".into(),
            state_dir: PathBuf::from("/state/manager-seed/s/feed"),
            workspace_root: PathBuf::from("/home/op/m/manager"),
            launch_config: config,
        }
    }

    /// A baseline whose kept seed state says it failed is refused (`409`);
    /// one handed off, or with no kept state (an unseeded baseline), is not.
    #[test]
    fn a_failed_seed_is_not_adopted() {
        let dir = tempfile::tempdir().unwrap();
        let adopted = AdoptedBaseline {
            conversation: "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f".into(),
            state_dir: dir.path().to_path_buf(),
            launch_config: ManagerLaunchConfig::default(),
        };
        let keep = |state: serde_json::Value| {
            std::fs::write(
                ah_domain_types::manager_seed::state_path(dir.path(), &adopted.conversation),
                state.to_string(),
            )
            .unwrap();
        };
        assert!(refuse_a_failed_seed(&adopted).is_ok(), "no kept state");
        keep(serde_json::json!({"handed_off": true, "failed": false}));
        assert!(refuse_a_failed_seed(&adopted).is_ok(), "handed off");
        keep(serde_json::json!({"handed_off": false, "failed": true}));
        assert!(matches!(
            refuse_a_failed_seed(&adopted),
            Err(ServerError::Conflict(_))
        ));
    }

    /// A usable request becomes the adopted baseline, S in its canonical
    /// spelling.
    #[test]
    fn a_usable_request_is_adopted() {
        let adopted = adopted_baseline(&request(serde_json::json!({
            "workdir": "/home/op/dotfiles",
            "env": { "PATH": "/tools/bin" },
            "appendSystemPromptFile": "/state/manager-seed/s/system-prompt.md",
        })))
        .unwrap();
        assert_eq!(adopted.conversation, "4b8d6c3e-2f1a-4c5d-9e7f-0a1b2c3d4e5f");
        assert_eq!(
            adopted.launch_config.workdir,
            Some(PathBuf::from("/home/op/dotfiles"))
        );
    }

    /// Only an owner or admin may register a baseline: a viewer, a member, an
    /// operator and a principal with no role are refused.
    #[test]
    fn only_an_owner_or_admin_may_register() {
        let principal = |role: Option<&str>| AuthenticatedTenantPrincipal {
            user_id: None,
            role: role.map(str::to_string),
        };
        assert!(require_adopting_role(&principal(Some("owner"))).is_ok());
        assert!(require_adopting_role(&principal(Some("admin"))).is_ok());
        for role in [Some("viewer"), Some("member"), Some("operator"), None] {
            assert!(
                matches!(
                    require_adopting_role(&principal(role)),
                    Err(ServerError::Forbidden(_))
                ),
                "{role:?}"
            );
        }
    }

    /// A configuration that pins an executor is refused.
    #[test]
    fn a_pinned_executor_is_refused() {
        assert!(
            adopted_baseline(&request(serde_json::json!({
                "workdir": "/w", "pinnedExecutor": "exec-elsewhere",
            })))
            .is_err()
        );
    }

    /// A configuration without its directory, or a malformed one, or a bad
    /// conversation or state directory, is refused.
    #[test]
    fn an_unusable_request_is_refused() {
        assert!(adopted_baseline(&request(serde_json::json!({ "env": {} }))).is_err());
        assert!(adopted_baseline(&request(serde_json::json!({ "workdir": "relative" }))).is_err());
        let mut bad = request(serde_json::json!({ "workdir": "/w" }));
        bad.conversation = "not-a-uuid".into();
        assert!(adopted_baseline(&bad).is_err());
        let mut bad = request(serde_json::json!({ "workdir": "/w" }));
        bad.state_dir = PathBuf::from("relative/feed");
        assert!(adopted_baseline(&bad).is_err());
    }
}
