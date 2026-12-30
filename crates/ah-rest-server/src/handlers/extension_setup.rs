// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The setup routes of an installed Extension (`specs/REST-Service/API.md`
//! "Setup"; `specs/Extensions.md` § "The setup plan and its operations";
//! milestone VA-I4):
//!
//! - `POST /api/v1/extensions/{name}/setup/plans` checks the plan's typed
//!   operations, stores it and raises its approval request (step `setup_plan`,
//!   bound to the plan's hash, raised only here);
//! - `POST /api/v1/extensions/{name}/setup/plans/{planId}/apply` applies the
//!   approved plan's next operation, or refuses any other;
//! - `GET /api/v1/extensions/{name}/setup` shows the latest plan, its decision
//!   and each operation's record.
//!
//! A plan's decision is read from its approval request when the plan is next
//! used, so deciding the request needs nothing from this module. A
//! multi-tenant server answers `404` on every route: setup runs on a
//! single-operator hub.

use std::path::PathBuf;

use ah_extensions::setup::{SetupOperation, plan_hash, validate_plan};
use ah_local_db::{
    CreateApprovalRequestParams, ExtensionSetupStore, LoginRequestStore, LoginStatus as DbStatus,
    RequestKind, SetupPlanRow, SetupPlanState, TenantContext,
};
use ah_rest_api_contract::{
    ApprovalActorKind, ApprovalAuditEntry, ApprovalAuditEvent, ApprovalDetail, ApprovalDocument,
    ApprovalOutcome, ApprovalStep, ApprovalStepKind, SETUP_PLAN_CATEGORY,
};
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{Value, json};

use super::approvals::{approval_document, now_timestamp, timestamp};
use crate::config::DeploymentMode;
use crate::extension_setup::{
    ApplyOutcome, ApplyRefusal, RecordView, SetupError, SetupNow, SetupTargets, operations_of,
};
use crate::state::AppState;

/// The setup routes, under `/api/v1`.
pub const PLANS_ROUTE: &str = "/extensions/:name/setup/plans";
pub const APPLY_ROUTE: &str = "/extensions/:name/setup/plans/:plan_id/apply";
pub const SETUP_ROUTE: &str = "/extensions/:name/setup";

/// How long a plan's approval request waits for a person.
const SETUP_PLAN_TTL: chrono::Duration = chrono::Duration::days(7);

/// The `details` labels of a setup-plan request.
pub const DETAIL_EXTENSION: &str = "extension";
pub const DETAIL_PLAN_HASH: &str = "planHash";
pub const DETAIL_OPERATION: &str = "operation";

fn error(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

fn internal(e: impl std::fmt::Display) -> Response {
    tracing::error!(error = %e, "extension setup");
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "the setup store is unavailable",
    )
}

fn hosted(state: &AppState) -> bool {
    state.config.deployment_mode == DeploymentMode::MultiTenant
}

fn org(tenant: &TenantContext) -> String {
    tenant.org_id().as_str().to_string()
}

/// Where state files go: the user's configuration directory.
fn state_root() -> Option<PathBuf> {
    ah_core::ah_base_config_dir()
}

/// The manifest of `extension` as installed, when it declares `[setup]`.
/// `Err` carries the refusal: a manifest that is there and does not load is
/// reported as such, never as one without `[setup]`.
#[allow(clippy::result_large_err)] // The refusal is the response itself, as in `recording.rs`.
fn setup_manifest(extension: &str) -> Result<ah_extensions::ExtensionManifest, Response> {
    match ah_extensions::manage::load_installed_manifest(extension) {
        Ok(Some(manifest)) if manifest.setup.is_some() => Ok(manifest),
        Ok(_) => Err(declares_no_setup(extension)),
        Err(why) => Err(manifest_does_not_load(extension, &why)),
    }
}

/// The failure of a setup request whose Extension's installed manifest is
/// there and does not load.
fn manifest_does_not_load(extension: &str, why: &dyn std::fmt::Display) -> Response {
    tracing::error!(extension, error = %why, "the installed manifest does not load");
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        format!("the installed manifest of Extension {extension} does not load"),
    )
}

