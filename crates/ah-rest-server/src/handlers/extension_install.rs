// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Extension install routes (`/api/v1/extensions/install`,
//! `/api/v1/extensions/install/plan`, `/api/v1/extensions/uninstall`): the one
//! install path. See [`crate::extension_install`].

use std::collections::BTreeSet;
use std::path::PathBuf;

use ah_extensions::capability::CapabilityAccess;
use ah_extensions::update_policy::PartKey;
use ah_extensions::{InstallError, PartGrantState};
use ah_local_db::TenantContext;
use ah_rest_api_contract::{
    ExtensionApprovalsRequest, ExtensionGrantsResponse, ExtensionInstallPlanRequest,
    ExtensionInstallPlanResponse, ExtensionInstallRequest, ExtensionInstallResponse,
    ExtensionPartApproval, ExtensionPartGrant, ExtensionPartRequests, ExtensionPartState,
    ExtensionRevokeRequest, ExtensionUninstallRequest, ExtensionUninstallResponse,
    ExtensionUpdateRequest, ExtensionUpdateResponse,
};
use axum::extract::{Path, State};
use axum::{Extension, Json};

use crate::error::{ServerError, ServerResult};
use crate::extension_install::{
    self as server_install, ApprovalChange, ExtensionInstallError, PartApproval, UpdateOutcome,
};
use crate::middleware::tenant::AuthenticatedTenantPrincipal;
use crate::state::AppState;

/// What [`require_org_admin`] refuses on this module's own routes.
const INSTALL_OR_GRANTS: &str = "installing an Extension or changing its grants";

/// Refuse with `403` unless the caller is an organization owner or operator (a
/// single-user server's caller is its owner). The routes that add, install,
/// update, uninstall or remove an Extension or change its grants call it before
/// they write anything; `action` names the refused act in the error.
pub(crate) fn require_org_admin(
    principal: &AuthenticatedTenantPrincipal,
    action: &str,
) -> ServerResult<()> {
    if principal.can_access_org_level_resources() {
        Ok(())
    } else {
        Err(ServerError::Forbidden(format!(
            "{action} needs the organization owner or operator role"
        )))
    }
}

fn to_server_error(error: ExtensionInstallError) -> ServerError {
    match error {
        ExtensionInstallError::Invalid(_)
        | ExtensionInstallError::Verification(_)
        | ExtensionInstallError::Install(
            InstallError::UnauthenticatedPublisher(_)
            | InstallError::HardCheck { .. }
            | InstallError::DuplicatePart(_)
            | InstallError::ForeignGrant { .. }
            | InstallError::Grant(_)
            | InstallError::Derivation(_),
        ) => ServerError::BadRequest(error.to_string()),
        ExtensionInstallError::PluginIdTaken { .. }
        | ExtensionInstallError::Install(InstallError::FragmentConflict { .. }) => {
            ServerError::Conflict(error.to_string())
        }
        other => ServerError::Internal(other.to_string()),
    }
}

fn access_documents(accesses: &BTreeSet<CapabilityAccess>) -> Vec<serde_json::Value> {
    accesses
        .iter()
        .map(|access| serde_json::to_value(access).unwrap_or(serde_json::Value::Null))
        .collect()
}

fn parse_approvals(approvals: Vec<ExtensionPartApproval>) -> ServerResult<Vec<PartApproval>> {
    approvals
        .into_iter()
        .map(|approval| {
            let approved = approval
                .approved
                .into_iter()
                .map(serde_json::from_value::<CapabilityAccess>)
                .collect::<Result<BTreeSet<_>, _>>()
                .map_err(|error| {
                    ServerError::BadRequest(format!(
                        "approval of part '{}' names an invalid capability: {error}",
                        approval.part_id
                    ))
                })?;
            Ok(PartApproval {
                part: PartKey {
                    part_type: approval.part_type,
                    part_id: approval.part_id,
                },
                approved,
            })
        })
        .collect()
}

