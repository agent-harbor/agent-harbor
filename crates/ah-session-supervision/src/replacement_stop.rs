// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The physical stop of a fenced recovery replacement before terminal state
//! is published (Agent Session Supervision §8 SS-14 "Fence what may have
//! launched", §4 step 6, §3.4; milestone M4).
//!
//! A terminal commit that wins the durable race while a recovery
//! replacement's launch has begun first records a durable stop intent for
//! that replacement (`SessionObligationStore::fence_recovery_replacement`).
//! Recording the fence grants no authority and stops nothing: the replacement
//! may still run and publish. [`stop_fenced_replacement`] acts on that intent:
//!
//! 1. It reads the attempt from the ledger and requires the fence it is
//!    asked to act on to be the one recorded there, and the launch to have
//!    begun (an attempt fenced before launch was cancelled and has nothing
//!    to stop). An attempt already recorded stopped is returned as it is.
//! 2. It reads the replacement runner's manifest (owner-only, of the runner
//!    manifest schema: `runner_adoption::read_runner_manifest`) and requires
//!    it to name the session and the attempt's execution epoch: the epoch the
//!    replacement was launched under. A manifest of another session or epoch
//!    is not the replacement's (it may be its predecessor's, or a later
//!    runner's), so nothing is signalled through it and the stop is refused.
//! 3. Through the shared kill path ([`crate::runner_stop`]) it retires the
//!    runner by its PID and start time and fences the agent's execution the
//!    manifest records through the containment controller, confirming the
//!    exact tree gone.
//! 4. It records the confirmation, with the boundary that proved absence
//!    (§3.4 rule 3), on the attempt
//!    (`SessionObligationStore::record_replacement_stop`). Only then does a
//!    terminal commit whose record names the fence proceed: the store refuses
//!    it while a launched replacement of the current epoch carrying that fence
//!    has no recorded stop.
//!
//! A refusal records nothing, so the commit stays refused; the caller may try
//! again. Where the replacement's manifest lives is the caller's to say: the
//! production caller that launches replacements and commits terminal state is
//! milestone M5's, and the operator decision of 2026-12-06 (§4 requirement 1)
//! keys a runner's manifest path by its session and records it on the
//! obligation (`runner_manifest_id`).

use std::path::Path;

use ah_local_db::{RecoveryAttempt, ReplacementStopConfirmation, SessionObligationStore};
use tracing::info;

use crate::runner_adoption::read_runner_manifest;
use crate::runner_stop::{
    RecordedRunner, RunnerStopTimings, StopRefusal, fence_runner_execution, retire_recorded_runner,
};

/// Which fenced replacement to stop, and where its runner is recorded.
#[derive(Debug, Clone, Copy)]
pub struct ReplacementStopRequest<'a> {
    pub session_id: &'a str,
    /// The recovery attempt whose replacement is stopped.
    pub effect_idempotency_key: &'a str,
    /// The fence the stop acts on: the attempt's recorded stop intent.
    pub fence_id: &'a str,
    /// The replacement runner's manifest.
    pub runner_manifest: &'a Path,
    /// The runner's own unit (`ah-runner-<session>-<generation>`, without
    /// `.service`), when the caller found the runner to be its main process;
    /// otherwise the runner is signalled through a pidfd.
    pub runner_unit: Option<&'a str>,
}

