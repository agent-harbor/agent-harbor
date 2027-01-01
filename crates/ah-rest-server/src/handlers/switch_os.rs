// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-leadership migration endpoint.
//!
//! # Endpoint
//!
//! `POST /api/v1/sessions/{id}/switch-os`
//!
//! This is the REST surface of `ah agent command switch-os <os>`
//! (`specs/Session-Leadership-Migration.md`). The in-session agent has already
//! force-drained its recorded history and blocked until the server acknowledged
//! every frame; this route is step 2 of the migration flow ("request the switch")
//! and drives the rest of it by composing the milestone modules that implement it:
//!
//! 1. [`crate::switch_os::SwitchOsOrchestrator::handle_switch_os`] (M1/M3) —
//!    authorize, refuse to confirm unless the server holds the flushed history,
//!    transition the session to `Dormant`, prefer a fleet host that already holds
//!    the fenced snapshot, provision/select the target-OS executor, retire the
//!    source lease, publish the fenced snapshot on teardown, and emit the
//!    leadership-migration event.
//! 2. [`crate::switch_os_materialize::WorkingTreeMaterializer::materialize`] (M2)
//!    — clean-clone the base commit on the target and materialize the fenced
//!    VCS-tracked tree content-addressed (`has_blob` local hit ⇒ no transfer;
//!    anything fetched is BLAKE3-verified), then apply the `ah-workspace-delta`
//!    layers. Skipped when the request carries no `fence`.
//! 3. Continuation — resume the session on the target through
//!    [`crate::resume_machinery::ProductionResumeMachinery`], whose launcher is
//!    the production [`crate::session_delivery::BridgeLauncher`] over the
//!    server's [`crate::dependencies::TaskController`], so the new leader process
//!    is owned by the same controller every later delivery routes through. The
//!    session's persisted workspace is repointed at the materialized tree and its
//!    status returns to `Running`.
//!
//! # Ordering guarantee
//!
//! `flushed_seq` is the acknowledged high-water-mark the client blocked on. The
//! orchestrator refuses to confirm unless the recorded history the server holds
//! reaches it, so a partial or failed flush yields `400` and leaves the session on
//! its current executor — nothing is provisioned, nothing is retired, no event is
//! emitted.
//!
//! # Status codes
//!
//! - `200 OK` — the handoff completed; the body reports the target and the
//!   content-addressed materialization evidence.
//! - `400 Bad Request` — malformed fence, or the server does not hold the flushed
//!   history (pre-confirmation: the session stays where it is).
//! - `403 Forbidden` — entitlement/policy denied the switch, or the caller lacks
//!   the bound `task.steer` grant in multi-tenant mode.
//! - `404 Not Found` — no such session in the caller's tenant.
//! - `500 Internal Server Error` — a post-confirmation failure (provisioning,
//!   lease, materialization, continuation).
//! - `501 Not Implemented` — this deployment has installed no
//!   [`crate::switch_os_wiring::SwitchOsWiring`], so it has no target-executor
//!   provisioning boundary to hand leadership to.

use std::sync::Arc;

use ah_local_db::{TeamContext, TenantContext};
use ah_rest_api_contract::{
    SessionStatus, SwitchOsFence, SwitchOsMaterialization, SwitchOsRequest, SwitchOsResponse,
};
use ah_workspace_delta::WorkspaceDelta;
use axum::{
    Json,
    extract::{Extension, Path, State},
};
use base64::Engine as _;
use tracing::{info, warn};

use crate::ServerResult;
use crate::config::DeploymentMode;
use crate::error::ServerError;
use crate::handlers::sessions::require_tenant_session;
use crate::resume_machinery::{ProductionResumeMachinery, ResumeContext, ResumeOutcome};
use crate::state::AppState;
use crate::switch_os::{SwitchOsOrchestrator, SwitchOsRequest as HandoffRequest};
use crate::switch_os_materialize::{
    FencedFile, FencedSnapshot, MaterializeEvidence, WorkingTreeMaterializer,
};
use crate::switch_os_wiring::SwitchOsWiring;

