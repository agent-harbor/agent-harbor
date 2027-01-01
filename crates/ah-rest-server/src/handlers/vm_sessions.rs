// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LR3 `POST /api/v1/vm-sessions/launch` — co-located VM-session launch.
//!
//! See `milestones/Legacy-Retirement-Integration.plan.org §LR3`.
//!
//! The handler runs INSIDE the daemon process (the only process that
//! holds the live [`crate::enrollment::EnrollmentService`] +
//! [`crate::executor_presence::ExecutorPresenceRegistry`]), wiring all
//! three pieces together:
//!
//! 1. Mint a per-VM bootstrap JWT against the daemon's
//!    [`crate::enrollment::tokens::BootstrapTokenIssuer`]. The in-VM
//!    daemon will redeem this JWT against the same issuer when it
//!    POSTs `/api/v1/executors/enroll`.
//! 2. Hand the JWT to the
//!    [`crate::vm_session_launcher::VmSessionLauncher`] hook so the CLI-
//!    side launcher can stage the BI1 bootstrap share and boot the VM
//!    via the appropriate `VmOrchestrator`.
//! 3. Wait for the in-VM daemon to register itself in
//!    [`crate::executor_presence::ExecutorPresenceRegistry`].
//!
//! The endpoint returns synchronously when the VM either enrolls
//! (`"ready"`), the requested wait window or bootstrap-token lifetime
//! elapses (`"timeout"`), the agent exits (`"agent_exited"`), or the
//! launcher/dispatch path reports an error (`"error"`).

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use ah_domain_types::starting_point::{
    StartingPointArtifactKind, StartingPointExecutionEnvironmentKind,
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::starting_point_selection::{
    StartingPointRuntimeSelector, validate_exact_image_backed_layer4_record,
};
use ah_local_db::{
    StartingPointStore, TaskId, TaskLaunchParamsRecord, TaskStore, TeamContext, TeamId,
    TenantContext, TenantId,
};
use axum::{Extension, Json, extract::State, http::StatusCode, response::IntoResponse};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::durable_session_inspection::{DurableSessionInspectionStore, MAX_ROUTE_ALIASES};
use crate::enrollment::tokens::BootstrapTokenScope;
use crate::executor_presence::{ExecutorPresence, PresenceScope};
use crate::executor_routing::ExecutorRoute;
use crate::handlers::sessions::legacy_session_material_exists;
use crate::models::InternalSession;
use crate::state::AppState;
use crate::vm_session_launcher::VmLaunchSpec;

use ah_executor_control_proto::{
    AgentCredentialEnv, AgentCredentialFile, AgentOutputFile, CodecError, PullRpcRequest,
    PullRpcResponse,
};
use ah_rest_api_contract::{
    RuntimeConfig, RuntimeType, Session, SessionEvent, SessionLinks, SessionLogLevel,
    SessionStatus, SnapshotReference, StartingPointSelection, StartingPointSelectionKind, TaskInfo,
    VcsInfo, WorkspaceInfo,
};

/// How often the await-enrollment loop polls the presence registry.
const ENROLLMENT_POLL_INTERVAL: Duration = Duration::from_millis(100);
/// Short grace period for single-user parent recordings that are being
/// registered by the local recorder while a VM launch starts.
const PARENT_SESSION_LOCAL_MATERIAL_WAIT: Duration = Duration::from_secs(1);
const PARENT_SESSION_LOCAL_MATERIAL_POLL_INTERVAL: Duration = Duration::from_millis(25);
/// Final inspection is best-effort relative to resource safety. A wedged or
/// hostile executor must not retain a cost-bearing VM/container forever.
const TERMINAL_INSPECTION_CAPTURE_TIMEOUT: Duration = Duration::from_secs(120);

/// Default tenant id stamped onto a minted bootstrap token when the
/// request body doesn't pin one.
///
/// Keep this aligned with [`ah_local_db::DEFAULT_TENANT_ID`] and the
/// dev fleet inventory's default tenant. Older code used the string
/// `"ah-local"`, which let JWT redemption succeed but caused the
/// fleet Hello/Authz context to miss the server's tenant scope, so VM
/// and devcontainer sessions timed out waiting for presence.
const DEFAULT_TENANT_ID: &str = ah_local_db::DEFAULT_TENANT_ID;

/// Default project id stamped onto a minted bootstrap token.
const DEFAULT_PROJECT_ID: &str = "ah-local-default";

const OWNER_REST_BASE_URL_LABEL: &str = "ah.owner_rest_base_url";

// =============================================================================
// Wire shapes
// =============================================================================

/// Request body for `POST /api/v1/vm-sessions/launch`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VmSessionLaunchRequest {
    /// Backend selection (`"tart"`, `"lima"`, `"qemu"`, `"auto"`,
    /// or — after SC10 — `"devcontainer"` / `"docker"` / `"podman"`
    /// to dispatch through the in-container pull-RPC topology
    /// described in `Project-VM-Recipes.md §"In-container bootstrap"`.
    /// The handler is substrate-agnostic; the installed
    /// `RoutingVmSessionLauncher` on the CLI side routes container
    /// requests to the Docker/Podman implementation and everything
    /// else to the VM implementation.
    pub vm_orchestrator: String,
    /// Stable VM identifier — surfaces in the JWT scope, the
    /// presence-registry key, and the response. This is the resource
    /// NAME, never the image reference.
    pub vm_name: String,
    /// Explicit host KVM policy from the launch caller.
    ///
    /// The REST handler is substrate-agnostic, but it must preserve this
    /// policy for launchers such as QEMU/KVM where `allow_kvm=false` means
    /// the backend must reject rather than silently access `/dev/kvm`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_kvm: Option<bool>,
    /// Optional base-image reference the cloud adapter boots from
    /// (e.g. an AMI id, a GCE image family, an Azure ACG version).
    /// `None` lets the adapter resolve its own default base image; the
    /// session id / `vm_name` is NEVER used as the image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_image: Option<String>,
    /// Image-backed starting-point provenance resolved by the launching CLI.
    /// The server persists this on the session exposed by CLI/REST/WebUI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starting_point_selection: Option<StartingPointSelection>,
    /// Optional vCPU count forwarded to the launcher. Omitted values let the
    /// launcher apply its deployment defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpus: Option<u32>,
    /// Optional guest memory size in MiB forwarded to the launcher.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mb: Option<u32>,
    /// Optional guest disk size in GiB forwarded to the launcher.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disk_gb: Option<u32>,
    /// Agent kind (`"claude"`, `"codex"`, …) — echoed back to the
    /// caller for symmetry but the dispatch step is its own RPC.
    pub agent: String,
    /// Natural-language prompt. Forwarded to the agent invocation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// Concise label for CLI/WebUI session monitoring.
    ///
    /// This is metadata only. The full `prompt` field remains the value
    /// forwarded to `ExecuteAgent` and persisted in task launch params.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_label: Option<String>,
    /// Existing logical task id that should own this remote executor session.
    ///
    /// The handler verifies that the task row exists before persisting the
    /// relationship so standalone VM launches do not fail on a foreign key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// Existing session id that spawned this remote executor session.
    ///
    /// Stored in `parent_session_ids` so task detail views can resolve the
    /// executable VM/devcontainer child as the active leaf session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    /// Working directory inside the VM. `None` lets the in-VM agent
    /// pick its default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Optional model override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Optional ACP stdio command for `agent = "acp"` launches. The executor
    /// uses this to bridge arbitrary ACP-compatible agents through
    /// `ah tui acp-client` inside the VM/container.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acp_agent_cmd: Option<String>,
    /// Snapshot provider requested for the executor-side workspace. `auto`
    /// lets the executor choose its best in-guest provider, which currently
    /// means trying AgentHarborFS and falling back when the daemon is unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fs_snapshots: Option<String>,
    /// Base URL the in-VM daemon will dial back to for REST JWT
    /// redemption (`POST /api/v1/executors/enroll`). Typically the
    /// same daemon's public REST address.
    pub server_url: String,
    /// Host-reachable REST endpoint that owns this session's monitoring
    /// surfaces. This differs from `server_url` when QEMU user networking
    /// rewrites host loopback URLs to the guest-only `10.0.2.2` gateway.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_rest_base_url: Option<String>,
    /// SC3: fleet QUIC URL the in-VM daemon will dial for the
    /// long-lived mTLS connection (after redeeming its SVID via
    /// REST). `None` falls back to `server_url` for the legacy
    /// co-located REST+QUIC topology. The consolidated `ah server
    /// start` runs REST on a TCP port and the fleet QUIC service on a
    /// separate UDP port; callers in that topology MUST pass
    /// `fleet_url` so the in-VM daemon dials the right endpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fleet_url: Option<String>,
    /// TLS leaf-cert pin (sha-256 hex). Empty string disables pinning
    /// (dev only).
    #[serde(default)]
    pub server_ca_pin_sha256: String,
    /// Tenant id stamped into the JWT scope. Falls back to the default
    /// tenant (`00000000-0000-0000-0000-000000000000`) when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub org_id: Option<String>,
    /// Project id stamped into the JWT scope. Falls back to
    /// `"ah-local-default"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Optional enrollment-await window in milliseconds. When omitted, the
    /// handler waits until the VM enrolls, the launcher/request is cancelled,
    /// or the bootstrap token expires. Tests and operators may set this to
    /// request a shorter bounded wait.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enrollment_timeout_ms: Option<u64>,
    /// Scoped credential files to install under the executor-side agent
    /// HOME before dispatch. These are not recorded into session metadata.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credential_files: Vec<AgentCredentialFile>,
    /// Scoped credential env vars to expose only to the executor-side
    /// agent process.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credential_env: Vec<AgentCredentialEnv>,
    /// Non-secret runtime environment needed by the executor host before
    /// it launches the scoped agent process. Unlike `credential_env`, these
    /// values may affect the enrollment daemon itself.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub runtime_env: BTreeMap<String, String>,
    /// Relative files to collect from the executor-side cwd after the
    /// agent exits.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub output_files: Vec<String>,
}

/// Successful response shape.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VmSessionLaunchResponse {
    /// Server-side session identifier. The CLI uses this when
    /// reporting status back to the user.
    pub session_id: String,
    /// Executor id the in-VM daemon registered under — equal to
    /// `vm_name` per the LR2 convention.
    pub executor_id: String,
    /// `"ready"` | `"timeout"` | `"error"` | `"agent_exited"`.
    /// `"agent_exited"` means the in-VM dispatch ran the agent to
    /// completion; the caller should read `exit_code`, `stdout`,
    /// `stderr` to relay the outcome to the user.
    pub status: String,
    /// Echo of the JWT JTI so the caller can correlate the launch
    /// with the `/executors/enroll` redemption row.
    pub bootstrap_jti: String,
    /// On `"timeout"` / `"error"`, a human-readable detail. On
    /// `"ready"` / `"agent_exited"` it is empty (or carries the
    /// dispatch-error message when the agent ran but the RPC failed).
    #[serde(default)]
    pub detail: String,
    /// SC7: agent's exit code from the in-VM dispatch. `None` when
    /// the handler returned before reaching the ExecuteAgent step
    /// (e.g. `status="timeout"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// SC7: agent stdout captured by the in-VM dispatcher. Bounded
    /// by the dispatcher's tail cap (4 MiB).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout: Option<String>,
    /// SC7: agent stderr captured by the in-VM dispatcher.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
    /// SC33: requested executor-side files returned by the in-VM dispatcher.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub output_files: Vec<AgentOutputFile>,
    /// The session's effective hard deadline (unix seconds): its launch plus
    /// the maximum session lifetime (Executor-Enrollment §3.1.1 D5), clamped
    /// to what the launch's substrate admits
    /// ([`crate::vm_session_launcher::VmSessionLauncher::max_instance_deadline`]:
    /// an AWS instance's `limits.max_deadline`). It is the deadline the
    /// token, the instance lease and the instance itself carry. `None` only
    /// from a server that predates it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_deadline_unix: Option<i64>,
}

/// Error body for 4xx / 5xx responses. Matches the existing
/// `executor_enrollment::EnrollErrorBody` shape so callers see a
/// uniform error envelope across the enrollment family.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VmSessionErrorBody {
    pub error: String,
    pub detail: String,
}

fn err(status: StatusCode, code: &str, detail: impl Into<String>) -> axum::response::Response {
    (
        status,
        Json(VmSessionErrorBody {
            error: code.to_string(),
            detail: detail.into(),
        }),
    )
        .into_response()
}

// =============================================================================
// Handler
// =============================================================================

/// [`launch`], called in process by the daemon rather than over HTTP (the
/// `cloud-vm-image` task route, `ah_cli::agent::cloud_image_task_backend`):
/// the same launch, for `tenant_ctx` and `team_ctx`, answered as the parsed
/// response or, for a refused launch, `(HTTP status, error body or text)`.
pub async fn launch_in_process(
    state: AppState,
    tenant_ctx: TenantContext,
    team_ctx: TeamContext,
    req: VmSessionLaunchRequest,
) -> std::result::Result<VmSessionLaunchResponse, (StatusCode, String)> {
    let response = launch(
        Extension(tenant_ctx),
        Extension(team_ctx),
        State(state),
        Json(req),
    )
    .await;
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 64 * 1024 * 1024)
        .await
        .map_err(|e| (status, format!("read the vm-sessions/launch response: {e}")))?;
    if !status.is_success() {
        let detail = serde_json::from_slice::<VmSessionErrorBody>(&body)
            .map(|e| format!("{}: {}", e.error, e.detail))
            .unwrap_or_else(|_| String::from_utf8_lossy(&body).into_owned());
        return Err((status, detail));
    }
    serde_json::from_slice(&body).map_err(|e| {
        (
            status,
            format!("parse the vm-sessions/launch response: {e}"),
        )
    })
}

/// `POST /api/v1/vm-sessions/launch` — co-locate mint + boot + await.
///
/// OpenAPI schema for this endpoint is omitted at LR3 — the wire shapes
/// here use `Option<T>` + `String` only, which the generic `serde_json`
/// surface in the OpenAPI doc covers. A typed `ToSchema` pass lands
/// alongside the broader OpenAPI refactor in a follow-up.
pub async fn launch(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(team_ctx): Extension<TeamContext>,
    State(state): State<AppState>,
    Json(mut req): Json<VmSessionLaunchRequest>,
) -> axum::response::Response {
    if req.vm_name.trim().is_empty() {
        return err(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "vm_name must not be empty",
        );
    }
    if req.server_url.trim().is_empty() {
        return err(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "server_url must not be empty",
        );
    }
    // Durable-Execution-State-and-HA M8 (§4 degraded-mode matrix): a NEW session
    // launch is cost-bearing NEW work. Consult the DB-saturation-keyed admission
    // gate BEFORE minting the JWT, recording any session state, or calling the
    // launcher — so a launch is shed cleanly (503) under saturation rather than
    // half-created. Stop/terminate + auth/membership + reconcile map to the
    // reserved SafetyControl class and keep their capacity; they do NOT pass
    // through this gate.
    if let Some(gate) = state.admission.as_ref() {
        if matches!(
            gate.admit(ah_local_db::OperationClass::NewWork),
            ah_local_db::AdmissionDecision::Shed
        ) {
            crate::perf::count_admission_shed("new_work");
            return err(
                StatusCode::SERVICE_UNAVAILABLE,
                "admission_shed",
                "control plane is saturated; new session launches are temporarily shed (retry later)",
            );
        }
    }

    let Some(service) = state.enrollment_service.clone() else {
        return err(
            StatusCode::SERVICE_UNAVAILABLE,
            "enrollment_disabled",
            "enrollment service is not configured on this server",
        );
    };

    // (1) Mint the per-VM bootstrap JWT against the live token issuer.
    //
    // In multi-tenant mode this token is a delegated capability: the remote
    // daemon redeems it and inherits the stamped tenant scope. Bind that scope
    // to the authenticated REST tenant instead of trusting request JSON.
    let org_id = if matches!(
        state.config.deployment_mode,
        crate::config::DeploymentMode::MultiTenant
    ) {
        let authenticated_tenant = tenant_ctx.org_id().as_str().to_string();
        if let Some(requested_tenant) = req.org_id.as_deref().map(str::trim) {
            if !requested_tenant.is_empty() && requested_tenant != authenticated_tenant {
                return err(
                    StatusCode::FORBIDDEN,
                    "tenant_mismatch",
                    "vm-sessions/launch org_id must match the authenticated tenant",
                );
            }
        }
        authenticated_tenant
    } else {
        req.org_id.clone().unwrap_or_else(|| DEFAULT_TENANT_ID.to_string())
    };

    // Reject a request that names a `parent_session_id` the authenticated
    // tenant does not own. Without this gate, the authenticated tenant could
    // install an executor route alias pointing at its own QUIC connection
    // under another tenant's session id (see `register_executor_session_routes`
    // below). Subsequent `/api/v1/sessions/{parent}/diff` reads for the victim
    // tenant would then dispatch over the attacker's QUIC channel; a follow-up
    // delete/stop on the attacker's VM session would also drop the legitimate
    // route via `forget_executor_session_route`'s parent fan-out.
    if let Err(response) = verify_parent_session_ownership(
        &state,
        tenant_ctx.org_id().as_str(),
        req.parent_session_id.as_deref(),
        team_ctx.team(),
    )
    .await
    {
        return response;
    }

    let verified_task_id = match verified_task_id_for_request(
        &state,
        tenant_ctx.org_id().as_str(),
        &req,
        team_ctx.team(),
    )
    .await
    {
        Ok(task_id) => task_id,
        Err(response) => return response,
    };
    // The request carries none of the task's limits into the guest, so a task
    // that has one is refused here, before a token or a lease exists.
    if let Err(refusal) = Box::pin(crate::task_limits::refuse_work_without_the_tasks_limits(
        &state.db,
        &state.db,
        &tenant_ctx,
        verified_task_id.as_deref(),
        crate::task_limits::Entry::New("a VM or devcontainer session of the task"),
    ))
    .await
    {
        return refusal.into_response();
    }

    // Before a lease, a token or a machine is made for it.
    let refused = match crate::hosted_placement::placement_config_scope(
        &state,
        &tenant_ctx,
        team_ctx.team(),
        verified_task_id.as_deref(),
        None,
        None,
    )
    .await
    {
        Ok(scope) => crate::shield_refusal::refuse_a_placement(&state, &scope).await.err(),
        Err(error) => Some(error),
    };
    if let Some(error) = refused {
        return error.into_response();
    }

    req.starting_point_selection =
        match validate_starting_point_selection_for_launch(&state, &tenant_ctx, &req).await {
            Ok(selection) => selection,
            Err(response) => return response,
        };

    let project_id = Some(req.project_id.clone().unwrap_or_else(|| DEFAULT_PROJECT_ID.to_string()));
    // The session id is derived from the token's `jti`, and the token names
    // the session, so the `jti` is chosen first.
    let jti = uuid::Uuid::new_v4().to_string();
    let session_id = launch_session_id(&req.vm_name, &jti);
    // Executor-Enrollment §3.1.1, K2, decision D5: the session ends at a hard
    // deadline, its launch plus the deployment's maximum session lifetime.
    // The token carries it (the VM's SVID never outlives it) and the
    // launcher's instance lease records it (the reaper enforces it).
    let launched_at = chrono::Utc::now().timestamp();
    let lifetime_deadline = session_deadline_from(
        launched_at,
        state.config.platform.max_session_lifetime_secs(),
    );
    // The launch, still without its token: the launcher sees everything it
    // records a lease from, and the token is filled in once minted.
    let mut spec = VmLaunchSpec {
        vm_orchestrator: req.vm_orchestrator.clone(),
        vm_name: req.vm_name.clone(),
        allow_kvm: req.allow_kvm,
        base_image: req.base_image.clone(),
        starting_point_selection: req.starting_point_selection.clone(),
        cpus: req.cpus,
        memory_mb: req.memory_mb,
        disk_gb: req.disk_gb,
        bootstrap_jwt: String::new(),
        bootstrap_jti: jti.clone(),
        server_url: req.server_url.clone(),
        fleet_url: req.fleet_url.clone(),
        server_ca_pin_sha256: req.server_ca_pin_sha256.clone(),
        org_id: org_id.clone(),
        project_id: project_id.clone(),
        runtime_env: req.runtime_env.clone(),
        session_id: Some(session_id.clone()),
        session_deadline_unix: Some(lifetime_deadline),
        fs_snapshots: req.fs_snapshots.clone(),
    };
    // The session cannot outlive what its substrate admits: an AWS instance
    // is terminated at the request time plus `limits.max_deadline`
    // (AWC-AREQ5 L5). Clamping here, before the lease and the token, makes
    // the lease, the token and SVID, the response and the instance carry one
    // deadline (`specs/Cloud-VM-AWS-Account-Contract.md` § "Tags and the
    // deadline").
    let max_instance_deadline = state.vm_session_launcher.max_instance_deadline(&spec).await;
    let session_deadline =
        effective_session_deadline(launched_at, lifetime_deadline, max_instance_deadline);
    if session_deadline != lifetime_deadline {
        info!(
            vm_id = %req.vm_name,
            session_id = %session_id,
            lifetime_deadline,
            session_deadline,
            max_instance_deadline_secs = max_instance_deadline.map(|cap| cap.as_secs()),
            "the session's lifetime deadline is beyond what its substrate admits: the session's \
             deadline is clamped to the launch plus the substrate's longest deadline"
        );
    }
    spec.session_deadline_unix = Some(session_deadline);
    // Durable-Execution-State-and-HA §2 I1, ahead of the token: a launcher
    // that keeps a `session_instance` lease commits its intent here and names
    // it, so the token (and the `issued_svids` row its redemption writes)
    // carries the lease the VM will run under, and the lease exists before
    // anything that can boot a VM does (Executor-Enrollment §3.1.1).
    let lease_id = match state.vm_session_launcher.reserve_instance_lease(&spec).await {
        Ok(lease_id) => lease_id,
        Err(detail) => {
            warn!(error = %detail, vm_id = %req.vm_name, "recording the instance lease intent failed");
            return err(
                StatusCode::SERVICE_UNAVAILABLE,
                "lease_intent_failed",
                format!("record the session's instance lease: {detail}"),
            );
        }
    };
    let scope = vm_session_bootstrap_scope(
        &req.vm_name,
        &org_id,
        project_id.clone(),
        &session_id,
        lease_id.clone(),
        Some(session_deadline),
    );
    let minted = match service.token_issuer.mint_with_jti(scope, jti) {
        Ok(m) => m,
        Err(e) => {
            warn!(error = %e, vm_id = %req.vm_name, "mint bootstrap token failed");
            // Nothing was booted under the reserved lease; give it back so it
            // does not wait for the reconciler.
            if lease_id.is_some() {
                if let Err(cleanup) = state.vm_session_launcher.teardown(&spec).await {
                    warn!(
                        vm_id = %req.vm_name,
                        error = %cleanup,
                        "releasing the reserved instance lease after a mint failure failed"
                    );
                }
            }
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "mint_failed",
                format!("mint bootstrap token: {e}"),
            );
        }
    };
    // (2) Hand the JWT to the pluggable launcher (CLI-side wiring
    //     stages the share + boots the VM).
    spec.bootstrap_jwt = minted.token.clone();
    debug_assert_eq!(spec.bootstrap_jti, minted.jti);
    // Lifecycle: register the spec before any await that can expose this
    // session to concurrent stop/delete handlers. Those handlers first gate on
    // the session row and then consult the active-launch map; inserting the
    // row first would let a concurrent delete remove the row while teardown
    // sees no launch spec, after which this handler could still boot the VM.
    //
    // Pre-registration is safe even when no resource exists yet because the
    // production launchers make teardown idempotent for unknown resources.
    remember_active_vm_session_launch(&state, &session_id, spec.clone()).await;
    let session_recorded = record_vm_session_state(
        &state,
        &req,
        &session_id,
        &org_id,
        project_id.as_deref(),
        VmSessionRecordUpdate::new(
            SessionStatus::Provisioning,
            &[],
            VmSessionRecordMode::InsertOrUpdate,
        )
        .with_creation_scope(team_ctx.team(), verified_task_id.as_deref()),
    )
    .await;
    if !session_recorded {
        if let Err(cleanup_error) =
            teardown_active_vm_session_launch(&state, &session_id, "session persistence failure")
                .await
        {
            warn!(
                session_id,
                error = %cleanup_error,
                "vm-sessions/launch: failed to clear pre-launch state after session persistence failure"
            );
        }
        return err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "session_persistence_failed",
            "failed to persist VM session provenance before launch".to_string(),
        );
    }
    if let Err(response) = record_validated_starting_point_usage(&state, &tenant_ctx, &req).await {
        if let Err(cleanup_error) = teardown_active_vm_session_launch(
            &state,
            &session_id,
            "starting-point identity changed before launch",
        )
        .await
        {
            warn!(
                session_id,
                error = %cleanup_error,
                "vm-sessions/launch: failed to clear pre-launch state after starting-point validation race"
            );
        }
        let _ = record_vm_session_state(
            &state,
            &req,
            &session_id,
            &org_id,
            project_id.as_deref(),
            VmSessionRecordUpdate::new(SessionStatus::Failed, &[], VmSessionRecordMode::UpdateOnly),
        )
        .await;
        return response;
    }
    let launch_result = state.vm_session_launcher.launch(&spec).await;

    // Lifecycle: a concurrent `stop_session` / `cancel_session` / `delete`
    // that fires while the launcher is still inside `launch().await`
    // routes through `teardown_active_vm_session_launch`, removing the
    // spec from the active map and invoking `launcher.teardown(&spec)`.
    // For Tart, devcontainer, and the cloud outbox path the launcher's
    // own resource registry (`active_vms`, container name, lease row) is
    // only populated AFTER the boot side-effect succeeds, so that
    // mid-flight teardown finds no resource to reap and silently
    // returns. The `launch()` future then completes, registers the
    // resource inside the launcher, and the request handler exits with a
    // "ready" response — leaving a leaked VM / container / cloud
    // instance behind a session id whose REST-layer spec is already
    // gone.
    //
    // Detect that race by checking whether the spec is still present in
    // the active map after `launch().await` returns. If it is missing,
    // a concurrent cancel ran and we must drive teardown a second time
    // — this time the launcher's resource registry sees the just-
    // created resource and reaps it.
    let cancelled_mid_launch =
        !state.active_vm_session_launches.lock().await.contains_key(&session_id);

    if let Err(detail) = launch_result {
        warn!(error = %detail, vm_id = %req.vm_name, "VmSessionLauncher::launch failed");
        // Best-effort cleanup of any partial side-effect. If a concurrent
        // teardown already removed the spec (cancelled_mid_launch), the
        // launcher itself may or may not hold transient state — call
        // teardown directly on the spec to reap it; teardown is idempotent
        // against an unknown resource.
        if cancelled_mid_launch {
            if let Err(cleanup_err) = state.vm_session_launcher.teardown(&spec).await {
                warn!(
                    vm_id = %req.vm_name,
                    error = %cleanup_err,
                    "VmSessionLauncher::teardown after mid-launch cancellation failed"
                );
            }
            // The concurrent teardown revoked the session's identity before
            // the VM could have enrolled; revoke whatever it enrolled since.
            revoke_session_identity(&state, &org_id, &session_id, "launch failure").await;
        } else if let Err(cleanup_err) =
            teardown_active_vm_session_launch(&state, &session_id, "launch failure").await
        {
            warn!(
                vm_id = %req.vm_name,
                error = %cleanup_err,
                "VmSessionLauncher::teardown failed while cleaning up after launch failure"
            );
        }
        record_vm_session_state(
            &state,
            &req,
            &session_id,
            &org_id,
            project_id.as_deref(),
            VmSessionRecordUpdate::new(
                SessionStatus::Failed,
                std::slice::from_ref(&detail),
                VmSessionRecordMode::UpdateOnly,
            ),
        )
        .await;
        // Boot errors come back as 200 + `status="error"` so the CLI
        // can surface the launcher's diagnostic verbatim without
        // re-encoding it as an HTTP error envelope.  Misconfigured
        // launchers (i.e. the `UnconfiguredVmSessionLauncher`) also
        // land here; the message in `detail` makes the configuration
        // gap obvious.
        let body = VmSessionLaunchResponse {
            session_deadline_unix: Some(session_deadline),
            session_id,
            executor_id: req.vm_name.clone(),
            status: "error".to_string(),
            bootstrap_jti: minted.jti,
            detail,
            exit_code: None,
            stdout: None,
            stderr: None,
            output_files: Vec::new(),
        };
        return (StatusCode::OK, Json(body)).into_response();
    }

    if cancelled_mid_launch {
        warn!(
            session_id = %session_id,
            vm_id = %req.vm_name,
            "VM session cancelled while launch() was suspended; tearing down \
             post-launch to reap the resource the launcher created after the \
             mid-flight teardown was a no-op"
        );
        if let Err(detail) = state.vm_session_launcher.teardown(&spec).await {
            warn!(
                vm_id = %req.vm_name,
                error = %detail,
                "VmSessionLauncher::teardown after mid-launch cancellation failed"
            );
        }
        // As above: the VM may have enrolled after the concurrent teardown
        // revoked the session's identity.
        revoke_session_identity(&state, &org_id, &session_id, "mid-launch cancellation").await;
        record_vm_session_state(
            &state,
            &req,
            &session_id,
            &org_id,
            project_id.as_deref(),
            VmSessionRecordUpdate::new(
                SessionStatus::Cancelled,
                &[],
                VmSessionRecordMode::UpdateOnly,
            ),
        )
        .await;
        let body = VmSessionLaunchResponse {
            session_deadline_unix: Some(session_deadline),
            session_id,
            executor_id: req.vm_name.clone(),
            status: "cancelled".to_string(),
            bootstrap_jti: minted.jti,
            detail: "session cancelled while launch was in flight".to_string(),
            exit_code: None,
            stdout: None,
            stderr: None,
            output_files: Vec::new(),
        };
        return (StatusCode::OK, Json(body)).into_response();
    }

    // (3) Await the in-VM daemon's enrollment via the LIVE presence
    //     registry. Because the launcher and the handler share the
    //     same `AppState`, the registry the in-VM daemon's
    //     `/executors/enroll` redemption writes into is the SAME one
    //     we poll here — no cross-process synchronization needed.
    let timeout = enrollment_timeout_for_request(&req, minted.exp_unix);
    let registry = state.executor_presence.clone();
    let vm_id = req.vm_name.clone();
    // The launching org's executor: another organization's executor under
    // the same id never answers this launch's enrollment wait.
    let presence_scope = PresenceScope::for_request(state.config.deployment_mode, &org_id);
    let await_result = await_enrollment(
        &registry,
        &vm_id,
        &presence_scope,
        timeout,
        Some(EnrollmentCancellationWatch {
            state: &state,
            session_id: &session_id,
        }),
    )
    .await;

    let response = match await_result {
        Ok(()) => {
            if let Err(detail) = state.vm_session_launcher.on_enrolled(&spec, Some(&vm_id)).await {
                warn!(
                    vm_id = %vm_id,
                    error = %detail,
                    "VmSessionLauncher::on_enrolled failed after executor enrollment"
                );
            }

            // SC8: keep a real session row in the host store before
            // dispatch so the in-VM recorder's AHR uploads to
            // `POST /api/v1/sessions/{id}/recording/append` find an
            // existing session and so CLI/WebUI monitoring surfaces
            // show the VM session as running while ExecuteAgent runs.
            record_vm_session_state(
                &state,
                &req,
                &session_id,
                &org_id,
                project_id.as_deref(),
                VmSessionRecordUpdate::new(
                    SessionStatus::Running,
                    &[],
                    VmSessionRecordMode::UpdateOnly,
                ),
            )
            .await;

            // SC7: VM is enrolled and the in-VM daemon has a live
            // pull-RPC dispatcher attached to its QUIC connection.
            // Dispatch `ExecuteAgent` over that connection and return
            // the captured stdout/stderr/exit_code synchronously.
            let mut response = dispatch_execute_agent(
                &state,
                &vm_id,
                &session_id,
                tenant_ctx.org_id().as_str(),
                &org_id,
                &req,
                &minted.jti,
            )
            .await;
            response.session_deadline_unix = Some(session_deadline);
            record_vm_session_response(
                &state,
                &req,
                &session_id,
                &org_id,
                project_id.as_deref(),
                &response,
            )
            .await;
            response
        }
        Err(AwaitEnrollmentError::Cancelled(detail)) => {
            record_vm_session_state(
                &state,
                &req,
                &session_id,
                &org_id,
                project_id.as_deref(),
                VmSessionRecordUpdate::new(
                    SessionStatus::Cancelled,
                    std::slice::from_ref(&detail),
                    VmSessionRecordMode::UpdateOnly,
                ),
            )
            .await;
            VmSessionLaunchResponse {
                session_deadline_unix: Some(session_deadline),
                session_id: session_id.clone(),
                executor_id: vm_id.clone(),
                status: "cancelled".to_string(),
                bootstrap_jti: minted.jti,
                detail,
                exit_code: None,
                stdout: None,
                stderr: None,
                output_files: Vec::new(),
            }
        }
        Err(AwaitEnrollmentError::Timeout(detail)) => {
            record_vm_session_state(
                &state,
                &req,
                &session_id,
                &org_id,
                project_id.as_deref(),
                VmSessionRecordUpdate::new(
                    SessionStatus::Failed,
                    std::slice::from_ref(&detail),
                    VmSessionRecordMode::UpdateOnly,
                ),
            )
            .await;
            VmSessionLaunchResponse {
                session_deadline_unix: Some(session_deadline),
                session_id: session_id.clone(),
                executor_id: vm_id.clone(),
                status: "timeout".to_string(),
                bootstrap_jti: minted.jti,
                detail,
                exit_code: None,
                stdout: None,
                stderr: None,
                output_files: Vec::new(),
            }
        }
    };
    if vm_session_launch_response_is_terminal(&response) {
        if let Err(detail) = finalize_terminal_vm_session_launch(
            &state,
            tenant_ctx.org_id().as_str(),
            &org_id,
            &session_id,
            &vm_id,
            &req,
            "terminal VM session response",
        )
        .await
        {
            warn!(
                vm_id = %vm_id,
                error = %detail,
                "VmSessionLauncher::teardown failed after terminal VM session response"
            );
        }
    }
    debug!(
        vm_id = %vm_id,
        status = %response.status,
        "vm-sessions/launch outcome"
    );
    (StatusCode::OK, Json(response)).into_response()
}

