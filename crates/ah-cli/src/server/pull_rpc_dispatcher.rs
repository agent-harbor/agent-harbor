// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M15 in-daemon dispatcher for the executor-resident pull RPCs.
//!
//! Run [`serve_connection`] against an inbound QUIC connection from the
//! server-side enrollment-agent. The dispatcher accepts each new bidi
//! stream, decodes a [`ah_executor_control_proto::PullRpcRequest`],
//! routes it to the matching method on the configured
//! [`LocalServices`] implementation, and writes back the response.
//!
//! ## Local service trait
//!
//! Tests inject a `MockLocalServices` returning fixture responses; the
//! production wiring (which talks to the in-VM AgentHarborFS branch service
//! and the in-VM recorder) lives outside this crate so the integration
//! test isn't dragged through a real AgentHarborFS instance.

use std::sync::Arc;
use std::time::Instant;

use ah_executor_control_proto::{
    AgentCredentialEnv, AgentCredentialFile, AgentExitPayload, BranchDiffPayload,
    BranchFilePayload, BranchFileWrittenPayload, BranchStatusPayload, BranchesPayload,
    CredentialBundle, FencedPullRpcRequest, PullRpcError, PullRpcRequest, PullRpcResponse,
    RpcFencing, SealedCredentialProjection, SessionDiffPathPayload, SessionDiffPayload,
    SessionFilePayload, SessionLogsPayload, write_message,
};
use ah_local_db::{
    AnyPool, CommandJournalStore, DeliveryDecision, EpochCheck, ExecutorEpochStore, JournalState,
};
use async_trait::async_trait;
use tokio::io::AsyncReadExt as _;
use tokio::sync::Mutex;
use tracing::{debug, warn};

/// Executor-side epoch fence (Durable-Execution-State-and-HA M4 §4). Persists
/// the highest accepted `shard_epoch` per `(cell_id, shard_id)` in the
/// executor-local database ([`ExecutorEpochStore`]) so the gate survives a
/// process restart, and rejects any RPC whose epoch is below the stored value
/// for that exact key (never a global value, never keyed by team).
#[derive(Clone)]
pub struct ExecutorEpochFence {
    pool: AnyPool,
}

impl ExecutorEpochFence {
    /// Wrap the executor-local connection pool.
    pub fn new(pool: AnyPool) -> Self {
        Self { pool }
    }

    /// The executor-local durable connection pool that backs both the
    /// accepted-epoch fence and the non-idempotent command journal
    /// (Durable-Execution-State-and-HA M5 §4). The journal gate runs over this
    /// same pool so the de-dupe state shares the executor's durable DB.
    pub fn pool(&self) -> &AnyPool {
        &self.pool
    }

    /// **Restart recovery (§4).** Run ONCE per executor process at boot, before
    /// serving begins: sweeps every non-idempotent command still in `started`
    /// (a crash was observed mid-side-effect) to `outcome_unknown` so it is
    /// never auto-re-executed, and resets idempotent `started` entries to
    /// `received`. Returns the number of entries that became `outcome_unknown`.
    pub async fn recover_on_restart(&self) -> Result<u64, ah_local_db::JournalError> {
        CommandJournalStore::new(&self.pool).recover_on_restart().await
    }

    /// Check-and-record an RPC's fencing tuple. `Ok(())` when accepted (and the
    /// per-key high-water mark advanced if higher); `Err(envelope)` with the
    /// `stale_shard_epoch` code when the RPC is from an old owner.
    pub async fn check(&self, fencing: &RpcFencing) -> Result<(), PullRpcError> {
        let store = ExecutorEpochStore::new(&self.pool);
        match store
            .check_and_record(&fencing.cell_id, &fencing.shard_id, fencing.shard_epoch)
            .await
        {
            Ok(EpochCheck::Accepted) => Ok(()),
            Ok(EpochCheck::Rejected { highest_accepted }) => {
                warn!(
                    component = "pull-rpc-dispatcher",
                    cell_id = %fencing.cell_id,
                    shard_id = %fencing.shard_id,
                    rpc_epoch = fencing.shard_epoch,
                    highest_accepted,
                    operation_id = %fencing.operation_id,
                    "M4: rejecting stale-owner RPC (shard_epoch below highest accepted for this (cell_id, shard_id))"
                );
                Err(PullRpcError::stale_epoch(format!(
                    "shard_epoch {} is below the highest accepted ({}) for ({}, {})",
                    fencing.shard_epoch, highest_accepted, fencing.cell_id, fencing.shard_id
                )))
            }
            Err(e) => Err(PullRpcError::internal(format!("epoch fence error: {e}"))),
        }
    }
}

/// Fence-then-dispatch (Durable-Execution-State-and-HA M4 §4). Checks the
/// fencing tuple against the executor's durable accepted-epoch state FIRST; a
/// stale-owner RPC is rejected with `stale_shard_epoch` and the underlying
/// [`LocalServices`] method is **never** invoked. An accepted RPC proceeds to
/// the normal [`dispatch`].
pub async fn dispatch_fenced(
    services: &dyn LocalServices,
    fence: &ExecutorEpochFence,
    fenced: FencedPullRpcRequest,
) -> PullRpcResponse {
    dispatch_fenced_with_redeemer(services, fence, fenced, None).await
}

/// [`dispatch_fenced`] for a connection that can redeem credential references
/// ([`CredentialRedeemer`]). An `ExecuteAgent` that carries a reference has it
/// redeemed after its journal entry is `started` and before the agent runs;
/// without a redeemer, or when the gateway refuses, the run fails with
/// [`ah_executor_control_proto::CREDENTIALS_REFUSED_CODE`] and never starts
/// without its credentials.
pub async fn dispatch_fenced_with_redeemer(
    services: &dyn LocalServices,
    fence: &ExecutorEpochFence,
    fenced: FencedPullRpcRequest,
    redeemer: Option<&dyn CredentialRedeemer>,
) -> PullRpcResponse {
    if let Err(envelope) = fence.check(&fenced.fencing).await {
        return PullRpcResponse::Error(envelope);
    }
    // Durable-Execution-State-and-HA M5 (§4): the non-idempotent verbs
    // (`ExecuteAgent`, `ExecuteOperation`) run behind the executor-local
    // command journal so a crash-then-redelivery cannot double-execute an
    // irreversible side effect.
    // The journal key is the RPC's `operation_id` (== the gateway's
    // `command_id`). Idempotent verbs keep their original behaviour (the journal
    // gate is not on their path). The gate runs AFTER the epoch fence passes.
    // A hosted workspace write, snapshot or fork is not idempotent either
    // (`PullRpcRequest::is_idempotent`): a redelivered append would append
    // twice, and a redelivered compare-and-set would fail against its own
    // first write.
    if !fenced.request.is_idempotent() {
        return dispatch_non_idempotent_journaled(
            services,
            fence.pool(),
            &fenced.fencing.operation_id,
            fenced.request,
            redeemer,
        )
        .await;
    }
    dispatch(services, fenced.request).await
}

/// Durable-Execution-State-and-HA M5 (§4): run a NON-idempotent command behind
/// the executor-local command journal so a crash-then-redelivery never
/// double-executes the irreversible side effect.
///
/// Ordering is the whole point: [`CommandJournalStore::mark_started`] is
/// committed to the durable DB **before** [`LocalServices::execute_agent`] runs;
/// a crash in that window is swept to `outcome_unknown` by
/// [`ExecutorEpochFence::recover_on_restart`] at the next boot and is never
/// re-run. On a redelivery the journal short-circuits:
///
/// - completed (`succeeded`/`failed`) → the STORED [`PullRpcResponse`] is
///   returned without re-running;
/// - mid-flight (`started`) or already `outcome_unknown` →
///   [`PullRpcResponse::OutcomeUnknown`] is returned without re-running.
async fn dispatch_non_idempotent_journaled(
    services: &dyn LocalServices,
    pool: &AnyPool,
    command_id: &str,
    request: PullRpcRequest,
    redeemer: Option<&dyn CredentialRedeemer>,
) -> PullRpcResponse {
    let journal = CommandJournalStore::new(pool);
    let decision = match journal.begin_or_dedupe(command_id, false).await {
        Ok(d) => d,
        Err(e) => {
            return PullRpcResponse::Error(PullRpcError::internal(format!(
                "command journal begin_or_dedupe failed: {e}"
            )));
        }
    };
    match decision {
        DeliveryDecision::Execute => {
            // CRITICAL: `started` must be durably committed BEFORE the side
            // effect runs, so a crash before the terminal write is recoverable
            // as `outcome_unknown`. The transition is a claim: every delivery
            // that read the entry while it was `received` was told `Execute`,
            // and only the one whose claim wins runs the side effect. Another
            // delivery of the same command (a gateway that reclaimed an
            // expired claim while the first was still being delivered) answers
            // what the journal holds now: the stored result, or
            // `OutcomeUnknown` while the winner is still running.
            match journal.claim_started(command_id).await {
                Ok(true) => {}
                Ok(false) => {
                    return match journal.begin_or_dedupe(command_id, false).await {
                        Ok(DeliveryDecision::ReturnStored(state, stored)) => {
                            decode_stored_response(command_id, state, stored)
                        }
                        Ok(_) => {
                            warn!(
                                component = "pull-rpc-dispatcher",
                                command_id = %command_id,
                                "M5: a concurrent delivery of this non-idempotent command is running it; reporting OutcomeUnknown (no second run)"
                            );
                            PullRpcResponse::OutcomeUnknown {
                                command_id: command_id.to_string(),
                                message: Some(
                                    "another delivery of this non-idempotent command is running it; never run twice"
                                        .to_string(),
                                ),
                            }
                        }
                        Err(e) => PullRpcResponse::Error(PullRpcError::internal(format!(
                            "command journal begin_or_dedupe failed: {e}"
                        ))),
                    };
                }
                Err(e) => {
                    return PullRpcResponse::Error(PullRpcError::internal(format!(
                        "command journal claim_started failed: {e}"
                    )));
                }
            }
            // The run's credentials, if the command references them: redeemed
            // now, at task start, after `started` is durable, so a redelivery
            // after a crash is `outcome_unknown` and never presents the spent
            // reference again.
            let response =
                match redeem_execute_agent_credentials(request, command_id, redeemer).await {
                    Ok(request) => dispatch(services, request).await,
                    Err(refused) => PullRpcResponse::Error(refused),
                };
            // Persist the terminal outcome with the serialized response so a
            // later redelivery returns the SAME wire result without re-running.
            let result = serde_json::to_string(&response).ok();
            let terminal = match &response {
                PullRpcResponse::Error(_) => {
                    journal.mark_failed(command_id, result.as_deref()).await
                }
                _ => journal.mark_succeeded(command_id, result.as_deref()).await,
            };
            if let Err(e) = terminal {
                warn!(
                    component = "pull-rpc-dispatcher",
                    command_id = %command_id,
                    error = %e,
                    "M5: failed to record terminal journal state after non-idempotent dispatch"
                );
            }
            response
        }
        DeliveryDecision::ReturnStored(state, stored) => {
            // A completed non-idempotent command is being redelivered: return
            // the stored result; the side effect is NOT re-run.
            debug!(
                component = "pull-rpc-dispatcher",
                command_id = %command_id,
                state = %state.as_str(),
                "M5: redelivery of completed non-idempotent command; returning stored result (no re-exec)"
            );
            decode_stored_response(command_id, state, stored)
        }
        DeliveryDecision::OutcomeUnknown(_) => {
            warn!(
                component = "pull-rpc-dispatcher",
                command_id = %command_id,
                "M5: non-idempotent command observed mid-flight/outcome_unknown on redelivery; reporting OutcomeUnknown (no re-exec)"
            );
            PullRpcResponse::OutcomeUnknown {
                command_id: command_id.to_string(),
                message: Some(
                    "non-idempotent command crashed in `started`; outcome unknown, never auto-re-executed".to_string(),
                ),
            }
        }
    }
}