/// Migrate a session's leader execution to an executor running another OS.
///
/// `POST /api/v1/sessions/{id}/switch-os`
#[utoipa::path(
    post,
    path = "/api/v1/sessions/{id}/switch-os",
    params(
        ("id" = String, Path, description = "Session whose leader execution migrates")
    ),
    request_body = SwitchOsRequest,
    responses(
        (status = 200, description = "Leadership handed off to the target executor", body = SwitchOsResponse),
        (status = 400, description = "Malformed fence, or the flushed history is not held"),
        (status = 401, description = "Authentication required in multi-tenant mode"),
        (status = 403, description = "Entitlement/policy denied the switch"),
        (status = 404, description = "Session not found"),
        (status = 500, description = "Post-confirmation handoff failure"),
        (status = 501, description = "No switch-os provisioning boundary is configured")
    ),
    security(
        (),
        ("bearer_jwt" = [])
    ),
    tag = "sessions"
)]
pub async fn switch_os_session(
    Extension(tenant_ctx): Extension<TenantContext>,
    Extension(team_ctx): Extension<TeamContext>,
    Extension(principal): Extension<crate::middleware::tenant::RequestPrincipal>,
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    Json(payload): Json<SwitchOsRequest>,
) -> ServerResult<Json<SwitchOsResponse>> {
    // Tenant/team ownership: `session_team_scope_middleware` already gated the
    // selected team; this resolves the session inside the caller's tenant so a
    // foreign session is a 404 rather than a handoff.
    let internal = require_tenant_session(&state, &tenant_ctx, &session_id).await?;

    // Migrating a session's leader is a steering action on someone else's
    // session, so hosted deployments require the same bound grant the other
    // steering routes do. Single-user mode treats the local user as the operator.
    let authority = crate::handlers::running_agent::request_caller_authority(
        &state,
        &principal,
        &tenant_ctx,
        &internal,
    )
    .await;
    if state.config.deployment_mode == DeploymentMode::MultiTenant && !authority.may_impersonate {
        return Err(ServerError::Forbidden(
            "switch-os requires an authenticated task.steer grant for the session".to_string(),
        ));
    }

    // A session that leaves repositories of its starting point out is not
    // started in this release, on another executor either.
    Box::pin(crate::admission::refuse_source_leaving_repositories_out(
        state.db.as_ref(),
        &tenant_ctx,
        &session_id,
    ))
    .await?;

    let wiring = state.switch_os.clone().ok_or_else(|| {
        ServerError::NotImplemented(
            "switch-os is not configured on this deployment: no target-executor \
             provisioning boundary is installed"
                .to_string(),
        )
    })?;

    // Decode the fence before anything is confirmed, so a malformed request is a
    // pre-confirmation 400 that leaves the session on its current executor.
    let fence = payload
        .fence
        .as_ref()
        .map(decode_fence)
        .transpose()
        .map_err(ServerError::BadRequest)?;
    let fenced_snapshot_id = resolve_fence_identity(payload.fenced_snapshot_id.as_deref(), &fence)
        .map_err(ServerError::BadRequest)?;

    info!(
        component = "ah-rest-server",
        session_id = %session_id,
        target_os = ?payload.target_os,
        pinned_executor = ?payload.executor,
        flushed_seq = payload.flushed_seq,
        has_fence = fence.is_some(),
        "switch-os: handoff requested"
    );

    // --- (1) M1/M3 handoff -------------------------------------------------
    let mut orchestrator = SwitchOsOrchestrator::new(
        state.db.pool().clone(),
        state.session_store.clone(),
        tenant_ctx.clone(),
        wiring.policy.clone(),
        wiring.provisioner.clone(),
    )
    .with_team(team_ctx.team().cloned())
    .with_fleet_optimization(wiring.placement.clone(), wiring.publisher.clone());
    if let Some(portability) = wiring.account_portability.clone() {
        orchestrator = orchestrator.with_account_portability(portability);
    }

    let outcome = orchestrator
        .handle_switch_os(HandoffRequest {
            session_id: session_id.clone(),
            source_executor: payload.source_executor.clone(),
            target_os: payload.target_os,
            pinned_executor: payload.executor.clone(),
            flushed_seq: payload.flushed_seq,
            fenced_snapshot_id,
            allow_account_switch: payload.allow_account_switch,
            account_handoff: payload.account_handoff.clone(),
        })
        .await?;

    // --- (2) M2 content-addressed working-tree materialization -------------
    let mut materialization = None;
    let mut continued = false;
    if let Some(fence) = fence.as_ref() {
        let workspace = wiring.workspace_for(&session_id);
        let evidence = materialize(&wiring, fence, &workspace).await?;
        materialization = Some(to_contract_evidence(&evidence, &workspace));

        // --- (3) Continue the session on the target ------------------------
        continued = continue_on_target(&state, &wiring, &session_id, &workspace).await?;
    } else {
        warn!(
            component = "ah-rest-server",
            session_id = %session_id,
            target_executor = %outcome.target_executor,
            "switch-os: the request carried no fenced working-tree state, so the target's \
             working tree was not materialized and the session was not resumed there"
        );
    }

    Ok(Json(SwitchOsResponse {
        session_id: outcome.session_id,
        source_executor: outcome.source_executor,
        target_os: outcome.target_os,
        target_executor: outcome.target_executor,
        flushed_seq: outcome.flushed_seq,
        target_lease_id: outcome.target_lease_id,
        retired_source_lease_id: outcome.retired_source_lease_id,
        preferred_host: outcome.preferred_host,
        published_blobs: outcome.published_blobs,
        materialization,
        continued,
        target_account: outcome.target_account,
    }))
}

