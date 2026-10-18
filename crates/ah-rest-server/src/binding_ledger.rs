// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The binding-level budget ledger (`specs/Execution-Profiles.md` § "Binding
//! budgets"; campaign milestone WA5).
//!
//! A binding — a schedule (`schedule:<id>`) or a conversation channel
//! (`conversation:<channel-id>`) — starts launches on its own, so a per-run
//! `budget` cannot bound what it spends in all. Its ledger is a lifetime
//! ceiling (`binding_budgets`, set and topped up through
//! `PUT /api/v1/binding-budgets/{binding}`) over every task admitted under it.
//!
//! - **Child accounting.** A child launch (an SDK sub-session, an operation's
//!   session) inherits its parent's binding in its contract record, and its
//!   session belongs to the parent's task, so the ledger counts it through
//!   the task: every session of every task, children included.
//! - **Derived, not booked.** What was spent is read off the sessions' event
//!   logs on every read, by the same derivation as a task's own budget
//!   ([`crate::handlers::sdk::session_spends`]), for the reasons
//!   [`crate::budget`] gives: nothing can leak a reservation, and the ledger
//!   survives a restart.
//! - **Exhaustion refuses the next launch, never the running work.** When the
//!   ledger has nothing left, admission refuses any further launch of the
//!   binding (`binding-budget-exhausted`, a `422` naming the binding), its
//!   children included. Sessions already running continue and stay listed as
//!   the ledger's `unfinishedObligations`, so what is still owed is visible
//!   rather than silently killed or forgotten.

use ah_local_db::{BindingBudgets, ExecutionContracts, TenantContext, TenantId};
use ah_rest_api_contract::{
    BindingLedger, BindingLedgerSession, BindingLedgerTask, BudgetUnit, DiagnosticCode,
    FieldDiagnostic, UnfinishedObligation,
};

use crate::error::{ServerError, ServerResult};
use crate::state::AppState;

/// The binding of a schedule.
pub fn schedule_binding(schedule_id: &str) -> String {
    format!("schedule:{schedule_id}")
}

/// The binding of a conversation channel.
pub fn conversation_binding(channel_type: &str) -> String {
    format!("conversation:{channel_type}")
}

/// Whether `binding` is one this server names: `schedule:<id>` or
/// `conversation:<channel-id>`, with a non-empty identity.
pub fn is_valid_binding(binding: &str) -> bool {
    ["schedule:", "conversation:"].iter().any(|prefix| {
        binding
            .strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| !c.is_control()))
    })
}

fn unit_of(stored: &str) -> BudgetUnit {
    if stored == "usd" {
        BudgetUnit::Usd
    } else {
        BudgetUnit::Tokens
    }
}

/// The ledger of `binding` in `org_id`: its ceiling, what its tasks spent
/// (children included) and what is unfinished.
pub async fn ledger(state: &AppState, org_id: &str, binding: &str) -> ServerResult<BindingLedger> {
    let mut tx = state.db.begin_tenant_tx(org_id).await?;
    let budget = BindingBudgets::get(tx.as_mut(), org_id, binding).await?;
    let contracts = ExecutionContracts::tasks_for_binding(tx.as_mut(), org_id, binding).await?;
    // The sessions each task admitted a child contract for: its children.
    let mut children = std::collections::HashMap::new();
    for contract in &contracts {
        if let Some(task_id) = &contract.task_id {
            let of_task = ExecutionContracts::list_for_task(tx.as_mut(), org_id, task_id).await?;
            let sessions: std::collections::HashSet<String> =
                of_task.into_iter().filter_map(|child| child.session_id).collect();
            children.insert(task_id.clone(), sessions);
        }
    }
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;

    let unit = budget.as_ref().map(|b| unit_of(&b.unit)).unwrap_or_default();
    let tenant = TenantContext::new(
        TenantId::new(org_id)
            .map_err(|error| ServerError::Internal(format!("invalid org {org_id}: {error}")))?,
    );
    let mut tasks = Vec::new();
    let mut unfinished = Vec::new();
    let mut spent = 0.0;
    let mut child_spent = 0.0;
    let mut unpriced_sessions = 0;
    for contract in contracts {
        let Some(task_id) = contract.task_id.clone() else {
            continue;
        };
        let sessions = crate::handlers::sdk::task_sessions(state, &tenant, &task_id).await?;
        let spends = crate::handlers::sdk::session_spends(state, &sessions, unit).await;
        let mut task = BindingLedgerTask {
            task_id: task_id.clone(),
            contract_id: contract.contract_id.clone(),
            spent: 0.0,
            child_spent: 0.0,
            sessions: Vec::new(),
        };
        for (session, (spend, status)) in sessions.iter().zip(spends) {
            // A child session (sub-session, operation session) is one its
            // task admitted a child contract for; the task's own sessions
            // run under the task's contract.
            let child = children.get(&task_id).is_some_and(|set| set.contains(&session.id));
            task.spent += spend.actual;
            if child {
                task.child_spent += spend.actual;
            }
            if spend.unpriced {
                unpriced_sessions += 1;
            }
            if !spend.terminal {
                unfinished.push(UnfinishedObligation {
                    task_id: task_id.clone(),
                    session_id: session.id.clone(),
                    status: status.clone(),
                    child,
                });
            }
            task.sessions.push(BindingLedgerSession {
                session_id: session.id.clone(),
                status,
                child,
                spent: spend.actual,
                terminal: spend.terminal,
            });
        }
        spent += task.spent;
        child_spent += task.child_spent;
        tasks.push(task);
    }
    let total = budget.as_ref().map(|b| b.total);
    let remaining = total.map(|total| total - spent);
    Ok(BindingLedger {
        binding: binding.to_string(),
        unit,
        total,
        spent,
        child_spent,
        remaining,
        // Unpriced usage is unbounded spend: a ledger carrying any admits
        // nothing more, as a task budget does.
        exhausted: remaining.is_some_and(|remaining| remaining <= 0.0)
            || (total.is_some() && unpriced_sessions > 0),
        unpriced_sessions,
        tasks,
        unfinished_obligations: unfinished,
    })
}

/// Refuse a launch of `binding` when its ledger is exhausted: the refusal
/// names the binding, what it spent and its ceiling. A binding without a
/// ceiling admits everything.
pub async fn check_admits(
    state: &AppState,
    org_id: &str,
    binding: &str,
) -> ServerResult<Option<FieldDiagnostic>> {
    let mut tx = state.db.begin_tenant_tx(org_id).await?;
    let budget = BindingBudgets::get(tx.as_mut(), org_id, binding).await?;
    tx.commit().await.map_err(|error| ServerError::Database(error.into()))?;
    if budget.is_none() {
        return Ok(None);
    }
    let ledger = ledger(state, org_id, binding).await?;
    if !ledger.exhausted {
        return Ok(None);
    }
    Ok(Some(FieldDiagnostic::error(
        "budget",
        DiagnosticCode::BindingBudgetExhausted,
        format!(
            "binding {binding} has spent {:.2} of its {:.2} {} budget ({:.2} by child \
             sessions{}); {} unfinished session(s) keep running. Top the budget up through \
             PUT /api/v1/binding-budgets/{binding} to launch again",
            ledger.spent,
            ledger.total.unwrap_or_default(),
            ledger.unit,
            ledger.child_spent,
            if ledger.unpriced_sessions > 0 {
                format!(", {} session(s) unpriced", ledger.unpriced_sessions)
            } else {
                String::new()
            },
            ledger.unfinished_obligations.len(),
        ),
        Vec::new(),
    )))
}