/// Decode the JSON `PullRpcResponse` stored in the journal for a completed
/// non-idempotent command. A missing/undecodable result falls back to a
/// structured `internal` error rather than re-running the side effect.
fn decode_stored_response(
    command_id: &str,
    state: JournalState,
    stored: Option<String>,
) -> PullRpcResponse {
    match stored.as_deref().and_then(|s| serde_json::from_str::<PullRpcResponse>(s).ok()) {
        Some(resp) => resp,
        None => PullRpcResponse::Error(PullRpcError::internal(format!(
            "command {command_id} is journaled {} but its stored result could not be decoded",
            state.as_str()
        ))),
    }
}

use crate::server::enrollment_pool::EnrollmentActivity;

/// Redeems the single-use credential reference of an `ExecuteAgent` command
/// (`specs/Durable-Execution-State-and-HA.md` §4, "No long-lived secrets in
/// durable payloads"). A durable command carries no credential value, only a
/// reference to a grant the server sealed for this executor and command.
#[async_trait]
pub trait CredentialRedeemer: Send + Sync {
    /// Exchange `reference` for the credentials of `command_id`. Every
    /// failure is a [`PullRpcError`] with
    /// [`ah_executor_control_proto::CREDENTIALS_REFUSED_CODE`].
    async fn redeem(
        &self,
        command_id: &str,
        reference: &str,
    ) -> Result<CredentialBundle, PullRpcError>;

    /// Open a [`SealedCredentialProjection`] the launching device sealed for
    /// this executor's vault device, returning the environment the agent is
    /// given (Self-Hosted-Fleet M7, "Launcher projection"). The default opens
    /// it with this host's own vault ([`VaultProjectionOpener::from_environment`]);
    /// an implementation may open it elsewhere. Every failure is a
    /// [`ah_executor_control_proto::CREDENTIALS_REFUSED_CODE`] error whose message
    /// names the remedy and carries no credential.
    async fn open_projection(
        &self,
        _command_id: &str,
        agent: &str,
        projection: &SealedCredentialProjection,
    ) -> Result<Vec<AgentCredentialEnv>, PullRpcError> {
        open_projection_with_environment_vault(agent, projection).await
    }
}

/// The production [`CredentialRedeemer`]: the executor's own
/// SVID-authenticated QUIC connection to its gateway. It opens a fresh
/// bidirectional stream, sends a
/// [`ah_connectivity::control_messages::RedeemCredentials`] and reads the
/// gateway's answer. The gateway binds the redemption to the connection's
/// validated SVID, never to anything this message says about who is asking.
pub struct ConnectionCredentialRedeemer {
    conn: quinn::Connection,
}

/// How long one redemption may take before it counts as a transport failure.
const CREDENTIAL_REDEMPTION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// How often a redemption that failed in transport (not refused) is tried.
const CREDENTIAL_REDEMPTION_ATTEMPTS: u32 = 3;

/// The largest answer a redemption reads: a bundle of credential files, far
/// below the pull-RPC frame limit.
const CREDENTIAL_REDEMPTION_MAX_BYTES: usize = 1024 * 1024;

impl ConnectionCredentialRedeemer {
    pub fn new(conn: quinn::Connection) -> Self {
        Self { conn }
    }

    async fn redeem_once(
        &self,
        command_id: &str,
        reference: &str,
    ) -> Result<ah_connectivity::control_messages::ControlMessage, String> {
        use ah_connectivity::control_messages::{ControlMessage, RedeemCredentials};
        let (mut send, mut recv) = self
            .conn
            .open_bi()
            .await
            .map_err(|err| format!("open a redemption stream: {err}"))?;
        let message = ControlMessage::RedeemCredentials(RedeemCredentials {
            command_id: command_id.to_string(),
            reference: reference.to_string(),
        });
        let encoded = serde_json::to_vec(&message)
            .map_err(|err| format!("encode the redemption request: {err}"))?;
        send.write_all(&encoded)
            .await
            .map_err(|err| format!("send the redemption: {err}"))?;
        send.finish().map_err(|err| format!("finish the redemption request: {err}"))?;
        let answer = recv
            .read_to_end(CREDENTIAL_REDEMPTION_MAX_BYTES)
            .await
            .map_err(|err| format!("read the redemption answer: {err}"))?;
        serde_json::from_slice(&answer)
            .map_err(|err| format!("decode the redemption answer: {err}"))
    }
}

#[async_trait]
impl CredentialRedeemer for ConnectionCredentialRedeemer {
    async fn redeem(
        &self,
        command_id: &str,
        reference: &str,
    ) -> Result<CredentialBundle, PullRpcError> {
        use ah_connectivity::control_messages::ControlMessage;
        let mut last_failure = String::new();
        for attempt in 1..=CREDENTIAL_REDEMPTION_ATTEMPTS {
            match tokio::time::timeout(
                CREDENTIAL_REDEMPTION_TIMEOUT,
                self.redeem_once(command_id, reference),
            )
            .await
            {
                Ok(Ok(ControlMessage::CredentialsRedeemed(granted))) => return Ok(granted.bundle),
                Ok(Ok(ControlMessage::CredentialRedemptionRefused(refused))) => {
                    return Err(PullRpcError::credentials_refused(format!(
                        "the gateway refused the credential reference of command {command_id} \
                         ({}){}",
                        refused.code,
                        refused.message.map(|message| format!(": {message}")).unwrap_or_default()
                    )));
                }
                Ok(Ok(other)) => {
                    last_failure =
                        format!("unexpected answer {:?}", std::mem::discriminant(&other));
                }
                Ok(Err(failure)) => last_failure = failure,
                Err(_) => {
                    last_failure = format!(
                        "no answer within {}s",
                        CREDENTIAL_REDEMPTION_TIMEOUT.as_secs()
                    );
                }
            }
            warn!(
                component = "pull-rpc-dispatcher",
                command_id = %command_id,
                attempt,
                failure = %last_failure,
                "credential redemption failed in transport"
            );
            if attempt < CREDENTIAL_REDEMPTION_ATTEMPTS {
                tokio::time::sleep(std::time::Duration::from_millis(500 * u64::from(attempt)))
                    .await;
            }
        }
        Err(PullRpcError::credentials_refused(format!(
            "the credential reference of command {command_id} could not be redeemed: \
             {last_failure}"
        )))
    }
}

/// Open a sealed credential projection with THIS host's vault, off the async
/// workers (the vault unlock is a memory-hard key derivation). The environment
/// it yields is what the agent is given; a failure names the remedy.
pub async fn open_projection_with_environment_vault(
    agent: &str,
    projection: &SealedCredentialProjection,
) -> Result<Vec<AgentCredentialEnv>, PullRpcError> {
    let agent = agent.to_string();
    let projection = projection.clone();
    let opened = tokio::task::spawn_blocking(move || {
        crate::credentials::projection::VaultProjectionOpener::from_environment()
            .open_blocking(&agent, &projection)
    })
    .await
    .map_err(|_| PullRpcError::credentials_refused("opening the credential projection failed"))?;
    opened
        .map(|env| {
            env.into_iter()
                .map(|(name, value)| AgentCredentialEnv { name, value })
                .collect()
        })
        .map_err(|error| PullRpcError::credentials_refused(error.to_string()))
}

/// Replace an `ExecuteAgent`'s credential reference by the credentials it
/// redeems for, and open its sealed credential projection, before the agent
/// runs. A request with neither is returned unchanged. Neither the reference
/// nor any credential is logged.
async fn redeem_execute_agent_credentials(
    mut request: PullRpcRequest,
    command_id: &str,
    redeemer: Option<&dyn CredentialRedeemer>,
) -> Result<PullRpcRequest, PullRpcError> {
    // A registered workflow command's execution references the SDK token
    // bound to its operation (Graph-Workflows GW4), redeemed the same way.
    if let PullRpcRequest::ExecuteOperation(execution) = &mut request {
        if let Some(reference) = execution.credential_reference.take() {
            let redeemer = redeemer.ok_or_else(|| {
                PullRpcError::credentials_refused(format!(
                    "command {command_id} references its credentials, and this executor has no \
                     connection to redeem them over"
                ))
            })?;
            let bundle = redeemer.redeem(command_id, &reference).await?;
            debug!(
                component = "pull-rpc-dispatcher",
                command_id = %command_id,
                credential_env = bundle.credential_env.len(),
                "redeemed the execution's credential reference"
            );
            execution.credential_env.extend(bundle.credential_env);
        }
        return Ok(request);
    }
    // A resumed Manager session's credentials (FM23 step 5, `sessions.resume`
    // 1.1.0): redeemed the same way, for the resumed agent's environment.
    if let PullRpcRequest::ResumeAgent(resume) = &mut request {
        if let Some(reference) = resume.credential_reference.take() {
            let redeemer = redeemer.ok_or_else(|| {
                PullRpcError::credentials_refused(format!(
                    "command {command_id} references its credentials, and this executor has no \
                     connection to redeem them over"
                ))
            })?;
            let bundle = redeemer.redeem(command_id, &reference).await?;
            debug!(
                component = "pull-rpc-dispatcher",
                command_id = %command_id,
                credential_env = bundle.credential_env.len(),
                "redeemed the resume's credential reference"
            );
            resume.credential_env.extend(bundle.credential_env);
        }
        return Ok(request);
    }
    let PullRpcRequest::ExecuteAgent {
        agent,
        credential_env,
        credential_files,
        credential_reference,
        credential_projection,
        ..
    } = &mut request
    else {
        return Ok(request);
    };
    if let Some(reference) = credential_reference.take() {
        let redeemer = redeemer.ok_or_else(|| {
            PullRpcError::credentials_refused(format!(
                "command {command_id} references its credentials, and this executor has no \
                 connection to redeem them over"
            ))
        })?;
        let bundle = redeemer.redeem(command_id, &reference).await?;
        debug!(
            component = "pull-rpc-dispatcher",
            command_id = %command_id,
            credential_env = bundle.credential_env.len(),
            credential_files = bundle.credential_files.len(),
            "redeemed the command's credential reference"
        );
        credential_env.extend(bundle.credential_env);
        credential_files.extend(bundle.credential_files);
    }
    if let Some(projection) = credential_projection.take() {
        let opened = match redeemer {
            Some(redeemer) => redeemer.open_projection(command_id, agent, &projection).await?,
            None => open_projection_with_environment_vault(agent, &projection).await?,
        };
        debug!(
            component = "pull-rpc-dispatcher",
            command_id = %command_id,
            credential_env = opened.len(),
            "opened the command's sealed credential projection"
        );
        // The projection's variables decide the credential the agent presents:
        // they replace any same-named variable the request carried.
        credential_env.retain(|existing| !opened.iter().any(|entry| entry.name == existing.name));
        credential_env.extend(opened);
    }
    Ok(request)
}