/// Decode the wire fence into the M2 [`FencedSnapshot`].
fn decode_fence(fence: &SwitchOsFence) -> Result<FencedSnapshot, String> {
    validate_base_commit(&fence.base_commit)?;
    let mut files = Vec::with_capacity(fence.files.len());
    for file in &fence.files {
        validate_fence_path(&file.path)?;
        let content = base64::engine::general_purpose::STANDARD
            .decode(file.content_base64.as_bytes())
            .map_err(|error| {
                format!(
                    "switch-os fence file '{}' has invalid base64 content: {error}",
                    file.path
                )
            })?;
        files.push(FencedFile {
            path: file.path.clone(),
            content,
            executable: file.executable,
        });
    }
    let delta = match fence.delta.as_ref() {
        Some(value) => {
            serde_json::from_value::<WorkspaceDelta>(value.clone()).map_err(|error| {
                format!("switch-os fence carries an invalid workspace delta: {error}")
            })?
        }
        None => WorkspaceDelta {
            ancestor_commit: fence.base_commit.clone(),
            head_commit: fence.base_commit.clone(),
            committed_patch: None,
            staged_patch: None,
            unstaged_patch: None,
            untracked_files: Vec::new(),
            binary_files: Vec::new(),
        },
    };
    Ok(FencedSnapshot {
        base_commit: fence.base_commit.clone(),
        files,
        delta,
    })
}

/// Reject a base commit a `CleanClone` would hand to a VCS as an **option**
/// rather than as a revision.
///
/// The base commit arrives over the network and is passed straight through to
/// the deployment's clean-clone boundary, which in the bundled
/// [`crate::switch_os_wiring::GitCleanClone`] becomes a positional argument of
/// `git checkout`. A value that begins with `-` is then parsed as a flag, not a
/// revision: `--pathspec-from-file=/etc/shadow`, for instance, makes the server
/// read a file of the caller's choosing and echo its contents into the failure
/// it logs. Whitespace and control characters are refused for the same reason —
/// a revision never contains them, and a `CleanClone` that builds a command line
/// rather than an argument vector would split on them.
///
/// Every producer in this repository sends an object id
/// (`ah_repo::VcsRepo::tip_commit`), so this refuses nothing legitimate. The
/// bundled `GitCleanClone` additionally passes `--end-of-options`, so the two
/// defenses are independent.
fn validate_base_commit(base_commit: &str) -> Result<(), String> {
    if base_commit.trim().is_empty() {
        return Err("switch-os fence is missing its base commit".to_string());
    }
    if base_commit.starts_with('-') {
        return Err(format!(
            "switch-os fence base commit '{base_commit}' must be a revision, not an option"
        ));
    }
    if base_commit.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!(
            "switch-os fence base commit '{base_commit}' contains whitespace or control characters"
        ));
    }
    Ok(())
}

/// Reject a fenced file path that could escape the target working tree.
///
/// Delegates to [`crate::switch_os_materialize::validate_fence_path`], which the
/// writer itself also applies, so this request-time check can only ever agree
/// with the one enforced at the write. Running it here as well is what makes a
/// hostile fence a pre-confirmation `400` instead of a post-confirmation `500`.
fn validate_fence_path(path: &str) -> Result<(), String> {
    crate::switch_os_materialize::validate_fence_path(path)
}

