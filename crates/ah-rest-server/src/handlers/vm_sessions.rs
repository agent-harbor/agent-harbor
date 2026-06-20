// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LR3 `POST /api/v1/vm-sessions/launch` — co-located VM-session launch.
//!
//! See `specs/Public/Legacy-Retirement-Integration.plan.org §LR3`.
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
//! The actual session-dispatch step (sending `ExecuteAgent` over the
//! QUIC channel) is the caller's responsibility once this endpoint
//! reports `ready`. The endpoint returns synchronously when the VM
//! either enrolls (`"ready"`), the wait times out (`"timeout"`), or
//! the launcher reports a boot error (`"error"`).

use std::time::{Duration, Instant};

use ah_local_db::TenantContext;
use axum::{Extension, Json, extract::State, http::StatusCode, response::IntoResponse};
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use crate::enrollment::tokens::BootstrapTokenScope;
use crate::executor_presence::ExecutorPresence;
use crate::state::AppState;
use crate::vm_session_launcher::VmLaunchSpec;

use ah_executor_control_proto::{PullRpcRequest, PullRpcResponse};

/// How long the handler waits for the in-VM daemon to register in
/// [`crate::executor_presence::ExecutorPresenceRegistry`] before
/// returning `status = "timeout"`. The LR2 plan-spec calls out 60 s
/// for the production path; the request may shorten via
/// `enrollment_timeout_ms` for tests.
const DEFAULT_ENROLLMENT_TIMEOUT_MS: u64 = 60_000;

/// How often the await-enrollment loop polls the presence registry.
const ENROLLMENT_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Default project id stamped onto a minted bootstrap token.
const DEFAULT_PROJECT_ID: &str = "ah-local-default";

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
    /// presence-registry key, and the response.
    pub vm_name: String,
    /// Agent kind (`"claude"`, `"codex"`, …) — echoed back to the
    /// caller for symmetry but the dispatch step is its own RPC.
    pub agent: String,
    /// Natural-language prompt. Forwarded to the agent invocation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// Working directory inside the VM. `None` lets the in-VM agent
    /// pick its default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Optional model override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Base URL the in-VM daemon will dial back to for REST JWT
    /// redemption (`POST /api/v1/executors/enroll`). Typically the
    /// same daemon's public REST address.
    pub server_url: String,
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
    /// Legacy tenant hint from older local launchers. The server ignores
    /// this field and derives tenant scope from the authenticated
    /// request context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<String>,
    /// Project id stamped into the JWT scope. Falls back to
    /// `"ah-local-default"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Override for the enrollment-await window in milliseconds.
    /// Tests use this to shorten the 60 s default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enrollment_timeout_ms: Option<u64>,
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

