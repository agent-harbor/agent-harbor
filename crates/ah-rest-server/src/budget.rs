// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The spend ceiling a loop can see BEFORE it hits it —
//! `Task-Orchestration-SDK.md` §"Spend budget", M17.
//!
//! [`crate::ask_service::AskAccounting`] already caps asks per task. Sub-session
//! token spend had no equivalent, which left a long campaign exactly two
//! behaviours: stop far too early, or take a `429` in the middle of a review
//! round and lose the round.
//!
//! ## Three properties this module exists to hold
//!
//! **Admission is checked BEFORE work starts.** Every spend decision goes
//! through [`BudgetSnapshot::admits`], which consults `remaining - reserved`.
//! A session that is admitted is admitted for its whole reservation and runs to
//! completion; the failure mode is "the next thing did not start", never "the
//! thing that was running got killed halfway". A half-finished implementation
//! session is worse than no session, because someone has to work out which half.
//!
//! **The ceiling is set at task creation and NO SDK route raises it.** It rides
//! in the create-task `labels` map (the same extension point
//! `agentHarbor.taskTitle` and `agentHarbor.executorId` use) and is read back
//! from the sessions that creation stamped it onto, so it is durable without a
//! second store. `create_sub_session` REFUSES a sub-session that tries to carry
//! one, and `budget` is in the task graph's forbidden-node-field list, so
//! neither of the two routes that create work can move the ceiling. A Manager
//! that wants more asks the user through `feedback.ask`.
//!
//! **The accounting is DERIVED, not incrementally booked.** `spent` and
//! `reserved` are recomputed from the task's sessions and their event logs on
//! every read. A running total in memory has to be decremented exactly once per
//! session by whichever code path happens to notice the session ended, and the
//! failure mode of getting that wrong — a reservation that is never released —
//! is a campaign that stops admitting work for no visible reason. Deriving it
//! makes "`reserved` is released and settled to actual on completion" true by
//! construction rather than by bookkeeping discipline, and makes it survive a
//! daemon restart for free.

use ah_rest_api_contract::{SessionEvent, SessionStatus};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Create-task label keys that declare the ceiling.
///
/// Two spellings, matching `loop_driver_task_title_from_labels` and
/// `requested_hosted_executor_id`: callers that cannot put a dot in a label key
/// use the camel form.
pub const BUDGET_TOTAL_LABELS: &[&str] = &["agentHarbor.budgetTotal", "agentHarborBudgetTotal"];
/// Create-task label keys that declare the ceiling's unit.
pub const BUDGET_UNIT_LABELS: &[&str] = &["agentHarbor.budgetUnit", "agentHarborBudgetUnit"];

/// The label an ask's recorded session carries its charge on.
///
/// A browser-driven ask reports no token counts — there is no provider `usage`
/// block behind `ah ask` — so the ask is charged its ESTIMATE and the estimate
/// is written down where `GET /budget` can read it back. Recording it as a
/// label rather than as a counter keeps ask spend on the same derived path as
/// session spend, so there is one accounting rule rather than two.
pub const ASK_CHARGE_LABEL: &str = "ask.budgetTokens";

/// The `sdk.role` an ask's recorded session carries. Mirrors
/// `handlers::sdk::ASK_SESSION_ROLE`, which is private to that module.
pub const ASK_ROLE: &str = "ask";

/// What the numbers are counted in.
///
/// `usd` is part of the wire contract in `Task-Orchestration-SDK.md` and is
/// therefore representable here, but a task may not currently DECLARE one — see
/// [`BudgetCeiling::from_labels`]. Enforcing a dollar ceiling needs per-model
/// pricing this deployment does not have, and a blended rate invented here would
/// report a spend figure nobody could reconcile against a real invoice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BudgetUnit {
    #[default]
    Tokens,
    Usd,
}

impl std::fmt::Display for BudgetUnit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Tokens => write!(f, "tokens"),
            Self::Usd => write!(f, "usd"),
        }
    }
}

/// The ceiling itself. `total: None` is uncapped.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BudgetCeiling {
    pub unit: BudgetUnit,
    pub total: Option<f64>,
}

impl BudgetCeiling {
    pub fn uncapped() -> Self {
        Self {
            unit: BudgetUnit::Tokens,
            total: None,
        }
    }

