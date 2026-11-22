// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable-Execution-State-and-HA M5 (§4): the command-dispatch worker.
//!
//! This is the gateway side of the durable command queue. A session workflow
//! enqueues a `commands` row (idempotent on `command_id`) carrying the canonical
//! fencing tuple `{cell_id, shard_id, shard_epoch}`. The gateway that owns the
//! target executor's QUIC connection consumes it and dispatches it over that
//! connection.
//!
//! For each drain pass the worker:
//!
//! 1. Discovers the executors this gateway currently OWNS — exactly the set of
//!    live QUIC connections it terminates, each with the tenant its validated
//!    SVID authorizes ([`ExecutorPresenceRegistry::owned_executors`]). A
//!    command for an executor this gateway does not own is left `queued`
//!    (backpressure, never spun on); a peer that owns the connection drains
//!    it.
//! 2. Claims one deliverable command for an owned `(executor_id, org_id)`
//!    connection with the leaderless `FOR UPDATE SKIP LOCKED` claim
//!    ([`CommandStore::claim_next_for`]), which also reclaims a dead gateway's
//!    expired claims and dead-letters TTL-expired commands. An executor id is
//!    not unique across organizations (an attested id is the cloud instance
//!    id), so another organization's command under the same id is never
//!    claimed here: it waits for that organization's own connection.
//!    The connection is read back for exactly the command's
//!    `(executor_id, org_id)` ([`ExecutorPresenceRegistry::connection_in`]):
//!    two organizations connected to this gateway under one executor id hold
//!    two independent connections, and each receives only its own
//!    organization's commands.
//! 3. Marks it `sent` and dispatches it over the executor's QUIC connection as a
//!    [`FencedPullRpcRequest`] stamped with the command's `{cell_id, shard_id,
//!    shard_epoch, command_id}` — so the executor fences a stale-owner command
//!    and de-dupes a redelivery.
//! 4. Records the result: `succeeded` with the executor's result, a retryable
//!    failure requeues with backoff, a terminal failure / attempt-exhaustion
//!    dead-letters with an alert, and a `stale_shard_epoch` rejection is treated
//!    as terminal (this gateway is no longer the owner of that shard's epoch).
//!
//! Before a command is sent, the worker re-checks the identity of the
//! connection it is sent over (Executor-Enrollment §3.1.1, Batch K1): the
//! issuance row of the SVID serial the command's `(cell_id, executor_id,
//! org_id)` lease is bound to. A revoked or expired SVID is never delivered
//! to: its connection is closed and the command requeued for the executor's
//! next, re-authenticated connection. A session-scoped identity (a
//! per-session VM's) is delivered only a command for its own session; any
//! other is dead-lettered as terminal (`executor_session_scope`).
//!
//! The worker is leaderless: any gateway may run one. The executor-side journal
//! (non-idempotent commands) and durable accepted-epoch (stale-epoch fence)
//! prevent double execution on redelivery.

use std::sync::Arc;
use std::time::Duration;

use ah_executor_control_proto::{
    AgentCredentialEnv, AgentCredentialFile, CREDENTIALS_REFUSED_CODE, PullRpcRequest,
    PullRpcResponse, RpcFencing, STALE_EPOCH_CODE, unary_call_fenced,
};
use ah_local_db::{
    AnyPool, ClaimedCommand, CommandStore, ConnectionBudget, ErrorClass, ExecutorGatewayStore,
    IssuedSvidStore, Workload,
};
use ah_rest_server::executor_presence::{ExecutorPresenceRegistry, PresenceScope};
use serde::de::DeserializeOwned;
use tracing::{info, warn};

/// The claim TTL (seconds) a gateway holds on a command while dispatching it. If
/// the gateway dies mid-dispatch, the claim expires after this and a peer
/// reclaims + redelivers (executor-side dedupe prevents double execution). A
/// live gateway waiting on a long-running call renews its claim every third of
/// it ([`claim_renewal_interval`]).
pub const CLAIM_TTL_SECS: i64 = 60;

/// Backoff (seconds) before a retryable command is re-claimed.
const RETRY_BACKOFF_SECS: i64 = 5;

/// Run a single drain pass: claim and dispatch every currently-deliverable
/// command for the executors this gateway owns. Returns the number of commands
/// dispatched (for tests/metrics).
pub async fn drain_once(
    pool: &AnyPool,
    presence: &ExecutorPresenceRegistry,
    gateway_node: &str,
) -> usize {
    drain_once_budgeted(pool, presence, gateway_node, None).await
}

/// Like [`drain_once`] but acquires a [`Workload::CommandWorker`] budget permit
/// from the shared [`ConnectionBudget`] (§4 per-workload connection budgets)
/// for the duration of the pass when one is provided, so the command poller's
/// concurrent DB use stays inside its reserved share and cannot starve the
/// request path or the operations worker. When `budget` is `None` the pass runs
/// unbudgeted (unit tests / single-node mode).
pub async fn drain_once_budgeted(
    pool: &AnyPool,
    presence: &ExecutorPresenceRegistry,
    gateway_node: &str,
    budget: Option<&ConnectionBudget>,
) -> usize {
    drain_pass(pool, presence, gateway_node, budget, false, CLAIM_TTL_SECS).await
}

