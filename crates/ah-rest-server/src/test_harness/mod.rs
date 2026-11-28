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