fn state_name(state: PartGrantState) -> &'static str {
    match state {
        PartGrantState::Granted => "granted",
        PartGrantState::GrantBlocked => "grant-blocked",
        PartGrantState::NotSelected => "not-selected",
    }
}

/// What installing an Extension would request, part by part, intent forms
/// included, without installing anything.
#[utoipa::path(
    post,
    path = "/api/v1/extensions/install/plan",
    request_body = ExtensionInstallPlanRequest,
    responses(
        (status = 200, description = "Each capability-bearing part and what it requests", body = ExtensionInstallPlanResponse),
        (status = 400, description = "Invalid reference or verification failure")
    ),
    tag = "extensions"
)]
pub async fn plan_install(
    Json(req): Json<ExtensionInstallPlanRequest>,
) -> ServerResult<Json<ExtensionInstallPlanResponse>> {
    let plan = server_install::plan(&PathBuf::from(&req.marketplace), &req.name)
        .await
        .map_err(to_server_error)?;
    Ok(Json(ExtensionInstallPlanResponse {
        extension: plan.extension,
        version: plan.version,
        revision: plan.revision,
        publisher: plan.publisher,
        parts: plan
            .parts
            .into_iter()
            .map(|part| ExtensionPartRequests {
                part_type: part.part.part_type,
                part_id: part.part.part_id,
                plugin_id: part.plugin_id,
                requested: access_documents(&part.requested),
                required: access_documents(&part.required),
            })
            .collect(),
    }))
}

/// Install an Extension for the caller's organization: verify it, record its
/// install, part states and the approvals given here in the organization's
/// owner grants record (its `extensions` configuration fragment is the
/// ceiling), stage its UI plugins into the plugin host, and add it to the
/// `[extensions] default` set at `scope`.
#[utoipa::path(
    post,
    path = "/api/v1/extensions/install",
    request_body = ExtensionInstallRequest,
    responses(
        (status = 200, description = "The Extension was installed", body = ExtensionInstallResponse),
        (status = 400, description = "Invalid request, verification failure, or a refused activation check"),
        (status = 403, description = "The caller is not an organization owner or operator"),
        (status = 409, description = "Another Extension runs a plugin under the same id, or the record moved")
    ),
    tag = "extensions"
)]
pub async fn install(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Json(req): Json<ExtensionInstallRequest>,
) -> ServerResult<Json<ExtensionInstallResponse>> {
    require_org_admin(&principal, INSTALL_OR_GRANTS)?;
    let scope = super::extensions::parse_scope(req.scope.as_deref())?;
    let approvals = parse_approvals(req.approvals)?;
    let update_policy = req
        .update_policy
        .as_deref()
        .map(|policy| {
            serde_json::from_value::<ah_extensions::UpdatePolicy>(serde_json::Value::String(
                policy.to_string(),
            ))
            .map_err(|_| ServerError::BadRequest(format!("unknown update policy '{policy}'")))
        })
        .transpose()?;
    let registry_root = PathBuf::from(&req.marketplace);
    let installed = server_install::install(server_install::ServerInstall {
        db: state.db.clone(),
        org: tenant.org_id().as_str(),
        installed_by: principal.user_id.clone(),
        registry_root: &registry_root,
        spec: &req.name,
        approvals,
        update_policy,
        store_root: ah_extensions::extensions_store_root(),
        plugins_dir: crate::plugin_frames::plugin_frames_enabled()
            .then(server_install::host_plugins_dir)
            .flatten(),
        supervisor: crate::plugin_host_supervisor::current_supervisor(),
    })
    .await
    .map_err(to_server_error)?;
    let outcome = installed.outcome;

    // The registry's revocations of this Extension's other versions reach the
    // launch revocation list too, so a version its publisher withdrew is
    // refused at launch without a separate local revoke.
    let revocations = ah_extensions::Registry::new(&registry_root)
        .revocations()
        .map_err(|error| ServerError::Internal(format!("{error:#}")))?;
    ah_extensions::RevocationList::merge_entries_for_name(
        &ah_extensions::extensions_store_root(),
        &revocations,
        &outcome.extra,
    )
    .map_err(|error| ServerError::Internal(format!("{error:#}")))?;

    let paths = super::extensions::host_paths();
    let policy = super::extensions::host_trust_policy(&paths);
    let added = ah_extensions::manage::add_extra(&paths, &outcome.extra, None, scope, &policy)
        .map_err(|error| ServerError::BadRequest(error.to_string()))?;
    // An Extension install changes the server's store, which every
    // organization resolves (Enabled-Practices EP5).
    state.practice_resources.request_all();

    Ok(Json(ExtensionInstallResponse {
        extension: outcome.extra.clone(),
        version: outcome.version.clone(),
        revision: outcome.revision.clone(),
        publisher: outcome.publisher.clone(),
        parts: outcome
            .parts
            .iter()
            .map(|part| ExtensionPartState {
                part_type: part.part.part_type,
                part_id: part.part.part_id.clone(),
                state: state_name(part.state).to_string(),
                missing_required: access_documents(&part.missing_required),
            })
            .collect(),
        staged_plugins: installed.staged.into_keys().collect(),
        default: added.default,
        floor_warning: added.floor_warning,
    }))
}