/// One drain pass of the production worker loop
/// ([`spawn_command_dispatch_worker`]): like [`drain_once_budgeted`], except
/// that a long-running command ([`is_long_running`]) is delivered on a task of
/// its own, so it never holds up the commands behind it.
///
/// Before this, the loop delivered every command in turn and waited for each
/// result. An `ExecuteAgent` answers when its agent exits, hours later, so
/// every other command for every executor this gateway serves waited behind
/// it: a hosted task's workspace operations, its sub-sessions' launches, and
/// the manager harness's own SDK calls into its task's state.
pub async fn drain_once_concurrent(
    pool: &AnyPool,
    presence: &ExecutorPresenceRegistry,
    gateway_node: &str,
    budget: Option<&ConnectionBudget>,
) -> usize {
    drain_pass(pool, presence, gateway_node, budget, true, CLAIM_TTL_SECS).await
}

/// Whether a command is delivered on a task of its own by
/// [`drain_once_concurrent`]: the verbs that answer only when an agent run or
/// an operation's program ends. A running program then never holds back the
/// `CancelOperation` that stops it.
pub fn is_long_running(request: &PullRpcRequest) -> bool {
    matches!(
        request,
        PullRpcRequest::ExecuteAgent { .. }
            | PullRpcRequest::AwaitAgentResult { .. }
            | PullRpcRequest::ExecuteOperation(_)
            | PullRpcRequest::ResumeAgent(_)
    )
}

async fn drain_pass(
    pool: &AnyPool,
    presence: &ExecutorPresenceRegistry,
    gateway_node: &str,
    budget: Option<&ConnectionBudget>,
    detach_long_running: bool,
    claim_ttl_secs: i64,
) -> usize {
    let _permit = match budget {
        Some(b) => match b.acquire(Workload::CommandWorker).await {
            Ok(p) => Some(p),
            Err(e) => {
                warn!(error = %e, "M8: command-worker budget acquire failed; skipping pass");
                return 0;
            }
        },
        None => None,
    };
    let store = CommandStore::new(pool);
    let owned = presence.owned_executors().await;
    let mut dispatched = 0usize;
    // Bound per-pass work so a flood can't starve the loop.
    for _ in 0..256 {
        let claimed = match store.claim_next_for(gateway_node, &owned, claim_ttl_secs).await {
            Ok(Some(c)) => c,
            Ok(None) => break,
            Err(e) => {
                warn!(error = %e, "M5: command worker claim failed");
                break;
            }
        };
        dispatch_claimed(
            pool,
            presence,
            gateway_node,
            &claimed,
            detach_long_running,
            claim_ttl_secs,
        )
        .await;
        dispatched += 1;
    }
    dispatched
}

/// Dispatch one command this gateway already claimed (under `gateway_node`,
/// through [`CommandStore::claim_next_for`]) over the owning executor's QUIC
/// connection and record the result. [`drain_once`] is a claim followed by
/// this; it is public so the tenant re-check below is testable on its own.
///
/// The connection is re-read here, after the claim, for exactly the command's
/// organization: the connection bound to `(executor_id, org_id)`, or an
/// untenanted local one, never another organization's connection under the
/// same executor id. Since the claim the executor may have disconnected, and
/// only another organization's executor may be connected under that id now
/// (the same executor id re-enrolled elsewhere). In both cases the command is
/// never delivered; it is requeued as a retryable failure for its own
/// organization's next connection (and dead-letters only on attempt
/// exhaustion, like any retryable failure).
pub async fn dispatch_claimed_command(
    pool: &AnyPool,
    presence: &ExecutorPresenceRegistry,
    gateway_node: &str,
    cmd: &ClaimedCommand,
) {
    dispatch_claimed(pool, presence, gateway_node, cmd, false, CLAIM_TTL_SECS).await;
}

/// The interval at which a long-running command claimed for `claim_ttl_secs`
/// has its claim renewed while it is in flight: a third of the TTL (20 s for
/// [`CLAIM_TTL_SECS`]), so two renewals can fail before a peer may reclaim it.
fn claim_renewal_interval(claim_ttl_secs: i64) -> Duration {
    Duration::from_secs(u64::try_from(claim_ttl_secs / 3).unwrap_or(0).max(1))
}