/// Side-effecting trait the dispatcher calls into. Production wires this
/// to the in-VM AgentHarborFS branch service + recorder; tests inject mocks.
///
/// Each method returns the matching `PullRpcResponse::*` variant on
/// success, or a [`PullRpcError`] envelope on failure. The dispatcher
/// itself does not synthesize errors except for transport-level cases
/// (a `Heartbeat`/`Goodbye` round-trip is handled internally).
#[async_trait]
pub trait LocalServices: Send + Sync {
    async fn get_session_diff(&self, session_id: &str) -> Result<SessionDiffPayload, PullRpcError>;

    async fn get_session_diff_path(
        &self,
        session_id: &str,
        path: &str,
    ) -> Result<SessionDiffPathPayload, PullRpcError> {
        let _ = (session_id, path);
        Err(PullRpcError::not_implemented(
            "get_session_diff_path not implemented in this LocalServices",
        ))
    }

    async fn read_session_file(
        &self,
        session_id: &str,
        path: &str,
    ) -> Result<SessionFilePayload, PullRpcError> {
        let _ = (session_id, path);
        Err(PullRpcError::not_implemented(
            "read_session_file not implemented in this LocalServices",
        ))
    }

    async fn list_branches(
        &self,
        workspace_path: Option<&str>,
    ) -> Result<BranchesPayload, PullRpcError> {
        let _ = workspace_path;
        Err(PullRpcError::not_implemented(
            "list_branches not implemented in this LocalServices",
        ))
    }

    async fn branch_status(&self, branch_id: &str) -> Result<BranchStatusPayload, PullRpcError> {
        let _ = branch_id;
        Err(PullRpcError::not_implemented(
            "branch_status not implemented in this LocalServices",
        ))
    }

    async fn branch_diff(
        &self,
        branch_id: &str,
        against: Option<&str>,
    ) -> Result<BranchDiffPayload, PullRpcError> {
        let _ = (branch_id, against);
        Err(PullRpcError::not_implemented(
            "branch_diff not implemented in this LocalServices",
        ))
    }

    async fn read_branch_file(
        &self,
        branch_id: &str,
        path: &str,
    ) -> Result<BranchFilePayload, PullRpcError>;

    async fn write_branch_file(
        &self,
        branch_id: &str,
        path: &str,
        bytes: Vec<u8>,
    ) -> Result<BranchFileWrittenPayload, PullRpcError>;

    async fn get_session_logs(
        &self,
        session_id: &str,
        since: Option<u64>,
        until: Option<u64>,
        limit: Option<u32>,
    ) -> Result<SessionLogsPayload, PullRpcError> {
        let _ = (session_id, since, until, limit);
        Err(PullRpcError::not_implemented(
            "get_session_logs not implemented in this LocalServices",
        ))
    }

    /// Session-Sharing M15: render the terminal snapshot-moment index for a
    /// session whose `recording.ahr` is held on this executor. Production
    /// wiring runs the SAME M13 render path the front-door REST handler uses
    /// (`ah_rest_server::handlers::recording_rpc`), so the delegated call
    /// reuses one implementation. Default = `not_implemented`.
    async fn get_recording_moments(
        &self,
        session_id: &str,
    ) -> Result<ah_executor_control_proto::RecordingRpcPayload, PullRpcError> {
        let _ = session_id;
        Err(PullRpcError::not_implemented(
            "get_recording_moments not implemented in this LocalServices",
        ))
    }

    /// Session-Sharing M15: seek-at-moment against the executor-held recording.
    /// `request_json` is a serialized `RecordingSeekRequest`.
    async fn recording_seek(
        &self,
        session_id: &str,
        request_json: &str,
    ) -> Result<ah_executor_control_proto::RecordingRpcPayload, PullRpcError> {
        let _ = (session_id, request_json);
        Err(PullRpcError::not_implemented(
            "recording_seek not implemented in this LocalServices",
        ))
    }

    /// Session-Sharing M15: bounded history range from the executor-held
    /// recording. `query_json` is a serialized `RecordingHistoryQuery`.
    async fn get_recording_history(
        &self,
        session_id: &str,
        query_json: &str,
    ) -> Result<ah_executor_control_proto::RecordingRpcPayload, PullRpcError> {
        let _ = (session_id, query_json);
        Err(PullRpcError::not_implemented(
            "get_recording_history not implemented in this LocalServices",
        ))
    }

    /// Hook the executor side wants to run when it sees its own
    /// Heartbeat reflected back from the server (e.g. update telemetry).
    /// Default = no-op.
    async fn on_heartbeat(&self, _executor_id: &str) {}

    /// Hook the executor side wants to run when it receives a Goodbye
    /// notification. Production may use this to flush local state. The
    /// dispatcher emits a structured log line either way.
    async fn on_goodbye(&self, _executor_id: &str, _reason: &str) {}

    /// LR3: run an agent invocation inside the executor's VM and
    /// return its captured exit status + stdout/stderr.
    ///
    /// Production implementations spawn the agent process (matching
    /// the non-VM `ah agent start` logic), wait for it to exit, and
    /// return the captured streams. The default returns
    /// `not_implemented` so executors that don't ship the agent
    /// runner can surface a structured error instead of an opaque
    /// framing failure.
    async fn execute_agent(
        &self,
        request: ExecuteAgentRequest<'_>,
    ) -> Result<AgentExitPayload, PullRpcError> {
        let _ = request;
        Err(PullRpcError::not_implemented(
            "execute_agent not implemented in this LocalServices",
        ))
    }

    /// Reattach (`Executor-Enrollment.md` §6.7.1): return the terminal result of
    /// an `ExecuteAgent` run this executor already started, identified by the
    /// host-assigned `session_id`.
    ///
    /// **This must never start an agent.** It either joins a run already in
    /// flight or returns a buffered one; see
    /// [`crate::server::agent_result_retention::RetainingLocalServices`], which
    /// is the implementation production installs. The default returns
    /// `not_implemented`, so an executor build without retention refuses the
    /// fetch with a structured envelope instead of hanging — and, critically,
    /// without re-running anything.
    async fn await_agent_result(&self, session_id: &str) -> Result<AgentExitPayload, PullRpcError> {
        let _ = session_id;
        Err(PullRpcError::not_implemented(
            "await_agent_result not implemented in this LocalServices (this executor cannot \
             resume an ExecuteAgent across a reconnect)",
        ))
    }

    /// A hosted workspace operation on the workspace of `session_id`, which is
    /// at `root` on this executor
    /// ([`ah_executor_control_proto::PullRpcRequest::Workspace`]). Production
    /// serves it with [`crate::server::executor_workspace`], which confines
    /// every path below `root`. The default refuses with `not_implemented`, so
    /// an executor that cannot serve hosted workspaces answers a defined error
    /// and the server never falls back to its own disk.
    async fn workspace(
        &self,
        session_id: &str,
        root: &str,
        op: ah_executor_control_proto::WorkspaceOp,
    ) -> Result<ah_executor_control_proto::WorkspaceResult, PullRpcError> {
        let _ = (session_id, root);
        Err(PullRpcError::not_implemented(format!(
            "workspace {} not implemented in this LocalServices",
            op.name()
        )))
    }

    /// Run a durable task operation's pinned program
    /// ([`PullRpcRequest::ExecuteOperation`]). Production wires
    /// [`crate::server::operation_runner::OperationRunner`]; the default is
    /// `not_implemented`, and an executor without it never advertises
    /// `operations.program`, so it is never sent one.
    async fn execute_operation(
        &self,
        request: ah_executor_control_proto::OperationExecutionRequest,
    ) -> Result<ah_executor_control_proto::OperationExitPayload, PullRpcError> {
        let _ = request;
        Err(PullRpcError::not_implemented(
            "execute_operation not implemented in this LocalServices",
        ))
    }

    /// Stop an operation execution's program
    /// ([`PullRpcRequest::CancelOperation`]).
    async fn cancel_operation(&self, session_id: &str) -> Result<(), PullRpcError> {
        let _ = session_id;
        Err(PullRpcError::not_implemented(
            "cancel_operation not implemented in this LocalServices",
        ))
    }

    /// Resume a session on this executor under `ah agent record`
    /// ([`PullRpcRequest::ResumeAgent`], Fleet-Session-Archive.md §5).
    /// Production wires [`crate::server::archived_resume_executor`]; the
    /// default is `not_implemented`, so an executor without it answers a
    /// defined error and runs nothing.
    async fn resume_agent(
        &self,
        request: ah_executor_control_proto::ResumeAgentRequest,
    ) -> Result<ah_executor_control_proto::ResumeAgentPayload, PullRpcError> {
        let _ = request;
        Err(PullRpcError::not_implemented(
            "resume_agent not implemented in this LocalServices",
        ))
    }

    /// The server says `session_id` ended
    /// ([`PullRpcRequest::EndSession`], `specs/Executor-Enrollment.md`
    /// §3.1.1, D8): release what this executor holds for it. Idempotent. The
    /// default holds nothing per session and releases nothing; a wrapper must
    /// pass it on to what it wraps.
    async fn end_session(&self, session_id: &str) -> Result<(), PullRpcError> {
        let _ = session_id;
        Ok(())
    }
}

/// LR3: borrowed view of the [`PullRpcRequest::ExecuteAgent`] payload
/// passed to [`LocalServices::execute_agent`]. Keeps the trait method
/// signature concise and avoids cloning a long argv vector.
pub struct ExecuteAgentRequest<'a> {
    pub session_id: Option<&'a str>,
    pub agent: &'a str,
    pub prompt: Option<&'a str>,
    pub cwd: Option<&'a str>,
    pub model: Option<&'a str>,
    pub acp_agent_cmd: Option<&'a str>,
    pub non_interactive: bool,
    pub fs_snapshots: Option<&'a str>,
    pub credential_files: &'a [AgentCredentialFile],
    pub credential_env: &'a [AgentCredentialEnv],
    pub output_files: &'a [String],
    /// The session's server-assembled prompt, as the JSON
    /// `ah_prompt_assembly::PromptSnapshot` document `ExecuteAgent` carries
    /// (Enabled-Practices EP2); the executor delivers it to the agent
    /// unchanged.
    pub prompt_snapshot: Option<&'a str>,
    /// The session's hard deadline (Unix seconds) the server sent
    /// (`ExecuteAgent.session_deadline_unix`, D5); `None` when it sent none.
    pub session_deadline_unix: Option<i64>,
}