    /// Read a ceiling out of a create-task label map.
    ///
    /// `Ok(None)` means this label set says nothing about the budget — which is
    /// every task created before this milestone, and the reason the absence of
    /// a ceiling is uncapped rather than zero.
    ///
    /// A malformed ceiling is an `Err` at task creation rather than a silently
    /// ignored label: a caller that asked for a bound and did not get one has
    /// been told the opposite of the truth, which is the failure mode this whole
    /// module exists to prevent.
    pub fn from_labels(labels: &HashMap<String, String>) -> Result<Option<Self>, String> {
        let raw_total = BUDGET_TOTAL_LABELS
            .iter()
            .filter_map(|key| labels.get(*key))
            .map(|value| value.trim())
            .find(|value| !value.is_empty());
        let raw_unit = BUDGET_UNIT_LABELS
            .iter()
            .filter_map(|key| labels.get(*key))
            .map(|value| value.trim())
            .find(|value| !value.is_empty());

        if raw_total.is_none() && raw_unit.is_none() {
            return Ok(None);
        }

        let unit = match raw_unit {
            None | Some("tokens") => BudgetUnit::Tokens,
            Some("usd") => {
                return Err(
                    "a usd spend ceiling is not enforceable on this deployment: there is no \
                     per-model price table, and a blended rate invented here would report a \
                     figure nobody could reconcile. Declare the ceiling in `tokens`"
                        .to_string(),
                );
            }
            Some(other) => {
                return Err(format!(
                    "unknown budget unit '{other}'; the spend ceiling is declared in `tokens`"
                ));
            }
        };

        let Some(raw_total) = raw_total else {
            return Err(
                "a budget unit was declared without a total; the ceiling is the number, not the \
                 unit"
                    .to_string(),
            );
        };
        let total: f64 = raw_total
            .parse()
            .map_err(|_| format!("budget total '{raw_total}' is not a number of {unit}"))?;
        if !total.is_finite() || total < 0.0 {
            return Err(format!(
                "budget total '{raw_total}' must be a finite, non-negative number of {unit}"
            ));
        }

        Ok(Some(Self {
            unit,
            total: Some(total),
        }))
    }
}

/// Where the spend went. `Task-Orchestration-SDK.md` §"Spend budget".
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BudgetBreakdown {
    pub asks: f64,
    pub sessions: f64,
}

/// The body of `GET /api/v1/tasks/{taskId}/budget`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BudgetSnapshot {
    pub unit: BudgetUnit,
    /// `null` = uncapped.
    pub total: Option<f64>,
    pub spent: f64,
    /// `total - spent`, or `null` when uncapped.
    ///
    /// The spec writes this as "Infinity when total is null". JSON has no
    /// `Infinity` literal — `serde_json` renders `f64::INFINITY` as `null`
    /// anyway — so the uncapped case is spelled `null` here exactly as it is
    /// for `total`, and a client tests one field rather than two encodings.
    pub remaining: Option<f64>,
    /// Admitted-but-unfinished work: what the in-flight sessions are still
    /// expected to spend beyond what they already have.
    pub reserved: f64,
    pub breakdown: BudgetBreakdown,
}

impl BudgetSnapshot {
    /// What is actually available to start something new.
    ///
    /// `None` is uncapped. This is the quantity every admission decision reads,
    /// and it is `remaining - reserved` rather than `remaining` because a
    /// session that has been admitted is admitted for its WHOLE reservation.
    pub fn available(&self) -> Option<f64> {
        self.remaining.map(|remaining| remaining - self.reserved)
    }

    /// May this task afford to start work costing `required`?
    pub fn admits(&self, required: f64) -> bool {
        match self.available() {
            None => true,
            Some(available) => available >= required,
        }
    }

    /// The `429` body for work that does not fit.
    pub fn refuse(&self, required: f64, what: &str) -> BudgetRefusal {
        BudgetRefusal {
            error: "budget_exhausted",
            unit: self.unit,
            remaining: self.remaining.unwrap_or_default(),
            reserved: self.reserved,
            available: self.available().unwrap_or_default(),
            required,
            detail: format!(
                "{what} needs {required} {unit} and this task has {available} {unit} available \
                 ({remaining} remaining, {reserved} reserved for work already admitted). The \
                 ceiling is set at task creation; ask the user to raise it via feedback.ask",
                unit = self.unit,
                available = self.available().unwrap_or_default(),
                remaining = self.remaining.unwrap_or_default(),
                reserved = self.reserved,
            ),
        }
    }
}

/// Why work was refused admission, as the `429` body.
///
/// Carries `remaining` and `required` because those are the two numbers the
/// spec names; `reserved` and `available` ride along because a Manager told only
/// "you have 50k remaining" cannot work out why 40k of work was refused.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BudgetRefusal {
    pub error: &'static str,
    pub unit: BudgetUnit,
    pub remaining: f64,
    pub reserved: f64,
    pub available: f64,
    pub required: f64,
    pub detail: String,
}

impl std::fmt::Display for BudgetRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

/// One session's contribution to the task's spend.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionSpend {
    /// The session's `sdk.role`, or `""` when it carries none.
    pub role: String,
    /// Whether the session has reached a terminal status. A non-terminal
    /// session still holds a reservation.
    pub terminal: bool,
    /// What it has already spent, read off its event log.
    pub actual: f64,
}