async fn dispatch_claimed(
    pool: &AnyPool,
    presence: &ExecutorPresenceRegistry,
    gateway_node: &str,
    cmd: &ClaimedCommand,
    detach_long_running: bool,
    claim_ttl_secs: i64,
) {
    let Some((conn, fencing, request)) = prepare_dispatch(pool, presence, gateway_node, cmd).await
    else {
        return;
    };
    if detach_long_running && is_long_running(&request) {
        let pool = pool.clone();
        let gateway_node = gateway_node.to_string();
        let cmd = cmd.clone();
        tokio::spawn(async move {
            // Renew the claim for as long as the call is in flight, so no peer
            // reclaims and redelivers a command this live gateway is still
            // delivering; if this gateway dies, renewal stops and the claim
            // expires as before.
            let renewal = {
                let pool = pool.clone();
                let gateway_node = gateway_node.clone();
                let command_id = cmd.command_id.clone();
                async move {
                    let store = CommandStore::new(&pool);
                    let mut ticker = tokio::time::interval(claim_renewal_interval(claim_ttl_secs));
                    ticker.tick().await;
                    loop {
                        ticker.tick().await;
                        match store.renew_claim(&command_id, &gateway_node, claim_ttl_secs).await {
                            Ok(true) => {}
                            Ok(false) => {
                                warn!(
                                    command_id = %command_id,
                                    "M5: an in-flight command's claim is no longer this gateway's; \
                                     stopping its renewal"
                                );
                                return;
                            }
                            Err(err) => warn!(
                                command_id = %command_id,
                                error = %err,
                                "M5: could not renew an in-flight command's claim"
                            ),
                        }
                    }
                }
            };
            let delivery = deliver(&pool, &gateway_node, &cmd, &conn, fencing, &request);
            tokio::pin!(delivery);
            tokio::select! {
                () = &mut delivery => {}
                () = renewal => {
                    // The claim is gone. Keep waiting for this delivery's
                    // result rather than cancel the stream from this side;
                    // its terminal write is fenced on the claim and becomes a
                    // no-op.
                    (&mut delivery).await;
                }
            }
        });
        return;
    }
    deliver(pool, gateway_node, cmd, &conn, fencing, &request).await;
}

fn fencing_for(cmd: &ClaimedCommand) -> RpcFencing {
    RpcFencing {
        cell_id: cmd.cell_id.clone(),
        org_id: cmd.org_id.clone(),
        shard_id: cmd.shard_id.clone(),
        shard_epoch: cmd.shard_epoch,
        // The command_id IS the operation identity carried on the RPC so the
        // executor journal de-dupes a redelivery of the SAME command.
        operation_id: cmd.command_id.clone(),
    }
}

