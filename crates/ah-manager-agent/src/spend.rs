// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Manager Agent's spend boundary (`specs/Spend-Circuit-Breakers.md`
//! §"Boundary 2", milestone M4).
//!
//! Three things reach the Manager from the spend circuit-breaker:
//!
//! * a [`SessionEvent::SpendWarning`] for each limit that a settled turn takes
//!   past its `soft_warn_percent` for the first time in its window
//!   ([`spend_warning_event`]);
//! * a structured notice in the Manager's context while a scope is in its
//!   soft band ([`with_spend_warning`]), telling it to avoid speculative
//!   forks and to ask for a top-up early;
//! * a check on every Manager turn and tool call before it runs
//!   ([`DispatchAdmitter`]): the server's evaluation scheduler admits each
//!   Manager turn through one, and a tool registry is given one with
//!   [`crate::ManagerAgentToolRegistry::set_dispatch_admitter`].

use std::time::{SystemTime, UNIX_EPOCH};

use ah_llm_cost::{DispatchAdmission, RoleReservation, ScopeSpend};
use ah_rest_api_contract::{SessionEvent, SessionSpendWarningEvent};
use ah_spend_gate::{BudgetEvent, BudgetWarning, SpendGate, scope_name};
use async_trait::async_trait;

use crate::ToolError;

/// The notice that tells the Manager where its budget stands.
///
/// It names the scope and window, the percentage used and what is left, and
/// asks for the behaviour the spec asks for: no speculative parallel forks,
/// targeted verification, and an early request for a top-up.
pub fn spend_warning_notice(warning: &BudgetWarning) -> String {
    let remaining = match (warning.remaining_usd, warning.remaining_tokens) {
        (Some(usd), Some(tokens)) => format!("${usd:.2} and {tokens} tokens"),
        (Some(usd), None) => format!("${usd:.2}"),
        (None, Some(tokens)) => format!("{tokens} tokens"),
        (None, None) => "no cap figure".to_string(),
    };
    format!(
        "SPEND NOTICE: the {scope} budget for the {window} window is at {used:.1}% and has {remaining} \
         left. Do not start speculative parallel forks. Prefer targeted verification over broad \
         re-runs, and if the remaining work needs more budget, ask the human for a top-up now with \
         feedback.ask rather than after the cap trips.",
        scope = warning.scope,
        window = warning.window,
        used = warning.used_percent,
    )
}

/// The heading the spend notice is placed under in a Manager prompt.
pub const SPEND_NOTICE_HEADING: &str = "# Spend notice";

/// `prompt` with the spend notice appended under [`SPEND_NOTICE_HEADING`]
/// while a scope is in its soft band; `prompt` unchanged when `warning` is
/// `None`.
///
/// The notice goes at the END. A Manager prompt starts with the shared role
/// prompt and the situation's static body, which is the prefix a prompt cache
/// keys on (`crate::decision::AssembledPrompt::cache_prefix`) and the prefix a
/// spawned Manager session's seed strips (`crate::spawn`); a notice placed
/// before them would break both whenever a warning comes or goes.
pub fn with_spend_warning(prompt: &str, warning: Option<&BudgetWarning>) -> String {
    match warning {
        None => prompt.to_string(),
        Some(warning) => format!(
            "{}\n\n{SPEND_NOTICE_HEADING}\n\n{}\n",
            prompt.trim_end(),
            spend_warning_notice(warning)
        ),
    }
}

/// The `SessionEvent::SpendWarning` for a limit a settled turn took past its
/// soft threshold.
///
/// `timestamp` is Unix milliseconds, as every session event carries.
pub fn spend_warning_event(event: &BudgetEvent, timestamp: u64) -> SessionEvent {
    let utilization = &event.utilization;
    SessionEvent::SpendWarning(SessionSpendWarningEvent {
        scope: scope_name(utilization.scope_kind, &utilization.scope_id).into_bytes(),
        window: utilization.window.as_str().as_bytes().to_vec(),
        unit: utilization.unit.as_str().as_bytes().to_vec(),
        limit: utilization.limit,
        spent: utilization.spent,
        soft_warn_percent: event.soft_warn_percent,
        timestamp,
    })
}

/// Admits every Manager turn and tool call against the spend caps before it
/// runs (`specs/Spend-Circuit-Breakers.md` §"Boundary 2", item 1).
///
/// An implementation decides from the caller's spend view. The registry asks
/// it once per tool call, and the server's evaluation scheduler once per
/// Manager turn; a refusal stops the call or the turn before any side effect.
/// An admission returns the soft warning in effect, which the caller puts in
/// the Manager's context ([`with_spend_warning`]).
#[async_trait]
pub trait DispatchAdmitter: Send + Sync {
    /// Admit one call of the named tool (or one turn), or refuse it with
    /// [`ToolError::BudgetExhausted`]. `Ok` carries the soft warning in
    /// effect, `None` when no scope is in its soft band.
    async fn admit(&self, tool_name: &str) -> Result<Option<BudgetWarning>, ToolError>;
}

/// A [`DispatchAdmitter`] over the spend ledger: each call is weighed as a
/// dispatch of one reservation against the gate's caps, with the reservations
/// the caller supplies.
pub struct LedgerDispatchAdmitter {
    gate: SpendGate,
    reserved: Vec<ScopeSpend>,
    reservation: RoleReservation,
}

impl LedgerDispatchAdmitter {
    /// An admitter that weighs each call as `reservation` against `gate`'s
    /// caps and the in-flight `reserved` amounts.
    pub fn new(gate: SpendGate, reserved: Vec<ScopeSpend>, reservation: RoleReservation) -> Self {
        Self {
            gate,
            reserved,
            reservation,
        }
    }
}

/// Milliseconds since the Unix epoch, the clock every spend row is stamped with.
pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

#[async_trait]
impl DispatchAdmitter for LedgerDispatchAdmitter {
    async fn admit(&self, tool_name: &str) -> Result<Option<BudgetWarning>, ToolError> {
        let admission = self
            .gate
            .admit_dispatch(&self.reserved, &self.reservation, now_ms())
            .await
            .map_err(ToolError::internal)?;
        match admission {
            DispatchAdmission::Admitted => {
                self.gate.warning(now_ms()).await.map_err(ToolError::internal)
            }
            DispatchAdmission::Refused(refusal) => Err(ToolError::BudgetExhausted {
                detail: format!(
                    "tool {tool_name:?} refused: {:?} (reserved {}, required {})",
                    refusal.refusal, refusal.reserved, refusal.required
                ),
            }),
        }
    }
}
