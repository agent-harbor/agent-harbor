// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Test-support harness for driving a REAL bound `ah-rest-server`.
//!
//! This lives in the crate rather than under `tests/` because two crates need
//! it. `ah-rest-server`'s own integration tests use it, and so does
//! `ah-cli`'s Fleet-Connect end-to-end suite, which needs a real server AND
//! the real `ah` binary (for a recorded PTY) in the same test — a combination
//! only reachable from the crate that owns the binary.
//!
//! Duplicating the `AppState` literal into a second crate was the alternative,
//! and it would have meant every new field had to be added in two places, with
//! a silent divergence the first time someone forgot.
//!
//! Gated on `test-support`, which is on by default and strippable from a
//! production build with `--no-default-features`.

pub mod rest_harness;
pub mod test_controller;

/// Measure the spend circuit breaker of workspace `workspace_uid` at
/// `now_ms`, exactly as a dispatch into the workspace measures it
/// (`crate::workspace_breaker::measure`: record each window's transition and
/// page a recorded trip that has no page yet), and return the two windows'
/// readings.
///
/// A dispatch measures at the wall clock; this is how a test reaches a later
/// window epoch (the next day or month) without waiting for it. The ledger
/// turns it weighs are dated by their own `recorded_at_ms`.
pub async fn measure_workspace_breaker_at(
    state: &crate::state::AppState,
    org_id: &str,
    workspace_uid: &str,
    now_ms: i64,
) -> crate::error::ServerResult<Vec<ah_local_db::WorkspaceBreakerReading>> {
    let breaker = Box::pin(crate::workspace_breaker::measure(
        state,
        org_id,
        workspace_uid,
        now_ms,
    ))
    .await?;
    Ok(breaker.readings(org_id, now_ms))
}

/// The proxies' turn gate of session `session_id`
/// (`crate::spend_dispatch::session_turn_gate`): its scopes, its policy caps
/// and its task's own ceiling, over the server's ledger. A test installs it
/// in a real proxy (`LlmApiProxy::install_session_spend_gate`) to drive the
/// session's turns through the gate.
pub async fn session_turn_gate(
    state: &crate::state::AppState,
    session_id: &str,
) -> crate::error::ServerResult<ah_spend_gate::SpendGate> {
    let internal = state
        .session_store
        .get_session(session_id)
        .await
        .map_err(|error| {
            crate::error::ServerError::Internal(format!("reading session {session_id}: {error}"))
        })?
        .ok_or_else(|| crate::error::ServerError::SessionNotFound(session_id.to_string()))?;
    Box::pin(crate::spend_dispatch::session_turn_gate(
        state,
        &internal.session,
    ))
    .await
}

/// One pass of the paused-process retirement at `now_ms`: the sessions whose
/// agent process it retired (`crate::budget_pause::retire_paused_processes`).
/// The server's worker runs it at the wall clock; a test reaches the end of
/// the grace period without waiting for it.
pub async fn retire_paused_processes_at(
    state: &crate::state::AppState,
    now_ms: i64,
) -> anyhow::Result<Vec<String>> {
    Box::pin(crate::budget_pause::retire_paused_processes(state, now_ms)).await
}

/// One pass of the release of budget pauses no cap blocks, at `now_ms`: the
/// sessions it released (`crate::budget_release::release_unblocked_pauses`).
/// The server's budget-pause worker runs it at the wall clock; a test weighs
/// the caps in the window instances of the time it gives, so a window rolls
/// over without waiting for it.
pub async fn release_unblocked_budget_pauses_at(
    state: &crate::state::AppState,
    now_ms: i64,
) -> anyhow::Result<Vec<String>> {
    Box::pin(crate::budget_release::release_unblocked_pauses(
        state, now_ms,
    ))
    .await
}

/// One pass of the trip escalation at `now_ms`: the escalation pages it
/// published (`crate::workspace_breaker_escalation::escalate_unacknowledged_pages`).
/// The server's trip escalator runs it at the wall clock; a test reaches the
/// end of an escalation timeout without waiting for it.
pub async fn escalate_trip_pages_at(
    state: &crate::state::AppState,
    now_ms: i64,
) -> anyhow::Result<Vec<crate::workspace_breaker_escalation::EscalationPage>> {
    Box::pin(crate::workspace_breaker_escalation::escalate_unacknowledged_pages(state, now_ms))
        .await
}

/// Record, for a session a test created directly in the session store, the
/// execution contract the server's Manager launch writes for the Manager's
/// own session (`FreshSpawnHost`, through `TaskLaunchOrigin`: caller kind
/// `manager`, the role as its reference). The route layer recognizes a Manager
/// session by this contract and not by its `ah.manager.role` label
/// (`data_auth::manager_session`), so a fixture that needs a Manager session
/// without launching one through the hub binds it here. A session that
/// carries the label but no such contract is a worker with a spoofed label.
pub async fn record_manager_launch(
    db: &ah_local_db::Database,
    session_id: &str,
    role: &str,
) -> anyhow::Result<()> {
    let sealed =
        ah_execution_profiles::admission::canonicalize(ah_rest_api_contract::ExecutionContract {
            schema_version: ah_execution_profiles::admission::CONTRACT_SCHEMA_VERSION,
            profile: None,
            profile_revision: None,
            fields: Default::default(),
            workspace: None,
            sandbox: None,
            closure: None,
            grants: Default::default(),
            launch_slot: None,
            llm_policy: None,
            contraction: None,
            policy_revision: ah_execution_profiles::admission::policy_revision([]),
        })
        .map_err(|diagnostic| anyhow::anyhow!("{diagnostic}"))?;
    let contract_id = format!("ctr_{}", uuid::Uuid::new_v4().simple());
    let mut tx = db.begin_tenant_tx(ah_local_db::DEFAULT_TENANT_ID).await?;
    let outcome = ah_local_db::ExecutionContracts::insert(
        tx.as_mut(),
        ah_local_db::DEFAULT_TENANT_ID,
        &ah_local_db::NewContract {
            contract_id: &contract_id,
            team_key: "",
            digest: &sealed.digest,
            document: &sealed.canonical_json,
            origins: "{}",
            caller_kind: ah_rest_api_contract::execution_profiles::LaunchCallerKind::Manager
                .as_str(),
            caller_ref: Some(role),
            task_id: None,
            session_id: Some(session_id),
            parent_contract_id: None,
            idempotency_key: None,
            request_digest: None,
            principal: None,
            scope_workspace: None,
            binding: None,
        },
    )
    .await?;
    tx.commit().await?;
    match outcome {
        ah_local_db::ContractInsertOutcome::Inserted(_) => Ok(()),
        other => anyhow::bail!("the Manager's contract was not stored: {other:?}"),
    }
}