async fn remember_active_vm_session_launch(state: &AppState, session_id: &str, spec: VmLaunchSpec) {
    state
        .active_vm_session_launches
        .lock()
        .await
        .insert(session_id.to_string(), spec);
}

pub(crate) async fn teardown_active_vm_session_launch(
    state: &AppState,
    session_id: &str,
    reason: &str,
) -> Result<bool, String> {
    teardown_active_vm_session_launch_with_capture_timeout(
        state,
        session_id,
        reason,
        TERMINAL_INSPECTION_CAPTURE_TIMEOUT,
    )
    .await
}

async fn teardown_active_vm_session_launch_with_capture_timeout(
    state: &AppState,
    session_id: &str,
    reason: &str,
    capture_timeout: Duration,
) -> Result<bool, String> {
    let state = state.clone();
    let session_id = session_id.to_string();
    let reason = reason.to_string();
    await_lifecycle_task(tokio::spawn(async move {
        let _lifecycle_guard = vm_session_lifecycle_lock(&state, &session_id).lock_owned().await;
        let spec = claim_active_vm_session_launch(&state, &session_id).await;
        if let Err(detail) =
            capture_active_vm_session_inspection(&state, &session_id, capture_timeout).await
        {
            warn!(
                session_id,
                reason,
                error = %detail,
                "active VM session inspection capture failed; proceeding with teardown"
            );
        }
        let Some(spec) = spec else {
            // Route-only sessions predate the launch registry and can also be
            // produced by integrations that own their runtime elsewhere. Stop
            // still has to reap their canonical route, but only while it is
            // self-bound; an alias rebound to another child must survive.
            forget_self_bound_executor_session_route(&state, &session_id, &reason).await;
            return Ok(false);
        };
        teardown_claimed_vm_session_launch(&state, &session_id, &reason, spec).await
    }))
    .await
}

async fn finalize_terminal_vm_session_launch(
    state: &AppState,
    storage_tenant_id: &str,
    route_tenant_id: &str,
    session_id: &str,
    expected_executor_id: &str,
    req: &VmSessionLaunchRequest,
    reason: &str,
) -> Result<bool, String> {
    let state = state.clone();
    let storage_tenant_id = storage_tenant_id.to_string();
    let route_tenant_id = route_tenant_id.to_string();
    let session_id = session_id.to_string();
    let expected_executor_id = expected_executor_id.to_string();
    let req = req.clone();
    let reason = reason.to_string();
    await_lifecycle_task(tokio::spawn(async move {
        let _lifecycle_guard = vm_session_lifecycle_lock(&state, &session_id).lock_owned().await;
        let Some(spec) = claim_active_vm_session_launch(&state, &session_id).await else {
            return Ok(false);
        };
        if spec.vm_name != expected_executor_id {
            restore_active_vm_session_launch(&state, &session_id, spec).await;
            return Err(format!(
                "active VM session '{session_id}' is bound to an unexpected executor"
            ));
        }
        if let Err(detail) = capture_terminal_vm_session_inspection(
            &state,
            &storage_tenant_id,
            &route_tenant_id,
            &session_id,
            &req,
        )
        .await
        {
            // Capture is all-or-nothing, but resource safety is authoritative:
            // malformed, oversized, unavailable, or timed-out executors must
            // never retain a cost-bearing runtime.
            warn!(
                expected_executor_id,
                session_id,
                error = %detail,
                "terminal VM session inspection capture failed; proceeding with teardown"
            );
        }
        let result = teardown_claimed_vm_session_launch(&state, &session_id, &reason, spec).await;
        if result.is_ok() {
            forget_executor_parent_aliases_from_request(
                &state,
                &session_id,
                &expected_executor_id,
                &req,
                &reason,
            )
            .await;
        }
        result
    }))
    .await
}

async fn forget_executor_parent_aliases_from_request(
    state: &AppState,
    session_id: &str,
    expected_executor_id: &str,
    req: &VmSessionLaunchRequest,
    reason: &str,
) {
    let Some(router) = state.executor_session_router.as_ref() else {
        return;
    };
    let route_session_ids = match executor_route_session_ids_for_request(session_id, req) {
        Ok(route_session_ids) => route_session_ids,
        Err(error) => {
            tracing::warn!(session_id, reason, %error, "request-declared route aliases are invalid");
            return;
        }
    };
    for route_session_id in route_session_ids {
        if route_session_id == session_id {
            continue;
        }
        let removed = router
            .forget_session_route_if_executor_binding_matches(
                &route_session_id,
                expected_executor_id,
                session_id,
            )
            .await;
        tracing::debug!(
            session_id = %route_session_id,
            launch_session_id = %session_id,
            expected_executor_id,
            removed,
            reason,
            "forgot request-declared executor parent alias during terminal teardown"
        );
    }
}

async fn claim_active_vm_session_launch(
    state: &AppState,
    session_id: &str,
) -> Option<VmLaunchSpec> {
    state.active_vm_session_launches.lock().await.remove(session_id)
}

fn vm_session_lifecycle_lock(
    state: &AppState,
    session_id: &str,
) -> std::sync::Arc<tokio::sync::Mutex<()>> {
    type LifecycleKey = (usize, String);
    type LifecycleLock = tokio::sync::Mutex<()>;
    static LOCKS: OnceLock<
        std::sync::Mutex<HashMap<LifecycleKey, std::sync::Weak<LifecycleLock>>>,
    > = OnceLock::new();

    let state_id = std::sync::Arc::as_ptr(&state.active_vm_session_launches) as usize;
    let registry = LOCKS.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut locks = registry.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    // Completed sessions leave only weak entries. Pruning on every lifecycle
    // operation keeps attacker-selected session ids from growing this process
    // registry without bound.
    locks.retain(|_, lock| lock.strong_count() != 0);
    let key = (state_id, session_id.to_string());
    if let Some(lock) = locks.get(&key).and_then(std::sync::Weak::upgrade) {
        return lock;
    }
    let lock = std::sync::Arc::new(LifecycleLock::new(()));
    locks.insert(key, std::sync::Arc::downgrade(&lock));
    lock
}

async fn restore_active_vm_session_launch(state: &AppState, session_id: &str, spec: VmLaunchSpec) {
    state
        .active_vm_session_launches
        .lock()
        .await
        .entry(session_id.to_string())
        .or_insert(spec);
}

async fn teardown_claimed_vm_session_launch(
    state: &AppState,
    session_id: &str,
    reason: &str,
    spec: VmLaunchSpec,
) -> Result<bool, String> {
    if let Err(detail) = state.vm_session_launcher.teardown(&spec).await {
        restore_active_vm_session_launch(state, session_id, spec).await;
        return Err(format!(
            "teardown active VM session '{session_id}' during {reason} failed: {detail}"
        ));
    }
    // Keep the exact live binding available when provider teardown fails so a
    // later stop/delete can retry safely. Once the cost-bearing resource is
    // gone, binding-checked parent cleanup prevents this child from deleting a
    // route that has already been rebound.
    forget_executor_session_route(state, session_id, &spec.vm_name, reason).await;
    revoke_session_identity(state, &spec.org_id, session_id, reason).await;
    Ok(true)
}

/// Revoke the session-scoped SVIDs of the session `session_id` of `org_id`
/// once its VM is gone (Executor-Enrollment §3.1.1: a per-session VM's
/// identity lives no longer than its session). A failure is logged and
/// leaves the identity to expire: renewal refuses it once the session is
/// terminal, so it cannot outlive its certificate.
async fn revoke_session_identity(state: &AppState, org_id: &str, session_id: &str, reason: &str) {
    let Some(service) = state.enrollment_service.as_ref() else {
        return;
    };
    let revoked = async {
        let mut tx = service.db.begin_tenant_tx(org_id).await?;
        let revoked = ah_local_db::IssuedSvidStore::revoke_by_session_on(
            &mut tx,
            org_id,
            session_id,
            Utc::now().timestamp(),
        )
        .await?;
        tx.commit().await?;
        Ok::<u64, ah_local_db::Error>(revoked)
    }
    .await;
    match revoked {
        Ok(revoked) => debug!(
            session_id,
            reason, revoked, "revoked the torn-down VM session's identity"
        ),
        Err(error) => warn!(
            session_id,
            reason,
            error = %error,
            "could not revoke the torn-down VM session's identity; it expires unrenewed"
        ),
    }
}

async fn await_lifecycle_task(
    task: tokio::task::JoinHandle<Result<bool, String>>,
) -> Result<bool, String> {
    task.await
        .map_err(|error| format!("VM session lifecycle task failed: {error}"))?
}

async fn forget_self_bound_executor_session_route(
    state: &AppState,
    session_id: &str,
    reason: &str,
) {
    let Some(router) = state.executor_session_router.as_ref() else {
        return;
    };
    let Some(ExecutorRoute::Executor {
        executor_id,
        executor_session_id,
        ..
    }) = router.route_session(session_id).await
    else {
        return;
    };
    if executor_session_id != session_id {
        tracing::debug!(
            session_id,
            executor_session_id,
            reason,
            "preserving canonical route rebound to another executor session"
        );
        return;
    }

    let removed = router
        .forget_session_route_if_executor_binding_matches(
            session_id,
            &executor_id,
            &executor_session_id,
        )
        .await;
    tracing::debug!(
        session_id,
        expected_executor_id = %executor_id,
        removed,
        reason,
        "forgot self-bound executor session route without an active launch spec"
    );
}

async fn forget_executor_session_route(
    state: &AppState,
    session_id: &str,
    expected_executor_id: &str,
    reason: &str,
) {
    let Some(router) = state.executor_session_router.as_ref() else {
        return;
    };
    let parent_route_session_ids: Vec<String> = match state
        .background_session_store
        .get_session(session_id)
        .await
    {
        Ok(Some(internal)) => {
            let mut candidates = vec![session_id.to_string()];
            for parent_session_id in &internal.session.parent_session_ids {
                if let Err(error) =
                    push_unique_inspection_route_id(&mut candidates, parent_session_id)
                {
                    tracing::warn!(session_id, reason, %error, "invalid VM session parent alias ignored during route cleanup");
                    if candidates.len() >= MAX_ROUTE_ALIASES {
                        break;
                    }
                }
            }
            // The own session id is handled separately and must not be
            // treated as a parent alias.
            candidates.retain(|id| id != session_id);
            candidates
        }
        Ok(None) => Vec::new(),
        Err(err) => {
            tracing::warn!(
                session_id,
                reason,
                error = %err,
                "failed to load VM session metadata while forgetting executor routes"
            );
            Vec::new()
        }
    };

    // Launch ids are designed to be unique, but cleanup still verifies the
    // exact executor + child binding. A corrupted registration or unexpected
    // key reuse must not let an older lifecycle task erase a newer live route.
    let removed = router
        .forget_session_route_if_executor_binding_matches(
            session_id,
            expected_executor_id,
            session_id,
        )
        .await;
    tracing::debug!(
        session_id,
        launch_session_id = %session_id,
        expected_executor_id,
        removed,
        reason,
        "forgot executor session route during VM session launch teardown"
    );

    // Parent aliases can be rebound by a different live child, including on
    // the same executor. Exact binding checks prevent this teardown from
    // silently de-routing the current owner's session inspection.

    for route_session_id in parent_route_session_ids {
        let removed = router
            .forget_session_route_if_executor_binding_matches(
                &route_session_id,
                expected_executor_id,
                session_id,
            )
            .await;
        tracing::debug!(
            session_id = %route_session_id,
            launch_session_id = %session_id,
            expected_executor_id,
            removed,
            reason,
            "forgot executor session route during VM session launch teardown"
        );
    }
}

async fn capture_terminal_vm_session_inspection(
    state: &AppState,
    storage_tenant_id: &str,
    route_tenant_id: &str,
    session_id: &str,
    req: &VmSessionLaunchRequest,
) -> Result<(), String> {
    let route_session_ids = executor_route_session_ids_for_request(session_id, req)?;
    capture_terminal_vm_session_inspection_for_routes(
        state,
        storage_tenant_id,
        route_tenant_id,
        session_id,
        route_session_ids,
    )
    .await
}

async fn capture_active_vm_session_inspection(
    state: &AppState,
    session_id: &str,
    capture_timeout: Duration,
) -> Result<(), String> {
    crate::durable_session_inspection::validate_identifier("canonical session id", session_id)
        .map_err(|error| error.to_string())?;
    let Some(router) = state.executor_session_router.as_ref() else {
        return Ok(());
    };
    let Some(route_tenant_id) = router.route_tenant_id(session_id).await else {
        // No tenant-bound canonical executor route means this is an early,
        // local, legacy, or already-drained teardown with nothing remote to
        // capture.
        return Ok(());
    };
    let internal = state
        .background_session_store
        .get_session(session_id)
        .await
        .map_err(|error| format!("load active VM session metadata before capture: {error}"))?
        .ok_or_else(|| format!("active VM session '{session_id}' has no durable metadata"))?;
    let metadata_tenant_id = internal.session.org_id.as_deref().unwrap_or(&route_tenant_id);
    if metadata_tenant_id != route_tenant_id {
        return Err(format!(
            "active VM session '{session_id}' metadata and route tenants disagree"
        ));
    }
    // Single-user middleware always resolves REST requests to tenant zero, even
    // when a legacy launch supplied a non-UUID org label for executor routing.
    // Persist under the tenant that later inspection handlers will actually use.
    let storage_tenant_id = if matches!(
        state.config.deployment_mode,
        crate::config::DeploymentMode::SingleUser
    ) {
        DEFAULT_TENANT_ID
    } else {
        metadata_tenant_id
    };
    let mut route_session_ids = vec![session_id.to_string()];
    for parent_session_id in &internal.session.parent_session_ids {
        push_unique_inspection_route_id(&mut route_session_ids, parent_session_id)?;
    }
    capture_terminal_vm_session_inspection_for_routes_with_timeout(
        state,
        storage_tenant_id,
        &route_tenant_id,
        session_id,
        route_session_ids,
        capture_timeout,
    )
    .await
}

async fn capture_terminal_vm_session_inspection_for_routes(
    state: &AppState,
    storage_tenant_id: &str,
    route_tenant_id: &str,
    session_id: &str,
    candidate_route_session_ids: Vec<String>,
) -> Result<(), String> {
    capture_terminal_vm_session_inspection_for_routes_with_timeout(
        state,
        storage_tenant_id,
        route_tenant_id,
        session_id,
        candidate_route_session_ids,
        TERMINAL_INSPECTION_CAPTURE_TIMEOUT,
    )
    .await
}

async fn capture_terminal_vm_session_inspection_for_routes_with_timeout(
    state: &AppState,
    storage_tenant_id: &str,
    route_tenant_id: &str,
    session_id: &str,
    candidate_route_session_ids: Vec<String>,
    capture_timeout: Duration,
) -> Result<(), String> {
    if candidate_route_session_ids.len() > MAX_ROUTE_ALIASES {
        return Err(format!(
            "terminal inspection supplied {} route aliases; maximum is {MAX_ROUTE_ALIASES}",
            candidate_route_session_ids.len()
        ));
    }
    crate::durable_session_inspection::validate_identifier("storage tenant id", storage_tenant_id)
        .map_err(|error| error.to_string())?;
    crate::durable_session_inspection::validate_identifier("route tenant id", route_tenant_id)
        .map_err(|error| error.to_string())?;
    crate::durable_session_inspection::validate_identifier("canonical session id", session_id)
        .map_err(|error| error.to_string())?;
    for route_session_id in &candidate_route_session_ids {
        crate::durable_session_inspection::validate_identifier(
            "route session id",
            route_session_id,
        )
        .map_err(|error| error.to_string())?;
    }
    let recordings_dir = state.config.recordings_dir.as_ref().ok_or_else(|| {
        "recordings directory is not configured; durable inspection storage is unavailable"
            .to_string()
    })?;
    let router = state
        .executor_session_router
        .as_ref()
        .ok_or_else(|| "executor session router is not configured".to_string())?;

    let owner_before = router
        .route_tenant_id(session_id)
        .await
        .ok_or_else(|| format!("canonical executor route '{session_id}' has no tenant binding"))?;
    if owner_before != route_tenant_id {
        return Err(format!(
            "canonical executor route '{session_id}' belongs to a different tenant"
        ));
    }
    let (executor_id, executor_session_id, client) = match router.route_session(session_id).await {
        Some(ExecutorRoute::Executor {
            executor_id,
            executor_session_id,
            client,
        }) => (executor_id, executor_session_id, client),
        Some(ExecutorRoute::Local) => {
            return Err(format!(
                "canonical session '{session_id}' is not executor-resident"
            ));
        }
        None => {
            return Err(format!(
                "canonical executor route '{session_id}' is missing"
            ));
        }
    };
    if router.route_tenant_id(session_id).await.as_deref() != Some(route_tenant_id) {
        return Err(format!(
            "canonical executor route '{session_id}' changed tenant ownership during capture setup"
        ));
    }
    if executor_session_id != session_id {
        return Err(format!(
            "canonical route '{session_id}' points at unexpected executor session '{executor_session_id}'"
        ));
    }

    // Parent aliases may have been rebound while this child was completing.
    // Publish only aliases that still identify this exact executor binding;
    // the canonical child key is always included by the store.
    let mut route_session_ids = vec![session_id.to_string()];
    for candidate in candidate_route_session_ids {
        if candidate == session_id {
            continue;
        }
        let tenant_before = router.route_tenant_id(&candidate).await;
        let route = router.route_session(&candidate).await;
        let tenant_after = router.route_tenant_id(&candidate).await;
        if tenant_before.as_deref() == Some(route_tenant_id)
            && tenant_after.as_deref() == Some(route_tenant_id)
            && matches!(
                route,
                Some(ExecutorRoute::Executor {
                    executor_id: ref candidate_executor_id,
                    executor_session_id: ref candidate_executor_session_id,
                    ..
                }) if candidate_executor_id == &executor_id
                    && candidate_executor_session_id == session_id
            )
        {
            push_unique_inspection_route_id(&mut route_session_ids, &candidate)?;
        }
    }

    let store = DurableSessionInspectionStore::new(recordings_dir);
    // Reusing a parent recording id supersedes its prior terminal child. A
    // fail-closed reservation makes the previous bundle unreadable before any
    // remote RPC and prevents an older concurrent capture from overwriting a
    // newer binding.
    let reservation = store
        .reserve_capture_aliases_if_binding_matches(
            storage_tenant_id,
            session_id,
            &route_session_ids,
            &executor_id,
        )
        .await
        .map_err(|error| format!("reserve durable aliases before capture: {error}"))?;

    let captured =
        tokio::time::timeout(capture_timeout, store.capture_reserved(reservation, client))
            .await
            .map_err(|_| {
                format!(
                    "terminal inspection capture exceeded {} seconds",
                    capture_timeout.as_secs_f64()
                )
            })?
            .map_err(|error| error.to_string())?;
    // Publication is bounded by the validated bundle limits and runs on the
    // blocking pool, but it is deliberately outside the executor deadline.
    // Dropping a timed-out future must never leave an unabortable writer that
    // can publish after route cleanup or alias rebinding.
    store.persist_captured(captured).await.map_err(|error| error.to_string())?;

    // Any route can be rebound while the executor RPCs are in flight. Remove
    // only this child's durable publication when that happened; a
    // concurrently completed replacement is protected by the canonical-id
    // comparison inside the store lock.
    for route_session_id in &route_session_ids {
        let tenant_before = router.route_tenant_id(route_session_id).await;
        let route = router.route_session(route_session_id).await;
        let tenant_after = router.route_tenant_id(route_session_id).await;
        let still_owned = tenant_before.as_deref() == Some(route_tenant_id)
            && tenant_after.as_deref() == Some(route_tenant_id)
            && match route {
                Some(ExecutorRoute::Executor {
                    executor_id: ref candidate_executor_id,
                    executor_session_id: ref candidate_executor_session_id,
                    ..
                }) => {
                    candidate_executor_id == &executor_id
                        && candidate_executor_session_id == session_id
                }
                Some(ExecutorRoute::Local) | None => false,
            };
        if !still_owned {
            store
                .remove_session_if_binding_matches_async(
                    storage_tenant_id,
                    route_session_id,
                    session_id,
                    &executor_id,
                )
                .await
                .map_err(|error| {
                    format!(
                        "remove rebound durable alias '{route_session_id}' after capture: {error}"
                    )
                })?;
        }
    }
    Ok(())
}

fn vm_session_launch_response_is_terminal(response: &VmSessionLaunchResponse) -> bool {
    !matches!(response.status.as_str(), "ready")
}

fn vm_session_status_from_response(response: &VmSessionLaunchResponse) -> SessionStatus {
    match response.status.as_str() {
        "agent_exited" if response.exit_code == Some(0) => SessionStatus::Completed,
        "ready" => SessionStatus::Running,
        _ => SessionStatus::Failed,
    }
}

/// The bootstrap scope a per-session VM's token is minted with, by
/// `/vm-sessions/launch` and by the in-process LR2 path
/// (`ah_cli::agent::vm_provisioning::stage_for_vm`).
///
/// The VM is a session instance: it runs the one session `session_id` and
/// holds its own SVID inside it, so the identity is **session-scoped**
/// (Executor-Enrollment §3.1.1): never a placement candidate, delivered
/// nothing but that session's work, renewed only while the session is live,
/// and revoked at teardown. It belongs to no person (Fleet Connect M1
/// §2.4.5) and to no team (OT5).
///
/// `lease_id` is the session's `session_instance` lease
/// (Durable-Execution-State-and-HA §2) when the launcher records one: its
/// intent is committed before this token is minted
/// ([`crate::vm_session_launcher::VmSessionLauncher::reserve_instance_lease`]),
/// so the token, and the `issued_svids` row its redemption writes, name a
/// lease that already exists. `None` for a launcher that keeps no lease.
///
/// `deadline` is the session's hard deadline (Unix seconds; K2, decision D5):
/// the SVID the token redeems, and every renewal of it, ends no later.
pub fn vm_session_bootstrap_scope(
    vm_name: &str,
    org_id: &str,
    project_id: Option<String>,
    session_id: &str,
    lease_id: Option<String>,
    deadline: Option<i64>,
) -> BootstrapTokenScope {
    BootstrapTokenScope {
        owner_user_id: None,
        vm_id: vm_name.to_string(),
        org_id: org_id.to_string(),
        team_id: None,
        project_id,
        session: Some(ah_local_db::SvidSessionScope {
            session_id: session_id.to_string(),
            lease_id,
            deadline,
        }),
        feature_set_hint: vec![],
        expires_at: None,
        managed: None,
    }
}