/// Remove an Extension from the caller's organization: its install record,
/// approvals and part states. Its plugins leave the plugin host once no
/// organization has it installed.
#[utoipa::path(
    post,
    path = "/api/v1/extensions/uninstall",
    request_body = ExtensionUninstallRequest,
    responses(
        (status = 200, description = "Whether the organization had the Extension installed", body = ExtensionUninstallResponse),
        (status = 403, description = "The caller is not an organization owner or operator")
    ),
    tag = "extensions"
)]
pub async fn uninstall(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Json(req): Json<ExtensionUninstallRequest>,
) -> ServerResult<Json<ExtensionUninstallResponse>> {
    require_org_admin(&principal, INSTALL_OR_GRANTS)?;
    let plugins_dir = crate::plugin_frames::plugin_frames_enabled()
        .then(server_install::host_plugins_dir)
        .flatten();
    let removed = server_install::uninstall(
        state.db.clone(),
        tenant.org_id().as_str(),
        principal.user_id.clone(),
        &req.name,
        plugins_dir.as_deref(),
        crate::plugin_host_supervisor::current_supervisor(),
    )
    .await
    .map_err(to_server_error)?;
    // Removal retires the Extension's setup: its applied operations are
    // reverted in reverse, and those changed since are listed
    // (Extensions.md § "The setup plan and its operations").
    let mut setup = crate::extension_setup::RevertReport::default();
    if removed && state.config.deployment_mode != crate::config::DeploymentMode::MultiTenant {
        if let Some(root) = ah_core::ah_base_config_dir() {
            let org = tenant.org_id().as_str().to_string();
            let targets = crate::extension_setup::SetupTargets {
                db: &state.db,
                org: &org,
                extension: &req.name,
                state_root: &root,
            };
            setup = crate::extension_setup::revert_extension(
                &targets,
                ah_local_db::SetupPlanState::Reverted,
            )
            .await
            .map_err(|e| ServerError::Internal(format!("reverting the Extension's setup: {e}")))?;
        }
    }
    if removed {
        state.practice_resources.request_all();
    }
    Ok(Json(ExtensionUninstallResponse {
        extension: req.name,
        removed,
        setup_reverted: setup.reverted,
        setup_left: setup
            .left
            .into_iter()
            .map(|left| ah_rest_api_contract::SetupLeftOperation {
                target: left.target,
                expected: left.expected.to_string(),
                found: left.found.map(|v| v.to_string()),
                reason: left.reason,
            })
            .collect(),
    }))
}