/// Resolve the content-addressed fence identity the M3 seams key off.
///
/// When the client supplies one it must agree with the fence it sent: the whole
/// point of the identity is that two hosts can decide "I already hold this" with
/// certainty, so accepting a claimed id that does not hash the sent content would
/// make a placement preference (and the teardown publish) point at the wrong
/// content. When no fence is sent the claimed id is taken as-is (handoff only).
fn resolve_fence_identity(
    claimed: Option<&str>,
    fence: &Option<FencedSnapshot>,
) -> Result<Option<agentharborfs_cas::SnapshotId>, String> {
    let derived = fence.as_ref().map(FencedSnapshot::snapshot_id);
    match (claimed, derived) {
        (None, derived) => Ok(derived),
        (Some(claimed), None) => parse_snapshot_id(claimed).map(Some),
        (Some(claimed), Some(derived)) => {
            if claimed != derived.as_str() {
                return Err(format!(
                    "fenced_snapshot_id {claimed} does not match the content-addressed identity \
                     of the fence that was sent ({derived})"
                ));
            }
            Ok(Some(derived))
        }
    }
}

/// Parse a wire-form content-addressed snapshot identity (`ah1s:b3:<root>`).
fn parse_snapshot_id(claimed: &str) -> Result<agentharborfs_cas::SnapshotId, String> {
    let root =
        claimed
            .strip_prefix("ah1s:b3:")
            .filter(|root| !root.is_empty())
            .ok_or_else(|| {
                format!(
                    "fenced_snapshot_id {claimed} is not a content-addressed snapshot identity \
             (expected ah1s:b3:<root>)"
                )
            })?;
    Ok(agentharborfs_cas::SnapshotId::from_root(root.to_string()))
}

/// Run the M2 materialization on a blocking thread (real filesystem + VCS work).
async fn materialize(
    wiring: &Arc<SwitchOsWiring>,
    fence: &FencedSnapshot,
    workspace: &std::path::Path,
) -> ServerResult<MaterializeEvidence> {
    let wiring = wiring.clone();
    let fence = fence.clone();
    let workspace = workspace.to_path_buf();
    tokio::task::spawn_blocking(move || {
        // `BlobStore` is not `Send`, so the target's content-addressed store is
        // opened here, on the thread that performs the materialization.
        let cas = wiring.open_cas().map_err(crate::switch_os_materialize::MaterializeError::Cas)?;
        let materializer = WorkingTreeMaterializer::new(Arc::new(cas), wiring.transport.clone());
        materializer.materialize(&fence, &workspace, |base_commit, root| {
            wiring.clean_clone.clean_clone(base_commit, root)
        })
    })
    .await
    .map_err(|error| ServerError::Internal(format!("switch-os materialization panicked: {error}")))?
    .map_err(|error| {
        ServerError::Internal(format!(
            "switch-os failed to materialize the target working tree: {error}"
        ))
    })
}

fn to_contract_evidence(
    evidence: &MaterializeEvidence,
    workspace: &std::path::Path,
) -> SwitchOsMaterialization {
    SwitchOsMaterialization {
        snapshot_id: evidence.snapshot_id.clone(),
        workspace_path: workspace.display().to_string(),
        local_hit_blobs: evidence.local_hit_blobs,
        fetched_blobs: evidence.fetched_blobs,
        verified_blobs: evidence.verified_blobs,
        files_materialized: evidence.files_materialized,
        delta_layers_applied: evidence.delta_layers_applied,
        delta_untracked_written: evidence.delta_untracked_written,
    }
}