/// What one role is expected to spend, in tokens.
///
/// Estimates, not measurements: `reserved` exists precisely because sub-session
/// spend is only known when the session ends. They are deliberately generous —
/// an under-estimate lets a task admit work it cannot pay for and discover the
/// overrun only after the money is gone, which is the failure this module is
/// built to avoid. An over-estimate merely defers work that the settlement on
/// completion then re-admits, which is the behaviour
/// `reserved_is_released_and_settled_to_actual` pins.
pub fn role_estimate_tokens(role: &str) -> f64 {
    match role {
        "implementation" => 120_000.0,
        "research" => 80_000.0,
        "reviewer" | "auditor" => 40_000.0,
        "synthesizer" | "supervisor" | "manager" => 30_000.0,
        ASK_ROLE => DEFAULT_ASK_ESTIMATE_TOKENS,
        // An unknown role is charged the widest estimate rather than the
        // narrowest: a role this table has not met is a role nobody has
        // measured.
        _ => 120_000.0,
    }
}

/// What one ask is expected to spend, in tokens.
///
/// A `--deep-research` fan-out against four providers costs far more than an
/// `--instant` question to a local CLI, and neither reports a token count. This
/// is the per-PROVIDER figure; [`ask_estimate_tokens`] scales it.
pub const DEFAULT_ASK_ESTIMATE_TOKENS: f64 = 25_000.0;

/// What an ask over `providers` providers is charged.
pub fn ask_estimate_tokens(providers: usize) -> f64 {
    DEFAULT_ASK_ESTIMATE_TOKENS * (providers.max(1) as f64)
}

/// Fold a task's sessions into the budget the SDK reports.
///
/// `reserved` is `estimate - already spent`, floored at zero. An in-flight
/// session that has already burned past its estimate therefore reserves nothing
/// more and shows its real spend, rather than double-counting itself.
pub fn snapshot(ceiling: &BudgetCeiling, sessions: &[SessionSpend]) -> BudgetSnapshot {
    let mut asks = 0.0;
    let mut session_spend = 0.0;
    let mut reserved = 0.0;

    for session in sessions {
        if session.role == ASK_ROLE {
            asks += session.actual;
        } else {
            session_spend += session.actual;
        }
        if !session.terminal {
            let estimate = role_estimate_tokens(&session.role);
            reserved += (estimate - session.actual).max(0.0);
        }
    }

    let spent = asks + session_spend;
    BudgetSnapshot {
        unit: ceiling.unit,
        total: ceiling.total,
        spent,
        remaining: ceiling.total.map(|total| total - spent),
        reserved,
        breakdown: BudgetBreakdown {
            asks,
            sessions: session_spend,
        },
    }
}

/// Tokens one session event accounts for.
///
/// Delegates to [`crate::tray_metrics::event_tokens`] rather than restating the
/// rule: the tray's per-session token counter and the budget must agree on what
/// a token is, and two copies of "`LlmRequest.usage` or `TurnComplete`'s two
/// halves" would eventually disagree about a third variant.
pub fn session_tokens(events: &[SessionEvent]) -> u64 {
    events
        .iter()
        .map(crate::tray_metrics::event_tokens)
        .fold(0u64, u64::saturating_add)
}