/// The session's effective deadline: `lifetime_deadline` (the launch plus
/// the maximum session lifetime, [`session_deadline_from`]), or, when the
/// launch's substrate admits less (`max_instance_deadline`, from
/// [`crate::vm_session_launcher::VmSessionLauncher::max_instance_deadline`]),
/// `now_unix` plus that. Never later than either.
pub fn effective_session_deadline(
    now_unix: i64,
    lifetime_deadline: i64,
    max_instance_deadline: Option<std::time::Duration>,
) -> i64 {
    match max_instance_deadline {
        Some(cap) => lifetime_deadline
            .min(now_unix.saturating_add(i64::try_from(cap.as_secs()).unwrap_or(i64::MAX))),
        None => lifetime_deadline,
    }
}

/// The hard deadline of a session launched at `now_unix` (Executor-Enrollment
/// §3.1.1, K2, decision D5): `now_unix` plus `max_lifetime_secs`, saturating.
pub fn session_deadline_from(now_unix: i64, max_lifetime_secs: u64) -> i64 {
    now_unix.saturating_add(i64::try_from(max_lifetime_secs).unwrap_or(i64::MAX))
}

/// The session id of a per-session VM launch: derived from the VM name and
/// the bootstrap token's `jti`, so it is unique per launch even when a VM
/// name is reused, and known before the token (which names it) is minted.
pub fn launch_session_id(vm_name: &str, bootstrap_jti: &str) -> String {
    let mut vm_component = String::with_capacity(vm_name.len());
    for ch in vm_name.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            vm_component.push(ch);
        } else {
            vm_component.push('-');
        }
    }
    let vm_component = vm_component.trim_matches('-');
    if vm_component.is_empty() {
        format!("vm-session-{bootstrap_jti}")
    } else {
        format!("vm-session-{vm_component}-{bootstrap_jti}")
    }
}

async fn record_vm_session_response(
    state: &AppState,
    req: &VmSessionLaunchRequest,
    session_id: &str,
    org_id: &str,
    project_id: Option<&str>,
    response: &VmSessionLaunchResponse,
) {
    let mut logs = Vec::new();
    if !response.detail.trim().is_empty() {
        logs.push(response.detail.clone());
    }
    if let Some(stdout) = response.stdout.as_ref().filter(|s| !s.trim().is_empty()) {
        logs.push(stdout.clone());
    }
    if let Some(stderr) = response.stderr.as_ref().filter(|s| !s.trim().is_empty()) {
        logs.push(stderr.clone());
    }
    record_vm_session_state(
        state,
        req,
        session_id,
        org_id,
        project_id,
        VmSessionRecordUpdate::new(
            vm_session_status_from_response(response),
            &logs,
            VmSessionRecordMode::UpdateOnly,
        ),
    )
    .await;
}

/// Controls whether [`record_vm_session_state`] may insert a fresh session row
/// when the store reports `Ok(None)` for the session id.
///
/// The launch handler inserts the row once at the initial Provisioning seed.
/// Later terminal/intermediate recordings must not recreate a row that a
/// concurrent `delete_session` already removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VmSessionRecordMode {
    /// Initial Provisioning seed: insert a new row if none exists.
    InsertOrUpdate,
    /// Later recording: skip if the row is missing.
    UpdateOnly,
}

struct VmSessionRecordUpdate<'a> {
    status: SessionStatus,
    log_messages: &'a [String],
    mode: VmSessionRecordMode,
    owning_team: Option<&'a TeamId>,
    task_id: Option<&'a str>,
}

impl<'a> VmSessionRecordUpdate<'a> {
    fn new(status: SessionStatus, log_messages: &'a [String], mode: VmSessionRecordMode) -> Self {
        Self {
            status,
            log_messages,
            mode,
            owning_team: None,
            task_id: None,
        }
    }

    fn with_creation_scope(
        mut self,
        owning_team: Option<&'a TeamId>,
        task_id: Option<&'a str>,
    ) -> Self {
        self.owning_team = owning_team;
        self.task_id = task_id;
        self
    }
}

async fn record_vm_session_state(
    state: &AppState,
    req: &VmSessionLaunchRequest,
    session_id: &str,
    org_id: &str,
    project_id: Option<&str>,
    update: VmSessionRecordUpdate<'_>,
) -> bool {
    let VmSessionRecordUpdate {
        status,
        log_messages,
        mode,
        owning_team,
        task_id,
    } = update;
    let now = Utc::now();
    let timestamp = now.timestamp_millis().max(0) as u64;
    let current_session = if matches!(
        state.config.deployment_mode,
        crate::config::DeploymentMode::SingleUser
    ) {
        state.session_store.get_session(session_id).await
    } else {
        state.session_store.get_session_for_tenant(session_id, org_id, false).await
    };
    let mut persisted = true;
    match current_session {
        Ok(Some(mut existing)) => {
            existing.session.org_id = tenant_id_for_session_metadata(org_id);
            existing.session.project_id = project_id.map(ToString::to_string);
            existing.session.task.labels = task_labels_for_request(req);
            existing.session.task.prompt = session_task_prompt_for_request(req);
            existing.session.agent = agent_choice_for_request(req);
            existing.session.runtime = runtime_config_for_request(req);
            existing.session.workspace = workspace_info_for_request(req);
            existing.session.parent_session_ids = parent_session_ids_for_request(req);
            existing.session.base_snapshot = starting_point_base_snapshot_for_request(req);
            existing.session.starting_point_selection = req.starting_point_selection.clone();
            existing.session.starting_point_fallback_reason = req
                .starting_point_selection
                .as_ref()
                .and_then(|selection| selection.fallback_reason.clone());
            existing.session.status = status.clone();
            if existing.session.started_at.is_none() {
                existing.session.started_at = Some(now);
            }
            if is_terminal_session_status(&status) {
                existing.session.ended_at = Some(now);
            }
            existing.touch_at(now);
            if let Err(err) = state.session_store.update_session(session_id, &existing).await {
                persisted = false;
                warn!(
                    session_id,
                    error = %err,
                    "vm-sessions/launch: failed to update VM session metadata"
                );
            }
        }
        Ok(None) => {
            if matches!(mode, VmSessionRecordMode::UpdateOnly) {
                warn!(
                    session_id,
                    status = ?status,
                    "vm-sessions/launch: session row missing during terminal recording; \
                     refusing to resurrect a concurrently-deleted VM session"
                );
                return false;
            }
            let mut events = vec![SessionEvent::status(status.clone(), timestamp)];
            events.extend(
                log_messages
                    .iter()
                    .filter_map(|message| vm_session_log_event(message, timestamp)),
            );
            let session = InternalSession {
                created_from_request: true,
                extensions_request: None,
                manager_request: None,
                provisioned_workspace_cleanup: None,
                session: Session {
                    cost: None,
                    id: session_id.to_string(),
                    org_id: tenant_id_for_session_metadata(org_id),
                    project_id: project_id.map(ToString::to_string),
                    task: TaskInfo {
                        prompt: session_task_prompt_for_request(req),
                        attachments: HashMap::new(),
                        labels: task_labels_for_request(req),
                    },
                    agent: agent_choice_for_request(req),
                    runtime: runtime_config_for_request(req),
                    workspace: workspace_info_for_request(req),
                    vcs: VcsInfo {
                        repo_url: None,
                        branch: None,
                        commit: None,
                    },
                    sandbox: None,
                    llm_provider: None,
                    status: status.clone(),
                    created_at: now,
                    updated_at: now,
                    started_at: Some(now),
                    ended_at: is_terminal_session_status(&status).then_some(now),
                    parent_session_ids: parent_session_ids_for_request(req),
                    continues_from: None,
                    forked_from: None,
                    agentharborfs_branch_id: None,
                    base_snapshot: starting_point_base_snapshot_for_request(req),
                    starting_point_selection: req.starting_point_selection.clone(),
                    starting_point_fallback_reason: req
                        .starting_point_selection
                        .as_ref()
                        .and_then(|selection| selection.fallback_reason.clone()),
                    head_snapshot: None,
                    activity: Default::default(),
                    description: None,
                    handle: None,
                    withheld: Vec::new(),
                    manager: None,
                    links: SessionLinks {
                        self_link: format!("/api/v1/sessions/{session_id}"),
                        events: format!("/api/v1/sessions/{session_id}/events"),
                        logs: format!("/api/v1/sessions/{session_id}/logs"),
                    },
                    priority: Default::default(),
                    origin_front_end: Default::default(),
                    allowed_tools: None,
                },
                logs: Vec::new(),
                events,
                observed_timeline: None,
                output: None,
                fleet_assignment: None,
                completion_criteria: None,
            };
            let launch_params = task_launch_params_for_request(session_id, req);
            if let Err(err) = state
                .session_store
                .insert_session_for_team(
                    session,
                    task_id.map(ToString::to_string),
                    Some(launch_params),
                    owning_team,
                )
                .await
            {
                persisted = false;
                warn!(
                    session_id,
                    error = %err,
                    "vm-sessions/launch: failed to insert VM session metadata"
                );
            }
            return persisted;
        }
        Err(err) => {
            warn!(
                session_id,
                error = %err,
                "vm-sessions/launch: failed to read VM session metadata"
            );
            return false;
        }
    }

    for message in log_messages {
        if let Some(event) = vm_session_log_event(message, timestamp) {
            if let Err(err) = state.session_store.add_session_event(session_id, event).await {
                persisted = false;
                warn!(
                    session_id,
                    error = %err,
                    "vm-sessions/launch: failed to append VM session log event"
                );
            }
        }
    }
    persisted
}

fn non_blank_string(value: &Option<String>) -> Option<String> {
    value
        .as_ref()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn starting_point_runtime_and_image_for_request(
    req: &VmSessionLaunchRequest,
) -> Result<(StartingPointRuntimeSelector, &str), &'static str> {
    let (artifact_kind, environment_kind, image) = match req.vm_orchestrator.as_str() {
        "devcontainer" | "docker" | "podman" => (
            StartingPointArtifactKind::OciImage,
            StartingPointExecutionEnvironmentKind::Devcontainer,
            req.vm_name.as_str(),
        ),
        "auto" | "tart" | "lima" | "qemu" | "hyperv" | "virtualbox" => (
            StartingPointArtifactKind::LocalVmImage,
            StartingPointExecutionEnvironmentKind::LocalVm,
            req.base_image
                .as_deref()
                .ok_or("image-backed local VM provenance requires a non-empty base_image")?,
        ),
        "aws-ec2" | "gcp-compute" | "azure-vm" | "oci-compute" | "hetzner-cloud"
        | "digitalocean" | "ovh-cloud" | "openstack" | "kube-pod" | "kubevirt" | "nomad-job" => (
            StartingPointArtifactKind::CloudVmImage,
            StartingPointExecutionEnvironmentKind::CloudVm,
            req.base_image
                .as_deref()
                .ok_or("image-backed cloud VM provenance requires a non-empty base_image")?,
        ),
        _ => {
            return Err("starting-point provenance is not supported for this VM orchestrator");
        }
    };
    if image.trim().is_empty() || image.trim() != image {
        return Err("the launched starting-point image reference must be non-empty and canonical");
    }
    Ok((
        StartingPointRuntimeSelector::new(artifact_kind, environment_kind),
        image,
    ))
}

fn starting_point_provider_matches_orchestrator(provider: &str, orchestrator: &str) -> bool {
    let tart = matches!(provider, "tart" | "tart-macos" | "tart-linux-arm");
    let qemu = matches!(
        provider,
        "qemu" | "qemu-linux" | "qemu-kvm" | "qemu-default"
    );
    match orchestrator {
        "devcontainer" | "docker" | "podman" => provider == "oci",
        "auto" if cfg!(target_os = "macos") => tart,
        "auto" if cfg!(target_os = "linux") => qemu,
        "auto" if cfg!(target_os = "windows") => provider == "hyperv",
        "tart" => tart,
        "qemu" => qemu,
        "lima" | "hyperv" | "virtualbox" | "aws-ec2" | "gcp-compute" | "azure-vm"
        | "oci-compute" | "hetzner-cloud" | "digitalocean" | "ovh-cloud" | "openstack"
        | "kube-pod" | "kubevirt" | "nomad-job" => provider == orchestrator,
        _ => false,
    }
}

async fn validate_starting_point_selection_for_launch(
    state: &AppState,
    tenant: &TenantContext,
    req: &VmSessionLaunchRequest,
) -> Result<Option<StartingPointSelection>, axum::response::Response> {
    let Some(selection) = req.starting_point_selection.as_ref() else {
        return Ok(None);
    };
    let invalid = |detail: String| {
        err(
            StatusCode::BAD_REQUEST,
            "invalid_starting_point_provenance",
            detail,
        )
    };
    if selection.kind != StartingPointSelectionKind::ImageBacked {
        return Err(invalid(
            "vm-sessions/launch only accepts image-backed starting-point provenance".to_string(),
        ));
    }
    let starting_point_id = selection.starting_point_id.trim();
    if starting_point_id.is_empty() || starting_point_id != selection.starting_point_id {
        return Err(invalid(
            "starting-point ID must be non-empty and canonical".to_string(),
        ));
    }
    let selected_artifact_identity = selection
        .selected_artifact_identity
        .as_deref()
        .map(str::trim)
        .filter(|identity| !identity.is_empty())
        .ok_or_else(|| invalid("immutable artifact identity is required".to_string()))?;
    if selection.selected_artifact_identity.as_deref() != Some(selected_artifact_identity) {
        return Err(invalid(
            "immutable artifact identity must not contain surrounding whitespace".to_string(),
        ));
    }
    if let Some(reason) = selection.fallback_reason.as_deref() {
        let trimmed = reason.trim();
        if trimmed.is_empty() || trimmed != reason || trimmed.len() > 2048 {
            return Err(invalid(
                "fallback reason must be canonical and at most 2048 bytes".to_string(),
            ));
        }
    }

    let (runtime, launched_image) = starting_point_runtime_and_image_for_request(req)
        .map_err(|detail| invalid(detail.to_string()))?;
    let store = StartingPointStore::for_database(&state.db, tenant);
    let record = store.get(starting_point_id).await.map_err(|error| {
        err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "starting_point_validation_failed",
            format!("query starting-point provenance: {error}"),
        )
    })?;
    let provider_ref =
        validate_exact_image_backed_layer4_record(record.as_ref(), starting_point_id, &runtime)
            .map_err(|error| invalid(error.to_string()))?;
    let Some(record) = record.as_ref() else {
        return Err(invalid(format!(
            "starting point '{starting_point_id}' disappeared during validation"
        )));
    };
    if !starting_point_provider_matches_orchestrator(
        provider_ref.provider.trim(),
        &req.vm_orchestrator,
    ) || provider_ref.provider.trim() != provider_ref.provider
    {
        return Err(invalid(format!(
            "starting point '{starting_point_id}' provider '{}' does not match orchestrator '{}'",
            provider_ref.provider, req.vm_orchestrator
        )));
    }
    let canonical_artifact_identity = record
        .artifact_identity
        .as_deref()
        .map(str::trim)
        .filter(|identity| !identity.is_empty())
        .ok_or_else(|| {
            invalid(format!(
                "starting point '{starting_point_id}' has no immutable artifact identity"
            ))
        })?;
    if selected_artifact_identity != canonical_artifact_identity {
        return Err(invalid(format!(
            "starting point '{starting_point_id}' artifact identity does not match the active tenant-scoped record"
        )));
    }
    if provider_ref.reference != launched_image {
        return Err(invalid(format!(
            "starting point '{starting_point_id}' does not identify the image being launched"
        )));
    }
    if let Some(build) = selection.build.as_ref() {
        let key = build
            .materialization_key
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .ok_or_else(|| {
                invalid("build provenance requires a materialization key".to_string())
            })?;
        if build.materialization_key.as_deref() != Some(key)
            || record.recipe_cache_key.as_deref() != Some(key)
        {
            return Err(invalid(format!(
                "starting point '{starting_point_id}' materialization key does not match the active tenant-scoped record"
            )));
        }
    }
    let mut canonical = StartingPointSelection::image_backed(
        record.id.clone(),
        canonical_artifact_identity,
        selection.fallback_reason.clone(),
    );
    canonical.build = selection.build.clone();
    Ok(Some(canonical))
}

async fn record_validated_starting_point_usage(
    state: &AppState,
    tenant: &TenantContext,
    req: &VmSessionLaunchRequest,
) -> Result<(), axum::response::Response> {
    let Some(selection) = req.starting_point_selection.as_ref() else {
        return Ok(());
    };
    let Some(artifact_identity) = selection.selected_artifact_identity.as_deref() else {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "invalid_starting_point_provenance",
            "immutable artifact identity disappeared before usage accounting".to_string(),
        ));
    };
    let store = StartingPointStore::for_database(&state.db, tenant);
    let recorded = store
        .record_image_usage_if_matches(&selection.starting_point_id, artifact_identity)
        .await
        .map_err(|error| {
            err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "starting_point_validation_failed",
                format!("record starting-point usage: {error}"),
            )
        })?;
    if !recorded {
        return Err(err(
            StatusCode::BAD_REQUEST,
            "invalid_starting_point_provenance",
            format!(
                "starting point '{}' changed before its launch provenance was committed",
                selection.starting_point_id
            ),
        ));
    }
    Ok(())
}

fn starting_point_base_snapshot_for_request(
    req: &VmSessionLaunchRequest,
) -> Option<SnapshotReference> {
    let selection = req.starting_point_selection.as_ref()?;
    Some(SnapshotReference {
        kind: "starting-point-image".to_string(),
        id: selection.starting_point_id.clone(),
        content_id: selection.selected_artifact_identity.clone().unwrap_or_default(),
    })
}

fn parent_session_ids_for_request(req: &VmSessionLaunchRequest) -> Vec<String> {
    non_blank_string(&req.parent_session_id).into_iter().collect()
}

fn executor_route_session_ids_for_request(
    session_id: &str,
    req: &VmSessionLaunchRequest,
) -> Result<Vec<String>, String> {
    crate::durable_session_inspection::validate_identifier("canonical session id", session_id)
        .map_err(|error| error.to_string())?;
    let mut route_session_ids = vec![session_id.to_string()];
    if let Some(parent_session_id) = req.parent_session_id.as_deref() {
        push_unique_inspection_route_id(&mut route_session_ids, parent_session_id)?;
    }
    Ok(route_session_ids)
}

fn push_unique_inspection_route_id(
    route_session_ids: &mut Vec<String>,
    value: &str,
) -> Result<(), String> {
    let value = value.trim();
    if value.is_empty() || route_session_ids.iter().any(|id| id == value) {
        return Ok(());
    }
    crate::durable_session_inspection::validate_identifier("route session id", value)
        .map_err(|error| error.to_string())?;
    if route_session_ids.len() >= MAX_ROUTE_ALIASES {
        return Err(format!(
            "terminal inspection supplied more than {MAX_ROUTE_ALIASES} route aliases"
        ));
    }
    route_session_ids.push(value.to_string());
    Ok(())
}

async fn register_executor_session_routes(
    state: &AppState,
    vm_id: &str,
    session_id: &str,
    storage_tenant_id: &str,
    route_tenant_id: &str,
    req: &VmSessionLaunchRequest,
    client: std::sync::Arc<dyn crate::executor_routing::ExecutorPullClient>,
) -> Result<(), String> {
    let Some(router) = state.executor_session_router.as_ref() else {
        return Ok(());
    };
    let route_session_ids = executor_route_session_ids_for_request(session_id, req)?;

    // A newly live binding must hide any terminal bundle retained under a
    // reused parent alias before the route itself becomes observable. The
    // pending reservation also prevents a superseded capture from publishing
    // after this launch has taken ownership of the alias.
    if let Some(recordings_dir) = state.config.recordings_dir.as_ref() {
        DurableSessionInspectionStore::new(recordings_dir)
            .reserve_capture_aliases_for_binding(
                storage_tenant_id,
                session_id,
                &route_session_ids,
                vm_id,
            )
            .await
            .map_err(|error| format!("reserve durable aliases for live executor route: {error}"))?;
    }

    for route_session_id in route_session_ids {
        router
            .register_executor_route_alias_with_tenant(
                &route_session_id,
                session_id,
                vm_id,
                route_tenant_id,
                client.clone(),
            )
            .await;
        debug!(
            vm_id = %vm_id,
            session_id = %route_session_id,
            launch_session_id = %session_id,
            org_id = route_tenant_id,
            "SC9: registered session in executor router for pull-RPC dispatch"
        );
    }
    Ok(())
}

/// Lifecycle security gate: refuse a launch whose `parent_session_id` is not
/// owned by the authenticated tenant.
///
/// `org_id` is the value derived from the authenticated tenant context. In
/// single-user deployments the session store accepts unscoped legacy rows, so
/// this still rejects launches that name a non-existent parent id. Otherwise
/// the launch could install a route alias under a free-floating key that a
/// later legitimate session may collide with.
async fn verify_parent_session_ownership(
    state: &AppState,
    org_id: &str,
    parent_session_id: Option<&str>,
    owning_team: Option<&TeamId>,
) -> Result<(), axum::response::Response> {
    let Some(parent_id) = parent_session_id.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(());
    };
    let allow_unscoped = matches!(
        state.config.deployment_mode,
        crate::config::DeploymentMode::SingleUser
    );

    if parent_session_ownership_visible(state, org_id, parent_id, allow_unscoped, owning_team)
        .await?
    {
        return Ok(());
    }

    if allow_unscoped {
        let started = Instant::now();
        let deadline = started + PARENT_SESSION_LOCAL_MATERIAL_WAIT;
        while Instant::now() < deadline {
            tokio::time::sleep(PARENT_SESSION_LOCAL_MATERIAL_POLL_INTERVAL).await;
            if parent_session_ownership_visible(
                state,
                org_id,
                parent_id,
                allow_unscoped,
                owning_team,
            )
            .await?
            {
                debug!(
                    parent_session_id = %parent_id,
                    org_id = %org_id,
                    waited_ms = started.elapsed().as_millis(),
                    "vm-sessions/launch: accepted parent_session_id after local recording material became visible"
                );
                return Ok(());
            }
        }
    }

    warn!(
        parent_session_id = %parent_id,
        org_id = %org_id,
        "vm-sessions/launch: refusing parent_session_id the authenticated tenant does not own"
    );
    Err(err(
        StatusCode::FORBIDDEN,
        "parent_session_forbidden",
        "vm-sessions/launch parent_session_id must reference a session owned by the authenticated tenant",
    ))
}

async fn parent_session_ownership_visible(
    state: &AppState,
    org_id: &str,
    parent_id: &str,
    allow_unscoped: bool,
    owning_team: Option<&TeamId>,
) -> Result<bool, axum::response::Response> {
    match state
        .session_store
        .session_team_scope_for_tenant(parent_id, org_id, allow_unscoped)
        .await
    {
        Ok(Some(parent_team)) => Ok(parent_team.as_deref() == owning_team.map(TeamId::as_str)),
        Ok(None) => {
            if allow_unscoped {
                if let Ok(tenant_uuid) = TenantId::new(org_id) {
                    let tenant_ctx = TenantContext::new(tenant_uuid);
                    match legacy_session_material_exists(state, &tenant_ctx, parent_id).await {
                        Ok(true) => return Ok(true),
                        Ok(false) => {}
                        Err(error) => {
                            warn!(
                                parent_session_id = %parent_id,
                                org_id = %org_id,
                                error = %error,
                                "vm-sessions/launch: failed to verify legacy parent session material"
                            );
                            return Err(err(
                                StatusCode::INTERNAL_SERVER_ERROR,
                                "parent_session_lookup_failed",
                                format!("verify legacy parent_session_id ownership: {error}"),
                            ));
                        }
                    }
                }
            }
            Ok(false)
        }
        Err(error) => {
            warn!(
                parent_session_id = %parent_id,
                org_id = %org_id,
                error = %error,
                "vm-sessions/launch: failed to verify parent_session_id ownership"
            );
            Err(err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "parent_session_lookup_failed",
                format!("verify parent_session_id ownership: {error}"),
            ))
        }
    }
}

async fn verified_task_id_for_request(
    state: &AppState,
    org_id: &str,
    req: &VmSessionLaunchRequest,
    owning_team: Option<&TeamId>,
) -> Result<Option<String>, axum::response::Response> {
    let Some(requested) = non_blank_string(&req.task_id) else {
        return Ok(None);
    };
    let Ok(org_id) = TenantId::new(org_id) else {
        warn!(
            task_id = %requested,
            "vm-sessions/launch: cannot verify task link because tenant id is invalid"
        );
        return Err(err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "task_lookup_failed",
            "vm-sessions/launch could not validate the authenticated tenant",
        ));
    };
    let tenant_ctx = TenantContext::new(org_id);
    let task_store = TaskStore::for_database(state.db.as_ref(), &tenant_ctx);

    match task_store.team_scope(&TaskId(requested.clone())).await {
        Ok(Some(task_team)) if task_team.as_ref() == owning_team => Ok(Some(requested)),
        Ok(Some(_)) => Err(err(
            StatusCode::FORBIDDEN,
            "task_forbidden",
            "vm-sessions/launch task_id must reference a task owned by the selected team",
        )),
        Ok(None) => {
            warn!(
                task_id = %requested,
                "vm-sessions/launch: requested task link does not exist"
            );
            Err(err(
                StatusCode::FORBIDDEN,
                "task_forbidden",
                "vm-sessions/launch task_id must reference a task owned by the selected team",
            ))
        }
        Err(error) => {
            warn!(
                task_id = %requested,
                error = %error,
                "vm-sessions/launch: failed to verify requested task link"
            );
            Err(err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "task_lookup_failed",
                format!("verify vm-sessions/launch task_id ownership: {error}"),
            ))
        }
    }
}

fn session_task_prompt_for_request(req: &VmSessionLaunchRequest) -> String {
    non_blank_string(&req.task_label)
        .or_else(|| req.prompt.clone())
        .unwrap_or_else(|| format!("VM session: {}", req.agent))
}

fn vm_session_log_event(message: &str, timestamp: u64) -> Option<SessionEvent> {
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(SessionEvent::log(
        SessionLogLevel::Info,
        trimmed.to_string(),
        None,
        timestamp,
    ))
}

fn task_launch_params_for_request(
    session_id: &str,
    req: &VmSessionLaunchRequest,
) -> TaskLaunchParamsRecord {
    let labels = task_labels_for_request(req);
    TaskLaunchParamsRecord {
        id: 0,
        session_id: session_id.to_string(),
        prompt: req.prompt.clone().unwrap_or_else(|| format!("VM session: {}", req.agent)),
        repo_url: None,
        branch: None,
        commit: None,
        delivery: None,
        instances: None,
        labels: Some(serde_json::to_string(&labels).unwrap_or_else(|_| "{}".to_string())),
        browser_automation: 1,
        browser_profile: None,
        chatgpt_username: None,
        codex_workspace: None,
    }
}

fn task_labels_for_request(req: &VmSessionLaunchRequest) -> HashMap<String, String> {
    let mut labels = HashMap::new();
    let owner_url = req
        .owner_rest_base_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| req.server_url.trim());
    if !owner_url.is_empty() {
        labels.insert(OWNER_REST_BASE_URL_LABEL.to_string(), owner_url.to_string());
    }
    labels
}

fn tenant_id_for_session_metadata(org_id: &str) -> Option<String> {
    ah_local_db::TenantId::new(org_id).ok().map(|_| org_id.to_string())
}

fn is_terminal_session_status(status: &SessionStatus) -> bool {
    status.is_terminal()
}

fn agent_choice_for_request(req: &VmSessionLaunchRequest) -> AgentChoice {
    let software = AgentSoftware::from_str_flexible(&req.agent).unwrap_or(AgentSoftware::Acp);
    AgentChoice {
        agent: AgentSoftwareBuild {
            software,
            version: "latest".to_string(),
        },
        model: req.model.clone().unwrap_or_else(|| "default".to_string()),
        count: 1,
        settings: HashMap::new(),
        display_name: AgentSoftware::from_str_flexible(&req.agent)
            .is_none()
            .then(|| req.agent.clone()),
        acp_stdio_launch_command: None,
        tier: None,
    }
}

fn runtime_config_for_request(req: &VmSessionLaunchRequest) -> RuntimeConfig {
    let is_devcontainer = matches!(
        req.vm_orchestrator.as_str(),
        "devcontainer" | "docker" | "podman"
    );
    RuntimeConfig {
        runtime_type: if is_devcontainer {
            RuntimeType::Devcontainer
        } else {
            RuntimeType::Local
        },
        devcontainer_path: is_devcontainer.then(|| req.vm_name.clone()),
        resources: None,
    }
}