async fn grants_response(
    state: &AppState,
    org: &str,
    name: &str,
) -> ServerResult<Json<ExtensionGrantsResponse>> {
    let view = server_install::grants_of(
        &state.db,
        org,
        name,
        &ah_extensions::extensions_store_root(),
    )
    .await
    .map_err(to_server_error)?
    .ok_or_else(|| {
        ServerError::NotFound(format!(
            "the organization has not installed Extension '{name}'"
        ))
    })?;
    Ok(Json(ExtensionGrantsResponse {
        extension: view.extension,
        version: view.version,
        revision: view.revision,
        publisher: view.publisher,
        parts: view
            .parts
            .into_iter()
            .map(|part| ExtensionPartGrant {
                part_type: part.planned.part.part_type,
                part_id: part.planned.part.part_id,
                plugin_id: part.planned.plugin_id,
                requested: access_documents(&part.planned.requested),
                required: access_documents(&part.planned.required),
                approved: access_documents(&part.approved),
                state: part.state.map(|state| state_name(state).to_string()),
                effective: part.effective,
                missing_required: part.missing_required,
            })
            .collect(),
    }))
}

/// An installed Extension's parts in the caller's organization: what each
/// requests (intent forms included), what the organization approved, and the
/// effective grant.
#[utoipa::path(
    get,
    path = "/api/v1/extensions/{name}/grants",
    params(("name" = String, Path, description = "The Extension's name")),
    responses(
        (status = 200, description = "Each part's requests, approval and state", body = ExtensionGrantsResponse),
        (status = 404, description = "The organization has not installed the Extension")
    ),
    tag = "extensions"
)]
pub async fn get_grants(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> ServerResult<Json<ExtensionGrantsResponse>> {
    grants_response(&state, tenant.org_id().as_str(), &name).await
}

async fn change(
    state: &AppState,
    tenant: &TenantContext,
    principal: &AuthenticatedTenantPrincipal,
    name: &str,
    change: ApprovalChange,
) -> ServerResult<Json<ExtensionGrantsResponse>> {
    require_org_admin(principal, INSTALL_OR_GRANTS)?;
    let org = tenant.org_id().as_str();
    server_install::change_approvals(
        state.db.clone(),
        org,
        principal.user_id.clone(),
        name,
        &ah_extensions::extensions_store_root(),
        change,
    )
    .await
    .map_err(to_server_error)?
    .ok_or_else(|| {
        ServerError::NotFound(format!(
            "the organization has not installed Extension '{name}'"
        ))
    })?;
    grants_response(state, org, name).await
}

/// Approve, narrow or deny parts of an installed Extension: each listed
/// part's approval becomes exactly its `approved` set, and the parts'
/// recorded states are re-resolved, so the next use sees the change.
#[utoipa::path(
    put,
    path = "/api/v1/extensions/{name}/grants",
    params(("name" = String, Path, description = "The Extension's name")),
    request_body = ExtensionApprovalsRequest,
    responses(
        (status = 200, description = "The grants after the change", body = ExtensionGrantsResponse),
        (status = 400, description = "An unknown part or capability"),
        (status = 403, description = "The caller is not an organization owner or operator"),
        (status = 404, description = "The organization has not installed the Extension")
    ),
    tag = "extensions"
)]
pub async fn set_approvals(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(req): Json<ExtensionApprovalsRequest>,
) -> ServerResult<Json<ExtensionGrantsResponse>> {
    let approvals = parse_approvals(req.approvals)?;
    change(
        &state,
        &tenant,
        &principal,
        &name,
        ApprovalChange::Set(approvals),
    )
    .await
}

