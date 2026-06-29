// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Crash-recovery reconciler (Cloud-VM-Adapters CV14).
//!
//! On daemon startup, [`reconcile_orphans`] walks every row in
//! `vm_provisioning_attempts` with `state = 'in_flight'`. For each
//! row, it asks the matching adapter to `list` VMs tagged with
//! `ah-attempt-id = <attempt_id>`. The outcomes:
//!
//! - **Cloud has at least one matching VM** → the adapter `destroy`s
//!   each of them and the row is moved to `reconciled_orphan`. This
//!   is the case where the daemon crashed AFTER the cloud accepted
//!   the provision but BEFORE the daemon got to record the response.
//! - **Cloud has no matching VM** → the row is moved to
//!   `reconciled_no_op`. This is the case where the daemon crashed
//!   BEFORE the adapter call started, or the cloud already cleaned up.
//!
//! See `specs/Public/Cloud-VM-Adapters.md` §"Crash-safe lifecycle"
//! for the design rationale.

use std::collections::HashMap;

use ah_local_db::{VmAttemptState, VmLifecycleStore, VmProvisioningAttempt};

use crate::{AH_ATTEMPT_ID_TAG_KEY, Result, VmAdapter};

/// One entry in the reconciliation report. Tells the operator
/// exactly what happened to one `in_flight` row.
#[derive(Debug, Clone)]
pub struct AttemptReconciliation {
    pub attempt_id: String,
    pub adapter_name: String,
    pub outcome: ReconciliationOutcome,
}

/// The terminal state assigned to a reconciled attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconciliationOutcome {
    /// The adapter's `list` returned matching VMs and the reconciler
    /// successfully destroyed all of them. The row was moved to
    /// `reconciled_orphan`. `destroyed_vm_ids` carries the
    /// adapter-assigned ids that were reaped.
    Orphan { destroyed_vm_ids: Vec<String> },

    /// No matching VMs in the cloud — there was nothing to do. The
    /// row was moved to `reconciled_no_op`.
    NoOp,

    /// The adapter for this row was not registered. The row is left
    /// in `in_flight` so a future daemon boot with the right
    /// adapter loaded can finish the job. Operators see this in
    /// the report so they can fix the adapter binary path.
    AdapterUnknown,

    /// Either `list` or `destroy` returned an error. The row is
    /// left in `in_flight` for retry on next boot. The error message
    /// is surfaced verbatim so operators can triage.
    AdapterError { op: &'static str, message: String },
}

/// Final report — one entry per `in_flight` row processed.
#[derive(Debug, Default)]
pub struct ReconciliationReport {
    pub entries: Vec<AttemptReconciliation>,
}

impl ReconciliationReport {
    /// Number of orphans actually destroyed.
    pub fn orphan_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| matches!(e.outcome, ReconciliationOutcome::Orphan { .. }))
            .count()
    }

    /// Number of `no_op` rows (clean recovery — nothing on the cloud).
    pub fn no_op_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| matches!(e.outcome, ReconciliationOutcome::NoOp))
            .count()
    }

    /// Rows that could not be reconciled (left in `in_flight`).
    pub fn unresolved_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| {
                matches!(
                    e.outcome,
                    ReconciliationOutcome::AdapterUnknown
                        | ReconciliationOutcome::AdapterError { .. }
                )
            })
            .count()
    }
}

/// Walk all `in_flight` rows and reconcile each one against its
/// adapter. The `adapters` map is keyed by `adapter_name` (the same
/// string the manager wrote into `vm_provisioning_attempts.adapter_name`).
///
/// This function does NOT panic on any single adapter failure: it
/// records the outcome and moves on. The returned report carries
/// per-row outcomes so callers can log, alert, or retry as they see
/// fit. Rows that could not be resolved are left in `in_flight` so
/// the next daemon boot can try again.
pub async fn reconcile_orphans<'a>(
    store: &VmLifecycleStore<'a>,
    adapters: &HashMap<String, &dyn VmAdapter>,
) -> Result<ReconciliationReport> {
    let attempts = store.list_in_flight_attempts().await?;
    let mut report = ReconciliationReport::default();
    for attempt in attempts {
        let entry = reconcile_one(store, adapters, &attempt).await?;
        report.entries.push(entry);
    }
    Ok(report)
}

async fn reconcile_one<'a>(
    store: &VmLifecycleStore<'a>,
    adapters: &HashMap<String, &dyn VmAdapter>,
    attempt: &VmProvisioningAttempt,
) -> Result<AttemptReconciliation> {
    let Some(&adapter) = adapters.get(&attempt.adapter_name) else {
        return Ok(AttemptReconciliation {
            attempt_id: attempt.attempt_id.clone(),
            adapter_name: attempt.adapter_name.clone(),
            outcome: ReconciliationOutcome::AdapterUnknown,
        });
    };

    let listed = match adapter.list_by_tag(AH_ATTEMPT_ID_TAG_KEY, &attempt.attempt_id).await {
        Ok(v) => v,
        Err(err) => {
            return Ok(AttemptReconciliation {
                attempt_id: attempt.attempt_id.clone(),
                adapter_name: attempt.adapter_name.clone(),
                outcome: ReconciliationOutcome::AdapterError {
                    op: "list",
                    message: err.message,
                },
            });
        }
    };

    if listed.is_empty() {
        store
            .mark_attempt_reconciled(&attempt.attempt_id, VmAttemptState::ReconciledNoOp)
            .await?;
        // Record an event so the audit log shows the reconciler ran.
        store
            .record_event(
                &attempt.attempt_id,
                "reconcile",
                "{\"reason\":\"no_matching_vm\"}",
                Some("{\"outcome\":\"no_op\"}"),
                None,
                None,
            )
            .await?;
        return Ok(AttemptReconciliation {
            attempt_id: attempt.attempt_id.clone(),
            adapter_name: attempt.adapter_name.clone(),
            outcome: ReconciliationOutcome::NoOp,
        });
    }

    let mut destroyed = Vec::with_capacity(listed.len());
    for vm in &listed {
        match adapter.destroy(&vm.vm_id).await {
            Ok(_) => destroyed.push(vm.vm_id.clone()),
            Err(err) => {
                // Don't mark the row reconciled — leave it
                // `in_flight` so next boot can try again. Surface
                // the failure in the report.
                store
                    .record_event(
                        &attempt.attempt_id,
                        "reconcile",
                        &serde_json::to_string(&serde_json::json!({
                            "vm_id": vm.vm_id,
                            "action": "destroy",
                        }))?,
                        None,
                        Some("internal_error"),
                        Some(&err.message),
                    )
                    .await?;
                return Ok(AttemptReconciliation {
                    attempt_id: attempt.attempt_id.clone(),
                    adapter_name: attempt.adapter_name.clone(),
                    outcome: ReconciliationOutcome::AdapterError {
                        op: "destroy",
                        message: err.message,
                    },
                });
            }
        }
    }

    store
        .mark_attempt_reconciled(&attempt.attempt_id, VmAttemptState::ReconciledOrphan)
        .await?;
    store
        .record_event(
            &attempt.attempt_id,
            "reconcile",
            &serde_json::to_string(&serde_json::json!({
                "destroyed": destroyed,
            }))?,
            Some("{\"outcome\":\"orphan\"}"),
            None,
            None,
        )
        .await?;

    Ok(AttemptReconciliation {
        attempt_id: attempt.attempt_id.clone(),
        adapter_name: attempt.adapter_name.clone(),
        outcome: ReconciliationOutcome::Orphan {
            destroyed_vm_ids: destroyed,
        },
    })
}