fn workspace_info_for_request(req: &VmSessionLaunchRequest) -> WorkspaceInfo {
    WorkspaceInfo {
        branch_id: None,
        continuous_snapshots: Some(ah_rest_api_contract::ContinuousSnapshots::Off),
        transport: None,
        snapshot_provider: if matches!(
            req.vm_orchestrator.as_str(),
            "devcontainer" | "docker" | "podman"
        ) {
            "devcontainer".to_string()
        } else {
            "vm".to_string()
        },
        snapshot_preference: Vec::new(),
        mount_path: req.cwd.clone().unwrap_or_else(|| "/tmp/workspace".to_string()),
        host: Some(req.vm_name.clone()),
        devcontainer_details: None,
        bound_clone: None,
    }
}

/// SC7: dispatch the `ExecuteAgent` pull-RPC into the just-enrolled
/// in-VM daemon. The presence registry retained the QUIC connection
/// after Hello/HelloAck; we open a fresh bidi stream on it, send the
/// request, and decode the response.
///
/// All error paths return a `VmSessionLaunchResponse` rather than
/// propagating an HTTP error, so the CLI sees a uniform 200-with-status
/// envelope and can surface the dispatch failure inline with the
/// agent's exit code.
async fn dispatch_execute_agent(
    state: &AppState,
    vm_id: &str,
    session_id: &str,
    storage_tenant_id: &str,
    route_tenant_id: &str,
    req: &VmSessionLaunchRequest,
    bootstrap_jti: &str,
) -> VmSessionLaunchResponse {
    // The route tenant's executor. Its connection and the tenant bound to it
    // are read under one lock; another organization's executor under the same
    // id is never dispatched to.
    let presence_scope = PresenceScope::for_request(state.config.deployment_mode, route_tenant_id);
    let (conn, dispatch_tenant) =
        match state.executor_presence.connection_in(vm_id, &presence_scope).await {
            Some(c) => c,
            None => {
                warn!(
                    vm_id = %vm_id,
                    "vm-sessions/launch: executor enrolled but no QUIC connection retained — \
                     cannot dispatch ExecuteAgent"
                );
                return VmSessionLaunchResponse {
                    session_deadline_unix: None,
                    session_id: session_id.to_string(),
                    executor_id: vm_id.to_string(),
                    status: "error".to_string(),
                    bootstrap_jti: bootstrap_jti.to_string(),
                    detail:
                        "executor enrolled but no QUIC connection retained on presence registry"
                            .to_string(),
                    exit_code: None,
                    stdout: None,
                    stderr: None,
                    output_files: Vec::new(),
                };
            }
        };

    // SC9: register the session in the executor-session router so subsequent
    // pull-RPC-backed REST endpoints (notably
    // `GET /api/v1/sessions/{id}/diff`) route the request over THIS QUIC
    // connection instead of falling back to the host's local AgentHarborFS state.
    // The route stays installed while the executor owns the live session. A
    // terminal response captures inspection state before lifecycle teardown
    // removes the route; an earlier disconnect instead surfaces the
    // `503 executor_unreachable` envelope via the presence check.
    let client: std::sync::Arc<dyn crate::executor_routing::ExecutorPullClient> =
        std::sync::Arc::new(crate::executor_routing::QuicPullClient::new(conn.clone()));
    if let Err(detail) = register_executor_session_routes(
        state,
        vm_id,
        session_id,
        storage_tenant_id,
        route_tenant_id,
        req,
        client,
    )
    .await
    {
        warn!(vm_id, session_id, error = %detail, "vm-sessions/launch: route registration failed");
        return VmSessionLaunchResponse {
            session_deadline_unix: None,
            session_id: session_id.to_string(),
            executor_id: vm_id.to_string(),
            status: "error".to_string(),
            bootstrap_jti: bootstrap_jti.to_string(),
            detail,
            exit_code: None,
            stdout: None,
            stderr: None,
            output_files: Vec::new(),
        };
    }

    let rpc_request = execute_agent_request_for_launch(req, session_id);

    debug!(
        vm_id = %vm_id,
        agent = %req.agent,
        "vm-sessions/launch: dispatching ExecuteAgent over QUIC"
    );

    // Executor-Enrollment.md §6.7.1: a reconnect inside the `reattach_window` is
    // a RESUME, not a loss. `execute_agent_with_reattach` sends `ExecuteAgent`
    // exactly once and, if the connection it went out on is superseded, fetches
    // the executor's buffered terminal result over the new one.
    let dispatch_outcome = execute_agent_with_reattach(
        state.executor_presence.clone(),
        vm_id,
        &presence_scope,
        session_id,
        &rpc_request,
        conn,
        dispatch_tenant,
    )
    .await;

    let (rpc_result, reattaches) = match dispatch_outcome {
        ExecuteAgentDispatchOutcome::Delivered { result, reattaches } => (result, reattaches),
        // The executor reached a TERMINAL presence state (see
        // [`wait_for_executor_gone`]) and — for a superseded connection — could
        // not be reattached to inside its `reattach_window` either. Only now is
        // the result genuinely unrecoverable: `ExecuteAgent` is unary and the
        // guest produces exit code, stdout, stderr and every
        // `--collect-output-file` payload in the single terminal `AgentExited`
        // frame (see `ah_cli::server::pull_rpc_dispatcher`), so with no frame and
        // no reachable buffer there is nothing left to return. What protects
        // delivered work is the `biased` ordering inside the guard, which hands
        // back a response that has already arrived rather than a simultaneously
        // ready presence verdict.
        ExecuteAgentDispatchOutcome::Gone { gone, reattach } => {
            warn!(
                vm_id = %vm_id,
                presence = gone.presence(),
                heartbeats_lapsed = gone.saw_heartbeat_lapse,
                reattach = reattach.as_ref().map(|failure| failure.detail.as_str()),
                reattach_attempts = reattach.as_ref().map_or(0, |failure| failure.attempts),
                "vm-sessions/launch: executor reached a terminal presence state while \
                 ExecuteAgent was in flight"
            );
            let mut detail = format!(
                "in-VM ExecuteAgent dispatch lost executor before completion: {} ({})",
                gone.presence(),
                gone.cause_hint()
            );
            if let Some(failure) = reattach.as_ref() {
                detail.push_str(&format!(
                    "; reattach attempt {} of {MAX_EXECUTE_AGENT_REATTACHES} did not recover the \
                     agent's result: {}",
                    failure.attempts, failure.detail
                ));
            }
            return VmSessionLaunchResponse {
                session_deadline_unix: None,
                session_id: session_id.to_string(),
                executor_id: vm_id.to_string(),
                status: "error".to_string(),
                bootstrap_jti: bootstrap_jti.to_string(),
                detail,
                exit_code: None,
                stdout: None,
                stderr: None,
                output_files: Vec::new(),
            };
        }
    };

    // Backward compatibility: an executor that predates reattach support cannot
    // decode `AwaitAgentResult`; its dispatcher logs the undecodable frame and
    // drops the stream, which surfaces here as a transport/decode error (or, on a
    // build that routes it to a default `LocalServices`, as a `not_implemented`
    // envelope). Either way the launch fails the way it failed BEFORE reattach
    // existed — never a hang, never a panic, and never a second agent run — and
    // this suffix tells the operator which of the two shapes they are looking at.
    let reattach_hint = |detail: String| -> String {
        if reattaches == 0 {
            return detail;
        }
        format!(
            "{detail} (this answer came from a post-reconnect buffered-result fetch after \
             {reattaches} reattach(es); an executor that predates reattach support cannot answer \
             it — the agent was NOT re-run)"
        )
    };

    if reattaches > 0 && matches!(rpc_result, Ok(PullRpcResponse::AgentExited(_))) {
        warn!(
            vm_id = %vm_id,
            session_id = %session_id,
            reattaches,
            "vm-sessions/launch: recovered the agent's result over a reconnect \
             (Executor-Enrollment.md §6.7.1 reattach); the agent was run exactly once"
        );
    }

    match rpc_result {
        Ok(PullRpcResponse::AgentExited(payload)) => VmSessionLaunchResponse {
            session_deadline_unix: None,
            session_id: session_id.to_string(),
            executor_id: vm_id.to_string(),
            status: "agent_exited".to_string(),
            bootstrap_jti: bootstrap_jti.to_string(),
            detail: String::new(),
            exit_code: Some(payload.exit_code),
            stdout: Some(payload.stdout),
            stderr: Some(payload.stderr),
            output_files: payload.output_files,
        },
        Ok(PullRpcResponse::Error(err)) => {
            warn!(
                vm_id = %vm_id,
                code = %err.code,
                message = %err.message,
                "vm-sessions/launch: ExecuteAgent dispatch returned RPC error"
            );
            VmSessionLaunchResponse {
                session_deadline_unix: None,
                session_id: session_id.to_string(),
                executor_id: vm_id.to_string(),
                status: "error".to_string(),
                bootstrap_jti: bootstrap_jti.to_string(),
                detail: reattach_hint(format!(
                    "in-VM ExecuteAgent dispatch failed: [{}] {}",
                    err.code, err.message
                )),
                exit_code: None,
                stdout: None,
                stderr: None,
                output_files: Vec::new(),
            }
        }
        Ok(other) => {
            warn!(
                vm_id = %vm_id,
                variant = ?std::mem::discriminant(&other),
                "vm-sessions/launch: ExecuteAgent dispatch returned unexpected response variant"
            );
            VmSessionLaunchResponse {
                session_deadline_unix: None,
                session_id: session_id.to_string(),
                executor_id: vm_id.to_string(),
                status: "error".to_string(),
                bootstrap_jti: bootstrap_jti.to_string(),
                detail: reattach_hint(
                    "in-VM ExecuteAgent dispatch returned an unexpected response variant"
                        .to_string(),
                ),
                exit_code: None,
                stdout: None,
                stderr: None,
                output_files: Vec::new(),
            }
        }
        Err(err) => {
            warn!(
                vm_id = %vm_id,
                error = %err,
                "vm-sessions/launch: ExecuteAgent transport / decode error"
            );
            VmSessionLaunchResponse {
                session_deadline_unix: None,
                session_id: session_id.to_string(),
                executor_id: vm_id.to_string(),
                status: "error".to_string(),
                bootstrap_jti: bootstrap_jti.to_string(),
                detail: reattach_hint(format!("in-VM ExecuteAgent transport error: {err}")),
                exit_code: None,
                stdout: None,
                stderr: None,
                output_files: Vec::new(),
            }
        }
    }
}

/// The ways an executor can stop being able to deliver an in-flight
/// `ExecuteAgent` response.
///
/// All of them are **terminal**: none can be walked back by a heartbeat
/// arriving late. `Lost` is deliberately absent — see
/// [`wait_for_executor_gone`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExecutorGoneReason {
    /// The presence FSM reached `Reaped`: the reattach window expired, the
    /// executor's sessions have already been rescheduled/failed per their
    /// `RestartPolicy`, and its SVIDs were revoked
    /// (`Executor-Enrollment.md §6.7.1`). Nothing this executor sends after
    /// that point can be honoured, and `transition()` never leaves `Reaped`.
    Reaped,
    /// The registry row itself disappeared. The access point removes it only
    /// after the executor's QUIC connection has been torn down
    /// (`ah_cli::agent::access_point::handle_executor_connection`), so the
    /// stream the response would have arrived on no longer exists.
    Forgotten,
    /// The executor is still (or again) present, but the registry no longer
    /// points at the QUIC connection this dispatch was sent on — it
    /// reconnected, or its binding was dropped.
    ///
    /// This one is load-bearing for the bound. An executor that is SIGKILLed
    /// never sends CONNECTION_CLOSE, so the connection it abandoned stays
    /// nominally open until `EXECUTOR_CONTROL_QUIC_IDLE_TIMEOUT` — six hours.
    /// If its supervisor then restarts it (the `ServiceActivator` path in
    /// `ExecutorPresenceRegistry::try_activation_before_reap` does exactly
    /// this), the fresh `Hello` re-registers the row as `Available` and the
    /// presence FSM would never reach `Reaped` again — leaving a wait with no
    /// bound short of those six hours. Fencing on connection identity closes
    /// that: a response can only arrive on the connection the request was sent
    /// on, so a different binding is proof it never will.
    Superseded,
}

impl ExecutorGoneReason {
    /// Machine-readable tag carried in the launch error `detail`. `"reaped"`
    /// and `"unknown"` keep their previous spellings; `"disconnected"` is new
    /// because the condition it names — a superseded connection — had no
    /// previous spelling. `"lost"` is deliberately no longer producible.
    fn as_str(self) -> &'static str {
        match self {
            Self::Reaped => "reaped",
            Self::Forgotten => "unknown",
            Self::Superseded => "disconnected",
        }
    }
}

/// A terminal verdict from [`wait_for_executor_gone`], plus the context an
/// operator needs to tell the failure shapes apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ExecutorGone {
    reason: ExecutorGoneReason,
    /// Whether the executor was observed `Degraded` or `Lost` at any point
    /// while the RPC was in flight. Distinguishes "heartbeats went quiet and
    /// never came back" from "the connection ended while the executor still
    /// looked healthy" (a guest reboot, a supervisor restart, a Goodbye).
    saw_heartbeat_lapse: bool,
}

impl ExecutorGone {
    fn presence(self) -> &'static str {
        self.reason.as_str()
    }

    /// Operator-facing explanation appended to the launch error `detail`.
    fn cause_hint(self) -> &'static str {
        match (self.reason, self.saw_heartbeat_lapse) {
            (ExecutorGoneReason::Reaped, _) => {
                "heartbeats lapsed past the reattach window and the executor's sessions were reaped"
            }
            (ExecutorGoneReason::Forgotten, true) => {
                "heartbeats lapsed and the executor's connection was then torn down"
            }
            (ExecutorGoneReason::Forgotten, false) => {
                "the executor's connection was torn down while it still looked healthy"
            }
            (ExecutorGoneReason::Superseded, _) => {
                "the executor reconnected on a new QUIC connection, so the connection this \
                 dispatch was sent on can no longer deliver a response"
            }
        }
    }
}

enum ExecuteAgentRpcGuardOutcome {
    Rpc(Result<PullRpcResponse, CodecError>),
    ExecutorGone(ExecutorGone),
}

/// Supervise an in-flight `ExecuteAgent` pull-RPC against the executor's
/// presence FSM.
///
/// The `biased;` is load-bearing, not a style choice. `tokio::select!`
/// normally polls its arms in a random order, so when the RPC response and a
/// terminal presence verdict become ready in the same poll the un-biased
/// version would discard a fully-delivered agent run — exit code, stdout,
/// stderr and every `--collect-output-file` payload — roughly half the time.
/// Polling `rpc` first makes "a result that has already arrived always wins"
/// a property of the code rather than a coin flip.
async fn execute_agent_rpc_with_presence_guard<RpcFuture, PresenceFuture>(
    rpc: RpcFuture,
    executor_gone: PresenceFuture,
) -> ExecuteAgentRpcGuardOutcome
where
    RpcFuture: Future<Output = Result<PullRpcResponse, CodecError>>,
    PresenceFuture: Future<Output = ExecutorGone>,
{
    tokio::pin!(rpc);
    tokio::pin!(executor_gone);
    tokio::select! {
        biased;
        result = &mut rpc => ExecuteAgentRpcGuardOutcome::Rpc(result),
        gone = &mut executor_gone => ExecuteAgentRpcGuardOutcome::ExecutorGone(gone),
    }
}

/// How many times one launch may follow its executor onto a fresh QUIC
/// connection before giving up.
///
/// Reattach must not become an unbounded retry loop: each attempt can wait up to
/// one `reattach_window` for a connection to be rebound, so the worst-case extra
/// wall-clock a launch can spend on reattaching is
/// `MAX_EXECUTE_AGENT_REATTACHES * reattach_window` (360 s with the production
/// 120 s window). Three is chosen to cover the realistic shapes — one supervisor
/// restart, or a flapping link that reconnects twice — without turning a guest
/// stuck in a crash/restart cycle into a launch that never returns.
const MAX_EXECUTE_AGENT_REATTACHES: usize = 3;

/// Why a reattach did not recover the agent's result. Carried alongside the
/// presence verdict so the operator-facing `detail` can say *both* what ended the
/// dispatch and what the recovery attempt found.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ReattachFailure {
    /// How many reattach attempts this launch made (1-based).
    attempts: usize,
    detail: String,
}

/// The result of dispatching `ExecuteAgent`, including any reattach attempts.
enum ExecuteAgentDispatchOutcome {
    /// A response (or a transport/decode error) came back from the executor.
    Delivered {
        result: Result<PullRpcResponse, CodecError>,
        /// How many reattaches preceded this answer. Non-zero means the answer
        /// came from a post-reconnect buffered-result fetch, which is worth
        /// saying out loud when that fetch failed: an executor predating
        /// reattach support cannot decode the fetch verb and drops the stream.
        reattaches: usize,
    },
    /// The executor is gone for good, and reattach — where it applied — did not
    /// recover the buffered result either.
    Gone {
        gone: ExecutorGone,
        reattach: Option<ReattachFailure>,
    },
}

/// Outcome of waiting for a superseded executor to rebind a usable connection.
enum ReattachAttempt {
    /// The same logical executor is back on this connection.
    Reattached(quinn::Connection),
    /// No reattach is possible (or the rebound connection is not the same
    /// logical executor). Carries an operator-facing reason.
    Refused(String),
}

/// Dispatch `ExecuteAgent` and, across a mid-run reconnect, collect the
/// executor's **buffered** terminal result instead of discarding the agent's work.
///
/// ## What the spec asks for
///
/// `Executor-Enrollment.md` §6.7.1 says a `Lost` executor's row and session graph
/// are kept for the `reattach_window`, and that when it reconnects inside that
/// window "the server re-emits any RPC-in-flight responses it buffered". For
/// `ExecuteAgent` the buffer has to live on the **executor**: the RPC is unary
/// and the guest emits exit code, stdout, stderr and every
/// `--collect-output-file` payload in one terminal frame, so until that frame
/// arrives the server holds nothing it could re-emit. The executor side is
/// `ah_cli::server::agent_result_retention`.
///
/// ## Why the second request is a different verb
///
/// `ExecuteAgent` is sent **exactly once per launch**. A reattach sends
/// [`PullRpcRequest::AwaitAgentResult`], which can only return an
/// already-started run's result. This makes at-most-once execution structural:
/// there is no path — not a bug, not an older guest, not a duplicated
/// reattach — on which the server asks for a second agent run. Re-sending
/// `ExecuteAgent` would have exactly that failure mode against any executor
/// whose de-duplication we could not verify first.
///
/// ## Identity boundary
///
/// A buffered agent result is confidential: it contains the agent's output and
/// the files it was told to collect. The fetch is therefore only issued on a
/// connection that is still bound to *this* `executor_id` (the access point binds
/// that key to the SPIFFE `vm_id` in the verified peer SVID, so it cannot be
/// claimed by another executor) **and** carries the same authorized tenant the
/// dispatch was made under. A rebound connection whose tenant differs is a
/// different logical executor — a re-issued or stolen SVID, or the
/// duplicate-identity case of §6.7.1 — and is refused without the fetch ever
/// being sent.
///
/// ## Bounds
///
/// The three termination bounds of [`wait_for_executor_gone`] still hold on every
/// attempt, unchanged. What changes is that a superseded connection no longer
/// ends the launch on the *first* reconnect: it ends it only after the reattach
/// window has genuinely expired, the executor was reaped or forgotten, the
/// rebound connection is not the same logical executor, or
/// [`MAX_EXECUTE_AGENT_REATTACHES`] attempts have been made.
async fn execute_agent_with_reattach(
    registry: std::sync::Arc<crate::executor_presence::ExecutorPresenceRegistry>,
    executor_id: &str,
    scope: &PresenceScope,
    session_id: &str,
    execute_request: &PullRpcRequest,
    initial_conn: quinn::Connection,
    dispatch_tenant: Option<String>,
) -> ExecuteAgentDispatchOutcome {
    let fetch_request = PullRpcRequest::AwaitAgentResult {
        session_id: session_id.to_string(),
    };
    let mut conn = initial_conn;
    let mut request: &PullRpcRequest = execute_request;
    let mut attempts = 0usize;
    loop {
        let outcome = execute_agent_rpc_with_presence_guard(
            ah_executor_control_proto::unary_call(&conn, request),
            wait_for_executor_gone(
                registry.clone(),
                executor_id.to_string(),
                scope.clone(),
                Some(conn.stable_id()),
            ),
        )
        .await;
        let gone = match outcome {
            ExecuteAgentRpcGuardOutcome::Rpc(result) => {
                return ExecuteAgentDispatchOutcome::Delivered {
                    result,
                    reattaches: attempts,
                };
            }
            ExecuteAgentRpcGuardOutcome::ExecutorGone(gone) => gone,
        };
        // `Reaped` and `Forgotten` are not reattachable: the reattach window has
        // already expired (sessions rescheduled, SVIDs revoked) or the row is
        // gone entirely.
        if gone.reason != ExecutorGoneReason::Superseded {
            return ExecuteAgentDispatchOutcome::Gone {
                gone,
                reattach: None,
            };
        }
        if attempts >= MAX_EXECUTE_AGENT_REATTACHES {
            return ExecuteAgentDispatchOutcome::Gone {
                gone,
                reattach: Some(ReattachFailure {
                    attempts,
                    detail: format!(
                        "the executor reconnected more than {MAX_EXECUTE_AGENT_REATTACHES} times \
                         during one ExecuteAgent; refusing to follow it further"
                    ),
                }),
            };
        }
        attempts += 1;
        warn!(
            executor_id = %executor_id,
            session_id = %session_id,
            attempt = attempts,
            "vm-sessions/launch: ExecuteAgent's connection was superseded; attempting to reattach \
             and collect the executor's buffered result (Executor-Enrollment.md §6.7.1)"
        );
        match await_reattached_connection(
            &registry,
            executor_id,
            scope,
            conn.stable_id(),
            &dispatch_tenant,
        )
        .await
        {
            ReattachAttempt::Reattached(next) => {
                debug!(
                    executor_id = %executor_id,
                    session_id = %session_id,
                    attempt = attempts,
                    "vm-sessions/launch: reattached to the executor; fetching the buffered \
                     ExecuteAgent result (the agent is NOT re-run)"
                );
                conn = next;
                request = &fetch_request;
            }
            ReattachAttempt::Refused(detail) => {
                return ExecuteAgentDispatchOutcome::Gone {
                    gone,
                    reattach: Some(ReattachFailure { attempts, detail }),
                };
            }
        }
    }
}

/// Wait — for at most one `reattach_window` — for `executor_id` to rebind a
/// connection that is (a) not the dead one and (b) still the same logical
/// executor.
///
/// Termination is bounded three ways, mirroring [`wait_for_executor_gone`]: the
/// window deadline, the presence FSM reaching `Reaped`, and the presence row
/// disappearing. It drives `tick_all` itself so the bound holds even where the
/// daemon's periodic tick task is not running.
async fn await_reattached_connection(
    registry: &std::sync::Arc<crate::executor_presence::ExecutorPresenceRegistry>,
    executor_id: &str,
    scope: &PresenceScope,
    superseded_connection_id: usize,
    dispatch_tenant: &Option<String>,
) -> ReattachAttempt {
    let window = registry.cfg().reattach_window;
    let poll = execute_agent_presence_poll_interval(registry.cfg());
    let deadline = Instant::now() + window;
    loop {
        registry.tick_all(Instant::now()).await;
        match registry.snapshot_in(executor_id, scope).await.map(|row| row.state.presence) {
            // A MISSING row is the normal shape of a reconnect here, not a
            // refusal. §6.7.1 asks the server to keep the row for the
            // `reattach_window`, but the access point's disconnect epilogue
            // (`ah_cli::agent::access_point::handle_executor_connection`) drops
            // the binding and then the row outright, and the reconnecting daemon
            // re-registers both on its next `Hello`. Refusing on the gap between
            // those two moments would make reattach impossible on exactly the
            // path it exists for. The deadline below still bounds the wait.
            None => {}
            Some(ExecutorPresence::Reaped) => {
                return ReattachAttempt::Refused(
                    "the executor was reaped before it reattached, so its sessions have already \
                     been resolved per their RestartPolicy and its SVIDs revoked"
                        .to_string(),
                );
            }
            Some(
                ExecutorPresence::Available | ExecutorPresence::Degraded | ExecutorPresence::Lost,
            ) => {}
        }
        // Read the connection and its authorized tenant together: taking them
        // from two separate locks would let a reconnect land in between and have
        // us validate one connection's tenant while using another's. The scope
        // is the dispatch's own organization, so another organization's
        // executor connected under the same id is never a candidate at all.
        if let Some((candidate, tenant)) = registry.connection_in(executor_id, scope).await {
            if candidate.stable_id() != superseded_connection_id
                && candidate.close_reason().is_none()
            {
                if &tenant != dispatch_tenant {
                    // SECURITY: a rebound connection under a different
                    // authorized tenant is a different logical executor (a
                    // re-issued or stolen SVID, or the duplicate-identity case of
                    // §6.7.1). It must not be handed another executor's buffered
                    // agent output, so the fetch is never sent.
                    warn!(
                        executor_id = %executor_id,
                        dispatch_tenant = ?dispatch_tenant,
                        reattach_tenant = ?tenant,
                        "vm-sessions/launch: refusing to collect a buffered ExecuteAgent result \
                         over a reconnect whose authorized tenant differs from the dispatch's"
                    );
                    // The detail reaches the launching caller's response, so it
                    // names no tenant: the tenants are in the log line above.
                    return ReattachAttempt::Refused(
                        "the reconnecting executor's authorized tenant is not the one this \
                         ExecuteAgent was dispatched under, so it is not the same logical \
                         executor and must not receive the buffered result"
                            .to_string(),
                    );
                }
                return ReattachAttempt::Reattached(candidate);
            }
        }
        if Instant::now() >= deadline {
            // Say so when the id is connected only under another organization:
            // that connection is a different logical executor, which is why it
            // was never used. The detail reaches the launching caller's
            // response, so it names no other organization (not even that one
            // exists by id): the organizations go to the operator log only.
            let connected = registry.connection_orgs(executor_id).await;
            if connected.iter().any(|org| org != dispatch_tenant) {
                warn!(
                    executor_id = %executor_id,
                    dispatch_tenant = ?dispatch_tenant,
                    connected_tenants = ?connected,
                    "vm-sessions/launch: no connection of the dispatch's own tenant was rebound \
                     within the reattach window; the executor id is connected only under another \
                     authorized tenant"
                );
                return ReattachAttempt::Refused(format!(
                    "no connection of the same logical executor was rebound within the {window:?} \
                     reattach window; a connection under another authorized tenant is a \
                     different executor and must not receive the buffered result"
                ));
            }
            return ReattachAttempt::Refused(format!(
                "no usable connection was rebound within the {window:?} reattach window"
            ));
        }
        tokio::time::sleep(poll).await;
    }
}