/// Revoke one grant: one access leaves one part's approval, and the next use
/// of it is refused.
#[utoipa::path(
    post,
    path = "/api/v1/extensions/{name}/grants/revoke",
    params(("name" = String, Path, description = "The Extension's name")),
    request_body = ExtensionRevokeRequest,
    responses(
        (status = 200, description = "The grants after the revocation", body = ExtensionGrantsResponse),
        (status = 400, description = "An unknown part or capability"),
        (status = 403, description = "The caller is not an organization owner or operator"),
        (status = 404, description = "The organization has not installed the Extension")
    ),
    tag = "extensions"
)]
pub async fn revoke_grant(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Path(name): Path<String>,
    Json(req): Json<ExtensionRevokeRequest>,
) -> ServerResult<Json<ExtensionGrantsResponse>> {
    let access = serde_json::from_value::<CapabilityAccess>(req.access)
        .map_err(|error| ServerError::BadRequest(format!("invalid capability: {error}")))?;
    let part = PartKey {
        part_type: req.part_type,
        part_id: req.part_id,
    };
    change(
        &state,
        &tenant,
        &principal,
        &name,
        ApprovalChange::Revoke { part, access },
    )
    .await
}

/// Update an installed Extension under its update policies: a candidate they
/// permit installs with the approvals carried to it; one they do not (a
/// widened request under `only-manual-update` or
/// `auto-update-only-with-the-same-capabilities`) stays pending until an
/// install with approvals approves it.
#[utoipa::path(
    post,
    path = "/api/v1/extensions/update",
    request_body = ExtensionUpdateRequest,
    responses(
        (status = 200, description = "Installed, already current, or pending approval", body = ExtensionUpdateResponse),
        (status = 400, description = "Invalid request or verification failure"),
        (status = 403, description = "The caller is not an organization owner or operator")
    ),
    tag = "extensions"
)]
pub async fn update(
    Extension(tenant): Extension<TenantContext>,
    Extension(principal): Extension<AuthenticatedTenantPrincipal>,
    State(state): State<AppState>,
    Json(req): Json<ExtensionUpdateRequest>,
) -> ServerResult<Json<ExtensionUpdateResponse>> {
    require_org_admin(&principal, INSTALL_OR_GRANTS)?;
    let registry_root = PathBuf::from(&req.marketplace);
    let org = tenant.org_id().as_str();
    let outcome = server_install::update(server_install::ServerInstall {
        db: state.db.clone(),
        org,
        installed_by: principal.user_id.clone(),
        registry_root: &registry_root,
        spec: &req.name,
        approvals: Vec::new(),
        update_policy: None,
        store_root: ah_extensions::extensions_store_root(),
        plugins_dir: crate::plugin_frames::plugin_frames_enabled()
            .then(server_install::host_plugins_dir)
            .flatten(),
        supervisor: crate::plugin_host_supervisor::current_supervisor(),
    })
    .await
    .map_err(to_server_error)?;
    let name = req.name.split('@').next().unwrap_or(&req.name).to_string();
    Ok(Json(match outcome {
        UpdateOutcome::Installed(installed) => {
            state.practice_resources.request_all();
            ExtensionUpdateResponse {
                extension: installed.outcome.extra.clone(),
                outcome: "installed".to_string(),
                version: installed.outcome.version.clone(),
                detail: None,
                parts: installed
                    .outcome
                    .parts
                    .iter()
                    .map(|part| ExtensionPartState {
                        part_type: part.part.part_type,
                        part_id: part.part.part_id.clone(),
                        state: state_name(part.state).to_string(),
                        missing_required: access_documents(&part.missing_required),
                    })
                    .collect(),
                staged_plugins: installed.staged.into_keys().collect(),
            }
        }
        UpdateOutcome::Current => {
            let view = server_install::grants_of(
                &state.db,
                org,
                &name,
                &ah_extensions::extensions_store_root(),
            )
            .await
            .map_err(to_server_error)?;
            ExtensionUpdateResponse {
                extension: name,
                outcome: "current".to_string(),
                version: view.map(|view| view.version).unwrap_or_default(),
                detail: None,
                parts: Vec::new(),
                staged_plugins: Vec::new(),
            }
        }
        UpdateOutcome::Pending {
            installed,
            candidate,
            detail,
        } => ExtensionUpdateResponse {
            extension: name,
            outcome: "pending".to_string(),
            version: installed,
            detail: Some(format!("{candidate} waits for approval: {detail}")),
            parts: Vec::new(),
            staged_plugins: Vec::new(),
        },
    }))
}