/// The refusal of a setup request for an Extension that declares no `[setup]`.
fn declares_no_setup(extension: &str) -> Response {
    error(
        StatusCode::CONFLICT,
        format!("Extension {extension} declares no [setup]"),
    )
}

/// Whether the organization's install record names `extension` as installed.
/// `Err` carries the refusal.
async fn install_recorded(state: &AppState, org: &str, extension: &str) -> Result<bool, Response> {
    let document = crate::extension_install::owner_document(&state.db, org)
        .await
        .map_err(internal)?;
    Ok(document
        .get("extensions")
        .and_then(|e| e.get(extension))
        .and_then(|e| e.get(ah_extensions::grants::INSTALLED_KEY))
        .is_some())
}

/// The manifest of `extension`, if it is installed in the organization and
/// declares `[setup]`. `Err` carries the refusal.
async fn check_extension(
    state: &AppState,
    org: &str,
    extension: &str,
) -> Result<ah_extensions::ExtensionManifest, Response> {
    if !install_recorded(state, org, extension).await? {
        return Err(error(
            StatusCode::NOT_FOUND,
            format!("Extension {extension} is not installed"),
        ));
    }
    setup_manifest(extension)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SubmitPlan {
    operations: Vec<SetupOperation>,
}

/// `POST /api/v1/extensions/{name}/setup/plans`.
pub async fn submit_plan(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(extension): Path<String>,
    body: Bytes,
) -> Response {
    if hosted(&state) {
        return error(StatusCode::NOT_FOUND, "setup is not served here");
    }
    let org = org(&tenant);
    let manifest = match check_extension(&state, &org, &extension).await {
        Ok(manifest) => manifest,
        Err(refusal) => return refusal,
    };
    let body: SubmitPlan = match serde_json::from_slice(&body) {
        Ok(b) => b,
        Err(e) => {
            return error(
                StatusCode::UNPROCESSABLE_ENTITY,
                format!(
                    "invalid plan (bindings and credential references are not operations yet): {e}"
                ),
            );
        }
    };
    if let Err(refusal) = validate_plan(&extension, &manifest, &body.operations) {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "error": refusal.to_string(), "operation": refusal.index })),
        )
            .into_response();
    }
    let hash = plan_hash(&extension, &body.operations);
    let plan_id = format!("setup-{}", uuid::Uuid::new_v4().simple());
    let requested_by = format!("extension-setup:{extension}");
    let document = setup_plan_document(&extension, &hash, &body.operations, &requested_by);
    let approval = match serde_json::to_value(&document) {
        Ok(v) => v,
        Err(e) => return internal(e),
    };
    let request = match LoginRequestStore::new(&state.db, &tenant)
        .create_approval(&CreateApprovalRequestParams {
            kind: RequestKind::Approval,
            task_id: None,
            session_id: None,
            owner: Some(requested_by.clone()),
            approval,
            expires_at: Some(timestamp(chrono::Utc::now() + SETUP_PLAN_TTL)),
        })
        .await
    {
        Ok(r) => r,
        Err(e) => return internal(e),
    };
    let request_id = request.id.0.to_string();
    let row = SetupPlanRow {
        plan_id: plan_id.clone(),
        org_id: org.clone(),
        extension: extension.clone(),
        operations: serde_json::to_string(&body.operations).unwrap_or_default(),
        plan_hash: hash.clone(),
        approval_request_id: Some(request_id.clone()),
        state: SetupPlanState::Pending,
        requested_by,
        created_at: String::new(),
        updated_at: String::new(),
    };
    if let Err(e) = ExtensionSetupStore::for_database(&state.db).create_plan(&row).await {
        return internal(e);
    }
    tracing::info!(target: "ah_audit", event = "setup_plan_raised", extension, plan = %plan_id, hash, request = %request_id,
        "an Extension's setup plan waits for a person's approval");
    (
        StatusCode::CREATED,
        Json(json!({ "planId": plan_id, "planHash": hash, "approvalRequestId": request_id })),
    )
        .into_response()
}