/// Resolve once the executor can no longer deliver the in-flight
/// `ExecuteAgent` response, and **only** then.
///
/// ## Why `Lost` is not a reason to abandon the RPC
///
/// `Executor-Enrollment.md §6.7.1` defines `Lost` as "the server stops
/// trusting the executor's 'alive' claim but keeps the executor row and its
/// session graph in memory for the `reattach_window`", and says in the same
/// paragraph that when the executor comes back inside that window "the server
/// re-emits any RPC-in-flight responses it buffered". `Lost` is a statement
/// about the freshness of a heartbeat, not about the liveness of the QUIC
/// connection the response rides on — so treating it as fatal contradicts the
/// state machine it reads from.
///
/// It is also empirically wrong. The executor heartbeat is a 5 s timer in the
/// guest (`ah_cli::server::enrollment_pool`, `HeartbeatPolicy::production`)
/// and `PresenceConfig::production` declares `Lost` after 30 s of silence, so
/// a guest whose tokio worker is starved for half a minute — exactly what a
/// parallel `cargo build` under host CPU oversubscription does — is declared
/// `Lost` while its agent is healthy and working. Aborting there threw away
/// arbitrarily long, completed agent runs.
///
/// Meanwhile the transport under this RPC was configured *specifically* to
/// tolerate that silence:
/// `ah_executor_control_proto::EXECUTOR_CONTROL_QUIC_IDLE_TIMEOUT` is 6 h with
/// a 15 s keepalive, because "cold VM devshell builds can legitimately run for
/// many minutes without sending QUIC application frames". A 30 s presence
/// watchdog on top of a 6 h transport policy is not a safety net, it is a
/// regression of that policy.
///
/// ## What still bounds the wait
///
/// Termination is bounded from three independent directions, so no hang is
/// introduced:
///
/// 1. **The RPC's own future.** A connection that closes — cleanly (CONNECTION_CLOSE
///    on guest shutdown/Goodbye) or by transport timeout — fails the
///    `read_message` inside `unary_call` with `CodecError::Io`, which this
///    guard returns unchanged.
/// 2. **This future.** With no heartbeats the FSM walks
///    `Available → Degraded → Lost → Reaped`, i.e. `lost_after` +
///    `reattach_window` (30 s + 120 s in production) after the last heartbeat
///    — plus, where a `ServiceActivator` is installed, at most one further
///    `reattach_window` spent inside
///    `ExecutorPresenceRegistry::try_activation_before_reap`, for a 270 s
///    production worst case. The access point's disconnect epilogue removes
///    the row outright on a tear-down, which lands here sooner as
///    [`ExecutorGoneReason::Forgotten`]. The loop drives `tick_all` itself
///    rather than relying on the daemon's tick task, so the bound holds even
///    where that task is not running.
///
/// 3. **Connection identity.** `dispatched_connection_id` is the
///    `stable_id()` of the `quinn::Connection` the request went out on. If the
///    registry stops pointing at it — a reconnect, or an unbound connection —
///    no response can arrive on it any more, so the wait ends
///    ([`ExecutorGoneReason::Superseded`]). Pass `None` only where there is no
///    registry-bound connection to fence on.
///
/// Note the ordering that matters: the transport alone would let an
/// ungracefully-killed guest hang the request for 6 h, so this watchdog is NOT
/// redundant — it is what makes the bound minutes instead of hours. What it
/// must not do is fire on a state the spec calls recoverable.
async fn wait_for_executor_gone(
    registry: std::sync::Arc<crate::executor_presence::ExecutorPresenceRegistry>,
    executor_id: String,
    scope: PresenceScope,
    dispatched_connection_id: Option<usize>,
) -> ExecutorGone {
    let poll = execute_agent_presence_poll_interval(registry.cfg());
    let mut saw_heartbeat_lapse = false;
    let mut logged_lapse = false;
    loop {
        registry.tick_all(Instant::now()).await;
        // Read the row BEFORE the connection binding. The two live under
        // separate locks, and the access point's disconnect epilogue
        // (`handle_executor_connection`) drops the binding and then the row.
        // Read the other way round, an epilogue landing between the reads
        // shows the old binding beside a missing row, and a dropped binding --
        // `Superseded`, which reattach recovers from -- is reported as
        // `Forgotten`, which ends the launch and discards the agent's result.
        // In this order a missing row was removed before the binding read, so
        // that read already sees the binding gone (or a newer one).
        let presence =
            registry.snapshot_in(&executor_id, &scope).await.map(|row| row.state.presence);
        if let Some(dispatched) = dispatched_connection_id {
            let bound = registry
                .connection_in(&executor_id, &scope)
                .await
                .map(|(conn, _)| conn.stable_id());
            if bound != Some(dispatched) {
                return ExecutorGone {
                    reason: ExecutorGoneReason::Superseded,
                    saw_heartbeat_lapse,
                };
            }
        }
        let reason = match presence {
            Some(ExecutorPresence::Available) => None,
            Some(presence @ (ExecutorPresence::Degraded | ExecutorPresence::Lost)) => {
                saw_heartbeat_lapse = true;
                // Advisory, once per dispatch: the operator should be able to
                // see that heartbeats flatlined under a long agent run without
                // that observation costing them the run.
                if matches!(presence, ExecutorPresence::Lost) && !logged_lapse {
                    logged_lapse = true;
                    warn!(
                        executor_id = %executor_id,
                        presence = presence.as_str(),
                        "executor heartbeats lapsed while ExecuteAgent was in flight; \
                         continuing to await the agent's result (the QUIC connection, not the \
                         heartbeat, decides whether the response can still arrive)"
                    );
                }
                None
            }
            Some(ExecutorPresence::Reaped) => Some(ExecutorGoneReason::Reaped),
            None => Some(ExecutorGoneReason::Forgotten),
        };
        if let Some(reason) = reason {
            return ExecutorGone {
                reason,
                saw_heartbeat_lapse,
            };
        }
        tokio::time::sleep(poll).await;
    }
}

fn execute_agent_presence_poll_interval(
    cfg: &crate::executor_presence::PresenceConfig,
) -> Duration {
    let degraded_quarter_ms = (cfg.degraded_after.as_millis() / 4).max(1);
    Duration::from_millis(degraded_quarter_ms.clamp(50, 500) as u64)
}

fn execute_agent_request_for_launch(
    req: &VmSessionLaunchRequest,
    session_id: &str,
) -> PullRpcRequest {
    PullRpcRequest::ExecuteAgent {
        session_id: Some(session_id.to_string()),
        agent: req.agent.clone(),
        prompt: req.prompt.clone(),
        cwd: req.cwd.clone(),
        model: req.model.clone(),
        acp_agent_cmd: req.acp_agent_cmd.clone(),
        non_interactive: true,
        fs_snapshots: req.fs_snapshots.clone(),
        credential_files: req.credential_files.clone(),
        credential_env: req.credential_env.clone(),
        // A VM session launch is a direct QUIC call to the just-enrolled
        // executor, never a durable command: nothing stores its request, so
        // its scoped credentials ride the TLS stream itself.
        credential_reference: None,
        credential_projection: None,
        output_files: req.output_files.clone(),
        prompt_snapshot: None,
        session_deadline_unix: None,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum AwaitEnrollmentError {
    Timeout(String),
    Cancelled(String),
}

struct EnrollmentCancellationWatch<'a> {
    state: &'a AppState,
    session_id: &'a str,
}

impl EnrollmentCancellationWatch<'_> {
    async fn is_cancelled(&self) -> bool {
        !self.state.active_vm_session_launches.lock().await.contains_key(self.session_id)
    }
}

/// Poll the registry for `vm_id` until it appears as `Available`
/// (or `Degraded`), `timeout` elapses, or the active launch spec is
/// concurrently removed by stop/delete.
async fn await_enrollment(
    registry: &crate::executor_presence::ExecutorPresenceRegistry,
    vm_id: &str,
    scope: &PresenceScope,
    timeout: Option<Duration>,
    cancellation: Option<EnrollmentCancellationWatch<'_>>,
) -> Result<(), AwaitEnrollmentError> {
    let deadline = timeout.map(|duration| Instant::now() + duration);
    loop {
        if let Some(watch) = cancellation.as_ref() {
            if watch.is_cancelled().await {
                return Err(AwaitEnrollmentError::Cancelled(format!(
                    "VM session '{}' was cancelled while awaiting executor enrollment -- vm_id='{}'",
                    watch.session_id, vm_id,
                )));
            }
        }
        if let Some(record) = registry.snapshot_in(vm_id, scope).await {
            match record.state.presence {
                ExecutorPresence::Available | ExecutorPresence::Degraded => return Ok(()),
                ExecutorPresence::Lost | ExecutorPresence::Reaped => {
                    // Still pending — a fresh enrollment may overwrite.
                }
            }
        }
        if let Some(deadline) = deadline {
            if Instant::now() < deadline {
                tokio::time::sleep(ENROLLMENT_POLL_INTERVAL).await;
                continue;
            }
            let timeout = timeout.expect("deadline exists only when timeout exists");
            return Err(AwaitEnrollmentError::Timeout(format!(
                "VM did not enroll within timeout ({:?}) — vm_id='{}'",
                timeout, vm_id,
            )));
        }
        tokio::time::sleep(ENROLLMENT_POLL_INTERVAL).await;
    }
}

fn enrollment_timeout_for_request(
    req: &VmSessionLaunchRequest,
    bootstrap_exp_unix: i64,
) -> Option<Duration> {
    enrollment_timeout_for_request_at(req, bootstrap_exp_unix, Utc::now().timestamp())
}