/// Owned counterpart of [`ExecuteAgentRequest`].
///
/// Needed because reattach support runs the agent in a **detached** task (see
/// [`crate::server::agent_result_retention`]): a `'static` task cannot hold the
/// borrowed view, whose lifetime is tied to the decoded request on the stream
/// handler's stack — the very stack that disappears when the connection dies.
#[derive(Debug, Clone)]
pub struct OwnedExecuteAgentRequest {
    pub session_id: Option<String>,
    pub agent: String,
    pub prompt: Option<String>,
    pub cwd: Option<String>,
    pub model: Option<String>,
    pub acp_agent_cmd: Option<String>,
    pub non_interactive: bool,
    pub fs_snapshots: Option<String>,
    pub credential_files: Vec<AgentCredentialFile>,
    pub credential_env: Vec<AgentCredentialEnv>,
    pub output_files: Vec<String>,
    pub prompt_snapshot: Option<String>,
    pub session_deadline_unix: Option<i64>,
}

impl OwnedExecuteAgentRequest {
    pub fn from_borrowed(request: &ExecuteAgentRequest<'_>) -> Self {
        Self {
            session_id: request.session_id.map(ToString::to_string),
            agent: request.agent.to_string(),
            prompt: request.prompt.map(ToString::to_string),
            cwd: request.cwd.map(ToString::to_string),
            model: request.model.map(ToString::to_string),
            acp_agent_cmd: request.acp_agent_cmd.map(ToString::to_string),
            non_interactive: request.non_interactive,
            fs_snapshots: request.fs_snapshots.map(ToString::to_string),
            credential_files: request.credential_files.to_vec(),
            credential_env: request.credential_env.to_vec(),
            output_files: request.output_files.to_vec(),
            prompt_snapshot: request.prompt_snapshot.map(ToString::to_string),
            session_deadline_unix: request.session_deadline_unix,
        }
    }

    pub fn borrowed(&self) -> ExecuteAgentRequest<'_> {
        ExecuteAgentRequest {
            session_id: self.session_id.as_deref(),
            agent: self.agent.as_str(),
            prompt: self.prompt.as_deref(),
            cwd: self.cwd.as_deref(),
            model: self.model.as_deref(),
            acp_agent_cmd: self.acp_agent_cmd.as_deref(),
            non_interactive: self.non_interactive,
            fs_snapshots: self.fs_snapshots.as_deref(),
            credential_files: self.credential_files.as_slice(),
            credential_env: self.credential_env.as_slice(),
            output_files: self.output_files.as_slice(),
            prompt_snapshot: self.prompt_snapshot.as_deref(),
            session_deadline_unix: self.session_deadline_unix,
        }
    }
}

/// What an inbound bidi stream on the fleet connection carries, as its first
/// bytes tell.
///
/// The hub opens two kinds of stream on an executor's enrollment connection:
/// pull-RPC requests, framed as a 4-byte little-endian length and a JSON body
/// ([`ah_executor_control_proto::write_message`]), and — Self-Hosted-Fleet
/// M14 — the terminal attach (`AttachSessionTerminal`), a bare JSON control
/// message with no length prefix (`ah_connectivity::attach_client`). They
/// cannot be confused: a bare JSON object starts with `{` followed by
/// printable ASCII, whose first four bytes read as a little-endian length are
/// at least `0x2000_0000` (512 MiB), far above the largest pull-RPC frame
/// ([`ah_executor_control_proto::MAX_MESSAGE_BYTES`], 8 MiB), so no valid
/// frame starts that way.
#[derive(Debug, PartialEq, Eq)]
enum InboundStream {
    /// A pull-RPC frame's body (the length prefix consumed).
    PullRpcFrame(Vec<u8>),
    /// A control-message stream; the bytes already read off it.
    ControlMessage(Vec<u8>),
}

/// Read the first bytes of an inbound stream and tell which kind it is
/// ([`InboundStream`]); for a pull-RPC frame, read the whole frame.
async fn read_inbound_stream<R>(
    recv: &mut R,
) -> Result<InboundStream, ah_executor_control_proto::CodecError>
where
    R: tokio::io::AsyncRead + Unpin + ?Sized,
{
    use ah_executor_control_proto::{CodecError, MAX_MESSAGE_BYTES};
    let mut prefix = [0u8; 4];
    recv.read_exact(&mut prefix).await.map_err(|err| {
        if err.kind() == std::io::ErrorKind::UnexpectedEof {
            CodecError::Truncated
        } else {
            CodecError::Io(err)
        }
    })?;
    let len = u32::from_le_bytes(prefix) as usize;
    if len > MAX_MESSAGE_BYTES {
        if prefix[0] == b'{' {
            return Ok(InboundStream::ControlMessage(prefix.to_vec()));
        }
        return Err(CodecError::TooLarge(len));
    }
    let mut body = vec![0u8; len];
    recv.read_exact(&mut body).await.map_err(|err| {
        if err.kind() == std::io::ErrorKind::UnexpectedEof {
            CodecError::Truncated
        } else {
            CodecError::Io(err)
        }
    })?;
    Ok(InboundStream::PullRpcFrame(body))
}

/// Serve a control-message stream that arrived on the fleet connection: the
/// terminal attach, served by the code `ah agent enroll` executors serve it
/// with ([`crate::agent::enroll::serve_fleet_attach_stream`]).
async fn serve_control_stream(send: quinn::SendStream, recv: quinn::RecvStream, prefix: Vec<u8>) {
    if let Err(err) = crate::agent::enroll::serve_fleet_attach_stream(send, recv, prefix).await {
        warn!(
            component = "pull-rpc-dispatcher",
            error = %err,
            "control stream on the fleet connection failed"
        );
    }
}

/// Accept and serve one inbound bidi stream. Decodes the request,
/// runs the matching `LocalServices` method, encodes the response; a
/// control-message stream (the terminal attach) is handed to
/// [`serve_control_stream`].
async fn serve_one_stream(
    conn: quinn::Connection,
    services: Arc<dyn LocalServices>,
    send: quinn::SendStream,
    recv: quinn::RecvStream,
    activity: Option<Arc<Mutex<EnrollmentActivity>>>,
) {
    with_pull_rpc_activity(activity, async move {
        serve_one_stream_inner(conn, services, send, recv).await;
    })
    .await;
}

async fn with_pull_rpc_activity<Fut, T>(
    activity: Option<Arc<Mutex<EnrollmentActivity>>>,
    fut: Fut,
) -> T
where
    Fut: std::future::Future<Output = T>,
{
    if let Some(activity) = activity.as_ref() {
        activity.lock().await.begin_pull_rpc(Instant::now());
    }

    let output = fut.await;

    if let Some(activity) = activity.as_ref() {
        activity.lock().await.finish_pull_rpc(Instant::now());
    }

    output
}

async fn serve_one_stream_inner(
    conn: quinn::Connection,
    services: Arc<dyn LocalServices>,
    mut send: quinn::SendStream,
    mut recv: quinn::RecvStream,
) {
    let bytes = match read_inbound_stream(&mut recv).await {
        Ok(InboundStream::PullRpcFrame(bytes)) => bytes,
        Ok(InboundStream::ControlMessage(prefix)) => {
            serve_control_stream(send, recv, prefix).await;
            return;
        }
        Err(err) => {
            warn!(
                component = "pull-rpc-dispatcher",
                error = %err,
                "failed to read inbound pull-RPC frame; dropping stream"
            );
            return;
        }
    };
    let request: PullRpcRequest = match serde_json::from_slice(&bytes) {
        Ok(req) => req,
        Err(err) => {
            warn!(
                component = "pull-rpc-dispatcher",
                error = %err,
                "failed to decode inbound pull-RPC request; dropping stream"
            );
            return;
        }
    };
    debug!(
        component = "pull-rpc-dispatcher",
        method = request.method_name(),
        "dispatching pull-RPC"
    );
    let send = &mut send;
    let peer_closed = async {
        tokio::select! {
            stopped = send.stopped() => {
                debug!(
                    component = "pull-rpc-dispatcher",
                    stopped = ?stopped,
                    "pull-RPC peer stopped receiving response; cancelling dispatch"
                );
            }
            _ = conn.closed() => {
                debug!(
                    component = "pull-rpc-dispatcher",
                    "pull-RPC connection closed before response; cancelling dispatch"
                );
            }
        }
    };
    let Some(response) = dispatch_until_peer_open(services.as_ref(), request, peer_closed).await
    else {
        return;
    };
    if let Err(err) = write_message(send, &response).await {
        warn!(
            component = "pull-rpc-dispatcher",
            error = %err,
            "failed to write pull-RPC response"
        );
        return;
    }
    if let Err(err) = send.finish() {
        debug!(
            component = "pull-rpc-dispatcher",
            error = %err,
            "send.finish() error (often benign — peer already closed)"
        );
    }
}

async fn dispatch_until_peer_open<C>(
    services: &dyn LocalServices,
    request: PullRpcRequest,
    peer_closed: C,
) -> Option<PullRpcResponse>
where
    C: std::future::Future<Output = ()>,
{
    tokio::pin!(peer_closed);
    tokio::select! {
        response = dispatch(services, request) => Some(response),
        _ = &mut peer_closed => None,
    }
}