/// `POST /api/v1/vm-sessions/launch` — co-locate mint + boot + await.
///
/// OpenAPI schema for this endpoint is omitted at LR3 — the wire shapes
/// here use `Option<T>` + `String` only, which the generic `serde_json`
/// surface in the OpenAPI doc covers. A typed `ToSchema` pass lands
/// alongside the broader OpenAPI refactor in a follow-up.
pub async fn launch(
    Extension(tenant_ctx): Extension<TenantContext>,
    State(state): State<AppState>,
    Json(req): Json<VmSessionLaunchRequest>,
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

    // Durable-Execution-State-and-HA M8 (§4 admission control + degraded-mode
    // matrix). A NEW session launch is cost-bearing work: when the
    // DB-saturation signal has crossed the shed threshold — i.e. BEFORE the
    // primary's connection budget is exhausted — we SHED the launch instead of
    // half-creating it under saturation. Safety/control ops (stop/terminate,
    // auth, membership, reconcile) run through their own reserved capacity and
    // are never gated here. When no gate is installed (single-node local mode /
    // tests) every launch is admitted.
    if let Some(gate) = state.admission.as_ref() {
        if !gate.admit(ah_local_db::OperationClass::NewWork).is_admitted() {
            let sat = gate.saturation();
            warn!(
                vm_id = %req.vm_name,
                occupancy = sat.occupancy,
                in_use = sat.in_use,
                max = sat.max,
                "M8: shedding NEW session launch — DB saturation crossed the shed \
                 threshold before connection-budget exhaustion (stop/terminate + \
                 auth/membership + reconcile keep their reserved capacity)"
            );
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(VmSessionErrorBody {
                    error: "admission_shed".to_string(),
                    detail: format!(
                        "control plane is shedding new launches under database saturation \
                         (occupancy {:.0}% of the request budget); retry shortly — \
                         existing sessions and stop/terminate stay available",
                        sat.occupancy * 100.0
                    ),
                }),
            )
                .into_response();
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
    let tenant_id = tenant_ctx.tenant_id().as_str().to_string();
    let project_id = Some(req.project_id.clone().unwrap_or_else(|| DEFAULT_PROJECT_ID.to_string()));
    let scope = BootstrapTokenScope {
        vm_id: req.vm_name.clone(),
        tenant_id: tenant_id.clone(),
        project_id: project_id.clone(),
        feature_set_hint: vec![],
        expires_at: None,
    };
    let minted = match service.token_issuer.mint(scope) {
        Ok(m) => m,
        Err(e) => {
            warn!(error = %e, vm_id = %req.vm_name, "mint bootstrap token failed");
            return err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "mint_failed",
                format!("mint bootstrap token: {e}"),
            );
        }
    };

    // (2) Hand the JWT to the pluggable launcher (CLI-side wiring
    //     stages the share + boots the VM).
    let spec = VmLaunchSpec {
        vm_orchestrator: req.vm_orchestrator.clone(),
        vm_name: req.vm_name.clone(),
        bootstrap_jwt: minted.token.clone(),
        bootstrap_jti: minted.jti.clone(),
        server_url: req.server_url.clone(),
        fleet_url: req.fleet_url.clone(),
        server_ca_pin_sha256: req.server_ca_pin_sha256.clone(),
        tenant_id: tenant_id.clone(),
        project_id: project_id.clone(),
    };
    if let Err(detail) = state.vm_session_launcher.launch(&spec).await {
        warn!(error = %detail, vm_id = %req.vm_name, "VmSessionLauncher::launch failed");
        // Boot errors come back as 200 + `status="error"` so the CLI
        // can surface the launcher's diagnostic verbatim without
        // re-encoding it as an HTTP error envelope.  Misconfigured
        // launchers (i.e. the `UnconfiguredVmSessionLauncher`) also
        // land here; the message in `detail` makes the configuration
        // gap obvious.
        let body = VmSessionLaunchResponse {
            session_id: format!("vm-session-{}", req.vm_name),
            executor_id: req.vm_name.clone(),
            status: "error".to_string(),
            bootstrap_jti: minted.jti,
            detail,
            exit_code: None,
            stdout: None,
            stderr: None,
        };
        return (StatusCode::OK, Json(body)).into_response();
    }

    // (3) Await the in-VM daemon's enrollment via the LIVE presence
    //     registry. Because the launcher and the handler share the
    //     same `AppState`, the registry the in-VM daemon's
    //     `/executors/enroll` redemption writes into is the SAME one
    //     we poll here — no cross-process synchronization needed.
    let timeout =
        Duration::from_millis(req.enrollment_timeout_ms.unwrap_or(DEFAULT_ENROLLMENT_TIMEOUT_MS));
    let registry = state.executor_presence.clone();
    let vm_id = req.vm_name.clone();
    let await_result = await_enrollment(&registry, &vm_id, timeout).await;

    let response = match await_result {
        Ok(()) => {
            // Durable-Execution-State-and-HA M2 (§5 step 3): enrollment
            // observed → drive the launcher's durable lease to `running`
            // and link the executor id. For non-cloud launchers this is a
            // default no-op; for the cloud launcher it advances the lease
            // that `launch()` committed as `creating`. A failure here is
            // non-fatal (the reconciler resolves the lease) so the agent
            // run still proceeds.
            if let Err(e) = state.vm_session_launcher.on_enrolled(&spec, Some(&vm_id)).await {
                warn!(error = %e, vm_id = %vm_id, "M2: on_enrolled lease transition failed");
            }

            // SC8: register the session id in the host's local DB so the
            // in-VM recorder's AHR uploads to
            // `POST /api/v1/sessions/{id}/recording/append` find an
            // existing session row (the append handler 404s on unknown
            // session ids). The session id is the canonical
            // `vm-session-<vm_id>` shape `dispatch_execute_agent`
            // returns so the CLI's later SSE subscription against the
            // same id sees the records the in-VM daemon streams up.
            let session_id = format!("vm-session-{}", vm_id);
            if let Err(err) = ah_local_db::test_insert_minimal_session_row(
                state.db.pool(),
                &session_id,
                &tenant_id,
            )
            .await
            {
                warn!(
                    vm_id = %vm_id,
                    session_id = %session_id,
                    error = %err,
                    "vm-sessions/launch: failed to pre-register session row for in-VM recording uploads"
                );
            }

            // Durable-Execution-State-and-HA M8b (§4): register this session's
            // emergency stop/terminate state while Postgres is UP. The controller
            // runs the live-membership + named-permission check, pre-mints a
            // ≤5-min CostControlCapability, and seals the resource descriptor, so
            // a later stop/terminate can fall back to the OLTP-independent safety
            // path during a Postgres outage. Best-effort: a failure here leaves
            // the session without an emergency fallback but does not fail the
            // launch (the normal stop path keeps working while Postgres is up).
            if let Some(safety) = state.safety_controller.as_ref() {
                let reg = crate::safety_fallback::SafetyLaunchRegistration {
                    session_id: session_id.clone(),
                    tenant_id: tenant_id.clone(),
                    acting_org_id: tenant_id.clone(),
                    user_id: tenant_id.clone(),
                    executor_id: vm_id.clone(),
                    provider_uri: vm_id.clone(),
                    orchestrator: req.vm_orchestrator.clone(),
                    lease_id: Some(session_id.clone()),
                    resource_generation: 0,
                };
                if let Err(e) = safety.register_launch(reg).await {
                    warn!(
                        vm_id = %vm_id,
                        session_id = %session_id,
                        error = %e,
                        "M8b: safety registration skipped; emergency stop fallback unavailable for this session"
                    );
                }
            }

            // SC7: VM is enrolled and the in-VM daemon has a live
            // pull-RPC dispatcher attached to its QUIC connection.
            // Dispatch `ExecuteAgent` over that connection and return
            // the captured stdout/stderr/exit_code synchronously.
            //
            // The authenticated tenant_id flows into `dispatch_execute_agent`
            // so the executor route is bound to the owning tenant — this
            // is the authorization anchor for subsequent
            // `read_branch_file`/`write_branch_file` dispatches that ride
            // the same QUIC channel.
            let dispatch_response =
                dispatch_execute_agent(&state, &tenant_id, &vm_id, &req, &minted.jti).await;

            // Durable-Execution-State-and-HA M2 (§5 steps 4–5): the agent
            // run is finished, so drive the launcher's teardown tail:
            // mark_desired_terminated → delete_vm → confirm gone via
            // tagged `list` → mark_terminated (I3). For non-cloud
            // launchers this is a default no-op; for the cloud launcher it
            // reaps the substrate resource so it does not leak and moves
            // the lease to a terminal state.
            if let Err(e) = state.vm_session_launcher.teardown(&spec).await {
                warn!(error = %e, vm_id = %vm_id, "M2: teardown lease/resource reap failed");
            }
            dispatch_response
        }
        Err(detail) => {
            // The VM never enrolled, but `launch()` may already have
            // created the substrate resource (the cloud launcher commits
            // `creating` + creates before returning). Drive teardown so a
            // timed-out launch reaps its resource instead of leaking it.
            if let Err(e) = state.vm_session_launcher.teardown(&spec).await {
                warn!(error = %e, vm_id = %vm_id, "M2: teardown after enrollment timeout failed");
            }
            VmSessionLaunchResponse {
                session_id: format!("vm-session-{}", vm_id),
                executor_id: vm_id.clone(),
                status: "timeout".to_string(),
                bootstrap_jti: minted.jti,
                detail,
                exit_code: None,
                stdout: None,
                stderr: None,
            }
        }
    };
    debug!(
        vm_id = %vm_id,
        status = %response.status,
        "vm-sessions/launch outcome"
    );
    (StatusCode::OK, Json(response)).into_response()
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
    tenant_id: &str,
    vm_id: &str,
    req: &VmSessionLaunchRequest,
    bootstrap_jti: &str,
) -> VmSessionLaunchResponse {
    let session_id = format!("vm-session-{}", vm_id);
    let conn = match state.executor_presence.get_connection(vm_id).await {
        Some(c) => c,
        None => {
            warn!(
                vm_id = %vm_id,
                "vm-sessions/launch: executor enrolled but no QUIC connection retained — \
                 cannot dispatch ExecuteAgent"
            );
            return VmSessionLaunchResponse {
                session_id,
                executor_id: vm_id.to_string(),
                status: "error".to_string(),
                bootstrap_jti: bootstrap_jti.to_string(),
                detail: "executor enrolled but no QUIC connection retained on presence registry"
                    .to_string(),
                exit_code: None,
                stdout: None,
                stderr: None,
            };
        }
    };

    // SC9: register the session in the executor-session router so subsequent
    // pull-RPC-backed REST endpoints (notably
    // `GET /api/v1/sessions/{id}/diff`) route the request over THIS QUIC
    // connection instead of falling back to the host's local AgentFS state.
    // The route stays installed for the lifetime of the session id; on
    // executor disconnect the connection drops and any in-flight RPC will
    // surface a transport error, which the REST handler maps to the
    // `503 executor_unreachable` envelope via the presence check.
    if let Some(router) = state.executor_session_router.as_ref() {
        let client: std::sync::Arc<dyn crate::executor_routing::ExecutorPullClient> =
            std::sync::Arc::new(crate::executor_routing::QuicPullClient::new(conn.clone()));
        router.register_executor_route(&session_id, vm_id, client).await;
        // Bind the route to the authenticated tenant so subsequent
        // pull-RPC-backed REST endpoints can prove ownership before
        // dispatching. Without this binding, branch-file dispatch in
        // multi-tenant mode would forward to whichever executor owns
        // the route regardless of the caller's tenant, which is a
        // cross-tenant IDOR via the executor channel.
        router.bind_route_tenant(&session_id, tenant_id).await;
        debug!(
            vm_id = %vm_id,
            session_id = %session_id,
            tenant_id = %tenant_id,
            "SC9: registered session in executor router for pull-RPC dispatch"
        );
    }

    let rpc_request = PullRpcRequest::ExecuteAgent {
        agent: req.agent.clone(),
        prompt: req.prompt.clone(),
        cwd: req.cwd.clone(),
        model: req.model.clone(),
        non_interactive: true,
        fs_snapshots: None,
    };

    debug!(
        vm_id = %vm_id,
        agent = %req.agent,
        "vm-sessions/launch: dispatching ExecuteAgent over QUIC"
    );

    match ah_executor_control_proto::unary_call(&conn, &rpc_request).await {
        Ok(PullRpcResponse::AgentExited(payload)) => VmSessionLaunchResponse {
            session_id,
            executor_id: vm_id.to_string(),
            status: "agent_exited".to_string(),
            bootstrap_jti: bootstrap_jti.to_string(),
            detail: String::new(),
            exit_code: Some(payload.exit_code),
            stdout: Some(payload.stdout),
            stderr: Some(payload.stderr),
        },
        Ok(PullRpcResponse::Error(err)) => {
            warn!(
                vm_id = %vm_id,
                code = %err.code,
                message = %err.message,
                "vm-sessions/launch: ExecuteAgent dispatch returned RPC error"
            );
            VmSessionLaunchResponse {
                session_id,
                executor_id: vm_id.to_string(),
                status: "error".to_string(),
                bootstrap_jti: bootstrap_jti.to_string(),
                detail: format!(
                    "in-VM ExecuteAgent dispatch failed: [{}] {}",
                    err.code, err.message
                ),
                exit_code: None,
                stdout: None,
                stderr: None,
            }
        }
        Ok(other) => {
            warn!(
                vm_id = %vm_id,
                variant = ?std::mem::discriminant(&other),
                "vm-sessions/launch: ExecuteAgent dispatch returned unexpected response variant"
            );
            VmSessionLaunchResponse {
                session_id,
                executor_id: vm_id.to_string(),
                status: "error".to_string(),
                bootstrap_jti: bootstrap_jti.to_string(),
                detail: "in-VM ExecuteAgent dispatch returned an unexpected response variant"
                    .to_string(),
                exit_code: None,
                stdout: None,
                stderr: None,
            }
        }
        Err(err) => {
            warn!(
                vm_id = %vm_id,
                error = %err,
                "vm-sessions/launch: ExecuteAgent transport / decode error"
            );
            VmSessionLaunchResponse {
                session_id,
                executor_id: vm_id.to_string(),
                status: "error".to_string(),
                bootstrap_jti: bootstrap_jti.to_string(),
                detail: format!("in-VM ExecuteAgent transport error: {err}"),
                exit_code: None,
                stdout: None,
                stderr: None,
            }
        }
    }
}

/// Poll the registry for `vm_id` until it appears as `Available`
/// (or `Degraded`), or `timeout` elapses.
async fn await_enrollment(
    registry: &crate::executor_presence::ExecutorPresenceRegistry,
    vm_id: &str,
    timeout: Duration,
) -> Result<(), String> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(record) = registry.snapshot(vm_id).await {
            match record.state.presence {
                ExecutorPresence::Available | ExecutorPresence::Degraded => return Ok(()),
                ExecutorPresence::Lost | ExecutorPresence::Reaped => {
                    // Still pending — a fresh enrollment may overwrite.
                }
            }
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "VM did not enroll within timeout ({:?}) — vm_id='{}'",
                timeout, vm_id,
            ));
        }
        tokio::time::sleep(ENROLLMENT_POLL_INTERVAL).await;
    }
}