fn enrollment_timeout_for_request_at(
    req: &VmSessionLaunchRequest,
    bootstrap_exp_unix: i64,
    now_unix: i64,
) -> Option<Duration> {
    let token_remaining_secs = bootstrap_exp_unix.saturating_sub(now_unix).max(0) as u64;
    let token_lifetime = Duration::from_secs(token_remaining_secs);
    let explicit = req.enrollment_timeout_ms.map(Duration::from_millis);
    Some(explicit.map_or(token_lifetime, |requested| requested.min(token_lifetime)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::executor_routing::ExecutorSessionRouter as _;
    use crate::models::DatabaseSessionStore;
    use ah_local_db::{CreateTaskParams, models::SessionStore as DbSessionStore};
    use std::fs;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn create_test_log(test_name: &str) -> std::path::PathBuf {
        let dir = std::env::current_dir()
            .unwrap_or_else(|_| std::path::PathBuf::from("."))
            .join("target")
            .join("test-logs")
            .join("ah-rest-vm-sessions");
        fs::create_dir_all(&dir).expect("create vm_sessions test log dir");
        let path = dir.join(format!("{}-{}.log", test_name, uuid::Uuid::new_v4()));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&path).expect("create private vm_sessions test log");
        use std::io::Write as _;
        writeln!(file, "test={test_name}").expect("write vm_sessions test log");
        path
    }

    struct FailureLog(std::path::PathBuf);

    impl Drop for FailureLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                use std::io::Write as _;

                let size = fs::metadata(&self.0).map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.0.display()
                );
            }
        }
    }

    fn append_test_log(path: &std::path::Path, message: &str) {
        use std::io::Write as _;

        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(path)
            .expect("open vm_sessions test log");
        writeln!(file, "{message}").expect("append vm_sessions test log");
    }

    struct RouteCleanupStubClient;

    #[async_trait::async_trait]
    impl crate::executor_routing::ExecutorPullClient for RouteCleanupStubClient {
        async fn call(
            &self,
            _request: PullRpcRequest,
        ) -> Result<PullRpcResponse, crate::executor_routing::PullClientError> {
            Err(crate::executor_routing::PullClientError::Transport(
                "route cleanup test client should not be called".to_string(),
            ))
        }
    }

    struct InspectionCaptureStubClient {
        session_id: String,
    }

    struct HangingInspectionClient;

    struct PausingInspectionClient {
        inner: InspectionCaptureStubClient,
        reached_diff: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
        release_diff: tokio::sync::Notify,
    }

    struct FailOnceTeardownLauncher {
        teardown_calls: AtomicUsize,
    }

    #[async_trait::async_trait]
    impl crate::executor_routing::ExecutorPullClient for HangingInspectionClient {
        async fn call(
            &self,
            _request: PullRpcRequest,
        ) -> Result<PullRpcResponse, crate::executor_routing::PullClientError> {
            std::future::pending().await
        }
    }

    #[async_trait::async_trait]
    impl crate::executor_routing::ExecutorPullClient for PausingInspectionClient {
        async fn call(
            &self,
            request: PullRpcRequest,
        ) -> Result<PullRpcResponse, crate::executor_routing::PullClientError> {
            if matches!(&request, PullRpcRequest::GetSessionDiff { .. }) {
                if let Some(sender) = self.reached_diff.lock().expect("diff barrier mutex").take() {
                    let _ = sender.send(());
                }
                self.release_diff.notified().await;
            }
            self.inner.call(request).await
        }
    }

    #[async_trait::async_trait]
    impl crate::vm_session_launcher::VmSessionLauncher for FailOnceTeardownLauncher {
        async fn launch(&self, _spec: &VmLaunchSpec) -> Result<(), String> {
            Ok(())
        }

        async fn teardown(&self, _spec: &VmLaunchSpec) -> Result<(), String> {
            let attempt = self.teardown_calls.fetch_add(1, Ordering::SeqCst);
            if attempt == 0 {
                Err("injected provider teardown failure".to_string())
            } else {
                Ok(())
            }
        }
    }

    #[async_trait::async_trait]
    impl crate::executor_routing::ExecutorPullClient for InspectionCaptureStubClient {
        async fn call(
            &self,
            request: PullRpcRequest,
        ) -> Result<PullRpcResponse, crate::executor_routing::PullClientError> {
            use ah_executor_control_proto::{
                SessionDiffPathPayload, SessionDiffPayload, SessionFilePayload,
            };
            use base64::{Engine as _, engine::general_purpose::STANDARD as B64};

            let file_diff = "diff --git a/src/lib.rs b/src/lib.rs\n-old\n+new\n";
            match request {
                PullRpcRequest::GetSessionDiff { session_id } => {
                    assert_eq!(session_id, self.session_id);
                    Ok(PullRpcResponse::SessionDiff(SessionDiffPayload {
                        session_id,
                        from_snapshot_id: "stop-before".to_string(),
                        to_snapshot_id: "stop-after".to_string(),
                        diff: file_diff.to_string(),
                        stat: " src/lib.rs | 2 +-".to_string(),
                        files_changed: 1,
                        lines_added: 1,
                        lines_removed: 1,
                        files: vec![serde_json::json!({
                            "path": "src/lib.rs",
                            "status": "modified",
                            "linesAdded": 1,
                            "linesRemoved": 1,
                            "binary": false
                        })],
                    }))
                }
                PullRpcRequest::GetSessionDiffPath { session_id, path } => {
                    assert_eq!(session_id, self.session_id);
                    assert_eq!(path, "src/lib.rs");
                    Ok(PullRpcResponse::SessionDiffPath(SessionDiffPathPayload {
                        session_id,
                        path,
                        diff: file_diff.to_string(),
                    }))
                }
                PullRpcRequest::ReadSessionFile { session_id, path } => {
                    assert_eq!(session_id, self.session_id);
                    assert_eq!(path, "src/lib.rs");
                    Ok(PullRpcResponse::SessionFile(SessionFilePayload {
                        session_id,
                        path,
                        snapshot_id: "stop-after".to_string(),
                        content_type: "text/plain".to_string(),
                        size_bytes: 4,
                        bytes_b64: B64.encode(b"new\n"),
                    }))
                }
                _ => unreachable!("inspection fixture received unrelated pull RPC"),
            }
        }
    }

    // =====================================================================
    // ExecuteAgent presence-guard regression suite
    //
    // The bug these pin down: the launch handler used to race the in-flight
    // `ExecuteAgent` RPC against the presence FSM and abandon the RPC as soon
    // as the executor went `Lost` — 30 s of heartbeat silence in production.
    // A guest whose tokio worker is starved by a parallel compile hits that
    // in seconds, and the abandoned response took the agent's exit code,
    // stdout, stderr and every `--collect-output-file` payload with it.
    // =====================================================================

    /// `PresenceConfig::tight_for_tests` reaps 500 ms after entering `Lost`,
    /// which is *shorter* than its own 600 ms `lost_after`. That is fine for
    /// the reap test below, but it leaves no room for a test that wants to
    /// sit in `Lost` and observe that nothing happens — so widen just the
    /// reattach window and keep the fast Degraded/Lost thresholds.
    fn tight_presence_config_with_room_to_dwell_in_lost() -> crate::executor_presence::PresenceConfig
    {
        crate::executor_presence::PresenceConfig {
            reattach_window: Duration::from_secs(60),
            ..crate::executor_presence::PresenceConfig::tight_for_tests()
        }
    }

    /// Thresholds far beyond any test's runtime, so the presence side of the
    /// guard provably cannot be what ends the wait.
    fn presence_config_that_cannot_fire() -> crate::executor_presence::PresenceConfig {
        crate::executor_presence::PresenceConfig {
            degraded_after: Duration::from_secs(3_600),
            lost_after: Duration::from_secs(7_200),
            reattach_window: Duration::from_secs(7_200),
        }
    }

    fn agent_exited_fixture() -> ah_executor_control_proto::AgentExitPayload {
        ah_executor_control_proto::AgentExitPayload {
            exit_code: 0,
            stdout: "review complete: 1 vulnerability fixed\n".to_string(),
            stderr: "warning: 1 unused import\n".to_string(),
            output_files: vec![ah_executor_control_proto::AgentOutputFile {
                path: "target/ah-review/report.json".to_string(),
                content_base64: "eyJmaW5kaW5ncyI6MX0=".to_string(),
                error: None,
            }],
        }
    }

    /// A healthy executor whose heartbeats stop for longer than `lost_after`
    /// while `ExecuteAgent` is still running must keep its result.
    ///
    /// This is the exact production failure: nine review VMs on one host, each
    /// running a Rust compile, three of them starved past the 30 s `lost_after`
    /// and answered with `in-VM ExecuteAgent dispatch lost executor before
    /// completion: lost` — discarding confirmed, finished security work.
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn execute_agent_survives_heartbeat_lapse_past_lost_threshold() {
        let log = create_test_log("execute-agent-survives-heartbeat-lapse-past-lost-threshold");
        let registry = Arc::new(crate::executor_presence::ExecutorPresenceRegistry::new(
            tight_presence_config_with_room_to_dwell_in_lost(),
        ));
        registry.register("executor-busy", "vm-busy", Instant::now()).await;

        let payload = agent_exited_fixture();
        let expected = payload.clone();
        let rpc_registry = registry.clone();
        // The "agent": it does not finish until the presence FSM has already
        // declared the executor `Lost`, then keeps working a little longer so
        // a guard that fires on `Lost` has every chance to win the race.
        let rpc = async move {
            loop {
                let presence =
                    rpc_registry.snapshot("executor-busy").await.map(|row| row.state.presence);
                if matches!(presence, Some(ExecutorPresence::Lost)) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
            Ok(PullRpcResponse::AgentExited(payload))
        };

        let outcome = tokio::time::timeout(
            Duration::from_secs(20),
            execute_agent_rpc_with_presence_guard(
                rpc,
                wait_for_executor_gone(
                    registry.clone(),
                    "executor-busy".to_string(),
                    PresenceScope::Unscoped,
                    None,
                ),
            ),
        )
        .await
        .unwrap_or_else(|_| {
            panic!(
                "ExecuteAgent guard never resolved for a heartbeat-starved executor; log={}",
                log.display()
            )
        });

        // The executor really did pass through `Lost` — otherwise this test
        // would pass for the wrong reason.
        let presence = registry.snapshot("executor-busy").await.map(|row| row.state.presence);
        assert!(
            matches!(
                presence,
                Some(ExecutorPresence::Lost | ExecutorPresence::Degraded)
            ),
            "fixture must actually starve the executor's heartbeats, saw {presence:?}; log={}",
            log.display()
        );

        match outcome {
            ExecuteAgentRpcGuardOutcome::Rpc(Ok(PullRpcResponse::AgentExited(got))) => {
                assert_eq!(
                    got,
                    expected,
                    "the agent's exit code, streams and collected output files must survive a \
                     heartbeat lapse; log={}",
                    log.display()
                );
            }
            ExecuteAgentRpcGuardOutcome::ExecutorGone(gone) => panic!(
                "guard abandoned a healthy in-flight ExecuteAgent on presence '{}' ({}); log={}",
                gone.presence(),
                gone.cause_hint(),
                log.display()
            ),
            other => panic!(
                "unexpected guard outcome variant {:?}; log={}",
                std::mem::discriminant(&other),
                log.display()
            ),
        }
    }

    /// A result that has already arrived is never traded for a simultaneously
    /// ready presence verdict. Without `biased;` in the guard's `select!`,
    /// tokio picks an arm at random, so this fails with probability
    /// `1 - 2^-ROUNDS`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn execute_agent_guard_prefers_a_delivered_result_over_terminal_presence() {
        let log = create_test_log(
            "execute-agent-guard-prefers-a-delivered-result-over-terminal-presence",
        );
        const ROUNDS: usize = 64;
        let expected = agent_exited_fixture();

        for round in 0..ROUNDS {
            let payload = expected.clone();
            let outcome = execute_agent_rpc_with_presence_guard(
                std::future::ready(Ok(PullRpcResponse::AgentExited(payload))),
                std::future::ready(ExecutorGone {
                    reason: ExecutorGoneReason::Reaped,
                    saw_heartbeat_lapse: true,
                }),
            )
            .await;

            match outcome {
                ExecuteAgentRpcGuardOutcome::Rpc(Ok(PullRpcResponse::AgentExited(got))) => {
                    assert_eq!(got, expected, "round {round}; log={}", log.display());
                }
                _ => panic!(
                    "round {round}: guard discarded an already-delivered agent result in favour \
                     of a presence verdict; log={}",
                    log.display()
                ),
            }
        }
    }

    /// The new threshold semantics, pinned: the guard tolerates `Degraded` and
    /// `Lost` and only gives up at `Reaped` — the state where
    /// `Executor-Enrollment.md §6.7.1` has already rescheduled the executor's
    /// sessions and revoked its SVIDs, and which `transition()` never leaves.
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn execute_agent_guard_terminates_only_at_reaped_not_at_lost() {
        let log = create_test_log("execute-agent-guard-terminates-only-at-reaped-not-at-lost");
        let cfg = crate::executor_presence::PresenceConfig::tight_for_tests();
        let registry = Arc::new(crate::executor_presence::ExecutorPresenceRegistry::new(cfg));
        registry.register("executor-gone", "vm-gone", Instant::now()).await;

        let started = std::time::Instant::now();
        let outcome = tokio::time::timeout(
            Duration::from_secs(20),
            execute_agent_rpc_with_presence_guard(
                std::future::pending::<Result<PullRpcResponse, CodecError>>(),
                wait_for_executor_gone(
                    registry,
                    "executor-gone".to_string(),
                    PresenceScope::Unscoped,
                    None,
                ),
            ),
        )
        .await
        .unwrap_or_else(|_| {
            panic!(
                "guard did not terminate a hung RPC against a reaped executor; log={}",
                log.display()
            )
        });
        let elapsed = started.elapsed();

        let ExecuteAgentRpcGuardOutcome::ExecutorGone(gone) = outcome else {
            panic!(
                "a reaped executor must end the dispatch; log={}",
                log.display()
            );
        };
        assert_eq!(
            gone,
            ExecutorGone {
                reason: ExecutorGoneReason::Reaped,
                saw_heartbeat_lapse: true,
            },
            "only the terminal Reaped state may abandon an in-flight ExecuteAgent; log={}",
            log.display()
        );
        assert_eq!(gone.presence(), "reaped", "log={}", log.display());
        // `Reaped` cannot be reached before `lost_after + reattach_window`, so
        // this lower bound is exactly the claim "Degraded and Lost are not
        // fatal": a guard that gave up at either would land well short of it.
        let earliest_possible_reap = cfg.lost_after + cfg.reattach_window;
        assert!(
            elapsed >= earliest_possible_reap,
            "guard fired after {elapsed:?}, earlier than the executor could possibly be \
             reaped ({earliest_possible_reap:?}) — it must not treat Degraded/Lost as \
             fatal; log={}",
            log.display()
        );
    }

    /// The disconnect path: the access point drops the presence row once the
    /// executor's QUIC connection is torn down. With the row gone there is no
    /// stream left for a response to arrive on, so the dispatch ends — this is
    /// the bound that keeps an ungracefully-killed guest from parking the
    /// request behind the channel's 6 h QUIC idle timeout.
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn execute_agent_guard_terminates_when_the_presence_row_disappears() {
        let log =
            create_test_log("execute-agent-guard-terminates-when-the-presence-row-disappears");
        // Thresholds that cannot fire, so the ONLY thing able to end this wait
        // is the row removal performed below.
        let registry = Arc::new(crate::executor_presence::ExecutorPresenceRegistry::new(
            presence_config_that_cannot_fire(),
        ));
        registry.register("executor-dropped", "vm-dropped", Instant::now()).await;

        let forgetter = registry.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            // Exactly what `handle_executor_connection`'s disconnect epilogue does.
            forgetter.forget("executor-dropped").await;
        });

        let outcome = tokio::time::timeout(
            Duration::from_secs(20),
            execute_agent_rpc_with_presence_guard(
                std::future::pending::<Result<PullRpcResponse, CodecError>>(),
                wait_for_executor_gone(
                    registry,
                    "executor-dropped".to_string(),
                    PresenceScope::Unscoped,
                    None,
                ),
            ),
        )
        .await
        .unwrap_or_else(|_| {
            panic!(
                "guard did not terminate after the executor's presence row was dropped; log={}",
                log.display()
            )
        });

        let ExecuteAgentRpcGuardOutcome::ExecutorGone(gone) = outcome else {
            panic!(
                "a removed presence row must end the dispatch; log={}",
                log.display()
            );
        };
        assert_eq!(
            gone,
            ExecutorGone {
                reason: ExecutorGoneReason::Forgotten,
                saw_heartbeat_lapse: false,
            },
            "log={}",
            log.display()
        );
        assert_eq!(gone.presence(), "unknown", "log={}", log.display());
    }

    // ---------------------------------------------------------------------
    // Real-QUIC fixture: a loopback endpoint pair running the SAME transport
    // policy as the production executor-control channel
    // (`executor_control_transport_config`), so the closed-connection test
    // below measures the real thing rather than a stand-in future.
    // ---------------------------------------------------------------------

    fn install_test_crypto_provider() {
        static PROVIDER: std::sync::Once = std::sync::Once::new();
        PROVIDER.call_once(|| {
            let _ = quinn::rustls::crypto::ring::default_provider().install_default();
        });
    }

    fn loopback_executor_control_endpoints() -> (quinn::Endpoint, quinn::Endpoint) {
        use quinn::rustls;
        use quinn::rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

        install_test_crypto_provider();

        let rcgen::CertifiedKey { cert, key_pair } =
            rcgen::generate_simple_self_signed(vec!["executor.test".to_string()])
                .expect("self-signed executor certificate");
        let cert_der: CertificateDer<'static> = cert.der().clone();
        let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_pair.serialize_der()));

        let mut server_crypto = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der.clone()], key_der)
            .expect("executor-side TLS config");
        server_crypto.alpn_protocols = vec![b"hq-29".to_vec()];
        let mut server_config = quinn::ServerConfig::with_crypto(Arc::new(
            quinn::crypto::rustls::QuicServerConfig::try_from(server_crypto)
                .expect("QUIC server config"),
        ));
        server_config
            .transport_config(ah_executor_control_proto::executor_control_transport_config());
        let server =
            quinn::Endpoint::server(server_config, "127.0.0.1:0".parse().expect("loopback addr"))
                .expect("bind loopback QUIC server");

        let mut roots = rustls::RootCertStore::empty();
        roots.add(cert_der).expect("trust the fixture certificate");
        let mut client_crypto = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        client_crypto.alpn_protocols = vec![b"hq-29".to_vec()];
        let mut client_config = quinn::ClientConfig::new(Arc::new(
            quinn::crypto::rustls::QuicClientConfig::try_from(client_crypto)
                .expect("QUIC client config"),
        ));
        client_config
            .transport_config(ah_executor_control_proto::executor_control_transport_config());
        let mut client = quinn::Endpoint::client("127.0.0.1:0".parse().expect("loopback addr"))
            .expect("bind loopback QUIC client");
        client.set_default_client_config(client_config);

        (server, client)
    }

    /// A genuinely closed executor connection still terminates the dispatch
    /// promptly, with a transport error rather than a presence verdict.
    ///
    /// The presence side is configured so it *cannot* fire, which is the point:
    /// the RPC future's own failure is what bounds this case, so relaxing the
    /// presence watchdog did not turn a dead executor into a hang.
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn execute_agent_guard_surfaces_a_closed_connection_as_a_transport_error() {
        let log = create_test_log(
            "execute-agent-guard-surfaces-a-closed-connection-as-a-transport-error",
        );
        let (server, client) = loopback_executor_control_endpoints();
        let server_addr = server.local_addr().expect("loopback server address");

        // The "in-VM daemon": accept the dispatch, then die the way a killed
        // guest daemon does — CONNECTION_CLOSE with no response written.
        let guest = tokio::spawn(async move {
            let incoming = server.accept().await.expect("incoming QUIC connection");
            let conn = incoming.await.expect("QUIC handshake");
            // Wait for the ExecuteAgent stream so the failure is "closed
            // mid-RPC" rather than "closed before the request landed", and keep
            // the halves alive until the close so the error the caller sees is
            // the connection dying, not a dropped stream being reset.
            let streams = tokio::time::timeout(Duration::from_secs(5), conn.accept_bi()).await;
            conn.close(1u32.into(), b"executor died");
            drop(streams);
            server.wait_idle().await;
        });

        let conn = client
            .connect(server_addr, "executor.test")
            .expect("dial loopback executor")
            .await
            .expect("connect to loopback executor");

        let registry = Arc::new(crate::executor_presence::ExecutorPresenceRegistry::new(
            presence_config_that_cannot_fire(),
        ));
        registry.register("executor-quic", "vm-quic", Instant::now()).await;

        let request =
            execute_agent_request_for_launch(&sample_request(Some("review")), "sess-quic");
        let started = std::time::Instant::now();
        let outcome = tokio::time::timeout(
            Duration::from_secs(30),
            execute_agent_rpc_with_presence_guard(
                ah_executor_control_proto::unary_call(&conn, &request),
                wait_for_executor_gone(
                    registry,
                    "executor-quic".to_string(),
                    PresenceScope::Unscoped,
                    None,
                ),
            ),
        )
        .await
        .unwrap_or_else(|_| {
            panic!(
                "a closed executor connection did not terminate the dispatch; log={}",
                log.display()
            )
        });
        let elapsed = started.elapsed();
        guest.await.expect("loopback guest task");

        match outcome {
            ExecuteAgentRpcGuardOutcome::Rpc(Err(err)) => {
                let rendered = err.to_string();
                assert!(
                    !rendered.trim().is_empty(),
                    "a dead executor connection must produce a legible error; log={}",
                    log.display()
                );
            }
            ExecuteAgentRpcGuardOutcome::Rpc(Ok(response)) => panic!(
                "closed connection produced a response {:?}; log={}",
                std::mem::discriminant(&response),
                log.display()
            ),
            ExecuteAgentRpcGuardOutcome::ExecutorGone(gone) => panic!(
                "the presence watchdog, not the transport, ended a closed-connection dispatch \
                 ({}); the fixture's thresholds were supposed to be unreachable; log={}",
                gone.presence(),
                log.display()
            ),
        }
        assert!(
            elapsed < Duration::from_secs(10),
            "closed executor connection took {elapsed:?} to surface; log={}",
            log.display()
        );
    }

    /// A hard-killed guest never sends CONNECTION_CLOSE, so the connection it
    /// abandoned looks open for the channel's 6 h idle timeout. When its
    /// supervisor restarts it the fresh `Hello` re-registers the row as
    /// `Available`, which would keep the presence FSM from ever reaching
    /// `Reaped` — so without a connection-identity fence the dispatch would
    /// have no bound short of those six hours. Here the executor reconnects on
    /// a second, real QUIC connection and the dispatch on the first one ends.
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn execute_agent_guard_terminates_when_the_executor_reconnects_on_a_new_connection() {
        let log = create_test_log(
            "execute-agent-guard-terminates-when-the-executor-reconnects-on-a-new-connection",
        );
        let (server, client) = loopback_executor_control_endpoints();
        let server_addr = server.local_addr().expect("loopback server address");

        // A guest that accepts connections and streams but never answers: the
        // RPC future stays pending, exactly as it does while an agent works.
        let guest = tokio::spawn(async move {
            let mut accepted = Vec::new();
            while let Ok(Some(incoming)) =
                tokio::time::timeout(Duration::from_secs(20), server.accept()).await
            {
                let conn = incoming.await.expect("QUIC handshake");
                accepted.push(conn.clone());
                tokio::spawn(async move {
                    // Hold the accepted halves ALIVE: dropping them would
                    // RESET_STREAM / STOP_SENDING and fail the caller's read
                    // instantly, which is not the condition under test.
                    let _streams = conn.accept_bi().await;
                    std::future::pending::<()>().await;
                });
                if accepted.len() == 2 {
                    break;
                }
            }
            // Keep both connections (and the endpoint) alive for the test.
            tokio::time::sleep(Duration::from_secs(10)).await;
            drop(accepted);
        });

        let first = client
            .connect(server_addr, "executor.test")
            .expect("dial loopback executor")
            .await
            .expect("first executor connection");

        // Thresholds that cannot fire: only the connection fence may end this.
        let registry = Arc::new(crate::executor_presence::ExecutorPresenceRegistry::new(
            presence_config_that_cannot_fire(),
        ));
        registry.register("executor-reconnect", "vm-reconnect", Instant::now()).await;
        registry.set_connection("executor-reconnect", first.clone()).await;

        let reconnector = registry.clone();
        let reconnect_client = client.clone();
        let reconnect = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let second = reconnect_client
                .connect(server_addr, "executor.test")
                .expect("re-dial loopback executor")
                .await
                .expect("second executor connection");
            // What the access point does for a reconnecting executor's Hello.
            reconnector.set_connection("executor-reconnect", second.clone()).await;
            second
        });

        let request =
            execute_agent_request_for_launch(&sample_request(Some("review")), "sess-reconnect");
        let outcome = tokio::time::timeout(
            Duration::from_secs(30),
            execute_agent_rpc_with_presence_guard(
                ah_executor_control_proto::unary_call(&first, &request),
                wait_for_executor_gone(
                    registry,
                    "executor-reconnect".to_string(),
                    PresenceScope::Unscoped,
                    Some(first.stable_id()),
                ),
            ),
        )
        .await
        .unwrap_or_else(|_| {
            panic!(
                "guard did not terminate after the executor reconnected on a new connection; \
                 log={}",
                log.display()
            )
        });
        let _second = reconnect.await.expect("reconnect task");
        guest.abort();

        let ExecuteAgentRpcGuardOutcome::ExecutorGone(gone) = outcome else {
            panic!(
                "a superseded connection must end the dispatch; log={}",
                log.display()
            );
        };
        assert_eq!(
            gone.reason,
            ExecutorGoneReason::Superseded,
            "log={}",
            log.display()
        );
        assert_eq!(gone.presence(), "disconnected", "log={}", log.display());
    }

    // =====================================================================
    // ExecuteAgent reattach suite (Executor-Enrollment.md §6.7.1)
    //
    // The bug these pin down: the connection-identity fence correctly refused
    // to wait on a superseded connection, but the launch then threw the agent's
    // work away. §6.7.1 says a reconnect inside the `reattach_window` is a
    // resume — "the server re-emits any RPC-in-flight responses it buffered".
    // =====================================================================

    /// Thresholds that cannot fire, with a short reattach window so a test can
    /// observe the window genuinely expiring rather than waiting two hours.
    fn presence_config_with_a_short_reattach_window() -> crate::executor_presence::PresenceConfig {
        crate::executor_presence::PresenceConfig {
            degraded_after: Duration::from_secs(3_600),
            lost_after: Duration::from_secs(7_200),
            reattach_window: Duration::from_millis(300),
        }
    }

    /// A loopback "in-VM daemon" that speaks the real pull-RPC wire format.
    ///
    /// It records every method it is asked for — which is how these tests assert
    /// that `ExecuteAgent` is sent exactly once and that a refused reattach never
    /// sends the fetch at all — and answers `AwaitAgentResult` from
    /// `fetch_payload` (the executor-side retention store's job in production).
    /// `ExecuteAgent` is deliberately never answered: that is what an agent still
    /// working looks like on the wire.
    async fn serve_fixture_guest(
        conn: quinn::Connection,
        seen: Arc<std::sync::Mutex<Vec<String>>>,
        fetch_payload: Option<ah_executor_control_proto::AgentExitPayload>,
        saw_execute_agent: Option<tokio::sync::oneshot::Sender<()>>,
    ) {
        let saw_execute_agent = Arc::new(std::sync::Mutex::new(saw_execute_agent));
        while let Ok((mut send, mut recv)) = conn.accept_bi().await {
            let seen = seen.clone();
            let fetch_payload = fetch_payload.clone();
            let saw_execute_agent = saw_execute_agent.clone();
            tokio::spawn(async move {
                let request: PullRpcRequest =
                    match ah_executor_control_proto::read_message(&mut recv).await {
                        Ok(request) => request,
                        Err(_) => return,
                    };
                seen.lock()
                    .expect("fixture guest ledger")
                    .push(request.method_name().to_string());
                match request {
                    PullRpcRequest::ExecuteAgent { .. } => {
                        if let Some(sender) =
                            saw_execute_agent.lock().expect("fixture guest signal").take()
                        {
                            let _ = sender.send(());
                        }
                        // Hold the halves alive: dropping them would RESET the
                        // stream and fail the caller's read, which is not the
                        // condition under test.
                        let _halves = (send, recv);
                        std::future::pending::<()>().await;
                    }
                    PullRpcRequest::AwaitAgentResult { .. } => match fetch_payload {
                        Some(payload) => {
                            let response = PullRpcResponse::AgentExited(payload);
                            if ah_executor_control_proto::write_message(&mut send, &response)
                                .await
                                .is_ok()
                            {
                                let _ = send.finish();
                            }
                        }
                        None => {
                            let _halves = (send, recv);
                            std::future::pending::<()>().await;
                        }
                    },
                    _ => {}
                }
            });
        }
    }

    /// THE regression test for the remaining campaign failure: the executor
    /// reconnects mid-`ExecuteAgent`, and the launch collects the agent's FULL
    /// result over the new connection instead of answering
    /// `lost executor before completion: disconnected`.
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn execute_agent_reattach_delivers_the_buffered_result_after_a_midrun_reconnect() {
        let log = create_test_log("execute-agent-reattach-delivers-the-buffered-result");
        let (server, client) = loopback_executor_control_endpoints();
        let server_addr = server.local_addr().expect("loopback server address");
        let expected = agent_exited_fixture();
        let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let (execute_agent_tx, execute_agent_rx) = tokio::sync::oneshot::channel();

        let guest_seen = seen.clone();
        let guest_payload = expected.clone();
        let guest = tokio::spawn(async move {
            let mut execute_agent_tx = Some(execute_agent_tx);
            let mut served = Vec::new();
            while let Ok(Some(incoming)) =
                tokio::time::timeout(Duration::from_secs(20), server.accept()).await
            {
                let conn = incoming.await.expect("QUIC handshake");
                let seen = guest_seen.clone();
                let payload = guest_payload.clone();
                let signal = execute_agent_tx.take();
                served.push(tokio::spawn(async move {
                    serve_fixture_guest(conn, seen, Some(payload), signal).await;
                }));
                if served.len() == 2 {
                    break;
                }
            }
            // Keep the endpoint alive until the test is done with it.
            tokio::time::sleep(Duration::from_secs(20)).await;
            for task in served {
                task.abort();
            }
        });

        let first = client
            .connect(server_addr, "executor.test")
            .expect("dial loopback executor")
            .await
            .expect("first executor connection");

        // Only the connection fence may end the first attempt, and only the
        // reattach may end the dispatch.
        let registry = Arc::new(crate::executor_presence::ExecutorPresenceRegistry::new(
            presence_config_that_cannot_fire(),
        ));
        registry.register("executor-reattach", "vm-reattach", Instant::now()).await;
        registry
            .set_authorized_connection("executor-reattach", "org-fixture", first.clone())
            .await;

        // The executor's supervisor reconnects while the agent is working: a
        // fresh Hello rebinds the registry to a new QUIC connection.
        let reconnector = registry.clone();
        let reconnect_client = client.clone();
        let reconnect = tokio::spawn(async move {
            execute_agent_rx.await.expect("guest must observe the ExecuteAgent dispatch");
            let second = reconnect_client
                .connect(server_addr, "executor.test")
                .expect("re-dial loopback executor")
                .await
                .expect("second executor connection");
            reconnector
                .set_authorized_connection("executor-reattach", "org-fixture", second.clone())
                .await;
            second
        });

        let request =
            execute_agent_request_for_launch(&sample_request(Some("review")), "sess-reattach");
        let outcome = tokio::time::timeout(
            Duration::from_secs(30),
            execute_agent_with_reattach(
                registry.clone(),
                "executor-reattach",
                &PresenceScope::org("org-fixture"),
                "sess-reattach",
                &request,
                first.clone(),
                Some("org-fixture".to_string()),
            ),
        )
        .await
        .unwrap_or_else(|_| {
            panic!(
                "the reattaching dispatch never resolved; log={}",
                log.display()
            )
        });
        let _second = reconnect.await.expect("reconnect task");
        guest.abort();

        match outcome {
            ExecuteAgentDispatchOutcome::Delivered {
                result: Ok(PullRpcResponse::AgentExited(got)),
                ..
            } => {
                assert_eq!(
                    got,
                    expected,
                    "a mid-run reconnect must yield the agent's exit code, both streams and every \
                     collected output file; log={}",
                    log.display()
                );
            }
            ExecuteAgentDispatchOutcome::Delivered { result: other, .. } => panic!(
                "reattach delivered {other:?} instead of the agent's result; log={}",
                log.display()
            ),
            ExecuteAgentDispatchOutcome::Gone { gone, reattach } => panic!(
                "the launch discarded a recoverable agent result: presence '{}' ({}), reattach \
                 {reattach:?}; log={}",
                gone.presence(),
                gone.cause_hint(),
                log.display()
            ),
        }

        let methods = seen.lock().expect("fixture guest ledger").clone();
        append_test_log(&log, &format!("guest saw methods: {methods:?}"));
        assert_eq!(
            methods.iter().filter(|method| *method == "execute_agent").count(),
            1,
            "the agent must be asked to run EXACTLY once across a reattach, saw {methods:?}; \
             log={}",
            log.display()
        );
        assert_eq!(
            methods.iter().filter(|method| *method == "await_agent_result").count(),
            1,
            "the reattach must collect the result with the fetch verb, saw {methods:?}; log={}",
            log.display()
        );
    }

    /// The access point's disconnect epilogue drops the binding and then the
    /// row. Wherever that lands relative to the wait's poll, the dispatch must
    /// see a superseded connection -- the reattachable outcome -- never a
    /// forgotten executor.
    ///
    /// The poll reads the connection binding and the presence row under two
    /// separate locks. It used to read the binding first: an epilogue landing
    /// between the two reads then showed the old binding next to a missing row,
    /// and the dispatch reported `Forgotten` -- not reattachable, so the launch
    /// ended at once and discarded the agent's buffered result -- for what is a
    /// dropped binding. That is the intermittent `Forgotten` of
    /// `execute_agent_reattach_gives_up_after_the_reattach_window_without_hanging`
    /// under a loaded full-suite run (it failed in 0.01 s, inside the first
    /// poll).
    ///
    /// The test makes that interleaving certain instead of likely: it holds the
    /// tables' locks so the poll stops at the binding read, lets that read see
    /// the dispatched binding, holds the row table so the poll stops again, and
    /// runs the epilogue there.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_disconnect_epilogue_reads_as_a_superseded_connection_never_a_forgotten_executor() {
        let log = create_test_log("disconnect-epilogue-reads-as-superseded");
        let (server, client) = loopback_executor_control_endpoints();
        let server_addr = server.local_addr().expect("loopback server address");
        let guest = tokio::spawn(async move {
            let incoming = server.accept().await.expect("incoming QUIC connection");
            let conn = incoming.await.expect("QUIC handshake");
            // Hold the connection open; nothing is asked of it.
            conn.closed().await;
        });
        let conn = client
            .connect(server_addr, "executor.test")
            .expect("dial loopback executor")
            .await
            .expect("executor connection");

        let registry = Arc::new(crate::executor_presence::ExecutorPresenceRegistry::new(
            presence_config_with_a_short_reattach_window(),
        ));
        registry.register("executor-epilogue", "vm-epilogue", Instant::now()).await;
        registry.set_connection("executor-epilogue", conn.clone()).await;

        let wait = wait_for_executor_gone(
            registry.clone(),
            "executor-epilogue".to_string(),
            PresenceScope::Unscoped,
            Some(conn.stable_id()),
        );
        let mut wait = std::pin::pin!(wait);

        // The poll stops at the binding read.
        let connections = registry.lock_connections_for_test().await;
        assert!(
            futures::poll!(wait.as_mut()).is_pending(),
            "the poll must wait for the connection table; log={}",
            log.display()
        );
        // Hold the row table, then let the binding read see the dispatched
        // binding. A poll that reads the row after the binding stops again here.
        let mut rows = registry.lock_rows_for_test().await;
        drop(connections);
        assert!(
            futures::poll!(wait.as_mut()).is_pending(),
            "nothing is gone yet; log={}",
            log.display()
        );
        // The epilogue: binding, then row.
        registry.forget_connection("executor-epilogue").await;
        rows.forget("executor-epilogue");
        drop(rows);

        let gone = tokio::time::timeout(Duration::from_secs(10), wait)
            .await
            .unwrap_or_else(|_| panic!("the wait never resolved; log={}", log.display()));
        guest.abort();
        append_test_log(&log, &format!("gone: {:?}", gone.reason));
        assert_eq!(
            gone.reason,
            ExecutorGoneReason::Superseded,
            "a dropped binding is a superseded connection, whatever the poll read in between; \
             log={}",
            log.display()
        );
    }

    /// Reattach must not reintroduce an unbounded wait: when no usable connection
    /// is rebound, the dispatch ends with a clear error once the reattach window
    /// has genuinely expired.
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn execute_agent_reattach_gives_up_after_the_reattach_window_without_hanging() {
        let log = create_test_log("execute-agent-reattach-gives-up-after-the-reattach-window");
        let (server, client) = loopback_executor_control_endpoints();
        let server_addr = server.local_addr().expect("loopback server address");
        let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let (execute_agent_tx, execute_agent_rx) = tokio::sync::oneshot::channel();

        let guest_seen = seen.clone();
        let guest = tokio::spawn(async move {
            let incoming = server.accept().await.expect("incoming QUIC connection");
            let conn = incoming.await.expect("QUIC handshake");
            serve_fixture_guest(conn, guest_seen, None, Some(execute_agent_tx)).await;
        });

        let first = client
            .connect(server_addr, "executor.test")
            .expect("dial loopback executor")
            .await
            .expect("first executor connection");

        let registry = Arc::new(crate::executor_presence::ExecutorPresenceRegistry::new(
            presence_config_with_a_short_reattach_window(),
        ));
        registry.register("executor-window", "vm-window", Instant::now()).await;
        registry.set_connection("executor-window", first.clone()).await;

        // The access point's real disconnect epilogue: drop the binding, then the
        // presence row (`handle_executor_connection`). The executor never comes
        // back, so the reattach window is what has to end this.
        let dropper = registry.clone();
        let drop_binding = tokio::spawn(async move {
            execute_agent_rx.await.expect("guest must observe the ExecuteAgent dispatch");
            dropper.forget_connection("executor-window").await;
            dropper.forget("executor-window").await;
        });

        let request =
            execute_agent_request_for_launch(&sample_request(Some("review")), "sess-window");
        let started = std::time::Instant::now();
        let outcome = tokio::time::timeout(
            Duration::from_secs(30),
            execute_agent_with_reattach(
                registry.clone(),
                "executor-window",
                &PresenceScope::Unscoped,
                "sess-window",
                &request,
                first.clone(),
                None,
            ),
        )
        .await
        .unwrap_or_else(|_| {
            panic!(
                "reattach hung instead of giving up after the reattach window; log={}",
                log.display()
            )
        });
        let elapsed = started.elapsed();
        drop_binding.await.expect("binding-drop task");
        guest.abort();

        let ExecuteAgentDispatchOutcome::Gone { gone, reattach } = outcome else {
            panic!(
                "an executor that never reattached must not appear to deliver a result; log={}",
                log.display()
            );
        };
        assert_eq!(
            gone.reason,
            ExecutorGoneReason::Superseded,
            "log={}",
            log.display()
        );
        let failure = reattach.unwrap_or_else(|| {
            panic!(
                "a superseded connection must record why reattach failed; log={}",
                log.display()
            )
        });
        assert!(
            failure.detail.contains("reattach window"),
            "the error must say the reattach window expired, got '{}'; log={}",
            failure.detail,
            log.display()
        );
        assert!(
            elapsed < Duration::from_secs(20),
            "reattach took {elapsed:?} to give up; log={}",
            log.display()
        );
        let methods = seen.lock().expect("fixture guest ledger").clone();
        append_test_log(&log, &format!("guest saw methods: {methods:?}"));
        assert_eq!(
            methods.iter().filter(|method| *method == "execute_agent").count(),
            1,
            "a failed reattach must not have re-run the agent, saw {methods:?}; log={}",
            log.display()
        );
    }

    /// SECURITY BOUNDARY: a buffered agent result holds the agent's output and
    /// the files it was told to collect. A connection that rebinds the executor
    /// key under a *different* authorized tenant is a different logical executor
    /// (a re-issued or stolen SVID, or §6.7.1's duplicate-identity case) and must
    /// never be handed the buffered result — the fetch must not even be sent.
    #[tokio::test(flavor = "multi_thread")]
    #[serial_test::parallel(env)]
    async fn execute_agent_reattach_refuses_a_reconnect_authorized_for_a_different_tenant() {
        let log = create_test_log("execute-agent-reattach-refuses-a-different-tenant");
        let (server, client) = loopback_executor_control_endpoints();
        let server_addr = server.local_addr().expect("loopback server address");
        let secret = agent_exited_fixture();
        let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let (execute_agent_tx, execute_agent_rx) = tokio::sync::oneshot::channel();

        let guest_seen = seen.clone();
        // The fixture guest WOULD hand over the result if asked. The assertion is
        // that it is never asked.
        let guest_payload = secret.clone();
        let guest = tokio::spawn(async move {
            let mut execute_agent_tx = Some(execute_agent_tx);
            let mut served = Vec::new();
            while let Ok(Some(incoming)) =
                tokio::time::timeout(Duration::from_secs(20), server.accept()).await
            {
                let conn = incoming.await.expect("QUIC handshake");
                let seen = guest_seen.clone();
                let payload = guest_payload.clone();
                let signal = execute_agent_tx.take();
                served.push(tokio::spawn(async move {
                    serve_fixture_guest(conn, seen, Some(payload), signal).await;
                }));
                if served.len() == 2 {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_secs(20)).await;
            for task in served {
                task.abort();
            }
        });

        let first = client
            .connect(server_addr, "executor.test")
            .expect("dial loopback executor")
            .await
            .expect("first executor connection");

        let registry = Arc::new(crate::executor_presence::ExecutorPresenceRegistry::new(
            presence_config_with_a_short_reattach_window(),
        ));
        registry.register("executor-tenant", "vm-tenant", Instant::now()).await;
        registry
            .set_authorized_connection("executor-tenant", "org-victim", first.clone())
            .await;

        // The victim's connection drops mid-run and an executor authorized for
        // ANOTHER tenant connects under the same executor id. Presence is keyed
        // by `(executor_id, org_id)` (Hosted-Tenant-Isolation M6), so the
        // impostor's binding is its own and never replaces or stands in for
        // the victim's: the reattach waits only for the victim's own tenant.
        let impostor_registry = registry.clone();
        let impostor_client = client.clone();
        let victim_connection = first.clone();
        let impostor = tokio::spawn(async move {
            execute_agent_rx.await.expect("guest must observe the ExecuteAgent dispatch");
            let second = impostor_client
                .connect(server_addr, "executor.test")
                .expect("re-dial loopback executor")
                .await
                .expect("impostor executor connection");
            assert!(
                impostor_registry
                    .forget_connection_if_matches(
                        &ah_local_db::OwnedExecutor::in_org("executor-tenant", "org-victim"),
                        &victim_connection,
                    )
                    .await,
                "the victim's own connection is the one bound for the victim's tenant"
            );
            impostor_registry
                .set_authorized_connection("executor-tenant", "org-attacker", second.clone())
                .await;
            second
        });

        let request =
            execute_agent_request_for_launch(&sample_request(Some("review")), "sess-tenant");
        let outcome = tokio::time::timeout(
            Duration::from_secs(30),
            execute_agent_with_reattach(
                registry.clone(),
                "executor-tenant",
                &PresenceScope::org("org-victim"),
                "sess-tenant",
                &request,
                first.clone(),
                Some("org-victim".to_string()),
            ),
        )
        .await
        .unwrap_or_else(|_| {
            panic!(
                "the tenant-mismatch reattach never resolved; log={}",
                log.display()
            )
        });
        let _second = impostor.await.expect("impostor task");
        guest.abort();

        match outcome {
            ExecuteAgentDispatchOutcome::Gone { gone, reattach } => {
                assert_eq!(
                    gone.reason,
                    ExecutorGoneReason::Superseded,
                    "log={}",
                    log.display()
                );
                let failure = reattach.unwrap_or_else(|| {
                    panic!(
                        "the refusal must be recorded as a reattach failure; log={}",
                        log.display()
                    )
                });
                assert!(
                    failure.detail.contains("same logical executor"),
                    "the refusal must name the identity boundary, got '{}'; log={}",
                    failure.detail,
                    log.display()
                );
                // The detail reaches the launching caller's response: it must
                // not disclose the other tenant (nor echo the caller's own).
                assert!(
                    !failure.detail.contains("org-attacker")
                        && !failure.detail.contains("org-victim"),
                    "the refusal must not name any tenant, got '{}'; log={}",
                    failure.detail,
                    log.display()
                );
            }
            ExecuteAgentDispatchOutcome::Delivered {
                result: Ok(PullRpcResponse::AgentExited(got)),
                ..
            } => panic!(
                "an executor authorized for a DIFFERENT tenant collected another executor's \
                 buffered agent result (exit_code={}, stdout={:?}); log={}",
                got.exit_code,
                got.stdout,
                log.display()
            ),
            ExecuteAgentDispatchOutcome::Delivered { result: other, .. } => {
                panic!("unexpected delivery {other:?}; log={}", log.display())
            }
        }

        let methods = seen.lock().expect("fixture guest ledger").clone();
        append_test_log(&log, &format!("guest saw methods: {methods:?}"));
        assert!(
            !methods.iter().any(|method| method == "await_agent_result"),
            "the buffered-result fetch must never be sent to a reconnect with a different \
             authorized tenant, saw {methods:?}; log={}",
            log.display()
        );
    }

    fn sample_request(prompt: Option<&str>) -> VmSessionLaunchRequest {
        VmSessionLaunchRequest {
            vm_orchestrator: "devcontainer".to_string(),
            vm_name: "ah-linux-nixos-24.11-agent-harbor:startingpoint-test".to_string(),
            allow_kvm: None,
            base_image: None,
            starting_point_selection: None,
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            agent: "claude".to_string(),
            prompt: prompt.map(ToString::to_string),
            task_label: None,
            task_id: None,
            parent_session_id: None,
            cwd: Some("/home/agent/agent-harbor".to_string()),
            model: Some("default".to_string()),
            acp_agent_cmd: None,
            fs_snapshots: Some("auto".to_string()),
            server_url: "http://127.0.0.1:3001".to_string(),
            owner_rest_base_url: None,
            fleet_url: Some("https://127.0.0.1:4433".to_string()),
            server_ca_pin_sha256: String::new(),
            org_id: Some(DEFAULT_TENANT_ID.to_string()),
            project_id: Some(DEFAULT_PROJECT_ID.to_string()),
            enrollment_timeout_ms: Some(1_000),
            credential_files: Vec::new(),
            credential_env: Vec::new(),
            runtime_env: BTreeMap::new(),
            output_files: Vec::new(),
        }
    }

    fn sample_launch_spec(vm_name: &str) -> VmLaunchSpec {
        VmLaunchSpec {
            vm_orchestrator: "devcontainer".to_string(),
            vm_name: vm_name.to_string(),
            allow_kvm: None,
            base_image: Some("agent-harbor-starting-point".to_string()),
            starting_point_selection: None,
            cpus: Some(2),
            memory_mb: Some(4096),
            disk_gb: Some(32),
            bootstrap_jwt: "test-bootstrap-jwt".to_string(),
            bootstrap_jti: "test-bootstrap-jti".to_string(),
            server_url: "https://127.0.0.1:9443".to_string(),
            fleet_url: None,
            server_ca_pin_sha256: String::new(),
            org_id: DEFAULT_TENANT_ID.to_string(),
            project_id: Some(DEFAULT_PROJECT_ID.to_string()),
            runtime_env: BTreeMap::new(),
            session_id: None,
            session_deadline_unix: None,
            fs_snapshots: None,
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn vm_session_agent_choice_accepts_grok() {
        let mut req = sample_request(Some("run Grok in the VM"));
        req.agent = "grok".to_string();
        req.model = Some("grok-composer-2.5-fast".to_string());

        let choice = agent_choice_for_request(&req);

        assert_eq!(choice.agent.software, AgentSoftware::Grok);
        assert_eq!(choice.agent.version, "latest");
        assert_eq!(choice.model, "grok-composer-2.5-fast");
        assert_eq!(choice.display_name, None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn starting_point_provider_validation_matches_production_local_vm_routes() {
        let log = create_test_log("starting-point-provider-production-local-vm-routes");
        for provider in ["tart", "tart-macos", "tart-linux-arm"] {
            assert!(
                starting_point_provider_matches_orchestrator(provider, "tart"),
                "Tart provider alias {provider:?} must match the Tart launcher; log={}",
                log.display()
            );
        }
        for provider in ["qemu", "qemu-linux", "qemu-kvm", "qemu-default"] {
            assert!(
                starting_point_provider_matches_orchestrator(provider, "qemu"),
                "QEMU provider alias {provider:?} must match the QEMU launcher; log={}",
                log.display()
            );
        }
        assert!(
            !starting_point_provider_matches_orchestrator("lima", "tart"),
            "a Lima artifact must not be attributed to a Tart launch; log={}",
            log.display()
        );
        assert!(
            !starting_point_provider_matches_orchestrator("tart-linux-arm", "qemu"),
            "a Tart artifact must not be attributed to a QEMU launch; log={}",
            log.display()
        );
        #[cfg(target_os = "macos")]
        assert!(
            starting_point_provider_matches_orchestrator("tart-linux-arm", "auto")
                && !starting_point_provider_matches_orchestrator("lima", "auto"),
            "macOS daemon auto routing is Tart-backed; log={}",
            log.display()
        );
        #[cfg(target_os = "linux")]
        assert!(
            starting_point_provider_matches_orchestrator("qemu-kvm", "auto")
                && !starting_point_provider_matches_orchestrator("tart", "auto"),
            "Linux daemon auto routing is QEMU-backed; log={}",
            log.display()
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn vm_session_creation_preserves_selected_team_and_task_scope() {
        let log = create_test_log("vm-session-selected-team-and-task-scope");
        let _failure_log = FailureLog(log.clone());
        let deps =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock deps");
        let mut state = deps.into_state();
        state.session_store = Arc::new(DatabaseSessionStore::new(Arc::clone(&state.db)));

        let tenant = TenantContext::default();
        let team_a = TeamId::new("aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa").unwrap();
        let team_b = TeamId::new("bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb").unwrap();
        sqlx::query(
            "INSERT INTO orgs (id, name, slug, status) VALUES (?, 'VM org', 'vm-org', 'active') \
             ON CONFLICT(id) DO NOTHING",
        )
        .bind(tenant.org_id().as_str())
        .execute(state.db.pool())
        .await
        .unwrap();
        for (team, slug) in [(&team_a, "vm-team-a"), (&team_b, "vm-team-b")] {
            sqlx::query(
                "INSERT INTO teams (id, org_id, name, slug, status) VALUES (?, ?, ?, ?, 'active')",
            )
            .bind(team.as_str())
            .bind(tenant.org_id().as_str())
            .bind(slug)
            .bind(slug)
            .execute(state.db.pool())
            .await
            .unwrap();
        }
        let task_id = "vm-team-a-task";
        TaskStore::for_database(state.db.as_ref(), &tenant)
            .with_team(Some(team_a.clone()))
            .create(&CreateTaskParams {
                id: Some(TaskId(task_id.to_string())),
                prompt: "team-scoped VM task".to_string(),
                workspace_path: None,
                created_by_user_id: None,
            })
            .await
            .unwrap();

        let mut foreground_request = sample_request(Some("foreground review session"));
        foreground_request.parent_session_id = Some("foreground-review-session".to_string());
        assert_eq!(
            verified_task_id_for_request(
                &state,
                tenant.org_id().as_str(),
                &foreground_request,
                Some(&team_a),
            )
            .await
            .unwrap(),
            None,
            "a foreground session with no task_id must not require or invent a persisted task link; log={}",
            log.display()
        );
        append_test_log(
            &log,
            "foreground task_id=None accepted without inventing a task link",
        );

        let mut missing_task_request = sample_request(Some("missing task must fail closed"));
        missing_task_request.task_id = Some("missing-persisted-task".to_string());
        let missing_task = verified_task_id_for_request(
            &state,
            tenant.org_id().as_str(),
            &missing_task_request,
            Some(&team_a),
        )
        .await
        .expect_err("an arbitrary missing task id must be rejected");
        assert_eq!(
            missing_task.status(),
            StatusCode::FORBIDDEN,
            "a nonexistent task_id must fail closed; log={}",
            log.display()
        );
        append_test_log(
            &log,
            &format!(
                "missing task_id rejected with status={}",
                missing_task.status()
            ),
        );

        let session_id = "vm-team-a-session";
        let mut request = sample_request(Some("run in Team A"));
        request.task_id = Some(task_id.to_string());
        record_vm_session_state(
            &state,
            &request,
            session_id,
            tenant.org_id().as_str(),
            Some(DEFAULT_PROJECT_ID),
            VmSessionRecordUpdate::new(
                SessionStatus::Provisioning,
                &[],
                VmSessionRecordMode::InsertOrUpdate,
            )
            .with_creation_scope(Some(&team_a), Some(task_id)),
        )
        .await;

        assert_eq!(
            DbSessionStore::team_id_for_session(state.db.pool(), session_id)
                .await
                .unwrap()
                .as_deref(),
            Some(team_a.as_str()),
            "the VM session row must be stamped with the selected team; log={}",
            log.display()
        );
        assert_eq!(
            DbSessionStore::for_database(state.db.as_ref(), &tenant)
                .get(session_id)
                .await
                .unwrap()
                .and_then(|record| record.task_id)
                .as_deref(),
            Some(task_id),
            "the VM session must retain its verified same-team task link; log={}",
            log.display()
        );
        assert!(
            parent_session_ownership_visible(
                &state,
                tenant.org_id().as_str(),
                session_id,
                false,
                Some(&team_a),
            )
            .await
            .unwrap(),
            "the owning team must be allowed to reuse the session as a parent; log={}",
            log.display()
        );
        assert!(
            !parent_session_ownership_visible(
                &state,
                tenant.org_id().as_str(),
                session_id,
                false,
                Some(&team_b),
            )
            .await
            .unwrap(),
            "a same-org foreign team must not reuse the VM session as a parent; log={}",
            log.display()
        );
        append_test_log(
            &log,
            &format!("same-team task_id={task_id} persisted on session_id={session_id}"),
        );

        let forbidden =
            verified_task_id_for_request(&state, tenant.org_id().as_str(), &request, Some(&team_b))
                .await
                .expect_err("Team B must not attach a VM session to Team A's task");
        assert_eq!(
            forbidden.status(),
            StatusCode::FORBIDDEN,
            "an explicit task_id must remain scoped to its selected team; log={}",
            log.display()
        );
        append_test_log(
            &log,
            &format!(
                "cross-team task reuse rejected with status={}",
                forbidden.status()
            ),
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn teardown_active_vm_session_launch_forgets_executor_route() {
        let deps =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock deps");
        let mut state = deps.into_state();
        let presence = Arc::new(crate::executor_presence::ExecutorPresenceRegistry::new(
            crate::executor_presence::PresenceConfig::tight_for_tests(),
        ));
        state.vm_session_launcher =
            crate::vm_session_launcher::StubVmSessionLauncher::new(presence);

        let router = Arc::new(crate::executor_routing::StaticExecutorRouter::new());
        let client: Arc<dyn crate::executor_routing::ExecutorPullClient> =
            Arc::new(RouteCleanupStubClient);
        let session_id = "vm-session-terminal-route-cleanup";
        let executor_id = "vm-terminal-route-cleanup";
        router.set_executor_route(session_id, executor_id, client).await;
        state.executor_session_router =
            Some(router.clone() as Arc<dyn crate::executor_routing::ExecutorSessionRouter>);
        remember_active_vm_session_launch(&state, session_id, sample_launch_spec(executor_id))
            .await;

        assert!(
            router.route_session(session_id).await.is_some(),
            "test setup must begin with an executor route"
        );

        let tore_down =
            teardown_active_vm_session_launch(&state, session_id, "terminal VM session response")
                .await
                .expect("teardown should succeed");

        assert!(tore_down, "active launch spec should be torn down");
        assert!(
            router.route_session(session_id).await.is_none(),
            "terminal launch teardown must forget the stale executor route"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn register_executor_session_routes_installs_parent_session_alias() {
        let deps =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock deps");
        let mut state = deps.into_state();
        let router = Arc::new(crate::executor_routing::StaticExecutorRouter::new());
        state.executor_session_router =
            Some(router.clone() as Arc<dyn crate::executor_routing::ExecutorSessionRouter>);

        let mut request = sample_request(Some("review focus"));
        request.parent_session_id = Some(" parent-recording-session ".to_string());
        let client: Arc<dyn crate::executor_routing::ExecutorPullClient> =
            Arc::new(RouteCleanupStubClient);

        register_executor_session_routes(
            &state,
            "executor-parent-alias",
            "vm-launch-session",
            DEFAULT_TENANT_ID,
            DEFAULT_TENANT_ID,
            &request,
            client,
        )
        .await
        .expect("route registration");

        assert!(
            router.route_session("vm-launch-session").await.is_some(),
            "the executable VM child session must remain routable"
        );
        assert!(
            router.route_session("parent-recording-session").await.is_some(),
            "the parent AHR recording session must route to the same live executor"
        );
        assert_eq!(
            router.route_tenant_id("vm-launch-session").await.as_deref(),
            Some(DEFAULT_TENANT_ID),
            "the child route must be bound to the authenticated tenant"
        );
        assert_eq!(
            router.route_tenant_id("parent-recording-session").await.as_deref(),
            Some(DEFAULT_TENANT_ID),
            "the parent alias must be bound to the authenticated tenant"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn durable_inspection_live_route_registration_invalidates_stale_parent_bundle() {
        let log = create_test_log("live-route-invalidates-stale-durable-parent");
        let _failure_log = FailureLog(log.clone());
        let temp = tempfile::tempdir().expect("inspection tempdir");
        let recordings_dir = temp.path().join("recordings");
        let config = crate::ServerConfig {
            recordings_dir: Some(recordings_dir.clone()),
            ..crate::ServerConfig::default()
        };
        let deps = crate::mock_dependencies::MockServerDependencies::new(config)
            .await
            .expect("mock deps");
        let mut state = deps.into_state();
        let router = Arc::new(crate::executor_routing::StaticExecutorRouter::new());
        state.executor_session_router =
            Some(router.clone() as Arc<dyn crate::executor_routing::ExecutorSessionRouter>);

        let store = DurableSessionInspectionStore::new(&recordings_dir);
        let prior_child = "vm-session-prior-live-alias";
        let replacement_child = "vm-session-replacement-live-alias";
        let parent = "parent-recording-reused-live-alias";
        store
            .capture_and_persist(
                DEFAULT_TENANT_ID,
                prior_child,
                &[parent.to_string()],
                Arc::new(InspectionCaptureStubClient {
                    session_id: prior_child.to_string(),
                }),
            )
            .await
            .expect("capture prior terminal parent binding");

        let mut request = sample_request(Some("replacement live session"));
        request.parent_session_id = Some(parent.to_string());
        let client: Arc<dyn crate::executor_routing::ExecutorPullClient> =
            Arc::new(RouteCleanupStubClient);
        register_executor_session_routes(
            &state,
            "replacement-executor",
            replacement_child,
            DEFAULT_TENANT_ID,
            DEFAULT_TENANT_ID,
            &request,
            client,
        )
        .await
        .expect("reserve aliases and register replacement route");

        assert!(router.route_session(parent).await.is_some());
        let error = store
            .load(DEFAULT_TENANT_ID, parent)
            .expect_err("live parent reservation must hide the prior terminal bundle");
        assert!(error.to_string().contains("did not publish a complete bundle"));
        assert!(
            store
                .load(DEFAULT_TENANT_ID, prior_child)
                .expect("load prior canonical child")
                .is_some(),
            "reusing a parent alias must not destroy the prior canonical child's inspection"
        );
        append_test_log(
            &log,
            "live route became visible only after stale durable parent invalidation",
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn teardown_active_vm_session_launch_forgets_parent_executor_route_alias() {
        let deps =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock deps");
        let mut state = deps.into_state();
        let presence = Arc::new(crate::executor_presence::ExecutorPresenceRegistry::new(
            crate::executor_presence::PresenceConfig::tight_for_tests(),
        ));
        state.vm_session_launcher =
            crate::vm_session_launcher::StubVmSessionLauncher::new(presence);

        let router = Arc::new(crate::executor_routing::StaticExecutorRouter::new());
        let client: Arc<dyn crate::executor_routing::ExecutorPullClient> =
            Arc::new(RouteCleanupStubClient);
        let session_id = "vm-session-terminal-alias-cleanup";
        let parent_session_id = "parent-recording-terminal-alias-cleanup";
        let executor_id = "vm-terminal-alias-cleanup";
        router.set_executor_route(session_id, executor_id, client.clone()).await;
        router
            .set_executor_route_alias(parent_session_id, session_id, executor_id, client)
            .await;
        state.executor_session_router =
            Some(router.clone() as Arc<dyn crate::executor_routing::ExecutorSessionRouter>);

        let mut request = sample_request(Some("review focus"));
        request.parent_session_id = Some(format!(" {parent_session_id} "));
        record_vm_session_state(
            &state,
            &request,
            session_id,
            DEFAULT_TENANT_ID,
            Some(DEFAULT_PROJECT_ID),
            VmSessionRecordUpdate::new(
                SessionStatus::Running,
                &[],
                VmSessionRecordMode::InsertOrUpdate,
            ),
        )
        .await;
        remember_active_vm_session_launch(&state, session_id, sample_launch_spec(executor_id))
            .await;

        assert!(
            router.route_session(session_id).await.is_some(),
            "test setup must begin with an executable child route"
        );
        assert!(
            router.route_session(parent_session_id).await.is_some(),
            "test setup must begin with a parent recording route alias"
        );

        let tore_down =
            teardown_active_vm_session_launch(&state, session_id, "terminal VM session response")
                .await
                .expect("teardown should succeed");

        assert!(tore_down, "active launch spec should be torn down");
        assert!(
            router.route_session(session_id).await.is_none(),
            "terminal launch teardown must forget the child route"
        );
        assert!(
            router.route_session(parent_session_id).await.is_none(),
            "terminal launch teardown must forget the parent route alias"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn teardown_active_vm_session_launch_captures_before_stop_or_delete_cleanup() {
        let log = create_test_log("teardown-active-captures-before-stop-delete");
        let _failure_log = FailureLog(log.clone());
        let temp = tempfile::tempdir().expect("inspection tempdir");
        let recordings_dir = temp.path().join("recordings");
        let config = crate::ServerConfig {
            recordings_dir: Some(recordings_dir.clone()),
            ..crate::ServerConfig::default()
        };
        let deps = crate::mock_dependencies::MockServerDependencies::new(config)
            .await
            .expect("mock deps");
        let mut state = deps.into_state();
        let presence = Arc::new(crate::executor_presence::ExecutorPresenceRegistry::new(
            crate::executor_presence::PresenceConfig::tight_for_tests(),
        ));
        let launcher = crate::vm_session_launcher::StubVmSessionLauncher::new(presence);
        state.vm_session_launcher = launcher.clone();

        let router = Arc::new(crate::executor_routing::StaticExecutorRouter::new());
        let session_id = "vm-session-stopped-before-launch-return";
        let parent_session_id = "parent-recording-stopped-session";
        let executor_id = "vm-stopped-session";
        let client: Arc<dyn crate::executor_routing::ExecutorPullClient> =
            Arc::new(InspectionCaptureStubClient {
                session_id: session_id.to_string(),
            });
        router
            .set_executor_route_alias_with_tenant(
                session_id,
                session_id,
                executor_id,
                DEFAULT_TENANT_ID,
                client.clone(),
            )
            .await;
        router
            .set_executor_route_alias_with_tenant(
                parent_session_id,
                session_id,
                executor_id,
                DEFAULT_TENANT_ID,
                client,
            )
            .await;
        state.executor_session_router =
            Some(router.clone() as Arc<dyn crate::executor_routing::ExecutorSessionRouter>);

        let mut request = sample_request(Some("capture stopped session"));
        request.parent_session_id = Some(parent_session_id.to_string());
        record_vm_session_state(
            &state,
            &request,
            session_id,
            DEFAULT_TENANT_ID,
            Some(DEFAULT_PROJECT_ID),
            VmSessionRecordUpdate::new(
                SessionStatus::Running,
                &[],
                VmSessionRecordMode::InsertOrUpdate,
            ),
        )
        .await;
        remember_active_vm_session_launch(&state, session_id, sample_launch_spec(executor_id))
            .await;

        assert!(
            teardown_active_vm_session_launch(&state, session_id, "stop/delete lifecycle")
                .await
                .expect("capture then teardown"),
            "active runtime must be torn down; log={} ",
            log.display()
        );
        assert_eq!(
            launcher.recorded_teardown_calls().await,
            vec![executor_id.to_string()],
            "provider teardown follows capture; log={}",
            log.display()
        );
        assert!(router.route_session(session_id).await.is_none());
        assert!(router.route_session(parent_session_id).await.is_none());

        let store = DurableSessionInspectionStore::new(&recordings_dir);
        let child = store
            .load(DEFAULT_TENANT_ID, session_id)
            .expect("load child after teardown")
            .expect("child capture exists");
        assert_eq!(child.diff().to_snapshot_id, "stop-after");
        let parent = store
            .load(DEFAULT_TENANT_ID, parent_session_id)
            .expect("load parent after teardown")
            .expect("parent capture exists");
        assert_eq!(parent.canonical_session_id(), session_id);
        assert_eq!(
            parent
                .file("src/lib.rs")
                .expect("captured file")
                .content()
                .expect("decode captured content")
                .expect("non-deleted content")
                .bytes,
            b"new\n"
        );
        append_test_log(
            &log,
            "stop/delete teardown captured child and parent before cleanup",
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn single_user_stop_capture_uses_default_tenant_storage_scope() {
        let log = create_test_log("single-user-stop-capture-default-tenant");
        let _failure_log = FailureLog(log.clone());
        let temp = tempfile::tempdir().expect("inspection tempdir");
        let recordings_dir = temp.path().join("recordings");
        let config = crate::ServerConfig {
            recordings_dir: Some(recordings_dir.clone()),
            deployment_mode: crate::config::DeploymentMode::SingleUser,
            ..crate::ServerConfig::default()
        };
        let deps = crate::mock_dependencies::MockServerDependencies::new(config)
            .await
            .expect("mock deps");
        let mut state = deps.into_state();
        let presence = Arc::new(crate::executor_presence::ExecutorPresenceRegistry::new(
            crate::executor_presence::PresenceConfig::tight_for_tests(),
        ));
        let launcher = crate::vm_session_launcher::StubVmSessionLauncher::new(presence);
        state.vm_session_launcher = launcher.clone();

        let router = Arc::new(crate::executor_routing::StaticExecutorRouter::new());
        let session_id = "vm-session-single-user-legacy-org";
        let parent_session_id = "parent-recording-single-user-legacy-org";
        let executor_id = "vm-single-user-legacy-org";
        let legacy_route_tenant = "legacy-local-org";
        let client: Arc<dyn crate::executor_routing::ExecutorPullClient> =
            Arc::new(InspectionCaptureStubClient {
                session_id: session_id.to_string(),
            });
        for route_session_id in [session_id, parent_session_id] {
            router
                .set_executor_route_alias_with_tenant(
                    route_session_id,
                    session_id,
                    executor_id,
                    legacy_route_tenant,
                    client.clone(),
                )
                .await;
        }
        state.executor_session_router =
            Some(router.clone() as Arc<dyn crate::executor_routing::ExecutorSessionRouter>);

        let mut request = sample_request(Some("capture legacy single-user tenant"));
        request.org_id = Some(legacy_route_tenant.to_string());
        request.parent_session_id = Some(parent_session_id.to_string());
        record_vm_session_state(
            &state,
            &request,
            session_id,
            legacy_route_tenant,
            Some(DEFAULT_PROJECT_ID),
            VmSessionRecordUpdate::new(
                SessionStatus::Running,
                &[],
                VmSessionRecordMode::InsertOrUpdate,
            ),
        )
        .await;
        remember_active_vm_session_launch(&state, session_id, sample_launch_spec(executor_id))
            .await;

        assert!(
            state
                .background_session_store
                .get_session_for_tenant(session_id, DEFAULT_TENANT_ID, true)
                .await
                .expect("read legacy single-user session")
                .is_some(),
            "single-user REST scope must own the legacy-labeled session; log={}",
            log.display()
        );
        assert!(
            teardown_active_vm_session_launch(&state, session_id, "single-user stop")
                .await
                .expect("capture then teardown"),
            "single-user runtime must be torn down; log={}",
            log.display()
        );

        let store = DurableSessionInspectionStore::new(&recordings_dir);
        for route_session_id in [session_id, parent_session_id] {
            let inspection = store
                .load(DEFAULT_TENANT_ID, route_session_id)
                .expect("load through single-user REST tenant")
                .expect("single-user terminal inspection exists");
            assert_eq!(inspection.canonical_session_id(), session_id);
            assert!(
                store
                    .load(legacy_route_tenant, route_session_id)
                    .expect("legacy route tenant lookup")
                    .is_none(),
                "capture must not be stranded under a tenant REST cannot resolve; log={}",
                log.display()
            );
        }
        assert_eq!(
            launcher.recorded_teardown_calls().await,
            vec![executor_id.to_string()]
        );
        assert!(router.route_session(session_id).await.is_none());
        assert!(router.route_session(parent_session_id).await.is_none());
        append_test_log(
            &log,
            "legacy single-user route tenant captured under the default REST tenant before teardown",
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn durable_inspection_teardown_failure_restores_spec_and_live_route_for_retry() {
        let log = create_test_log("teardown-failure-restores-live-binding");
        let _failure_log = FailureLog(log.clone());
        let deps =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock deps");
        let mut state = deps.into_state();
        let launcher = Arc::new(FailOnceTeardownLauncher {
            teardown_calls: AtomicUsize::new(0),
        });
        state.vm_session_launcher = launcher.clone();
        let router = Arc::new(crate::executor_routing::StaticExecutorRouter::new());
        let session_id = "vm-session-provider-retry";
        let parent_session_id = "parent-recording-provider-retry";
        let executor_id = "vm-provider-retry";
        let client: Arc<dyn crate::executor_routing::ExecutorPullClient> =
            Arc::new(RouteCleanupStubClient);
        router
            .set_executor_route_with_tenant(
                session_id,
                executor_id,
                DEFAULT_TENANT_ID,
                client.clone(),
            )
            .await;
        router
            .set_executor_route_alias_with_tenant(
                parent_session_id,
                session_id,
                executor_id,
                DEFAULT_TENANT_ID,
                client,
            )
            .await;
        state.executor_session_router =
            Some(router.clone() as Arc<dyn crate::executor_routing::ExecutorSessionRouter>);
        let mut request = sample_request(Some("provider retry"));
        request.parent_session_id = Some(parent_session_id.to_string());
        record_vm_session_state(
            &state,
            &request,
            session_id,
            DEFAULT_TENANT_ID,
            Some(DEFAULT_PROJECT_ID),
            VmSessionRecordUpdate::new(
                SessionStatus::Running,
                &[],
                VmSessionRecordMode::InsertOrUpdate,
            ),
        )
        .await;
        remember_active_vm_session_launch(&state, session_id, sample_launch_spec(executor_id))
            .await;

        let error = teardown_active_vm_session_launch(&state, session_id, "first stop")
            .await
            .expect_err("first provider teardown is injected to fail");
        assert!(error.contains("injected provider teardown failure"));
        assert!(
            state.active_vm_session_launches.lock().await.contains_key(session_id),
            "failed teardown must restore the launch spec for retry; log={}",
            log.display()
        );
        assert!(
            router.route_session(session_id).await.is_some(),
            "failed teardown must preserve the exact live route for retry; log={}",
            log.display()
        );
        assert!(router.route_session(parent_session_id).await.is_some());

        assert!(
            teardown_active_vm_session_launch(&state, session_id, "retry stop")
                .await
                .expect("retry provider teardown"),
            "retry must consume the restored launch spec; log={}",
            log.display()
        );
        assert_eq!(launcher.teardown_calls.load(Ordering::SeqCst), 2);
        assert!(router.route_session(session_id).await.is_none());
        assert!(router.route_session(parent_session_id).await.is_none());
        append_test_log(
            &log,
            "provider failure retained spec/route and the next stop reaped both",
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn durable_inspection_cancelled_teardown_continues_and_redundant_teardown_waits() {
        let log = create_test_log("cancelled-teardown-continues");
        let _failure_log = FailureLog(log.clone());
        let temp = tempfile::tempdir().expect("inspection tempdir");
        let recordings_dir = temp.path().join("recordings");
        let config = crate::ServerConfig {
            recordings_dir: Some(recordings_dir.clone()),
            ..crate::ServerConfig::default()
        };
        let deps = crate::mock_dependencies::MockServerDependencies::new(config)
            .await
            .expect("mock deps");
        let mut state = deps.into_state();
        let presence = Arc::new(crate::executor_presence::ExecutorPresenceRegistry::new(
            crate::executor_presence::PresenceConfig::tight_for_tests(),
        ));
        let launcher = crate::vm_session_launcher::StubVmSessionLauncher::new(presence);
        state.vm_session_launcher = launcher.clone();

        let router = Arc::new(crate::executor_routing::StaticExecutorRouter::new());
        let session_id = "vm-session-cancelled-teardown";
        let parent_session_id = "parent-recording-cancelled-teardown";
        let executor_id = "vm-cancelled-teardown";
        let (reached_tx, reached_rx) = tokio::sync::oneshot::channel();
        let client = Arc::new(PausingInspectionClient {
            inner: InspectionCaptureStubClient {
                session_id: session_id.to_string(),
            },
            reached_diff: std::sync::Mutex::new(Some(reached_tx)),
            release_diff: tokio::sync::Notify::new(),
        });
        for route_session_id in [session_id, parent_session_id] {
            router
                .set_executor_route_alias_with_tenant(
                    route_session_id,
                    session_id,
                    executor_id,
                    DEFAULT_TENANT_ID,
                    client.clone(),
                )
                .await;
        }
        state.executor_session_router =
            Some(router.clone() as Arc<dyn crate::executor_routing::ExecutorSessionRouter>);
        let mut request = sample_request(Some("cancel teardown caller"));
        request.parent_session_id = Some(parent_session_id.to_string());
        record_vm_session_state(
            &state,
            &request,
            session_id,
            DEFAULT_TENANT_ID,
            Some(DEFAULT_PROJECT_ID),
            VmSessionRecordUpdate::new(
                SessionStatus::Running,
                &[],
                VmSessionRecordMode::InsertOrUpdate,
            ),
        )
        .await;
        remember_active_vm_session_launch(&state, session_id, sample_launch_spec(executor_id))
            .await;

        let first_state = state.clone();
        let first = tokio::spawn(async move {
            teardown_active_vm_session_launch(&first_state, session_id, "cancelled caller").await
        });
        reached_rx.await.expect("capture reached executor diff RPC");
        let second_state = state.clone();
        let second = tokio::spawn(async move {
            teardown_active_vm_session_launch(&second_state, session_id, "redundant caller").await
        });
        tokio::time::sleep(Duration::from_millis(25)).await;
        assert!(
            !second.is_finished(),
            "redundant lifecycle call must wait for the capture owner; log={}",
            log.display()
        );
        first.abort();
        assert!(first.await.expect_err("outer teardown caller is cancelled").is_cancelled());
        client.release_diff.notify_waiters();
        assert!(
            !second
                .await
                .expect("join redundant teardown caller")
                .expect("redundant teardown result"),
            "the detached owner must consume the spec exactly once; log={}",
            log.display()
        );

        assert_eq!(
            launcher.recorded_teardown_calls().await,
            vec![executor_id.to_string()]
        );
        assert!(router.route_session(session_id).await.is_none());
        assert!(router.route_session(parent_session_id).await.is_none());
        assert!(
            DurableSessionInspectionStore::new(&recordings_dir)
                .load(DEFAULT_TENANT_ID, parent_session_id)
                .expect("load capture after caller cancellation")
                .is_some(),
            "capture/publication and teardown must outlive the cancelled HTTP caller"
        );
        append_test_log(
            &log,
            "cancelled caller detached safely; redundant caller waited; capture and teardown completed once",
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn timed_out_terminal_inspection_still_tears_down_runtime() {
        let log = create_test_log("timed-out-terminal-inspection-teardown");
        let _failure_log = FailureLog(log.clone());
        let temp = tempfile::tempdir().expect("inspection tempdir");
        let recordings_dir = temp.path().join("recordings");
        let config = crate::ServerConfig {
            recordings_dir: Some(recordings_dir.clone()),
            ..crate::ServerConfig::default()
        };
        let deps = crate::mock_dependencies::MockServerDependencies::new(config)
            .await
            .expect("mock deps");
        let mut state = deps.into_state();
        let presence = Arc::new(crate::executor_presence::ExecutorPresenceRegistry::new(
            crate::executor_presence::PresenceConfig::tight_for_tests(),
        ));
        let launcher = crate::vm_session_launcher::StubVmSessionLauncher::new(presence);
        state.vm_session_launcher = launcher.clone();

        let router = Arc::new(crate::executor_routing::StaticExecutorRouter::new());
        let session_id = "vm-session-wedged-inspection";
        let parent_session_id = "parent-recording-wedged-inspection";
        let executor_id = "vm-wedged-inspection";
        let client: Arc<dyn crate::executor_routing::ExecutorPullClient> =
            Arc::new(HangingInspectionClient);
        for route_session_id in [session_id, parent_session_id] {
            router
                .set_executor_route_alias_with_tenant(
                    route_session_id,
                    session_id,
                    executor_id,
                    DEFAULT_TENANT_ID,
                    client.clone(),
                )
                .await;
        }
        state.executor_session_router =
            Some(router.clone() as Arc<dyn crate::executor_routing::ExecutorSessionRouter>);
        let mut request = sample_request(Some("wedged inspection"));
        request.parent_session_id = Some(parent_session_id.to_string());
        record_vm_session_state(
            &state,
            &request,
            session_id,
            DEFAULT_TENANT_ID,
            Some(DEFAULT_PROJECT_ID),
            VmSessionRecordUpdate::new(
                SessionStatus::Running,
                &[],
                VmSessionRecordMode::InsertOrUpdate,
            ),
        )
        .await;
        remember_active_vm_session_launch(&state, session_id, sample_launch_spec(executor_id))
            .await;

        let started = Instant::now();
        assert!(
            teardown_active_vm_session_launch_with_capture_timeout(
                &state,
                session_id,
                "timed-out inspection",
                Duration::from_millis(25),
            )
            .await
            .expect("teardown after timed-out capture"),
            "active provider resource must still be reaped; log={}",
            log.display()
        );
        // Nothing else in this path has a timeout (`await_lifecycle_task` just awaits
        // the join handle), and `HangingInspectionClient` is `std::future::pending()`,
        // so the alternative this rules out is the capture running under
        // TERMINAL_INSPECTION_CAPTURE_TIMEOUT instead of the 25 ms argument. Compare
        // against that bound rather than a flat second: the surrounding teardown work
        // is unbounded by the capture deadline and took longer than a second on a
        // contended runner.
        let elapsed = started.elapsed();
        let bound = TERMINAL_INSPECTION_CAPTURE_TIMEOUT / 4;
        assert!(
            elapsed < bound,
            "capture deadline did not bound the real teardown path; elapsed={elapsed:?}, \
             bound={bound:?}, log={}",
            log.display()
        );
        assert_eq!(
            launcher.recorded_teardown_calls().await,
            vec![executor_id.to_string()]
        );
        assert!(router.route_session(session_id).await.is_none());
        assert!(router.route_session(parent_session_id).await.is_none());
        let store = DurableSessionInspectionStore::new(&recordings_dir);
        assert!(
            store.load(DEFAULT_TENANT_ID, session_id).is_err(),
            "timed-out capture reservation must prevent host-local fallback"
        );
        assert!(
            store.load(DEFAULT_TENANT_ID, parent_session_id).is_err(),
            "timed-out parent reservation must prevent stale fallback"
        );
        append_test_log(
            &log,
            "capture deadline fired before unconditional route/provider cleanup",
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn terminal_vm_session_cleanup_removes_parent_route_after_capture_boundary() {
        let log = create_test_log("terminal-cleanup-request-parent-fallback");
        let _failure_log = FailureLog(log.clone());
        let deps =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock deps");
        let mut state = deps.into_state();
        let presence = Arc::new(crate::executor_presence::ExecutorPresenceRegistry::new(
            crate::executor_presence::PresenceConfig::tight_for_tests(),
        ));
        let launcher = crate::vm_session_launcher::StubVmSessionLauncher::new(presence);
        state.vm_session_launcher = launcher.clone();

        let router = Arc::new(crate::executor_routing::StaticExecutorRouter::new());
        let client: Arc<dyn crate::executor_routing::ExecutorPullClient> =
            Arc::new(RouteCleanupStubClient);
        let session_id = "vm-session-terminal-preserve-route";
        let parent_session_id = "parent-recording-terminal-preserve-route";
        let executor_id = "vm-terminal-preserve-route";
        router.set_executor_route(session_id, executor_id, client.clone()).await;
        router
            .set_executor_route_alias(parent_session_id, session_id, executor_id, client)
            .await;
        state.executor_session_router =
            Some(router.clone() as Arc<dyn crate::executor_routing::ExecutorSessionRouter>);

        let mut request = sample_request(Some("review focus"));
        request.parent_session_id = Some(parent_session_id.to_string());
        record_vm_session_state(
            &state,
            &request,
            session_id,
            DEFAULT_TENANT_ID,
            Some(DEFAULT_PROJECT_ID),
            VmSessionRecordUpdate::new(
                SessionStatus::Running,
                &[],
                VmSessionRecordMode::InsertOrUpdate,
            ),
        )
        .await;
        remember_active_vm_session_launch(&state, session_id, sample_launch_spec(executor_id))
            .await;
        state
            .background_session_store
            .delete_session(session_id)
            .await
            .expect("remove persisted metadata to exercise request-owned alias cleanup");

        let tore_down = finalize_terminal_vm_session_launch(
            &state,
            DEFAULT_TENANT_ID,
            DEFAULT_TENANT_ID,
            session_id,
            executor_id,
            &request,
            "terminal VM session response",
        )
        .await
        .expect("teardown should succeed");

        assert!(tore_down, "active launch spec should be torn down");
        assert_eq!(
            launcher.recorded_teardown_calls().await,
            vec![executor_id.to_string()],
            "terminal cleanup must still tear down the VM/container resource"
        );
        assert!(
            router.route_session(session_id).await.is_none(),
            "terminal cleanup must remove the child route because the VM/container was torn down"
        );
        assert!(
            router.route_session(parent_session_id).await.is_none(),
            "terminal cleanup must remove the request-owned parent alias even when persisted metadata is unavailable; log={}",
            log.display()
        );
        append_test_log(
            &log,
            "request-declared parent fallback cleaned both terminal routes",
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn teardown_active_vm_session_launch_preserves_rebound_parent_alias() {
        let deps =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock deps");
        let mut state = deps.into_state();
        let presence = Arc::new(crate::executor_presence::ExecutorPresenceRegistry::new(
            crate::executor_presence::PresenceConfig::tight_for_tests(),
        ));
        state.vm_session_launcher =
            crate::vm_session_launcher::StubVmSessionLauncher::new(presence);

        let router = Arc::new(crate::executor_routing::StaticExecutorRouter::new());
        let client: Arc<dyn crate::executor_routing::ExecutorPullClient> =
            Arc::new(RouteCleanupStubClient);
        let old_session_id = "vm-session-old-child";
        let old_executor_id = "vm-old-executor";
        let new_session_id = "vm-session-new-child";
        let new_executor_id = "vm-new-executor";
        let parent_session_id = "parent-recording-rebound-alias";

        router.set_executor_route(old_session_id, old_executor_id, client.clone()).await;
        router
            .set_executor_route_alias(parent_session_id, new_session_id, new_executor_id, client)
            .await;
        state.executor_session_router =
            Some(router.clone() as Arc<dyn crate::executor_routing::ExecutorSessionRouter>);

        let mut request = sample_request(Some("review focus"));
        request.parent_session_id = Some(parent_session_id.to_string());
        record_vm_session_state(
            &state,
            &request,
            old_session_id,
            DEFAULT_TENANT_ID,
            Some(DEFAULT_PROJECT_ID),
            VmSessionRecordUpdate::new(
                SessionStatus::Running,
                &[],
                VmSessionRecordMode::InsertOrUpdate,
            ),
        )
        .await;
        remember_active_vm_session_launch(
            &state,
            old_session_id,
            sample_launch_spec(old_executor_id),
        )
        .await;

        let tore_down = teardown_active_vm_session_launch(
            &state,
            old_session_id,
            "terminal VM session response",
        )
        .await
        .expect("teardown should succeed");

        assert!(tore_down, "old launch spec should be torn down");
        assert!(
            router.route_session(old_session_id).await.is_none(),
            "old child route should be removed"
        );
        match router.route_session(parent_session_id).await {
            Some(crate::executor_routing::ExecutorRoute::Executor {
                executor_id,
                executor_session_id,
                ..
            }) => {
                assert_eq!(executor_id, new_executor_id);
                assert_eq!(executor_session_id, new_session_id);
            }
            other => panic!("rebound parent alias should survive old child teardown: {other:?}"),
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn teardown_active_vm_session_launch_preserves_same_executor_rebound_parent_alias() {
        let deps =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock deps");
        let mut state = deps.into_state();
        let presence = Arc::new(crate::executor_presence::ExecutorPresenceRegistry::new(
            crate::executor_presence::PresenceConfig::tight_for_tests(),
        ));
        state.vm_session_launcher =
            crate::vm_session_launcher::StubVmSessionLauncher::new(presence);

        let router = Arc::new(crate::executor_routing::StaticExecutorRouter::new());
        let client: Arc<dyn crate::executor_routing::ExecutorPullClient> =
            Arc::new(RouteCleanupStubClient);
        let old_session_id = "vm-session-old-child-same-executor";
        let new_session_id = "vm-session-new-child-same-executor";
        let shared_executor_id = "vm-shared-executor";
        let parent_session_id = "parent-recording-rebound-alias-same-executor";

        router
            .set_executor_route(old_session_id, shared_executor_id, client.clone())
            .await;
        router
            .set_executor_route_alias(
                parent_session_id,
                new_session_id,
                shared_executor_id,
                client,
            )
            .await;
        state.executor_session_router =
            Some(router.clone() as Arc<dyn crate::executor_routing::ExecutorSessionRouter>);

        let mut request = sample_request(Some("review focus"));
        request.parent_session_id = Some(parent_session_id.to_string());
        record_vm_session_state(
            &state,
            &request,
            old_session_id,
            DEFAULT_TENANT_ID,
            Some(DEFAULT_PROJECT_ID),
            VmSessionRecordUpdate::new(
                SessionStatus::Running,
                &[],
                VmSessionRecordMode::InsertOrUpdate,
            ),
        )
        .await;
        remember_active_vm_session_launch(
            &state,
            old_session_id,
            sample_launch_spec(shared_executor_id),
        )
        .await;

        let tore_down = teardown_active_vm_session_launch(
            &state,
            old_session_id,
            "terminal VM session response",
        )
        .await
        .expect("teardown should succeed");

        assert!(tore_down, "old launch spec should be torn down");
        assert!(
            router.route_session(old_session_id).await.is_none(),
            "old child route should be removed"
        );
        match router.route_session(parent_session_id).await {
            Some(crate::executor_routing::ExecutorRoute::Executor {
                executor_id,
                executor_session_id,
                ..
            }) => {
                assert_eq!(executor_id, shared_executor_id);
                assert_eq!(
                    executor_session_id, new_session_id,
                    "parent alias must still point at the new child session on the same executor"
                );
            }
            other => panic!(
                "same-executor rebound parent alias should survive old child teardown: {other:?}"
            ),
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn teardown_active_vm_session_launch_preserves_rebound_canonical_route() {
        let log = create_test_log("teardown-preserves-rebound-canonical-route");
        let _failure_log = FailureLog(log.clone());
        let deps =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock deps");
        let mut state = deps.into_state();
        let presence = Arc::new(crate::executor_presence::ExecutorPresenceRegistry::new(
            crate::executor_presence::PresenceConfig::tight_for_tests(),
        ));
        let launcher = crate::vm_session_launcher::StubVmSessionLauncher::new(presence);
        state.vm_session_launcher = launcher.clone();

        let router = Arc::new(crate::executor_routing::StaticExecutorRouter::new());
        let route_key = "vm-session-rebound-canonical-key";
        let replacement_child = "vm-session-replacement-canonical-owner";
        let old_executor = "vm-old-canonical-executor";
        let replacement_executor = "vm-new-canonical-executor";
        let client: Arc<dyn crate::executor_routing::ExecutorPullClient> =
            Arc::new(RouteCleanupStubClient);
        router
            .set_executor_route_alias_with_tenant(
                route_key,
                replacement_child,
                replacement_executor,
                DEFAULT_TENANT_ID,
                client,
            )
            .await;
        state.executor_session_router =
            Some(router.clone() as Arc<dyn crate::executor_routing::ExecutorSessionRouter>);
        remember_active_vm_session_launch(&state, route_key, sample_launch_spec(old_executor))
            .await;

        assert!(
            teardown_active_vm_session_launch(&state, route_key, "rebound canonical cleanup")
                .await
                .expect("old provider teardown succeeds"),
            "old launch must still release its provider resource; log={}",
            log.display()
        );
        assert_eq!(
            launcher.recorded_teardown_calls().await,
            vec![old_executor.to_string()]
        );
        match router.route_session(route_key).await {
            Some(ExecutorRoute::Executor {
                executor_id,
                executor_session_id,
                ..
            }) => {
                assert_eq!(executor_id, replacement_executor);
                assert_eq!(executor_session_id, replacement_child);
            }
            other => panic!(
                "replacement canonical binding must survive old teardown: {other:?}; log={}",
                log.display()
            ),
        }
        append_test_log(
            &log,
            "old provider was reaped without deleting the rebound canonical route",
        );
    }

    /// Lifecycle regression: a second teardown for the same session id MUST
    /// NOT unconditionally forget executor routes that have since been
    /// re-registered by a different live session.
    ///
    /// Scenario:
    ///   1. Session A finishes (terminal response) and its launch teardown
    ///      runs once: the spec is removed and the conditional-forget cleans
    ///      up the parent alias because executor_id matches.
    ///   2. Session B launches with the same `parent_session_id` and
    ///      registers the alias under a different live executor (vm-Y).
    ///   3. A redundant teardown for session A fires (e.g. follow-up
    ///      `DELETE /sessions/A`). The spec is now `None`, but session A's
    ///      row still records `parent_session_ids=[parent_p]`.
    ///
    /// Without the fix the second teardown takes the "unconditional forget"
    /// branch (because there is no expected_executor_id) and removes
    /// session B's freshly-registered alias, breaking executor dispatch for
    /// session B's `/api/v1/sessions/{parent}/diff` reads and forcing them
    /// through the host-local fallback — which can expose the wrong tenant's
    /// AgentHarborFS state if the host happens to hold a stale local mirror under
    /// the same parent id.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn redundant_teardown_after_spec_drained_preserves_new_owner_parent_alias() {
        let deps =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock deps");
        let mut state = deps.into_state();
        let presence = Arc::new(crate::executor_presence::ExecutorPresenceRegistry::new(
            crate::executor_presence::PresenceConfig::tight_for_tests(),
        ));
        state.vm_session_launcher =
            crate::vm_session_launcher::StubVmSessionLauncher::new(presence);

        let router = Arc::new(crate::executor_routing::StaticExecutorRouter::new());
        let client: Arc<dyn crate::executor_routing::ExecutorPullClient> =
            Arc::new(RouteCleanupStubClient);
        let old_session_id = "vm-session-old-after-terminal";
        let new_session_id = "vm-session-new-owner";
        let new_executor_id = "vm-new-owner-executor";
        let parent_session_id = "parent-recording-double-teardown";

        // Pre-condition: session A's row still records the parent alias even
        // though its launch already completed and its routes were cleaned up.
        let mut old_request = sample_request(Some("terminal session"));
        old_request.parent_session_id = Some(parent_session_id.to_string());
        record_vm_session_state(
            &state,
            &old_request,
            old_session_id,
            DEFAULT_TENANT_ID,
            Some(DEFAULT_PROJECT_ID),
            VmSessionRecordUpdate::new(
                SessionStatus::Completed,
                &[],
                VmSessionRecordMode::InsertOrUpdate,
            ),
        )
        .await;

        // No active launch spec for session A — the first teardown already
        // drained it.

        // A different live session (B) now owns the parent alias.
        router
            .set_executor_route_alias(parent_session_id, new_session_id, new_executor_id, client)
            .await;
        state.executor_session_router =
            Some(router.clone() as Arc<dyn crate::executor_routing::ExecutorSessionRouter>);

        let tore_down = teardown_active_vm_session_launch(
            &state,
            old_session_id,
            "redundant delete after terminal teardown",
        )
        .await
        .expect("redundant teardown should succeed");

        assert!(
            !tore_down,
            "redundant teardown for an already-drained session must report no spec was reaped"
        );
        match router.route_session(parent_session_id).await {
            Some(crate::executor_routing::ExecutorRoute::Executor {
                executor_id,
                executor_session_id,
                ..
            }) => {
                assert_eq!(
                    executor_id, new_executor_id,
                    "parent alias must continue to point at the new owner's executor"
                );
                assert_eq!(
                    executor_session_id, new_session_id,
                    "parent alias must continue to point at the new owner's child session"
                );
            }
            other => panic!(
                "redundant teardown after a drained spec must not forget the new owner's \
                 parent alias: {other:?}"
            ),
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn route_only_teardown_forgets_self_binding_but_preserves_rebound_child() {
        let log = create_test_log("route-only-teardown-binding-check");
        let _failure_log = FailureLog(log.clone());
        let deps =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock deps");
        let mut state = deps.into_state();
        let router = Arc::new(crate::executor_routing::StaticExecutorRouter::new());
        let client: Arc<dyn crate::executor_routing::ExecutorPullClient> =
            Arc::new(RouteCleanupStubClient);
        let route_key = "route-only-canonical-session";

        router
            .set_executor_route(route_key, "route-only-executor", client.clone())
            .await;
        state.executor_session_router =
            Some(router.clone() as Arc<dyn crate::executor_routing::ExecutorSessionRouter>);

        assert!(
            !teardown_active_vm_session_launch(&state, route_key, "route-only stop")
                .await
                .expect("route-only teardown succeeds"),
            "route-only teardown must not report a provider resource; log={}",
            log.display()
        );
        assert!(
            router.route_session(route_key).await.is_none(),
            "a self-bound route without a launch spec must be reaped; log={}",
            log.display()
        );

        router
            .set_executor_route_alias(
                route_key,
                "replacement-child",
                "replacement-executor",
                client,
            )
            .await;
        assert!(
            !teardown_active_vm_session_launch(&state, route_key, "redundant route-only stop")
                .await
                .expect("redundant route-only teardown succeeds"),
            "redundant teardown must still report no provider resource; log={}",
            log.display()
        );
        match router.route_session(route_key).await {
            Some(ExecutorRoute::Executor {
                executor_id,
                executor_session_id,
                ..
            }) => {
                assert_eq!(executor_id, "replacement-executor");
                assert_eq!(executor_session_id, "replacement-child");
            }
            other => panic!(
                "a route rebound to another child must survive route-only teardown: {other:?}; \
                 log={}",
                log.display()
            ),
        }
        append_test_log(
            &log,
            "route-only cleanup removed the self binding and preserved the rebound child",
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn task_launch_params_preserve_vm_session_prompt() {
        let mut request = sample_request(Some("full review prompt"));
        request.task_label = Some("ah review security reviewer".to_string());
        let params = task_launch_params_for_request("vm-session-1", &request);
        assert_eq!(params.session_id, "vm-session-1");
        assert_eq!(params.prompt, "full review prompt");
        let labels: HashMap<String, String> =
            serde_json::from_str(params.labels.as_deref().expect("labels json"))
                .expect("labels should be structured JSON");
        assert_eq!(
            labels.get(OWNER_REST_BASE_URL_LABEL).map(String::as_str),
            Some("http://127.0.0.1:3001")
        );

        let fallback = task_launch_params_for_request("vm-session-2", &sample_request(None));
        assert_eq!(fallback.prompt, "VM session: claude");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn session_task_prompt_uses_task_label_without_changing_execution_prompt() {
        let mut request = sample_request(Some("full review prompt with generated context"));
        request.task_label = Some(" ah review security reviewer ".to_string());

        assert_eq!(
            session_task_prompt_for_request(&request),
            "ah review security reviewer",
            "monitoring metadata should use the concise label"
        );

        let PullRpcRequest::ExecuteAgent { prompt, .. } =
            execute_agent_request_for_launch(&request, "vm-session-review")
        else {
            panic!("expected ExecuteAgent request");
        };
        assert_eq!(
            prompt.as_deref(),
            Some("full review prompt with generated context"),
            "the remote agent must still receive the full execution prompt"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn execute_agent_request_preserves_acp_stdio_command() {
        let mut request = sample_request(Some("review focus"));
        request.agent = "acp".to_string();
        request.acp_agent_cmd =
            Some("mock-agent --scenario '/workspace/security review.yaml'".to_string());

        let PullRpcRequest::ExecuteAgent {
            agent,
            acp_agent_cmd,
            ..
        } = execute_agent_request_for_launch(&request, "vm-session-acp")
        else {
            panic!("expected ExecuteAgent request");
        };

        assert_eq!(agent, "acp");
        assert_eq!(
            acp_agent_cmd.as_deref(),
            Some("mock-agent --scenario '/workspace/security review.yaml'"),
            "VM/devcontainer ACP launches must carry the requested stdio command to the executor"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn parent_session_ids_preserve_remote_executor_parent_link() {
        let mut request = sample_request(Some("review focus"));
        request.parent_session_id = Some(" parent-session ".to_string());

        assert_eq!(
            parent_session_ids_for_request(&request),
            vec!["parent-session"]
        );

        request.parent_session_id = Some("   ".to_string());
        assert!(parent_session_ids_for_request(&request).is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn executor_route_session_ids_trim_and_dedupe_parent_alias() {
        let log = create_test_log("executor-route-id-bounds");
        let _failure_log = FailureLog(log.clone());
        let mut request = sample_request(Some("review focus"));
        request.parent_session_id = Some(" parent-session ".to_string());

        assert_eq!(
            executor_route_session_ids_for_request("vm-session", &request),
            Ok(vec!["vm-session".to_string(), "parent-session".to_string()])
        );

        request.parent_session_id = Some(" vm-session ".to_string());
        assert_eq!(
            executor_route_session_ids_for_request("vm-session", &request),
            Ok(vec!["vm-session".to_string()])
        );

        request.parent_session_id = Some("   ".to_string());
        assert_eq!(
            executor_route_session_ids_for_request("vm-session", &request),
            Ok(vec!["vm-session".to_string()])
        );

        request.parent_session_id = Some("x".repeat(1_025));
        assert!(
            executor_route_session_ids_for_request("vm-session", &request).is_err(),
            "oversized parent aliases must fail before cloning into the route set"
        );

        let mut bounded = vec!["vm-session".to_string()];
        for index in 1..MAX_ROUTE_ALIASES {
            push_unique_inspection_route_id(&mut bounded, &format!("parent-{index}"))
                .expect("aliases through the hard ceiling are accepted");
        }
        assert!(
            push_unique_inspection_route_id(&mut bounded, "one-parent-too-many").is_err(),
            "the route set must reject an alias before cloning beyond its hard ceiling"
        );
        append_test_log(
            &log,
            "route aliases were trimmed, deduplicated, and bounded before cloning",
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn task_labels_prefer_host_owner_url_over_guest_callback_url() {
        let mut request = sample_request(Some("review focus"));
        request.server_url = "http://10.0.2.2:3001".to_string();
        request.owner_rest_base_url = Some("http://127.0.0.1:3001".to_string());

        let labels = task_labels_for_request(&request);

        assert_eq!(
            labels.get(OWNER_REST_BASE_URL_LABEL).map(String::as_str),
            Some("http://127.0.0.1:3001")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn execute_agent_request_preserves_requested_snapshot_provider() {
        let req = sample_request(Some("review focus"));

        let PullRpcRequest::ExecuteAgent {
            session_id,
            fs_snapshots,
            cwd,
            output_files,
            ..
        } = execute_agent_request_for_launch(&req, "vm-session-agentharborfs")
        else {
            panic!("expected ExecuteAgent request");
        };

        assert_eq!(session_id.as_deref(), Some("vm-session-agentharborfs"));
        assert_eq!(fs_snapshots.as_deref(), Some("auto"));
        assert_eq!(cwd.as_deref(), Some("/home/agent/agent-harbor"));
        assert!(output_files.is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn enrollment_timeout_defaults_to_bootstrap_token_lifetime() {
        let mut req = sample_request(Some("review focus"));
        req.enrollment_timeout_ms = None;

        assert_eq!(
            enrollment_timeout_for_request_at(&req, 1_600, 1_000),
            Some(Duration::from_secs(600))
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn enrollment_timeout_preserves_shorter_explicit_override() {
        let mut req = sample_request(Some("review focus"));
        req.enrollment_timeout_ms = Some(42);

        assert_eq!(
            enrollment_timeout_for_request_at(&req, 1_600, 1_000),
            Some(Duration::from_millis(42))
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn enrollment_timeout_caps_explicit_override_at_bootstrap_token_expiry() {
        let mut req = sample_request(Some("review focus"));
        req.enrollment_timeout_ms = Some(600_000);

        assert_eq!(
            enrollment_timeout_for_request_at(&req, 1_001, 1_000),
            Some(Duration::from_secs(1))
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn await_enrollment_without_timeout_waits_for_late_registration() {
        let registry = crate::executor_presence::ExecutorPresenceRegistry::new(
            crate::executor_presence::PresenceConfig::tight_for_tests(),
        );
        let vm_id = "vm-late-enroll";

        tokio::time::timeout(Duration::from_millis(250), async {
            tokio::join!(
                await_enrollment(&registry, vm_id, &PresenceScope::Unscoped, None, None),
                async {
                    tokio::time::sleep(Duration::from_millis(120)).await;
                    registry.register(vm_id, vm_id, Instant::now()).await;
                }
            )
            .0
        })
        .await
        .expect("unbounded enrollment wait should return after registration")
        .expect("late registration should satisfy await_enrollment");
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn await_enrollment_with_explicit_timeout_still_fails_when_absent() {
        let registry = crate::executor_presence::ExecutorPresenceRegistry::new(
            crate::executor_presence::PresenceConfig::tight_for_tests(),
        );

        let err = await_enrollment(
            &registry,
            "vm-never-enrolls",
            &PresenceScope::Unscoped,
            Some(Duration::from_millis(1)),
            None,
        )
        .await
        .expect_err("explicit timeout should fail when no executor registers");

        assert!(
            matches!(err, AwaitEnrollmentError::Timeout(ref detail) if detail.contains("VM did not enroll within timeout")),
            "timeout error should stay actionable, got: {err:?}"
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn await_enrollment_stops_when_active_launch_is_cancelled() {
        let deps =
            crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig::default())
                .await
                .expect("mock deps");
        let state = deps.into_state();
        let registry = crate::executor_presence::ExecutorPresenceRegistry::new(
            crate::executor_presence::PresenceConfig::tight_for_tests(),
        );
        let session_id = "vm-session-cancelled-before-enrollment";
        remember_active_vm_session_launch(
            &state,
            session_id,
            sample_launch_spec("vm-cancelled-before-enrollment"),
        )
        .await;

        let wait = await_enrollment(
            &registry,
            "vm-cancelled-before-enrollment",
            &PresenceScope::Unscoped,
            Some(Duration::from_secs(30)),
            Some(EnrollmentCancellationWatch {
                state: &state,
                session_id,
            }),
        );
        let cancel = async {
            tokio::time::sleep(Duration::from_millis(120)).await;
            state.active_vm_session_launches.lock().await.remove(session_id);
        };

        let (err, _) = tokio::time::timeout(Duration::from_millis(600), async {
            tokio::join!(wait, cancel)
        })
        .await
        .expect("enrollment wait should observe cancellation before the long timeout");
        let err = err.expect_err("cancellation should fail the enrollment wait");

        assert!(
            matches!(err, AwaitEnrollmentError::Cancelled(ref detail)
                if detail.contains(session_id)
                    && detail.contains("vm-cancelled-before-enrollment")),
            "cancellation error should name the session and VM, got: {err:?}"
        );
    }
}