/// Pure dispatch function: maps a [`PullRpcRequest`] to a
/// [`PullRpcResponse`] via the supplied [`LocalServices`].
pub async fn dispatch(services: &dyn LocalServices, request: PullRpcRequest) -> PullRpcResponse {
    match request {
        PullRpcRequest::GetSessionDiff { session_id } => {
            match services.get_session_diff(&session_id).await {
                Ok(p) => PullRpcResponse::SessionDiff(p),
                Err(e) => PullRpcResponse::Error(e),
            }
        }
        PullRpcRequest::GetSessionDiffPath { session_id, path } => {
            match services.get_session_diff_path(&session_id, &path).await {
                Ok(p) => PullRpcResponse::SessionDiffPath(p),
                Err(e) => PullRpcResponse::Error(e),
            }
        }
        PullRpcRequest::ReadSessionFile { session_id, path } => {
            match services.read_session_file(&session_id, &path).await {
                Ok(p) => PullRpcResponse::SessionFile(p),
                Err(e) => PullRpcResponse::Error(e),
            }
        }
        PullRpcRequest::ListBranches { workspace_path } => {
            match services.list_branches(workspace_path.as_deref()).await {
                Ok(p) => PullRpcResponse::Branches(p),
                Err(e) => PullRpcResponse::Error(e),
            }
        }
        PullRpcRequest::BranchStatus { branch_id } => {
            match services.branch_status(&branch_id).await {
                Ok(p) => PullRpcResponse::BranchStatus(p),
                Err(e) => PullRpcResponse::Error(e),
            }
        }
        PullRpcRequest::BranchDiff { branch_id, against } => {
            match services.branch_diff(&branch_id, against.as_deref()).await {
                Ok(p) => PullRpcResponse::BranchDiff(p),
                Err(e) => PullRpcResponse::Error(e),
            }
        }
        PullRpcRequest::ReadBranchFile { branch_id, path } => {
            match services.read_branch_file(&branch_id, &path).await {
                Ok(p) => PullRpcResponse::BranchFile(p),
                Err(e) => PullRpcResponse::Error(e),
            }
        }
        PullRpcRequest::WriteBranchFile {
            branch_id,
            path,
            bytes_b64,
        } => {
            use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
            match B64.decode(bytes_b64) {
                Ok(bytes) => match services.write_branch_file(&branch_id, &path, bytes).await {
                    Ok(p) => PullRpcResponse::BranchFileWritten(p),
                    Err(e) => PullRpcResponse::Error(e),
                },
                Err(err) => PullRpcResponse::Error(PullRpcError::bad_request(format!(
                    "write_branch_file: bytes_b64 was not valid base64: {err}"
                ))),
            }
        }
        PullRpcRequest::GetSessionLogs {
            session_id,
            since,
            until,
            limit,
        } => match services.get_session_logs(&session_id, since, until, limit).await {
            Ok(p) => PullRpcResponse::SessionLogs(p),
            Err(e) => PullRpcResponse::Error(e),
        },
        PullRpcRequest::GetRecordingMoments { session_id } => {
            match services.get_recording_moments(&session_id).await {
                Ok(p) => PullRpcResponse::RecordingMoments(p),
                Err(e) => PullRpcResponse::Error(e),
            }
        }
        PullRpcRequest::RecordingSeek {
            session_id,
            request_json,
        } => match services.recording_seek(&session_id, &request_json).await {
            Ok(p) => PullRpcResponse::RecordingSeek(p),
            Err(e) => PullRpcResponse::Error(e),
        },
        PullRpcRequest::GetRecordingHistory {
            session_id,
            query_json,
        } => match services.get_recording_history(&session_id, &query_json).await {
            Ok(p) => PullRpcResponse::RecordingHistory(p),
            Err(e) => PullRpcResponse::Error(e),
        },
        PullRpcRequest::StreamSessionEvents { session_id } => {
            // M15: streaming is deferred. We return an explicit
            // `not_implemented` so the server-side handler can map it
            // onto `501 Not Implemented` (or its own equivalent)
            // without parsing free-form text.
            let _ = session_id;
            PullRpcResponse::Error(PullRpcError::not_implemented(
                "stream_session_events: long-lived bidi stream RPC is deferred to a follow-up milestone",
            ))
        }
        PullRpcRequest::Heartbeat { executor_id } => {
            services.on_heartbeat(&executor_id).await;
            PullRpcResponse::Ack
        }
        PullRpcRequest::Goodbye {
            executor_id,
            reason,
        } => {
            services.on_goodbye(&executor_id, &reason).await;
            tracing::info!(
                component = "pull-rpc-dispatcher",
                executor_id = %executor_id,
                reason = %reason,
                "executor goodbye received"
            );
            PullRpcResponse::Ack
        }
        // A reference still here was never redeemed: the request reached this
        // executor outside a fenced durable command (the only path that
        // redeems), and the run never starts without its credentials.
        PullRpcRequest::ExecuteAgent {
            credential_reference: Some(_),
            ..
        } => PullRpcResponse::Error(PullRpcError::credentials_refused(
            "execute_agent: the command references its credentials, which are redeemed only \
             for a fenced durable command",
        )),
        // A sealed projection still here was never opened: like a reference, it
        // is opened only for a fenced durable command, and the run never starts
        // without the credential it carries.
        PullRpcRequest::ExecuteAgent {
            credential_projection: Some(_),
            ..
        } => PullRpcResponse::Error(PullRpcError::credentials_refused(
            "execute_agent: the command carries a sealed credential projection, which is \
             opened only for a fenced durable command",
        )),
        PullRpcRequest::ExecuteAgent {
            session_id,
            agent,
            prompt,
            cwd,
            model,
            acp_agent_cmd,
            non_interactive,
            fs_snapshots,
            credential_files,
            credential_env,
            credential_reference: None,
            credential_projection: None,
            output_files,
            prompt_snapshot,
            session_deadline_unix,
        } => {
            let req = ExecuteAgentRequest {
                session_id: session_id.as_deref(),
                agent: agent.as_str(),
                prompt: prompt.as_deref(),
                cwd: cwd.as_deref(),
                model: model.as_deref(),
                acp_agent_cmd: acp_agent_cmd.as_deref(),
                non_interactive,
                fs_snapshots: fs_snapshots.as_deref(),
                credential_files: credential_files.as_slice(),
                credential_env: credential_env.as_slice(),
                output_files: output_files.as_slice(),
                prompt_snapshot: prompt_snapshot.as_deref(),
                session_deadline_unix,
            };
            match services.execute_agent(req).await {
                Ok(p) => PullRpcResponse::AgentExited(p),
                Err(e) => PullRpcResponse::Error(e),
            }
        }
        // Reattach fetch (`Executor-Enrollment.md` §6.7.1). Deliberately routed
        // to a DIFFERENT `LocalServices` method than `ExecuteAgent`: there is no
        // code path from here that can spawn an agent, which is what makes
        // at-most-once execution across a reconnect structural rather than a
        // convention the caller has to honour.
        PullRpcRequest::AwaitAgentResult { session_id } => {
            match services.await_agent_result(&session_id).await {
                Ok(p) => PullRpcResponse::AgentExited(p),
                Err(e) => PullRpcResponse::Error(e),
            }
        }
        PullRpcRequest::Workspace {
            session_id,
            root,
            op,
        } => match services.workspace(&session_id, &root, op).await {
            Ok(result) => PullRpcResponse::Workspace { result },
            Err(e) => PullRpcResponse::Error(e),
        },
        PullRpcRequest::ExecuteOperation(request) => {
            match services.execute_operation(request).await {
                Ok(p) => PullRpcResponse::OperationExited(p),
                Err(e) => PullRpcResponse::Error(e),
            }
        }
        PullRpcRequest::CancelOperation { session_id } => {
            match services.cancel_operation(&session_id).await {
                Ok(()) => PullRpcResponse::Ack,
                Err(e) => PullRpcResponse::Error(e),
            }
        }
        // As for `ExecuteAgent`: a resume's reference still here was never
        // redeemed, and the resumed agent never runs without its credentials.
        PullRpcRequest::ResumeAgent(request) if request.credential_reference.is_some() => {
            PullRpcResponse::Error(PullRpcError::credentials_refused(
                "resume_agent: the command references its credentials, which are redeemed only \
                 for a fenced durable command",
            ))
        }
        PullRpcRequest::ResumeAgent(request) => match services.resume_agent(request).await {
            Ok(p) => PullRpcResponse::AgentResumed(p),
            Err(e) => PullRpcResponse::Error(e),
        },
        PullRpcRequest::EndSession { session_id } => {
            match services.end_session(&session_id).await {
                Ok(()) => PullRpcResponse::Ack,
                Err(e) => PullRpcResponse::Error(e),
            }
        }
    }
}

/// Accept and serve one inbound bidi stream carrying a
/// [`FencedPullRpcRequest`] (Durable-Execution-State-and-HA M4 §4). Decodes the
/// request, runs the **epoch fence first** (a stale-owner RPC is rejected
/// before any [`LocalServices`] method runs), then encodes the response.
async fn serve_one_fenced_stream(
    services: Arc<dyn LocalServices>,
    fence: ExecutorEpochFence,
    redeemer: Arc<dyn CredentialRedeemer>,
    mut send: quinn::SendStream,
    mut recv: quinn::RecvStream,
) {
    // Read the raw frame once, then prefer the fenced envelope. A legacy
    // sender that still writes a bare `PullRpcRequest` (e.g. the Hello
    // handshake path or an older client) is dispatched UNFENCED so the
    // serving side is always fenced-capable without breaking existing peers.
    // A control-message stream (the terminal attach) is not a pull RPC and
    // carries no fencing tuple; it is served as `ah agent enroll` serves it.
    let bytes = match read_inbound_stream(&mut recv).await {
        Ok(InboundStream::PullRpcFrame(b)) => b,
        Ok(InboundStream::ControlMessage(prefix)) => {
            serve_control_stream(send, recv, prefix).await;
            return;
        }
        Err(err) => {
            warn!(
                component = "pull-rpc-dispatcher",
                error = %err,
                "failed to read inbound pull-RPC frame; dropping stream"
            );
            return;
        }
    };
    let response = match serde_json::from_slice::<FencedPullRpcRequest>(&bytes) {
        Ok(fenced) => {
            debug!(
                component = "pull-rpc-dispatcher",
                method = fenced.request.method_name(),
                cell_id = %fenced.fencing.cell_id,
                shard_id = %fenced.fencing.shard_id,
                shard_epoch = fenced.fencing.shard_epoch,
                "dispatching fenced pull-RPC"
            );
            dispatch_fenced_with_redeemer(
                services.as_ref(),
                &fence,
                fenced,
                Some(redeemer.as_ref()),
            )
            .await
        }
        Err(_) => match serde_json::from_slice::<PullRpcRequest>(&bytes) {
            Ok(request) => {
                debug!(
                    component = "pull-rpc-dispatcher",
                    method = request.method_name(),
                    "dispatching legacy unfenced pull-RPC (no fencing tuple on the wire)"
                );
                dispatch(services.as_ref(), request).await
            }
            Err(err) => {
                warn!(
                    component = "pull-rpc-dispatcher",
                    error = %err,
                    "inbound frame is neither a fenced nor a bare pull-RPC request; dropping stream"
                );
                return;
            }
        },
    };
    if let Err(err) = write_message(&mut send, &response).await {
        warn!(component = "pull-rpc-dispatcher", error = %err, "failed to write fenced pull-RPC response");
        return;
    }
    if let Err(err) = send.finish() {
        debug!(component = "pull-rpc-dispatcher", error = %err, "send.finish() error (often benign)");
    }
}

/// Drive an inbound QUIC connection whose streams carry
/// [`FencedPullRpcRequest`]s (Durable-Execution-State-and-HA M4 §4): every RPC
/// is epoch-fenced against the executor's durable accepted-epoch state before
/// it runs. This is the production executor RPC path once the canonical
/// identity tuple is threaded onto RPCs.
pub async fn serve_connection_fenced(
    conn: quinn::Connection,
    services: Arc<dyn LocalServices>,
    fence: ExecutorEpochFence,
) {
    serve_connection_fenced_with_activity(conn, services, fence, None).await;
}

/// Drive an epoch-fenced inbound QUIC connection while reflecting in-flight
/// pull-RPC work into the enrollment activity counters used by idle shutdown.
pub async fn serve_connection_fenced_with_activity(
    conn: quinn::Connection,
    services: Arc<dyn LocalServices>,
    fence: ExecutorEpochFence,
    activity: Option<Arc<Mutex<EnrollmentActivity>>>,
) {
    // A credential reference is redeemed over this same connection: the
    // gateway at its other end authenticated this executor's SVID.
    let redeemer: Arc<dyn CredentialRedeemer> =
        Arc::new(ConnectionCredentialRedeemer::new(conn.clone()));
    loop {
        match conn.accept_bi().await {
            Ok((send, recv)) => {
                let services = services.clone();
                let fence = fence.clone();
                let activity = activity.clone();
                let redeemer = redeemer.clone();
                tokio::spawn(async move {
                    with_pull_rpc_activity(activity, async move {
                        serve_one_fenced_stream(services, fence, redeemer, send, recv).await;
                    })
                    .await;
                });
            }
            Err(err) => {
                debug!(component = "pull-rpc-dispatcher", error = %err, "QUIC connection closed; fenced dispatcher exiting");
                return;
            }
        }
    }
}