/// Resolve the connection a claimed command is delivered over, build its
/// request, and mark it `sent`; `None` when it cannot be delivered now (the
/// failure is already recorded).
async fn prepare_dispatch(
    pool: &AnyPool,
    presence: &ExecutorPresenceRegistry,
    gateway_node: &str,
    cmd: &ClaimedCommand,
) -> Option<(quinn::Connection, RpcFencing, PullRpcRequest)> {
    let store = CommandStore::new(pool);

    // Read the command's own organization's connection and the tenant bound
    // to it under ONE lock acquisition, so the tenant checked below is the
    // tenant of the very connection the command is sent over.
    let scope = PresenceScope::org(cmd.org_id.clone());
    let Some((conn, connection_tenant)) = presence.connection_in(&cmd.executor_id, &scope).await
    else {
        // No connection of the command's organization: requeue (backpressure,
        // it stays queued until that organization's executor reconnects).
        // Record whether the executor id is connected under another
        // organization instead: that connection is a different executor and
        // is never used for this command.
        let other_orgs = presence.connection_orgs(&cmd.executor_id).await;
        let (reason, detail) = if other_orgs.is_empty() {
            (
                "M5: executor connection gone before dispatch; requeueing command",
                r#"{"reason":"connection gone before dispatch"}"#,
            )
        } else {
            (
                "M7: only another organization's executor is connected under this executor id; \
                 requeueing for the command's own organization",
                r#"{"error":"executor_tenant_mismatch"}"#,
            )
        };
        warn!(
            command_id = %cmd.command_id,
            executor_id = %cmd.executor_id,
            command_tenant = %cmd.org_id,
            connected_tenants = ?other_orgs,
            "{reason}"
        );
        let _ = store
            .record_failure(
                &cmd.command_id,
                ErrorClass::Retryable,
                ah_local_db::DEFAULT_MAX_ATTEMPTS,
                RETRY_BACKOFF_SECS,
                Some(detail),
                gateway_node,
            )
            .await;
        return None;
    };

    if let Some(org_id) = connection_tenant {
        if org_id != cmd.org_id {
            // Defense in depth: the lookup above answers with the command's
            // own organization's connection or an untenanted one, so a
            // connection bound to another tenant never reaches here. Never
            // deliver one tenant's command over a connection that
            // authenticated with another tenant's SVID; requeue it for its own
            // tenant rather than dead-letter it.
            warn!(
                command_id = %cmd.command_id,
                executor_id = %cmd.executor_id,
                command_tenant = %cmd.org_id,
                connection_tenant = %org_id,
                "M7: refusing cross-tenant executor command dispatch; requeueing for the command's own tenant"
            );
            let _ = store
                .record_failure(
                    &cmd.command_id,
                    ErrorClass::Retryable,
                    ah_local_db::DEFAULT_MAX_ATTEMPTS,
                    RETRY_BACKOFF_SECS,
                    Some(r#"{"error":"executor_tenant_mismatch"}"#),
                    gateway_node,
                )
                .await;
            return None;
        }
    }

    let request = match build_request(cmd) {
        Some(r) => r,
        None => {
            warn!(
                command_id = %cmd.command_id,
                verb = %cmd.verb,
                "M5: unsupported command verb; dead-lettering (terminal)"
            );
            let _ = store
                .record_failure(
                    &cmd.command_id,
                    ErrorClass::Terminal,
                    ah_local_db::DEFAULT_MAX_ATTEMPTS,
                    RETRY_BACKOFF_SECS,
                    Some(r#"{"error":"unsupported command verb"}"#),
                    gateway_node,
                )
                .await;
            return None;
        }
    };

    // Executor-Enrollment §3.1.1, D8: an `EndSession` is not sent to an
    // executor built before it. Such an executor drops the frame, and the
    // command would be retried until it dead-lettered; it holds nothing a
    // session's end would release, so the command is completed without
    // delivery. Only an inventory that positively lacks `sessions.end` says
    // so: an empty one (cleared by an older connection's disconnect racing
    // this one's Hello) is delivered to, since skipping it would leave a
    // guest-mode host's guest running until its deadline, and an inventory
    // that cannot be read now is retried.
    if matches!(request, PullRpcRequest::EndSession { .. }) {
        match end_session_support(pool, &cmd.executor_id, &cmd.org_id).await {
            EndSessionSupport::Deliver => {}
            EndSessionSupport::Predates => {
                info!(
                    command_id = %cmd.command_id,
                    executor_id = %cmd.executor_id,
                    "K2c: the executor does not advertise sessions.end; completing its \
                     EndSession without delivery"
                );
                let _ = store
                    .mark_succeeded(
                        &cmd.command_id,
                        Some(r#"{"skipped":"the executor does not advertise sessions.end"}"#),
                        gateway_node,
                    )
                    .await;
                return None;
            }
            EndSessionSupport::Unknown => {
                let _ = store
                    .record_failure(
                        &cmd.command_id,
                        ErrorClass::Retryable,
                        ah_local_db::DEFAULT_MAX_ATTEMPTS,
                        RETRY_BACKOFF_SECS,
                        Some(r#"{"error":"the executor's inventory could not be read"}"#),
                        gateway_node,
                    )
                    .await;
                return None;
            }
        }
    }

    // Executor-Enrollment §3.1.1: re-check the identity the connection answers
    // for before anything is delivered on it.
    match delivery_identity(pool, cmd, &request).await {
        DeliveryIdentity::Deliver => {}
        DeliveryIdentity::Inactive(reason) => {
            warn!(
                target: "ah_audit",
                event = "executor_connection_closed_svid_inactive",
                command_id = %cmd.command_id,
                executor_id = %cmd.executor_id,
                org_id = %cmd.org_id,
                reason = %reason,
                "refusing to deliver a command over a connection whose SVID is no longer active; \
                 closing it and requeueing the command"
            );
            crate::agent::access_point::close_for_inactive_svid(&conn);
            let _ = store
                .record_failure(
                    &cmd.command_id,
                    ErrorClass::Retryable,
                    ah_local_db::DEFAULT_MAX_ATTEMPTS,
                    RETRY_BACKOFF_SECS,
                    Some(r#"{"error":"executor_identity_inactive"}"#),
                    gateway_node,
                )
                .await;
            return None;
        }
        DeliveryIdentity::Unknown(reason) => {
            warn!(
                command_id = %cmd.command_id,
                executor_id = %cmd.executor_id,
                reason = %reason,
                "could not re-check the executor's identity before delivery; requeueing the command"
            );
            let _ = store
                .record_failure(
                    &cmd.command_id,
                    ErrorClass::Retryable,
                    ah_local_db::DEFAULT_MAX_ATTEMPTS,
                    RETRY_BACKOFF_SECS,
                    Some(r#"{"reason":"executor identity unavailable"}"#),
                    gateway_node,
                )
                .await;
            return None;
        }
        DeliveryIdentity::OutOfScope { bound_session } => {
            warn!(
                target: "ah_audit",
                event = "executor_command_refused_session_scope",
                command_id = %cmd.command_id,
                executor_id = %cmd.executor_id,
                org_id = %cmd.org_id,
                bound_session = %bound_session,
                command_session = ?request.session_id(),
                "refusing a command for another session than the one this executor identity is \
                 bound to (terminal)"
            );
            let _ = store
                .record_failure(
                    &cmd.command_id,
                    ErrorClass::Terminal,
                    ah_local_db::DEFAULT_MAX_ATTEMPTS,
                    RETRY_BACKOFF_SECS,
                    Some(r#"{"error":"executor_session_scope"}"#),
                    gateway_node,
                )
                .await;
            return None;
        }
    }

    let fencing = fencing_for(cmd);

    // Mark sent BEFORE the wire call: a crash after this leaves the command in
    // `sent`; its claim expires and a peer reclaims + redelivers, and the
    // executor-side dedupe (journal / accepted-epoch) prevents double execution.
    let _ = store.mark_sent(&cmd.command_id, gateway_node).await;

    info!(
        command_id = %cmd.command_id,
        executor_id = %cmd.executor_id,
        verb = %cmd.verb,
        shard_id = %cmd.shard_id,
        shard_epoch = cmd.shard_epoch,
        "M5: dispatching command over owned QUIC connection (fenced)"
    );
    Some((conn, fencing, request))
}

/// Whether an `EndSession` is delivered to `executor_id` of `org_id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EndSessionSupport {
    /// Its inventory advertises `sessions.end`, or is empty (see
    /// [`end_session_support`]).
    Deliver,
    /// Its inventory is the Hello of an executor built before `EndSession`.
    Predates,
    /// Its inventory could not be read: retry later.
    Unknown,
}

/// What `executor_id`'s inventory for `org_id` (what its live connection
/// advertised at `Hello`) says about `EndSession`. Every daemon that has an
/// inventory at all advertises several features; one that understands
/// `EndSession` advertises `sessions.end` among them. An empty inventory is
/// not evidence of an old executor: the disconnect of an older connection
/// clears the rows its successor's Hello wrote when the two race, so it is
/// delivered to (an old executor drops the frame, and the command is retried
/// and eventually dead-lettered, which releases nothing it held).
async fn end_session_support(pool: &AnyPool, executor_id: &str, org_id: &str) -> EndSessionSupport {
    match ah_local_db::ExecutorFeaturesStore::new(pool)
        .list_for_executor_of_org(executor_id, org_id)
        .await
    {
        Ok(features) if features.is_empty() => EndSessionSupport::Deliver,
        Ok(features) => {
            if features.iter().any(|feature| {
                feature.name.as_str() == ah_executor_control_proto::SESSION_END_FEATURE
            }) {
                EndSessionSupport::Deliver
            } else {
                EndSessionSupport::Predates
            }
        }
        Err(error) => {
            warn!(executor_id, %error, "could not read the executor's inventory");
            EndSessionSupport::Unknown
        }
    }
}

/// Deliver a prepared command over `conn` and record its result.
async fn deliver(
    pool: &AnyPool,
    gateway_node: &str,
    cmd: &ClaimedCommand,
    conn: &quinn::Connection,
    fencing: RpcFencing,
    request: &PullRpcRequest,
) {
    let store = CommandStore::new(pool);
    match unary_call_fenced(conn, fencing, request).await {
        Ok(PullRpcResponse::Error(err)) if err.code == STALE_EPOCH_CODE => {
            // The executor rejected the command as stale-owner: this gateway is
            // no longer authoritative for that shard's epoch. Terminal — never
            // retried (the new owner will enqueue its own command).
            warn!(
                command_id = %cmd.command_id,
                "M5: command rejected by executor as stale shard epoch; terminal (not retried)"
            );
            let _ = store
                .record_failure(
                    &cmd.command_id,
                    ErrorClass::Terminal,
                    ah_local_db::DEFAULT_MAX_ATTEMPTS,
                    RETRY_BACKOFF_SECS,
                    Some(r#"{"error":"stale_shard_epoch"}"#),
                    gateway_node,
                )
                .await;
        }
        Ok(PullRpcResponse::Error(err)) => {
            // A structured RPC error. `not_implemented`/`bad_request`/`not_found`
            // are terminal, and so is a refused credential reference: the
            // executor journaled the run as failed, and a redelivery could only
            // present the same, now spent, reference. Anything else we treat as
            // retryable.
            let class = match err.code.as_str() {
                "not_implemented" | "bad_request" | "not_found" => ErrorClass::Terminal,
                code if code == CREDENTIALS_REFUSED_CODE => ErrorClass::Terminal,
                // A refused session identity is the configuration's answer, not
                // a transient failure: the same request is refused again.
                code if code == ah_executor_control_proto::SESSION_IDENTITY_REFUSED_CODE => {
                    ErrorClass::Terminal
                }
                // A prompt snapshot the executor cannot deliver is refused the
                // same way on a redelivery, which carries the same snapshot.
                code if code == ah_executor_control_proto::PROMPT_SNAPSHOT_REFUSED_CODE => {
                    ErrorClass::Terminal
                }
                // A hosted workspace operation's refusals are its answer: the
                // same request is refused the same way again.
                code if code == ah_executor_control_proto::workspace::PATH_REFUSED_CODE
                    || code == ah_executor_control_proto::workspace::PRECONDITION_FAILED_CODE
                    || code == ah_executor_control_proto::workspace::TOO_LARGE_CODE =>
                {
                    ErrorClass::Terminal
                }
                // A resume's refusals (Fleet-Session-Archive FSA7, FSA7b) are
                // the executor's answer too: its agent, its configuration or
                // the source it may read do not change on a redelivery. A
                // native session in use is terminal as well: a redelivery
                // would run the agent whenever the owner happened to end, long
                // after the caller was told it was refused; the caller asks
                // again instead.
                // A guest-mode host's refusals (Batch K2c) are its configuration's
                // answer: a redelivery is refused the same way.
                code if ah_executor_control_proto::guest::TERMINAL_GUEST_CODES.contains(&code) => {
                    ErrorClass::Terminal
                }
                code if code == ah_executor_control_proto::RESUME_AGENT_UNAVAILABLE_CODE
                    || code == ah_executor_control_proto::RESUME_SOURCE_REFUSED_CODE
                    || code == ah_executor_control_proto::RESUME_SOURCE_UNUSABLE_CODE
                    || code == ah_executor_control_proto::RESUME_UNSUPPORTED_CODE
                    || code == ah_executor_control_proto::RESUME_SOURCE_NOT_FOUND_CODE
                    || code == ah_executor_control_proto::RESUME_SOURCE_IN_USE_CODE =>
                {
                    ErrorClass::Terminal
                }
                _ => ErrorClass::Retryable,
            };
            let st = store
                .record_failure(
                    &cmd.command_id,
                    class,
                    ah_local_db::DEFAULT_MAX_ATTEMPTS,
                    RETRY_BACKOFF_SECS,
                    Some(
                        &serde_json::json!({"error": err.code, "message": err.message}).to_string(),
                    ),
                    gateway_node,
                )
                .await;
            warn!(
                command_id = %cmd.command_id,
                code = %err.code,
                ?st,
                "M5: command RPC returned error"
            );
        }
        Ok(PullRpcResponse::OutcomeUnknown {
            command_id: reported_id,
            message,
        }) => {
            // M5 §4: the executor crashed mid-side-effect for this non-idempotent
            // command (observed in `started` on redelivery). The outcome is
            // unknowable, so the command is surfaced upstream as
            // `outcome_unknown` and NEVER auto-re-executed; resolution needs a
            // command-specific probe / reconciliation / operator action.
            let result = serde_json::json!({
                "outcome": "unknown",
                "command_id": reported_id,
                "message": message,
            })
            .to_string();
            let _ = store.mark_outcome_unknown(&cmd.command_id, Some(&result), gateway_node).await;
            warn!(
                command_id = %cmd.command_id,
                "M5: command reported outcome_unknown by executor (non-idempotent crash window); surfaced upstream, not re-executed"
            );
        }
        Ok(resp) => {
            let result = serde_json::to_string(&resp).unwrap_or_else(|_| "{}".to_string());
            let _ = store.mark_succeeded(&cmd.command_id, Some(&result), gateway_node).await;
            info!(command_id = %cmd.command_id, "M5: command succeeded");
        }
        Err(err) => {
            // Transport failure (connection lost mid-call). Retryable — the
            // command requeues; redelivery is deduped executor-side.
            warn!(
                command_id = %cmd.command_id,
                error = %err,
                "M5: command transport error; requeueing (retryable)"
            );
            let _ = store
                .record_failure(
                    &cmd.command_id,
                    ErrorClass::Retryable,
                    ah_local_db::DEFAULT_MAX_ATTEMPTS,
                    RETRY_BACKOFF_SECS,
                    Some(r#"{"reason":"transport error"}"#),
                    gateway_node,
                )
                .await;
        }
    }
}

/// What the identity a claimed command would be delivered to permits.
enum DeliveryIdentity {
    /// Deliver it.
    Deliver,
    /// The SVID the executor's lease is bound to is revoked, expired, unknown
    /// to the hosted store, or no SVID is bound at all.
    Inactive(String),
    /// The identity could not be read (a database error): requeue, try again.
    Unknown(String),
    /// A session-scoped identity, and the command is for another session (or
    /// for none).
    OutOfScope { bound_session: String },
}

/// Re-check the identity a claimed command would be delivered to
/// (Executor-Enrollment §3.1.1): the issuance row of the serial the command's
/// `(cell_id, executor_id, org_id)` lease is bound to, read on this gateway's
/// own login. The lease's serial is the one the live connection answers for
/// (bound at `Hello`, rebound on a renewal). A serial the store does not know
/// is delivered to only off PostgreSQL, where the workstation access point
/// admits development certificates (`access_point::check_presented_svid`).
/// A connection with no lease row was registered without one and is
/// delivered to as before.
async fn delivery_identity(
    pool: &AnyPool,
    cmd: &ClaimedCommand,
    request: &PullRpcRequest,
) -> DeliveryIdentity {
    let hosted = match ah_local_db::db_time::backend_is_postgres(pool).await {
        Ok(hosted) => hosted,
        Err(error) => return DeliveryIdentity::Unknown(error.to_string()),
    };
    let lease = match ExecutorGatewayStore::new(pool)
        .get(&cmd.cell_id, &cmd.executor_id, &cmd.org_id)
        .await
    {
        Ok(lease) => lease,
        Err(error) => return DeliveryIdentity::Unknown(error.to_string()),
    };
    // No lease row at all: the connection was not admitted through a durable
    // gateway lease (a gateway with no store, or a harness that registers a
    // connection directly), so there is no bound identity to re-check. Every
    // connection `access_point::handle_executor_connection` admits with a
    // store has one, claimed before the connection is published.
    let Some(lease) = lease else {
        return DeliveryIdentity::Deliver;
    };
    // A lease whose serial was cleared was released: its connection is going.
    let Some(serial) = lease.svid_serial else {
        return DeliveryIdentity::Inactive("no SVID is bound to the executor's lease".to_string());
    };
    let row = match IssuedSvidStore::new(pool).get_by_serial(&serial).await {
        Ok(row) => row,
        Err(error) => return DeliveryIdentity::Unknown(error.to_string()),
    };
    let Some(row) = row else {
        return if hosted {
            DeliveryIdentity::Inactive(format!("SVID serial {serial} is not registered"))
        } else {
            DeliveryIdentity::Deliver
        };
    };
    if row.revoked_at.is_some() {
        return DeliveryIdentity::Inactive("the executor's SVID has been revoked".to_string());
    }
    if row.expires_at <= chrono::Utc::now().timestamp() {
        return DeliveryIdentity::Inactive("the executor's SVID has expired".to_string());
    }
    if row.vm_id != cmd.executor_id || (hosted && row.tenant != cmd.org_id) {
        return DeliveryIdentity::Inactive(
            "the executor's lease is bound to another identity's SVID".to_string(),
        );
    }
    match row.session {
        Some(session) if request.session_id() != Some(session.session_id.as_str()) => {
            DeliveryIdentity::OutOfScope {
                bound_session: session.session_id,
            }
        }
        _ => DeliveryIdentity::Deliver,
    }
}

/// Map a command `(verb, payload)` to the executor [`PullRpcRequest`] it
/// dispatches. The payload is the JSON-encoded request body. Returns `None` for
/// an unsupported verb (→ terminal dead-letter).
fn build_request(cmd: &ClaimedCommand) -> Option<PullRpcRequest> {
    request_of(&cmd.verb, cmd.payload.as_deref())
}

/// `build_request` for a command's stored `verb` and `payload`: the request
/// a command delivers, also read back by the gateway to check what a later
/// request on the connection is for (`access_point`).
pub fn request_of(verb: &str, payload: Option<&str>) -> Option<PullRpcRequest> {
    let payload: serde_json::Value = payload
        .and_then(|p| serde_json::from_str(p).ok())
        .unwrap_or(serde_json::Value::Null);
    // M7-BYO1 HTTP replicas enqueue the complete typed request under a
    // `request` envelope.  Keep accepting the older flattened payloads below
    // for already-deployed M5 producers and rolling upgrades.
    if let Some(request) = payload
        .get("request")
        .cloned()
        .and_then(|value| serde_json::from_value::<PullRpcRequest>(value).ok())
    {
        return Some(request);
    }
    let s = |k: &str| payload.get(k).and_then(|v| v.as_str()).map(str::to_string);
    let string_array = |k: &str| {
        payload
            .get(k)
            .and_then(|v| v.as_array())
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect::<Vec<_>>()
    };
    match verb {
        "execute_agent" => {
            let credential_files: Vec<AgentCredentialFile> =
                decode_payload_vec(&payload, "credential_files")?;
            let credential_env: Vec<AgentCredentialEnv> =
                decode_payload_vec(&payload, "credential_env")?;
            Some(PullRpcRequest::ExecuteAgent {
                session_id: s("session_id"),
                agent: s("agent").unwrap_or_default(),
                prompt: s("prompt"),
                cwd: s("cwd"),
                model: s("model"),
                acp_agent_cmd: s("acp_agent_cmd"),
                non_interactive: payload
                    .get("non_interactive")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true),
                fs_snapshots: s("fs_snapshots"),
                credential_files,
                credential_env,
                credential_reference: s("credential_reference"),
                credential_projection: None,
                output_files: string_array("output_files"),
                prompt_snapshot: None,
                session_deadline_unix: None,
            })
        }
        "get_session_diff" => Some(PullRpcRequest::GetSessionDiff {
            session_id: s("session_id").unwrap_or_default(),
        }),
        "read_session_file" => Some(PullRpcRequest::ReadSessionFile {
            session_id: s("session_id").unwrap_or_default(),
            path: s("path").unwrap_or_default(),
        }),
        "read_branch_file" => Some(PullRpcRequest::ReadBranchFile {
            branch_id: s("branch_id").unwrap_or_default(),
            path: s("path").unwrap_or_default(),
        }),
        "list_branches" => Some(PullRpcRequest::ListBranches {
            workspace_path: s("workspace_path"),
        }),
        _ => None,
    }
}

fn decode_payload_vec<T: DeserializeOwned>(
    payload: &serde_json::Value,
    key: &str,
) -> Option<Vec<T>> {
    match payload.get(key) {
        None => Some(Vec::new()),
        Some(value) => serde_json::from_value(value.clone()).ok(),
    }
}

/// Spawn the periodic command-dispatch worker loop. Any gateway may run one; the
/// claim is leaderless. Returns immediately with the loop's handle; the loop
/// runs until the process exits or the handle is aborted. Each long-running
/// command is delivered on a task of its own ([`drain_once_concurrent`]),
/// which outlives an aborted loop until its call ends. A periodic retention
/// purge runs alongside the dispatch drain.
pub fn spawn_command_dispatch_worker(
    pool: AnyPool,
    presence: Arc<ExecutorPresenceRegistry>,
    gateway_node: String,
    interval: Duration,
    budget: Option<Arc<ConnectionBudget>>,
) -> tokio::task::JoinHandle<()> {
    spawn_command_dispatch_worker_with_claim_ttl(
        pool,
        presence,
        gateway_node,
        interval,
        budget,
        CLAIM_TTL_SECS,
    )
}

/// [`spawn_command_dispatch_worker`] claiming each command for
/// `claim_ttl_secs` instead of [`CLAIM_TTL_SECS`] (at least one second): how
/// long a peer waits to redeliver the command of a gateway that died
/// mid-dispatch, and the period (a third of it) at which a live gateway renews
/// a long-running call's claim. A shorter TTL lets a test observe the
/// keep-alive within one run of a short program.
pub fn spawn_command_dispatch_worker_with_claim_ttl(
    pool: AnyPool,
    presence: Arc<ExecutorPresenceRegistry>,
    gateway_node: String,
    interval: Duration,
    budget: Option<Arc<ConnectionBudget>>,
    claim_ttl_secs: i64,
) -> tokio::task::JoinHandle<()> {
    let claim_ttl_secs = claim_ttl_secs.max(1);
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut purge_counter = 0u64;
        loop {
            ticker.tick().await;
            let n = drain_pass(
                &pool,
                &presence,
                &gateway_node,
                budget.as_deref(),
                true,
                claim_ttl_secs,
            )
            .await;
            if n > 0 {
                info!(
                    dispatched = n,
                    "M5: command-dispatch worker drained a batch"
                );
            }
            // Retention purge every ~600 ticks (cheap; bounded delete).
            purge_counter += 1;
            if purge_counter.is_multiple_of(600) {
                let store = CommandStore::new(&pool);
                if let Ok(n) = store.purge_retained(ah_local_db::DEFAULT_RETENTION_SECS).await {
                    if n > 0 {
                        info!(
                            purged = n,
                            "M5: purged retained completed commands past the window"
                        );
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn claimed_command(verb: &str, payload: serde_json::Value) -> ClaimedCommand {
        ClaimedCommand {
            command_id: "cmd-1".to_string(),
            executor_id: "executor-1".to_string(),
            cell_id: "cell-1".to_string(),
            shard_id: "shard-1".to_string(),
            org_id: "org-1".to_string(),
            shard_epoch: 7,
            verb: verb.to_string(),
            payload: Some(payload.to_string()),
            idempotent: true,
            attempt_count: 0,
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn execute_agent_command_preserves_scoped_credentials() {
        let cmd = claimed_command(
            "execute_agent",
            json!({
                "session_id": "session-1",
                "agent": "codex",
                "credential_files": [
                    {
                        "relative_path": ".codex/auth.json",
                        "contents_utf8": "{\"token\":\"secret\"}"
                    }
                ],
                "credential_env": [
                    {
                        "name": "OPENAI_API_KEY",
                        "value": "sk-test"
                    }
                ],
                "acp_agent_cmd": "mock-agent --scenario /tmp/review.yaml",
                "output_files": ["target/ah-review/report.json"]
            }),
        );

        let request = build_request(&cmd).expect("execute_agent payload should decode");
        let PullRpcRequest::ExecuteAgent {
            credential_files,
            credential_env,
            output_files,
            acp_agent_cmd,
            ..
        } = request
        else {
            panic!("expected ExecuteAgent request");
        };

        assert_eq!(credential_files.len(), 1);
        assert_eq!(credential_files[0].relative_path, ".codex/auth.json");
        assert_eq!(credential_files[0].contents_utf8, "{\"token\":\"secret\"}");
        assert_eq!(credential_env.len(), 1);
        assert_eq!(credential_env[0].name, "OPENAI_API_KEY");
        assert_eq!(credential_env[0].value, "sk-test");
        assert_eq!(output_files, vec!["target/ah-review/report.json"]);
        assert_eq!(
            acp_agent_cmd.as_deref(),
            Some("mock-agent --scenario /tmp/review.yaml")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn execute_agent_command_rejects_malformed_credential_payload() {
        let cmd = claimed_command(
            "execute_agent",
            json!({
                "session_id": "session-1",
                "agent": "codex",
                "credential_files": {"relative_path": ".codex/auth.json"}
            }),
        );

        assert!(
            build_request(&cmd).is_none(),
            "malformed credential payload must not dispatch as a credentialless agent run"
        );
    }
}