/// Continue the session on the target: repoint its persisted workspace at the
/// materialized tree, resume it through the production resume machinery (snapshot
/// restore, native session-file regeneration and a launch with the agent's resume
/// flag), then project it back to `Running` so later deliveries route to the new
/// leader.
async fn continue_on_target(
    state: &AppState,
    wiring: &Arc<SwitchOsWiring>,
    session_id: &str,
    workspace: &std::path::Path,
) -> ServerResult<bool> {
    let controller = state.task_controller.clone().ok_or_else(|| {
        ServerError::NotImplemented(
            "switch-os cannot continue the session: this server has no task controller".to_string(),
        )
    })?;

    // Repoint the durable projection at the migrated working tree BEFORE the
    // resume, so the resumed leader and every later reader agree on where the
    // session now lives.
    let mut internal = state
        .session_store
        .get_session(session_id)
        .await?
        .ok_or_else(|| ServerError::SessionNotFound(session_id.to_string()))?;
    internal.session.workspace.mount_path = workspace.display().to_string();
    state.session_store.update_session(session_id, &internal).await?;

    let history = state.session_store.get_session_events(session_id).await?;
    let mut machinery = match wiring.resume_provider_factory.clone() {
        Some(factory) => ProductionResumeMachinery::new(
            factory,
            Arc::new(crate::session_delivery::BridgeLauncher::new(controller)),
        ),
        None => ProductionResumeMachinery::for_controller(controller, state.session_store.clone()),
    };
    for (agent_type, writer) in &wiring.resume_writers {
        machinery.register_writer(agent_type.clone(), writer.clone());
    }

    let mut ctx = ResumeContext::from_internal(
        session_id,
        format!(
            "switch-os-{}",
            internal.session.updated_at.timestamp_millis()
        ),
        &internal,
        history,
        Vec::new(),
    );
    // The migrated leader continues from the MATERIALIZED tree, not the source
    // executor's workspace.
    ctx.workspace_path = workspace.to_path_buf();

    let ResumeOutcome {
        handle: resumed,
        restore_events,
        ..
    } = machinery.resume_with_restore(ctx).await.map_err(|error| {
        ServerError::Internal(format!(
            "switch-os failed to continue session {session_id} on the target executor: {error}"
        ))
    })?;
    // An agent that cannot resume continues by prompt replay; record that,
    // and its warning, on the session (`contextReconstruction: "replay"`).
    for event in restore_events {
        state.session_store.add_session_event(session_id, event).await?;
    }
    let live = resumed.is_running().await;

    // The session is live again on the target; project that so subsequent
    // deliveries route to the new leader instead of resuming a second one.
    let mut internal = state
        .session_store
        .get_session(session_id)
        .await?
        .ok_or_else(|| ServerError::SessionNotFound(session_id.to_string()))?;
    internal.session.status = SessionStatus::Running;
    state.session_store.update_session(session_id, &internal).await?;

    info!(
        component = "ah-rest-server",
        session_id = %session_id,
        workspace = %workspace.display(),
        live,
        "switch-os: session continued on the target executor"
    );
    Ok(live)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::SwitchOsFencedFile;

    fn fence(files: Vec<SwitchOsFencedFile>) -> SwitchOsFence {
        SwitchOsFence {
            base_commit: "abc123".into(),
            files,
            delta: None,
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn decode_fence_rejects_invalid_base64_before_anything_is_confirmed() {
        let error = decode_fence(&fence(vec![SwitchOsFencedFile {
            path: "src/lib.rs".into(),
            content_base64: "not base64!!".into(),
            executable: false,
        }]))
        .expect_err("invalid base64 must be rejected");
        assert!(error.contains("invalid base64"), "got: {error}");
    }

    /// A fence path that could escape the workspace is refused before anything is
    /// confirmed — the fence arrives over the network and its paths are joined onto
    /// the target's workspace root.
    #[test]
    #[serial_test::parallel(env)]
    fn decode_fence_rejects_paths_that_escape_the_workspace() {
        for path in [
            "../../etc/passwd",
            "/etc/passwd",
            "src/../../outside.txt",
            "C:\\Windows\\system32\\evil",
            "..\\outside.txt",
            "   ",
        ] {
            let error = decode_fence(&fence(vec![SwitchOsFencedFile {
                path: path.to_string(),
                content_base64: "aGk=".into(),
                executable: false,
            }]))
            .unwrap_err_or_else(path);
            assert!(
                error.contains("repo-relative")
                    || error.contains("traverse")
                    || error.contains("empty path"),
                "path {path:?} was rejected for the wrong reason: {error}"
            );
        }

        // An ordinary nested path is still accepted.
        decode_fence(&fence(vec![SwitchOsFencedFile {
            path: "src/nested/lib.rs".into(),
            content_base64: "aGk=".into(),
            executable: false,
        }]))
        .expect("a repo-relative nested path is accepted");
    }

    /// Small helper so the loop above reports which path slipped through.
    trait UnwrapErrOrElse {
        fn unwrap_err_or_else(self, path: &str) -> String;
    }

    impl UnwrapErrOrElse for Result<FencedSnapshot, String> {
        fn unwrap_err_or_else(self, path: &str) -> String {
            match self {
                Ok(_) => panic!("fence path {path:?} must be rejected, but it was accepted"),
                Err(error) => error,
            }
        }
    }

    /// **Argument injection into the clean-clone boundary.** `base_commit` is
    /// passed straight through to the deployment's `CleanClone`, which in the
    /// bundled `GitCleanClone` becomes a positional argument of `git checkout`.
    /// A value beginning with `-` is then parsed as a FLAG: with
    /// `--pathspec-from-file=<path>` the server reads a file of the caller's
    /// choosing and echoes its first line into the error it logs. It must be
    /// refused before anything is confirmed.
    #[test]
    #[serial_test::parallel(env)]
    fn decode_fence_rejects_a_base_commit_that_is_really_an_option() {
        for base_commit in [
            "--pathspec-from-file=/etc/shadow",
            "--orphan=attacker",
            "-b",
            "--upload-pack=touch /tmp/pwned",
            "abc123 --pathspec-from-file=/etc/shadow",
            "abc123\nrm -rf /",
            "",
            "   ",
        ] {
            let error = decode_fence(&SwitchOsFence {
                base_commit: base_commit.to_string(),
                files: Vec::new(),
                delta: None,
            })
            .err()
            .unwrap_or_else(|| {
                panic!("base commit {base_commit:?} was accepted; it must be refused")
            });
            assert!(
                error.contains("must be a revision, not an option")
                    || error.contains("whitespace or control characters")
                    || error.contains("missing its base commit"),
                "base commit {base_commit:?} was rejected for the wrong reason: {error}"
            );
        }

        // An ordinary object id — what every producer in this repository sends —
        // is still accepted.
        decode_fence(&SwitchOsFence {
            base_commit: "9f1c0ac2c3f0f2a1d4b5c6e7f8091a2b3c4d5e6f".to_string(),
            files: Vec::new(),
            delta: None,
        })
        .expect("a real object id is accepted");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn decode_fence_defaults_an_absent_delta_to_a_no_op_at_the_base_commit() {
        let decoded = decode_fence(&fence(vec![SwitchOsFencedFile {
            path: "README.md".into(),
            content_base64: "aGk=".into(),
            executable: false,
        }]))
        .expect("decode fence");
        assert_eq!(decoded.files[0].content, b"hi");
        assert_eq!(decoded.delta.ancestor_commit, "abc123");
        assert_eq!(decoded.delta.head_commit, "abc123");
        assert!(decoded.delta.committed_patch.is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_claimed_fence_identity_must_match_the_fence_that_was_sent() {
        let decoded = decode_fence(&fence(vec![SwitchOsFencedFile {
            path: "README.md".into(),
            content_base64: "aGk=".into(),
            executable: false,
        }]))
        .expect("decode fence");
        let real = decoded.snapshot_id().as_str().to_string();

        // Agreeing ids resolve to the derived identity.
        let resolved = resolve_fence_identity(Some(&real), &Some(decoded.clone()))
            .expect("matching identity is accepted");
        assert_eq!(resolved.expect("identity").as_str(), real);

        // A mismatched claim is rejected rather than steering placement at
        // content the target does not actually hold.
        let error = resolve_fence_identity(Some("ah1s:b3:deadbeef"), &Some(decoded))
            .expect_err("a mismatched identity must be rejected");
        assert!(error.contains("does not match"), "got: {error}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_claimed_identity_without_a_fence_is_taken_as_is() {
        let resolved = resolve_fence_identity(Some("ah1s:b3:abc"), &None)
            .expect("handoff-only requests keep the claimed identity");
        assert_eq!(resolved.expect("identity").as_str(), "ah1s:b3:abc");
        assert!(
            resolve_fence_identity(None, &None).expect("no identity").is_none(),
            "no fence and no claim yields no identity"
        );
        // A claim that is not a content-addressed identity is rejected rather
        // than silently re-encoded as one.
        assert!(resolve_fence_identity(Some("not-an-identity"), &None).is_err());
    }
}