/// Drive an inbound QUIC connection: accept bidi streams in a loop and
/// hand each one off to [`serve_one_stream`]. Returns when the peer
/// closes the connection.
pub async fn serve_connection(conn: quinn::Connection, services: Arc<dyn LocalServices>) {
    serve_connection_with_activity(conn, services, None).await;
}

/// Drive an inbound QUIC connection while reflecting in-flight pull-RPC
/// work into the enrollment activity counters used by idle shutdown.
pub async fn serve_connection_with_activity(
    conn: quinn::Connection,
    services: Arc<dyn LocalServices>,
    activity: Option<Arc<Mutex<EnrollmentActivity>>>,
) {
    loop {
        match conn.accept_bi().await {
            Ok((send, recv)) => {
                let services = services.clone();
                let stream_conn = conn.clone();
                let activity = activity.clone();
                tokio::spawn(async move {
                    serve_one_stream(stream_conn, services, send, recv, activity).await;
                });
            }
            Err(err) => {
                debug!(
                    component = "pull-rpc-dispatcher",
                    error = %err,
                    "QUIC connection closed; dispatcher exiting"
                );
                return;
            }
        }
    }
}

// =============================================================================
// Mock implementation used by tests
// =============================================================================

#[cfg(any(test, feature = "test-mock"))]
pub mod mock {
    use super::*;
    use std::collections::HashMap;
    use tokio::sync::RwLock;

    type AgentRunRecord = (Option<String>, String, Option<String>);

    /// A `LocalServices` impl that answers from a pre-populated fixture
    /// table. Tests build one of these, register fixtures, and pass it
    /// into the M15 integration tests' QUIC harness.
    #[derive(Default)]
    pub struct MockBranchService {
        pub session_diffs: RwLock<HashMap<String, SessionDiffPayload>>,
        pub session_files: RwLock<HashMap<(String, String), SessionFilePayload>>,
        pub branch_files: RwLock<HashMap<(String, String), BranchFilePayload>>,
        pub branch_lists: RwLock<HashMap<Option<String>, BranchesPayload>>,
        pub writes: RwLock<Vec<(String, String, Vec<u8>)>>,
        pub heartbeats: RwLock<Vec<String>>,
        pub goodbyes: RwLock<Vec<(String, String)>>,
        /// LR3: captured `ExecuteAgent` invocations
        /// (`(session_id, agent, prompt)`) so tests can assert the
        /// dispatcher routed the call.
        pub agent_runs: RwLock<Vec<AgentRunRecord>>,
        /// LR3: synthetic exit payload returned by `execute_agent`.
        /// Defaults to `(0, "", "")`; tests override via
        /// `install_agent_exit`.
        pub agent_exit: RwLock<Option<AgentExitPayload>>,
    }

    impl MockBranchService {
        pub fn new() -> Self {
            Self::default()
        }

        pub async fn install_session_diff(&self, session_id: &str, payload: SessionDiffPayload) {
            self.session_diffs.write().await.insert(session_id.to_string(), payload);
        }

        pub async fn install_session_file(
            &self,
            session_id: &str,
            path: &str,
            payload: SessionFilePayload,
        ) {
            self.session_files
                .write()
                .await
                .insert((session_id.to_string(), path.to_string()), payload);
        }

        pub async fn install_branch_file(
            &self,
            branch_id: &str,
            path: &str,
            payload: BranchFilePayload,
        ) {
            self.branch_files
                .write()
                .await
                .insert((branch_id.to_string(), path.to_string()), payload);
        }

        pub async fn install_branches(&self, key: Option<String>, payload: BranchesPayload) {
            self.branch_lists.write().await.insert(key, payload);
        }

        pub async fn writes_for(&self, branch_id: &str, path: &str) -> Vec<Vec<u8>> {
            let g = self.writes.read().await;
            g.iter()
                .filter(|(b, p, _)| b == branch_id && p == path)
                .map(|(_, _, body)| body.clone())
                .collect()
        }

        pub async fn heartbeats(&self) -> Vec<String> {
            self.heartbeats.read().await.clone()
        }

        pub async fn goodbyes(&self) -> Vec<(String, String)> {
            self.goodbyes.read().await.clone()
        }

        /// LR3: register the synthetic [`AgentExitPayload`] that
        /// `execute_agent` returns. Defaults to `Ok((0, "", ""))`
        /// when not registered.
        pub async fn install_agent_exit(&self, payload: AgentExitPayload) {
            *self.agent_exit.write().await = Some(payload);
        }

        /// LR3: snapshot the captured `(session_id, agent, prompt)` tuples.
        pub async fn agent_runs(&self) -> Vec<AgentRunRecord> {
            self.agent_runs.read().await.clone()
        }
    }

    #[async_trait]
    impl LocalServices for MockBranchService {
        async fn get_session_diff(
            &self,
            session_id: &str,
        ) -> Result<SessionDiffPayload, PullRpcError> {
            self.session_diffs.read().await.get(session_id).cloned().ok_or_else(|| {
                PullRpcError::not_found(format!(
                    "mock: no session_diff registered for {session_id}"
                ))
            })
        }

        async fn read_session_file(
            &self,
            session_id: &str,
            path: &str,
        ) -> Result<SessionFilePayload, PullRpcError> {
            self.session_files
                .read()
                .await
                .get(&(session_id.to_string(), path.to_string()))
                .cloned()
                .ok_or_else(|| {
                    PullRpcError::not_found(format!(
                        "mock: no session_file for ({session_id}, {path})"
                    ))
                })
        }

        async fn list_branches(
            &self,
            workspace_path: Option<&str>,
        ) -> Result<BranchesPayload, PullRpcError> {
            let key = workspace_path.map(|s| s.to_string());
            self.branch_lists.read().await.get(&key).cloned().ok_or_else(|| {
                PullRpcError::not_found(format!(
                    "mock: no branches registered for workspace_path={key:?}"
                ))
            })
        }

        async fn branch_status(
            &self,
            branch_id: &str,
        ) -> Result<BranchStatusPayload, PullRpcError> {
            let files = self.branch_files.read().await;
            let head = files
                .iter()
                .find(|((b, _), _)| b == branch_id)
                .map(|(_, p)| p.snapshot_id.clone())
                .ok_or_else(|| {
                    PullRpcError::not_found(format!("mock: no files for branch {branch_id}"))
                })?;
            Ok(BranchStatusPayload {
                branch_id: branch_id.to_string(),
                head_snapshot_id: head,
                dirty: false,
            })
        }

        async fn read_branch_file(
            &self,
            branch_id: &str,
            path: &str,
        ) -> Result<BranchFilePayload, PullRpcError> {
            self.branch_files
                .read()
                .await
                .get(&(branch_id.to_string(), path.to_string()))
                .cloned()
                .ok_or_else(|| {
                    PullRpcError::not_found(format!(
                        "mock: no branch_file for ({branch_id}, {path})"
                    ))
                })
        }

        async fn write_branch_file(
            &self,
            branch_id: &str,
            path: &str,
            bytes: Vec<u8>,
        ) -> Result<BranchFileWrittenPayload, PullRpcError> {
            let bytes_written = bytes.len() as u64;
            self.writes.write().await.push((
                branch_id.to_string(),
                path.to_string(),
                bytes.clone(),
            ));
            // Synthesize a new snapshot id so the round-trip response
            // looks plausible. The mock keeps the bytes in the branch
            // file table so a subsequent read sees the latest content.
            let head_snapshot_id = format!("mock-snap-{}", bytes_written);
            let payload = BranchFilePayload {
                branch_id: branch_id.to_string(),
                path: path.to_string(),
                snapshot_id: head_snapshot_id.clone(),
                content_type: "application/octet-stream".to_string(),
                size_bytes: bytes_written,
                bytes_b64: {
                    use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
                    B64.encode(&bytes)
                },
            };
            self.branch_files
                .write()
                .await
                .insert((branch_id.to_string(), path.to_string()), payload);

            Ok(BranchFileWrittenPayload {
                branch_id: branch_id.to_string(),
                path: path.to_string(),
                head_snapshot_id,
                bytes_written,
            })
        }

        async fn on_heartbeat(&self, executor_id: &str) {
            self.heartbeats.write().await.push(executor_id.to_string());
        }

        async fn on_goodbye(&self, executor_id: &str, reason: &str) {
            self.goodbyes.write().await.push((executor_id.to_string(), reason.to_string()));
        }