/// The approval document of a plan: one `operation` detail per typed
/// operation, so the person sees exactly what will change.
fn setup_plan_document(
    extension: &str,
    hash: &str,
    operations: &[SetupOperation],
    requested_by: &str,
) -> ApprovalDocument {
    let mut details = vec![
        ApprovalDetail {
            label: DETAIL_EXTENSION.into(),
            value: extension.into(),
        },
        ApprovalDetail {
            label: DETAIL_PLAN_HASH.into(),
            value: hash.into(),
        },
    ];
    details.extend(operations.iter().map(|op| ApprovalDetail {
        label: DETAIL_OPERATION.into(),
        value: format!(
            "{}: {}",
            op.target(extension),
            serde_json::to_string(op).unwrap_or_default()
        ),
    }));
    ApprovalDocument {
        category: SETUP_PLAN_CATEGORY.as_str().to_string(),
        step: ApprovalStep {
            kind: ApprovalStepKind::SetupPlan,
            summary: format!(
                "let Extension {extension}'s setup make {} change(s)",
                operations.len()
            ),
            counterparty: None,
            template: None,
            template_fields: None,
            rendered_from_template: false,
            text: None,
            details,
            site: None,
            amount_minor: None,
            currency: None,
        },
        evidence: Vec::new(),
        requested_by: Some(requested_by.to_string()),
        surface: None,
        decision: None,
        covered_by: None,
        pending_grant: None,
        pending_policy: None,
        also_requires: Vec::new(),
        also_covered_by: Vec::new(),
        order: None,
        audit: vec![ApprovalAuditEntry {
            at: now_timestamp(),
            event: ApprovalAuditEvent::Raised,
            actor: Some(requested_by.to_string()),
            actor_kind: ApprovalActorKind::System,
            grant: None,
            detail: Some(format!(
                "Extension {extension}'s setup plan {hash} needs a person's approval"
            )),
            policy_change: None,
        }],
    }
}