/// Why a fenced replacement was not recorded stopped.
#[derive(Debug, thiserror::Error)]
pub enum ReplacementStopError {
    /// The ledger could not be read or written, or refused the record.
    #[error("the ledger: {0}")]
    Store(#[from] ah_local_db::Error),
    /// The attempt carries no fence, or another one: a stop acts only on the
    /// recorded stop intent.
    #[error("recovery attempt '{key}' is not fenced by '{fence_id}' (recorded: {recorded:?})")]
    NotFenced {
        key: String,
        fence_id: String,
        recorded: Option<String>,
    },
    /// The attempt's launch never began: it was cancelled with its fence and
    /// has no replacement to stop.
    #[error("recovery attempt '{0}' launched no replacement")]
    NotLaunched(String),
    /// The replacement was not confirmed gone; it is treated as still
    /// present and nothing was recorded.
    #[error(transparent)]
    Refused(#[from] StopRefusal),
}

/// Stop the fenced replacement `request` names and record the confirmation;
/// see the [module docs](self). Returns the attempt with its recorded stop.
///
/// # Errors
///
/// A [`ReplacementStopError`]; on any of them no stop is recorded.
pub async fn stop_fenced_replacement(
    store: &SessionObligationStore,
    request: ReplacementStopRequest<'_>,
    timings: RunnerStopTimings,
) -> Result<RecoveryAttempt, ReplacementStopError> {
    let key = request.effect_idempotency_key;
    let attempt = store
        .list_recovery_attempts(request.session_id)
        .await?
        .into_iter()
        .find(|attempt| attempt.effect_idempotency_key == key)
        .ok_or_else(|| {
            ah_local_db::Error::generic(format!(
                "recovery attempt '{key}' is not an attempt of session '{}'",
                request.session_id
            ))
        })?;
    if attempt.replacement_fence_id.as_deref() != Some(request.fence_id) {
        return Err(ReplacementStopError::NotFenced {
            key: key.to_string(),
            fence_id: request.fence_id.to_string(),
            recorded: attempt.replacement_fence_id,
        });
    }
    if attempt.replacement_stop.is_some() {
        return Ok(attempt);
    }
    if !attempt.state.may_have_launched() {
        return Err(ReplacementStopError::NotLaunched(key.to_string()));
    }
    let manifest = read_runner_manifest(request.runner_manifest)
        .map_err(|refusal| StopRefusal::Unverifiable(refusal.to_string()))?;
    if manifest.session_id.as_deref() != Some(request.session_id) {
        return Err(StopRefusal::Unverifiable(format!(
            "the manifest names session {:?}, not '{}'",
            manifest.session_id, request.session_id
        ))
        .into());
    }
    if manifest.execution_epoch != Some(attempt.execution_epoch) {
        return Err(StopRefusal::Unverifiable(format!(
            "the manifest names epoch {:?}; the replacement of recovery generation {} ran under \
             epoch {}",
            manifest.execution_epoch, attempt.attempt_number, attempt.execution_epoch
        ))
        .into());
    }
    let runner = RecordedRunner::from_manifest(&manifest)?;
    let unit = request.runner_unit.map(str::to_string);
    let stop_runner = runner.clone();
    let (retired, execution) = tokio::task::spawn_blocking(move || {
        // The runner first, so it starts and publishes nothing more; the
        // agent's tree is fenced even when the runner is not confirmed gone,
        // and the first refusal is reported.
        let retired = retire_recorded_runner(&stop_runner, unit.as_deref(), timings);
        let execution =
            fence_runner_execution(manifest.containment.as_ref(), timings.confirm_timeout);
        (retired, execution)
    })
    .await
    .map_err(|error| StopRefusal::Unverifiable(format!("the stop did not run: {error}")))?;
    let retired = retired?;
    let execution = execution?;
    let confirmation = ReplacementStopConfirmation {
        fence_id: request.fence_id.to_string(),
        execution_epoch: attempt.execution_epoch,
        runner_pid: runner.pid,
        runner_start_ticks: runner.start_ticks,
        runner_boot_id: runner.boot_id.unwrap_or_default(),
        runner: retired,
        execution,
    };
    info!(
        session_id = request.session_id,
        attempt = attempt.attempt_number,
        fence_id = request.fence_id,
        ?confirmation,
        "the fenced recovery replacement is confirmed gone"
    );
    Ok(store.record_replacement_stop(request.session_id, key, &confirmation).await?)
}