        async fn execute_agent(
            &self,
            request: ExecuteAgentRequest<'_>,
        ) -> Result<AgentExitPayload, PullRpcError> {
            self.agent_runs.write().await.push((
                request.session_id.map(str::to_string),
                request.agent.to_string(),
                request.prompt.map(str::to_string),
            ));
            Ok(
                self.agent_exit.read().await.clone().unwrap_or(AgentExitPayload {
                    exit_code: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                    output_files: Vec::new(),
                }),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_executor_control_proto::{PullRpcError, SessionDiffPayload, SessionFilePayload};
    use mock::MockBranchService;
    use tokio::sync::Notify;

    fn create_test_log(test_name: &str) -> std::path::PathBuf {
        let dir = std::path::PathBuf::from("target/test-logs/ah-cli");
        std::fs::create_dir_all(&dir).expect("create pull-rpc test log directory");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time should be after Unix epoch")
            .as_nanos();
        let path = dir.join(format!(
            "pull-rpc-{test_name}-{}-{now}.log",
            std::process::id()
        ));
        std::fs::write(
            &path,
            format!("test_name={test_name}\npid={}\n", std::process::id()),
        )
        .expect("write pull-rpc test log");
        path
    }

    /// Self-Hosted-Fleet M14: the fleet connection's two stream kinds are told
    /// apart by their first bytes. A length-prefixed pull-RPC frame (of any
    /// length, including one whose low length byte is `{`) is read whole; a
    /// bare JSON control message (the terminal attach the hub opens) is
    /// handed on with the bytes already read; a prefix that is neither is
    /// refused as too large rather than allocated.
    #[tokio::test]
    async fn inbound_streams_are_told_apart_by_their_first_bytes() {
        let log = create_test_log("inbound_streams_are_told_apart_by_their_first_bytes");
        let mut framed = Vec::new();
        write_message(
            &mut framed,
            &PullRpcRequest::GetSessionDiff {
                session_id: "s-1".into(),
            },
        )
        .await
        .expect("frame a pull-RPC request");
        let body = framed[4..].to_vec();
        let mut reader = framed.as_slice();
        assert_eq!(
            read_inbound_stream(&mut reader).await.expect("read the frame"),
            InboundStream::PullRpcFrame(body),
            "log={}",
            log.display()
        );

        // A frame whose low length byte happens to be `{` (0x7b) is still a
        // frame: its length is within the frame limit.
        let mut brace_len = vec![b'{', 0, 0, 0];
        brace_len.extend(std::iter::repeat_n(b'x', usize::from(b'{')));
        let mut reader = brace_len.as_slice();
        assert!(matches!(
            read_inbound_stream(&mut reader).await,
            Ok(InboundStream::PullRpcFrame(body)) if body.len() == usize::from(b'{')
        ));

        let attach = serde_json::to_vec(
            &ah_connectivity::control_messages::ControlMessage::AttachSessionTerminal(
                ah_connectivity::control_messages::AttachSessionTerminal {
                    session_id: "s-1".into(),
                    execution_id: None,
                    mode: "rw".into(),
                    backlog: None,
                    cols: 80,
                    rows: 24,
                    connection_epoch: None,
                },
            ),
        )
        .expect("encode an attach request");
        let mut reader = attach.as_slice();
        assert_eq!(
            read_inbound_stream(&mut reader).await.expect("classify the attach stream"),
            InboundStream::ControlMessage(attach[..4].to_vec()),
            "log={}",
            log.display()
        );

        let mut reader: &[u8] = &[0xff, 0xff, 0xff, 0x7f];
        assert!(matches!(
            read_inbound_stream(&mut reader).await,
            Err(ah_executor_control_proto::CodecError::TooLarge(_))
        ));
    }

    /// Records the credentials each `ExecuteAgent` reached the agent with.
    #[derive(Default)]
    struct CredentialCapturingService {
        runs: Mutex<Vec<(Vec<AgentCredentialEnv>, Vec<AgentCredentialFile>)>>,
        /// The credential environment each resume ran with.
        resumes: Mutex<Vec<Vec<AgentCredentialEnv>>>,
    }

    #[async_trait]
    impl LocalServices for CredentialCapturingService {
        async fn get_session_diff(
            &self,
            _session_id: &str,
        ) -> Result<SessionDiffPayload, PullRpcError> {
            Err(PullRpcError::not_implemented("not used by this test"))
        }

        async fn read_branch_file(
            &self,
            _branch_id: &str,
            _path: &str,
        ) -> Result<BranchFilePayload, PullRpcError> {
            Err(PullRpcError::not_implemented("not used by this test"))
        }

        async fn write_branch_file(
            &self,
            _branch_id: &str,
            _path: &str,
            _bytes: Vec<u8>,
        ) -> Result<BranchFileWrittenPayload, PullRpcError> {
            Err(PullRpcError::not_implemented("not used by this test"))
        }

        async fn execute_agent(
            &self,
            request: ExecuteAgentRequest<'_>,
        ) -> Result<AgentExitPayload, PullRpcError> {
            self.runs.lock().await.push((
                request.credential_env.to_vec(),
                request.credential_files.to_vec(),
            ));
            Ok(AgentExitPayload {
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
                output_files: Vec::new(),
            })
        }

        async fn resume_agent(
            &self,
            request: ah_executor_control_proto::ResumeAgentRequest,
        ) -> Result<ah_executor_control_proto::ResumeAgentPayload, PullRpcError> {
            self.resumes.lock().await.push(request.credential_env.clone());
            Ok(ah_executor_control_proto::ResumeAgentPayload {
                exit_code: 0,
                native_session_id: "native-1".to_string(),
                uploaded_frames: 0,
                result_json: None,
                output_tail: String::new(),
            })
        }
    }

    /// A gateway stand-in: grants exactly one reference for exactly one
    /// command, once.
    struct OneShotRedeemer {
        command_id: String,
        reference: String,
        bundle: CredentialBundle,
        redeemed: Mutex<u32>,
    }

    #[async_trait]
    impl CredentialRedeemer for OneShotRedeemer {
        async fn redeem(
            &self,
            command_id: &str,
            reference: &str,
        ) -> Result<CredentialBundle, PullRpcError> {
            let mut redeemed = self.redeemed.lock().await;
            if command_id != self.command_id || reference != self.reference || *redeemed > 0 {
                return Err(PullRpcError::credentials_refused(
                    "refused by the test gateway",
                ));
            }
            *redeemed += 1;
            Ok(self.bundle.clone())
        }
    }

    fn referenced_execute_agent(reference: Option<&str>) -> PullRpcRequest {
        PullRpcRequest::ExecuteAgent {
            session_id: Some("session-ref".to_string()),
            agent: ah_executor_control_proto::MANAGER_HARNESS_AGENT.to_string(),
            prompt: Some("go".to_string()),
            cwd: None,
            model: None,
            acp_agent_cmd: None,
            non_interactive: true,
            fs_snapshots: None,
            credential_files: Vec::new(),
            credential_env: Vec::new(),
            credential_reference: reference.map(str::to_string),
            credential_projection: None,
            output_files: Vec::new(),
            prompt_snapshot: None,
            session_deadline_unix: None,
        }
    }

    fn referenced_resume_agent(reference: Option<&str>) -> PullRpcRequest {
        PullRpcRequest::ResumeAgent(ah_executor_control_proto::ResumeAgentRequest {
            session_id: "continuation-ref".to_string(),
            agent: "claude-code".to_string(),
            source: ah_executor_control_proto::ResumeSource::Archived {
                session_id: "source-ref".to_string(),
            },
            prompt: "go on".to_string(),
            cwd: None,
            prompt_snapshot: None,
            credential_env: Vec::new(),
            credential_reference: reference.map(str::to_string),
        })
    }

    /// FM23 step 5 (`sessions.resume` 1.1.0): a durable `ResumeAgent` that
    /// references its credentials (a resumed Manager session's `AH_JWT` and
    /// `AH_API_BASE_URL`) is redeemed at task start, before the agent resumes,
    /// and the resume runs with exactly the redeemed credentials. A refused
    /// reference, an executor with no connection to redeem over and a
    /// reference that reaches the unfenced path are `credentials_refused` and
    /// never resume the agent; a resume without a reference runs as before.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_resume_credential_reference_is_redeemed_before_the_agent_resumes() {
        let log = create_test_log("resume-credential-reference-redemption");
        let db = ah_local_db::Database::open_in_memory().await.expect("in-memory db");
        let fence = ExecutorEpochFence::new(db.pool().clone());
        let services = CredentialCapturingService::default();
        let bundle = CredentialBundle {
            credential_env: vec![
                AgentCredentialEnv {
                    name: "AH_JWT".to_string(),
                    value: "redeemed-manager-token".to_string(),
                },
                AgentCredentialEnv {
                    name: "AH_API_BASE_URL".to_string(),
                    value: "https://hub.example.test".to_string(),
                },
            ],
            credential_files: Vec::new(),
        };
        let redeemer = OneShotRedeemer {
            command_id: "resume-ok".to_string(),
            reference: "ahcr1.resume-ok".to_string(),
            bundle: bundle.clone(),
            redeemed: Mutex::new(0),
        };
        let resumed = dispatch_fenced_with_redeemer(
            &services,
            &fence,
            fenced(
                "resume-ok",
                referenced_resume_agent(Some("ahcr1.resume-ok")),
            ),
            Some(&redeemer),
        )
        .await;
        assert!(
            matches!(resumed, PullRpcResponse::AgentResumed(_)),
            "{resumed:?}"
        );
        assert_eq!(
            services.resumes.lock().await.as_slice(),
            std::slice::from_ref(&bundle.credential_env)
        );

        let refused = dispatch_fenced_with_redeemer(
            &services,
            &fence,
            fenced(
                "resume-other",
                referenced_resume_agent(Some("ahcr1.resume-ok")),
            ),
            Some(&redeemer),
        )
        .await;
        let unconnected = dispatch_fenced(
            &services,
            &fence,
            fenced(
                "resume-unconnected",
                referenced_resume_agent(Some("ahcr1.x")),
            ),
        )
        .await;
        let unfenced = dispatch(&services, referenced_resume_agent(Some("ahcr1.y"))).await;
        std::fs::write(
            &log,
            format!("refused={refused:?}\nunconnected={unconnected:?}\nunfenced={unfenced:?}\n"),
        )
        .expect("record the refusals");
        for response in [&refused, &unconnected, &unfenced] {
            assert!(
                matches!(response, PullRpcResponse::Error(error)
                    if error.code == ah_executor_control_proto::CREDENTIALS_REFUSED_CODE),
                "{response:?}; log: {}",
                log.display()
            );
        }
        assert_eq!(
            services.resumes.lock().await.len(),
            1,
            "a refused reference must never resume the agent"
        );

        // A resume from a hub that sends no credential runs as before.
        let plain = dispatch_fenced(
            &services,
            &fence,
            fenced("resume-plain", referenced_resume_agent(None)),
        )
        .await;
        assert!(
            matches!(plain, PullRpcResponse::AgentResumed(_)),
            "{plain:?}"
        );
        assert_eq!(
            services.resumes.lock().await.last().map(Vec::len),
            Some(0),
            "a resume without a reference has no credential"
        );
    }

    fn fenced(command_id: &str, request: PullRpcRequest) -> FencedPullRpcRequest {
        FencedPullRpcRequest {
            fencing: RpcFencing {
                cell_id: "cell".to_string(),
                org_id: "org".to_string(),
                shard_id: "shard".to_string(),
                shard_epoch: 1,
                operation_id: command_id.to_string(),
            },
            request,
        }
    }

    /// Batch S2: a durable `ExecuteAgent` carries only a credential
    /// reference. The executor redeems it at task start, before the agent
    /// runs, and the agent receives exactly the redeemed credentials. A
    /// refused reference, an executor with no connection to redeem over, and a
    /// reference that reaches the unfenced path all fail with
    /// `credentials_refused` and never run the agent without its credentials.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_credential_reference_is_redeemed_before_the_agent_runs_or_the_run_is_refused() {
        let log = create_test_log("credential-reference-redemption");
        let db = ah_local_db::Database::open_in_memory().await.expect("in-memory db");
        let fence = ExecutorEpochFence::new(db.pool().clone());
        let services = CredentialCapturingService::default();
        let bundle = CredentialBundle {
            credential_env: vec![AgentCredentialEnv {
                name: "AH_SDK_TOKEN".to_string(),
                value: "redeemed-token".to_string(),
            }],
            credential_files: vec![AgentCredentialFile {
                relative_path: ".config/token".to_string(),
                contents_utf8: "redeemed-file".to_string(),
            }],
        };
        let redeemer = OneShotRedeemer {
            command_id: "cmd-ok".to_string(),
            reference: "ahcr1.reference-ok".to_string(),
            bundle: bundle.clone(),
            redeemed: Mutex::new(0),
        };

        let response = dispatch_fenced_with_redeemer(
            &services,
            &fence,
            fenced(
                "cmd-ok",
                referenced_execute_agent(Some("ahcr1.reference-ok")),
            ),
            Some(&redeemer),
        )
        .await;
        assert!(
            matches!(response, PullRpcResponse::AgentExited(_)),
            "{response:?}"
        );
        {
            let runs = services.runs.lock().await;
            assert_eq!(runs.len(), 1);
            assert_eq!(runs[0].0, bundle.credential_env);
            assert_eq!(runs[0].1, bundle.credential_files);
        }

        // A reference the gateway refuses (here: another command's).
        let refused = dispatch_fenced_with_redeemer(
            &services,
            &fence,
            fenced(
                "cmd-other",
                referenced_execute_agent(Some("ahcr1.reference-ok")),
            ),
            Some(&redeemer),
        )
        .await;
        // No connection to redeem over.
        let unconnected = dispatch_fenced(
            &services,
            &fence,
            fenced(
                "cmd-unconnected",
                referenced_execute_agent(Some("ahcr1.reference-x")),
            ),
        )
        .await;
        // The unfenced path never redeems.
        let unfenced = dispatch(
            &services,
            referenced_execute_agent(Some("ahcr1.reference-y")),
        )
        .await;
        std::fs::write(
            &log,
            format!("refused={refused:?}\nunconnected={unconnected:?}\nunfenced={unfenced:?}\n"),
        )
        .expect("record the refusals");
        for response in [&refused, &unconnected, &unfenced] {
            assert!(
                matches!(response, PullRpcResponse::Error(error)
                    if error.code == ah_executor_control_proto::CREDENTIALS_REFUSED_CODE),
                "{response:?}"
            );
        }
        assert_eq!(
            services.runs.lock().await.len(),
            1,
            "a refused reference must never run the agent"
        );

        // A redelivery of the run that redeemed is answered from the journal:
        // the spent reference is never presented again.
        let redelivered = dispatch_fenced_with_redeemer(
            &services,
            &fence,
            fenced(
                "cmd-ok",
                referenced_execute_agent(Some("ahcr1.reference-ok")),
            ),
            Some(&redeemer),
        )
        .await;
        assert!(
            matches!(redelivered, PullRpcResponse::AgentExited(_)),
            "{redelivered:?}"
        );
        assert_eq!(*redeemer.redeemed.lock().await, 1);
        assert_eq!(services.runs.lock().await.len(), 1);
    }