/// Has this session finished, as far as spend is concerned?
pub fn is_terminal(status: SessionStatus) -> bool {
    matches!(
        status,
        SessionStatus::Completed
            | SessionStatus::Failed
            | SessionStatus::Cancelled
            | SessionStatus::Stopped
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect()
    }

    #[test]
    fn a_task_with_no_budget_label_is_uncapped() {
        assert_eq!(BudgetCeiling::from_labels(&labels(&[])), Ok(None));
        // Uncapped admits anything, including work larger than any total.
        let snapshot = snapshot(&BudgetCeiling::uncapped(), &[]);
        assert_eq!(snapshot.total, None);
        assert_eq!(snapshot.remaining, None);
        assert!(snapshot.admits(f64::MAX));
    }

    #[test]
    fn the_ceiling_is_read_from_the_create_task_labels() {
        let ceiling = BudgetCeiling::from_labels(&labels(&[("agentHarbor.budgetTotal", "250000")]))
            .expect("parses")
            .expect("a ceiling was declared");
        assert_eq!(ceiling.total, Some(250_000.0));
        assert_eq!(ceiling.unit, BudgetUnit::Tokens);
        // The camel spelling is the same ceiling.
        assert_eq!(
            BudgetCeiling::from_labels(&labels(&[("agentHarborBudgetTotal", "250000")])),
            Ok(Some(ceiling))
        );
    }

    #[test]
    fn a_malformed_ceiling_is_refused_rather_than_ignored() {
        // Silently ignoring it would tell a caller who asked for a bound that
        // they had one.
        for bad in ["", "  ", "lots", "-1", "NaN"] {
            let labels = labels(&[("agentHarbor.budgetTotal", bad)]);
            let parsed = BudgetCeiling::from_labels(&labels);
            assert!(
                parsed.is_err() || parsed == Ok(None),
                "'{bad}' must not parse as a usable ceiling: {parsed:?}"
            );
        }
        // A unit with no total is a caller mistake, not an uncapped task.
        assert!(
            BudgetCeiling::from_labels(&labels(&[("agentHarbor.budgetUnit", "tokens")])).is_err()
        );
        // `usd` is refused explicitly rather than accepted and mis-enforced.
        let err = BudgetCeiling::from_labels(&labels(&[
            ("agentHarbor.budgetTotal", "100"),
            ("agentHarbor.budgetUnit", "usd"),
        ]))
        .expect_err("a usd ceiling is not enforceable here");
        assert!(err.contains("usd"), "{err}");
    }

    #[test]
    fn reserved_holds_a_per_role_estimate_and_settles_to_actual() {
        let ceiling = BudgetCeiling {
            unit: BudgetUnit::Tokens,
            total: Some(500_000.0),
        };
        let running = SessionSpend {
            role: "implementation".to_string(),
            terminal: false,
            actual: 0.0,
        };
        let in_flight = snapshot(&ceiling, std::slice::from_ref(&running));
        assert_eq!(in_flight.reserved, role_estimate_tokens("implementation"));
        assert_eq!(in_flight.spent, 0.0);

        // The same session, finished, having spent a tenth of its estimate: the
        // reservation is gone and the spend is the actual.
        let settled = snapshot(
            &ceiling,
            &[SessionSpend {
                role: "implementation".to_string(),
                terminal: true,
                actual: 12_000.0,
            }],
        );
        assert_eq!(settled.reserved, 0.0);
        assert_eq!(settled.spent, 12_000.0);
        assert_eq!(settled.breakdown.sessions, 12_000.0);
        assert!(
            settled.available().expect("capped") > in_flight.available().expect("capped"),
            "an overshooting estimate must free headroom when it settles"
        );
    }

    #[test]
    fn an_in_flight_session_past_its_estimate_does_not_double_count() {
        let ceiling = BudgetCeiling {
            unit: BudgetUnit::Tokens,
            total: Some(500_000.0),
        };
        let over = snapshot(
            &ceiling,
            &[SessionSpend {
                role: "reviewer".to_string(),
                terminal: false,
                actual: role_estimate_tokens("reviewer") * 2.0,
            }],
        );
        assert_eq!(over.reserved, 0.0, "the estimate is spent; nothing is held");
        assert_eq!(over.spent, role_estimate_tokens("reviewer") * 2.0);
    }

    #[test]
    fn admission_reads_remaining_minus_reserved() {
        let ceiling = BudgetCeiling {
            unit: BudgetUnit::Tokens,
            total: Some(100_000.0),
        };
        let snapshot = snapshot(
            &ceiling,
            &[SessionSpend {
                role: "reviewer".to_string(),
                terminal: false,
                actual: 0.0,
            }],
        );
        // 100k total, nothing spent, 40k reserved for the running reviewer.
        assert_eq!(snapshot.remaining, Some(100_000.0));
        assert_eq!(snapshot.reserved, 40_000.0);
        assert!(snapshot.admits(60_000.0));
        assert!(
            !snapshot.admits(60_001.0),
            "admission must consult remaining MINUS reserved, not remaining"
        );
        let refusal = snapshot.refuse(60_001.0, "a reviewer sub-session");
        assert_eq!(refusal.error, "budget_exhausted");
        assert_eq!(refusal.required, 60_001.0);
        assert_eq!(refusal.remaining, 100_000.0);
        assert_eq!(refusal.available, 60_000.0);
    }

    #[test]
    fn asks_and_sessions_are_reported_separately() {
        let ceiling = BudgetCeiling {
            unit: BudgetUnit::Tokens,
            total: Some(1_000_000.0),
        };
        let snapshot = snapshot(
            &ceiling,
            &[
                SessionSpend {
                    role: ASK_ROLE.to_string(),
                    terminal: true,
                    actual: 50_000.0,
                },
                SessionSpend {
                    role: "reviewer".to_string(),
                    terminal: true,
                    actual: 7_000.0,
                },
            ],
        );
        assert_eq!(snapshot.breakdown.asks, 50_000.0);
        assert_eq!(snapshot.breakdown.sessions, 7_000.0);
        assert_eq!(snapshot.spent, 57_000.0);
    }
}