/// Bring a pending plan up to its request's decision: approved, or
/// rejected. The request must be a `setup_plan` step bound to this plan's hash.
async fn settle(
    state: &AppState,
    tenant: &TenantContext,
    plan: SetupPlanRow,
) -> Result<SetupPlanRow, Response> {
    if plan.state != SetupPlanState::Pending {
        return Ok(plan);
    }
    let Some(request_id) = plan.approval_request_id.as_deref() else {
        return Ok(plan);
    };
    let store = LoginRequestStore::new(&state.db, tenant);
    let Ok(id) = request_id.parse::<i64>() else {
        return Ok(plan);
    };
    let record = match store.get(ah_local_db::LoginRequestId(id)).await {
        Ok(Some(r)) => r,
        Ok(None) => return Ok(plan),
        Err(e) => return Err(internal(e)),
    };
    let Ok(document) = approval_document(&record) else {
        return Ok(plan);
    };
    let bound = document.step.kind == ApprovalStepKind::SetupPlan
        && document
            .step
            .details
            .iter()
            .any(|d| d.label == DETAIL_PLAN_HASH && d.value == plan.plan_hash);
    let to = match (record.status, document.decision.as_ref()) {
        (DbStatus::Completed, Some(d)) if bound && d.outcome == ApprovalOutcome::Approved => {
            SetupPlanState::Approved
        }
        (DbStatus::Completed, Some(_)) => SetupPlanState::Rejected,
        _ => return Ok(plan),
    };
    let setup = ExtensionSetupStore::for_database(&state.db);
    setup
        .transition(&plan.org_id, &plan.plan_id, SetupPlanState::Pending, to)
        .await
        .map_err(internal)?;
    setup
        .plan(&plan.org_id, &plan.plan_id)
        .await
        .map_err(internal)?
        .ok_or_else(|| error(StatusCode::NOT_FOUND, "no such plan"))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplyBody {
    operation: SetupOperation,
}

/// `POST /api/v1/extensions/{name}/setup/plans/{planId}/apply`.
pub async fn apply_operation(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Path((extension, plan_id)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    if hosted(&state) {
        return error(StatusCode::NOT_FOUND, "setup is not served here");
    }
    let org = org(&tenant);
    let body: ApplyBody = match serde_json::from_slice(&body) {
        Ok(b) => b,
        Err(e) => {
            return error(
                StatusCode::CONFLICT,
                format!("not an operation of the plan: {e}"),
            );
        }
    };
    let plan = match ExtensionSetupStore::for_database(&state.db).plan(&org, &plan_id).await {
        Ok(Some(p)) if p.extension == extension => p,
        Ok(_) => return error(StatusCode::NOT_FOUND, "no such plan"),
        Err(e) => return internal(e),
    };
    let plan = match settle(&state, &tenant, plan).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    let Some(root) = state_root() else {
        return internal("no configuration directory for state files");
    };
    // The plan is checked again against the manifest installed now: an option
    // it no longer declares, or no longer as a type a setup may write, is not
    // written. The organization's install record decides whether the
    // Extension is installed. With it or its `[setup]` gone, the plan fails
    // and what it applied is reverted, like any failed plan. A store folder
    // that is missing (an update replaces it) or a manifest that does not
    // load leaves the plan as it is.
    let recorded = match install_recorded(&state, &org, &extension).await {
        Ok(recorded) => recorded,
        Err(refusal) => return refusal,
    };
    let setup = match crate::extension_setup::setup_now(&extension, recorded, || {
        ah_extensions::manage::load_installed_manifest(&extension)
    }) {
        SetupNow::Declared(manifest) => Ok(*manifest),
        SetupNow::Gone(why) => Err(why),
        SetupNow::Missing => {
            return error(
                StatusCode::CONFLICT,
                format!(
                    "Extension {extension} is not in the store at the moment (an update may be \
                     replacing it); try again, or install it again"
                ),
            );
        }
        SetupNow::Unloadable(why) => return manifest_does_not_load(&extension, &why),
    };
    let targets = SetupTargets {
        db: &state.db,
        org: &org,
        extension: &extension,
        state_root: &root,
    };
    let setup = setup.as_ref().map_err(String::as_str);
    match crate::extension_setup::apply_next(&targets, setup, &plan, &body.operation).await {
        Ok(Ok(ApplyOutcome::Applied { record, done })) => {
            Json(json!({ "record": record, "done": done })).into_response()
        }
        Ok(Ok(ApplyOutcome::Failed { error: why, revert })) => {
            tracing::warn!(target: "ah_audit", event = "setup_plan_failed", extension, plan = %plan_id, error = %why,
                left = revert.left.len(), "a setup operation failed; the plan stopped and was reverted");
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({ "error": why, "revert": revert })),
            )
                .into_response()
        }
        Ok(Err(ApplyRefusal::NotApproved(s))) => error(
            StatusCode::CONFLICT,
            format!("the plan is {}, not approved", s.as_str()),
        ),
        Ok(Err(ApplyRefusal::Complete)) => error(
            StatusCode::CONFLICT,
            "every operation of the plan is applied",
        ),
        Ok(Err(ApplyRefusal::NotNext { expected_index })) => error(
            StatusCode::CONFLICT,
            format!("not the plan's next operation (operation {expected_index} is next)"),
        ),
        Err(SetupError::Invalid(why)) => internal(why),
        Err(e) => internal(e),
    }
}

/// `GET /api/v1/extensions/{name}/setup`.
pub async fn get_setup(
    Extension(tenant): Extension<TenantContext>,
    State(state): State<AppState>,
    Path(extension): Path<String>,
) -> Response {
    if hosted(&state) {
        return error(StatusCode::NOT_FOUND, "setup is not served here");
    }
    let org = org(&tenant);
    let store = ExtensionSetupStore::for_database(&state.db);
    let latest = match store.plans(&org, &extension).await {
        Ok(plans) => plans.into_iter().next(),
        Err(e) => return internal(e),
    };
    let Some(plan) = latest else {
        return Json(json!({ "plan": Value::Null })).into_response();
    };
    let plan = match settle(&state, &tenant, plan).await {
        Ok(p) => p,
        Err(r) => return r,
    };
    let records = match store.records(&org, &plan.plan_id).await {
        Ok(r) => r,
        Err(e) => return internal(e),
    };
    let operations = operations_of(&plan).ok().map(|ops| json!(ops)).unwrap_or(Value::Null);
    Json(json!({
        "plan": {
            "planId": plan.plan_id,
            "planHash": plan.plan_hash,
            "state": plan.state.as_str(),
            "approvalRequestId": plan.approval_request_id,
            "operations": operations,
            "records": records.iter().map(RecordView::of).collect::<Vec<_>>(),
        }
    }))
    .into_response()
}