    #[derive(Default)]
    struct BlockingExecuteAgentService {
        started: Arc<Notify>,
        dropped: Arc<Notify>,
    }

    #[async_trait]
    impl LocalServices for BlockingExecuteAgentService {
        async fn get_session_diff(
            &self,
            _session_id: &str,
        ) -> Result<SessionDiffPayload, PullRpcError> {
            Err(PullRpcError::not_implemented("not used by this test"))
        }

        async fn read_branch_file(
            &self,
            _branch_id: &str,
            _path: &str,
        ) -> Result<BranchFilePayload, PullRpcError> {
            Err(PullRpcError::not_implemented("not used by this test"))
        }

        async fn write_branch_file(
            &self,
            _branch_id: &str,
            _path: &str,
            _bytes: Vec<u8>,
        ) -> Result<BranchFileWrittenPayload, PullRpcError> {
            Err(PullRpcError::not_implemented("not used by this test"))
        }

        async fn execute_agent(
            &self,
            _request: ExecuteAgentRequest<'_>,
        ) -> Result<AgentExitPayload, PullRpcError> {
            self.started.notify_one();
            let dropped = self.dropped.clone();
            let _drop_notify = scopeguard::guard(dropped, |notify| notify.notify_one());
            std::future::pending().await
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn dispatch_get_session_diff_returns_fixture() {
        let svc = MockBranchService::new();
        svc.install_session_diff(
            "s-1",
            SessionDiffPayload {
                session_id: "s-1".into(),
                from_snapshot_id: "a".into(),
                to_snapshot_id: "b".into(),
                diff: "diff body".into(),
                stat: " x | 1 +".into(),
                files_changed: 1,
                lines_added: 1,
                lines_removed: 0,
                files: Vec::new(),
            },
        )
        .await;
        let resp = dispatch(
            &svc,
            PullRpcRequest::GetSessionDiff {
                session_id: "s-1".into(),
            },
        )
        .await;
        match resp {
            PullRpcResponse::SessionDiff(p) => assert_eq!(p.diff, "diff body"),
            other => panic!("unexpected response variant: {other:?}"),
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn dispatch_read_session_file_returns_fixture() {
        let svc = MockBranchService::new();
        svc.install_session_file(
            "s-1",
            "src/lib.rs",
            SessionFilePayload {
                session_id: "s-1".into(),
                path: "src/lib.rs".into(),
                snapshot_id: "git-worktree".into(),
                content_type: "text/plain; charset=utf-8".into(),
                size_bytes: 6,
                bytes_b64: "aGVsbG8K".into(),
            },
        )
        .await;
        let resp = dispatch(
            &svc,
            PullRpcRequest::ReadSessionFile {
                session_id: "s-1".into(),
                path: "src/lib.rs".into(),
            },
        )
        .await;
        match resp {
            PullRpcResponse::SessionFile(p) => {
                assert_eq!(p.path, "src/lib.rs");
                assert_eq!(p.bytes_b64, "aGVsbG8K");
            }
            other => panic!("unexpected response variant: {other:?}"),
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn dispatch_unknown_session_returns_not_found() {
        let svc = MockBranchService::new();
        let resp = dispatch(
            &svc,
            PullRpcRequest::GetSessionDiff {
                session_id: "no".into(),
            },
        )
        .await;
        match resp {
            PullRpcResponse::Error(PullRpcError { code, .. }) => assert_eq!(code, "not_found"),
            other => panic!("unexpected response: {other:?}"),
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn dispatch_stream_session_events_returns_not_implemented() {
        let svc = MockBranchService::new();
        let resp = dispatch(
            &svc,
            PullRpcRequest::StreamSessionEvents {
                session_id: "s".into(),
            },
        )
        .await;
        match resp {
            PullRpcResponse::Error(PullRpcError { code, .. }) => {
                assert_eq!(code, "not_implemented")
            }
            other => panic!("unexpected response: {other:?}"),
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn dispatch_heartbeat_records_call() {
        let svc = MockBranchService::new();
        let resp = dispatch(
            &svc,
            PullRpcRequest::Heartbeat {
                executor_id: "exec-1".into(),
            },
        )
        .await;
        assert_eq!(resp, PullRpcResponse::Ack);
        assert_eq!(svc.heartbeats().await, vec!["exec-1".to_string()]);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn dispatch_goodbye_records_call() {
        let svc = MockBranchService::new();
        let resp = dispatch(
            &svc,
            PullRpcRequest::Goodbye {
                executor_id: "exec-1".into(),
                reason: "shutting down".into(),
            },
        )
        .await;
        assert_eq!(resp, PullRpcResponse::Ack);
        let goodbyes = svc.goodbyes().await;
        assert_eq!(
            goodbyes,
            vec![("exec-1".to_string(), "shutting down".to_string())]
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn dispatch_write_branch_file_round_trips_bytes() {
        let svc = MockBranchService::new();
        use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
        let resp = dispatch(
            &svc,
            PullRpcRequest::WriteBranchFile {
                branch_id: "br".into(),
                path: "a.txt".into(),
                bytes_b64: B64.encode(b"hello"),
            },
        )
        .await;
        match resp {
            PullRpcResponse::BranchFileWritten(p) => {
                assert_eq!(p.branch_id, "br");
                assert_eq!(p.path, "a.txt");
                assert_eq!(p.bytes_written, 5);
            }
            other => panic!("unexpected response: {other:?}"),
        }
        let writes = svc.writes_for("br", "a.txt").await;
        assert_eq!(writes, vec![b"hello".to_vec()]);
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn dispatch_execute_agent_preserves_host_session_id() {
        let svc = MockBranchService::new();
        let resp = dispatch(
            &svc,
            PullRpcRequest::ExecuteAgent {
                session_id: Some("vm-session-launch-123".into()),
                agent: "codex".into(),
                prompt: Some("review".into()),
                cwd: Some("/workspace".into()),
                model: None,
                acp_agent_cmd: None,
                non_interactive: true,
                fs_snapshots: None,
                credential_files: Vec::new(),
                credential_env: Vec::new(),
                credential_reference: None,
                credential_projection: None,
                output_files: Vec::new(),
                prompt_snapshot: None,
                session_deadline_unix: None,
            },
        )
        .await;
        match resp {
            PullRpcResponse::AgentExited(payload) => assert_eq!(payload.exit_code, 0),
            other => panic!("unexpected response: {other:?}"),
        }
        assert_eq!(
            svc.agent_runs().await,
            vec![(
                Some("vm-session-launch-123".to_string()),
                "codex".to_string(),
                Some("review".to_string())
            )]
        );
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn dispatch_until_peer_open_cancels_execute_agent_on_peer_close() {
        let log_path = create_test_log("dispatch-cancels-execute-agent-on-peer-close");
        let svc = BlockingExecuteAgentService::default();
        let started = svc.started.clone();
        let dropped = svc.dropped.clone();
        let request = PullRpcRequest::ExecuteAgent {
            session_id: Some("vm-session-cancel-test".into()),
            agent: "codex".into(),
            prompt: Some("review".into()),
            cwd: Some("/workspace".into()),
            model: None,
            acp_agent_cmd: None,
            non_interactive: true,
            fs_snapshots: None,
            credential_files: Vec::new(),
            credential_env: Vec::new(),
            credential_reference: None,
            credential_projection: None,
            output_files: Vec::new(),
            prompt_snapshot: None,
            session_deadline_unix: None,
        };
        let peer_closed = async move {
            started.notified().await;
        };

        let response = dispatch_until_peer_open(&svc, request, peer_closed).await;
        assert!(
            response.is_none(),
            "peer closure should cancel the in-flight dispatch; diagnostic log: {}",
            log_path.display()
        );
        tokio::time::timeout(std::time::Duration::from_secs(1), dropped.notified())
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "execute_agent future was not dropped after peer closure; diagnostic log: {}",
                    log_path.display()
                )
            });
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn pull_rpc_activity_stays_active_until_execute_agent_finishes() {
        let log_path = create_test_log("pull-rpc-activity-execute-agent");
        let activity = Arc::new(Mutex::new(EnrollmentActivity::default()));
        let svc = BlockingExecuteAgentService::default();
        let started = svc.started.clone();
        let dropped = svc.dropped.clone();
        let request = PullRpcRequest::ExecuteAgent {
            session_id: Some("vm-session-activity-test".into()),
            agent: "claude".into(),
            prompt: Some("review".into()),
            cwd: Some("/workspace".into()),
            model: None,
            acp_agent_cmd: None,
            non_interactive: true,
            fs_snapshots: None,
            credential_files: Vec::new(),
            credential_env: Vec::new(),
            credential_reference: None,
            credential_projection: None,
            output_files: Vec::new(),
            prompt_snapshot: None,
            session_deadline_unix: None,
        };
        let activity_for_task = activity.clone();
        let task = tokio::spawn(async move {
            with_pull_rpc_activity(Some(activity_for_task), async move {
                dispatch(&svc, request).await
            })
            .await
        });

        tokio::time::timeout(std::time::Duration::from_secs(1), started.notified())
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "execute_agent future did not start; diagnostic log: {}",
                    log_path.display()
                )
            });
        assert_eq!(
            activity.lock().await.pending_pull_rpcs,
            1,
            "in-flight ExecuteAgent must keep idle-shutdown activity active; diagnostic log: {}",
            log_path.display()
        );

        task.abort();
        let _ = task.await;
        tokio::time::timeout(std::time::Duration::from_secs(1), dropped.notified())
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "execute_agent future was not dropped after task abort; diagnostic log: {}",
                    log_path.display()
                )
            });
    }
}
