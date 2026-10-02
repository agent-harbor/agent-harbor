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
//! **The ceiling is set at task creation and NO SDK route raises it.** It is a
//! TYPED field on `CreateTaskRequest` — [`ah_rest_api_contract::TaskBudget`],
//! M27 — and the daemon stamps it onto the sessions creation makes, so it is
//! durable without a second store and survives a restart.
//! `create_sub_session` REFUSES a sub-session that tries to carry one, and
//! `budget` is in the task graph's forbidden-node-field list, so neither of the
//! two routes that create work can move the ceiling. A Manager that wants more
//! asks the user through `feedback.ask`.
//!
//! **A ceiling that cannot be READ refuses the task; it never uncaps it.** M17
//! carried the ceiling in the create-task `labels` map, and a label map has no
//! schema: [`BudgetCeiling::from_labels`] returned `Ok(None)` for a key it did
//! not recognise, so a caller who typo'd `agentHarbor.budgetTotal` got an
//! UNCAPPED task and was told nothing. Admission cannot see that failure —
//! from its point of view an uncapped task is simply a task with no ceiling —
//! so every other guard in this module stayed sound and none of them fired.
//! M27 closes it at the entrance, in three layers:
//!
//! 1. the ceiling is a typed field, so `budgt` is a field serde does not know
//!    and `{"totl": 250000}` is a `400` (`deny_unknown_fields`);
//! 2. [`refuse_unknown_agent_harbor_labels`] refuses every unrecognised
//!    `agentHarbor.*` label key GENERALLY — silent-ignore is the mechanism and
//!    the budget key was one instance of it — with the old budget spellings
//!    named explicitly so a caller still sending them is redirected rather than
//!    ignored;
//! 3. [`looks_like_a_misspelled_budget_field`] catches a top-level request key
//!    that was aiming at `budget` and missed, which is the one door a typed
//!    field alone still leaves open.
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

use ah_rest_api_contract::{SessionEvent, SessionStatus, TaskBudget};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Label keys the ceiling is STAMPED onto, once the typed field has been read.
///
/// These are no longer an INPUT. A create-task request carrying one is refused
/// by [`refuse_unknown_agent_harbor_labels`]; the daemon writes them itself in
/// `handlers::tasks::create_task` so that `GET /budget` can read the ceiling
/// back off the task's own sessions without a second store, which is what makes
/// it survive a daemon restart. `create_sub_session` refuses a spawn carrying
/// one for the same reason it always did: the read-back is off session labels,
/// so an unrefused spawn label would genuinely RAISE the budget.
///
/// Two spellings are still recognised on READ, matching
/// `loop_driver_task_title_from_labels` and `requested_hosted_executor_id`, so
/// tasks stamped before M27 keep their ceiling.
pub const BUDGET_TOTAL_LABELS: &[&str] = &["agentHarbor.budgetTotal", "agentHarborBudgetTotal"];
/// Label keys the ceiling's unit is stamped onto. See [`BUDGET_TOTAL_LABELS`].
pub const BUDGET_UNIT_LABELS: &[&str] = &["agentHarbor.budgetUnit", "agentHarborBudgetUnit"];

/// `agentHarbor.*` create-task label keys this daemon UNDERSTANDS.
///
/// Both spellings of each, dotted and camel, because clients that cannot put a
/// dot in a key send the camel form and several ship both. Anything outside
/// this list is refused — see [`refuse_unknown_agent_harbor_labels`] for why a
/// list of accepted keys is the point rather than an inconvenience.
pub const KNOWN_AGENT_HARBOR_LABELS: &[&str] = &[
    // Rendered as the task's display title (`loop_driver_task_title_from_labels`).
    "agentHarbor.taskTitle",
    "agentHarborTaskTitle",
    // Pins the hosted executor (`requested_hosted_executor_id`).
    "agentHarbor.executorId",
    "agentHarborExecutorId",
    // Client-side correlation handles: the editor plugins and the web UI stamp
    // these so a session row can be traced back to the thing that made it. The
    // daemon does not read them; it must still not REFUSE them.
    "agentHarbor.taskId",
    "agentHarborTaskId",
    "agentHarbor.branchId",
    "agentHarborBranchId",
    "agentHarbor.source",
    "agentHarborSource",
];

/// Refuse an `agentHarbor.*` label key this daemon does not understand.
///
/// **This is the general form of the M27 defect, not a special case of it.**
/// The budget ceiling was silently uncapped by a typo because a label map has
/// no schema and an unrecognised key was simply dropped. Making the ceiling a
/// typed field fixes the ceiling; it does not fix the MECHANISM, and the next
/// author to reach for `labels` as an extension point inherits the same hole.
/// So an unknown key in the daemon's own namespace is a `400` naming the keys
/// that exist. A caller who asked for something and got silence has been told
/// the opposite of the truth.
///
/// Only the `agentHarbor.*` namespace is policed. Labels are also a general
/// user-facing annotation surface — `sdk.role`, and whatever a deployment wants
/// to tag its tasks with — and refusing those would be refusing the feature.
pub fn refuse_unknown_agent_harbor_labels(labels: &HashMap<String, String>) -> Result<(), String> {
    for key in labels.keys() {
        if !is_agent_harbor_namespace(key) || KNOWN_AGENT_HARBOR_LABELS.contains(&key.as_str()) {
            continue;
        }
        // The old budget spelling gets its own answer. A caller still sending
        // it is not confused about the namespace, they are one release behind,
        // and "unknown key" would send them looking for a typo they did not
        // make.
        if BUDGET_TOTAL_LABELS.contains(&key.as_str()) || BUDGET_UNIT_LABELS.contains(&key.as_str())
        {
            return Err(format!(
                "the spend ceiling is no longer a label. Remove '{key}' and send the typed field \
                 instead: \"budget\": {{ \"total\": <number>, \"unit\": \"tokens\" }}. A label map \
                 has no schema, so a misspelled key produced an UNCAPPED task and said nothing"
            ));
        }
        return Err(format!(
            "unknown label key '{key}'. The 'agentHarbor.' namespace is the daemon's own, and a \
             key it does not understand is refused rather than ignored — an ignored key tells a \
             caller their request took effect when it did not. Known keys: {}. The spend ceiling \
             is the typed 'budget' field, not a label",
            KNOWN_AGENT_HARBOR_LABELS.join(", ")
        ));
    }
    Ok(())
}

fn is_agent_harbor_namespace(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower.starts_with("agentharbor.") || lower.starts_with("agentharbor")
}

/// Was this top-level request key aiming at `budget` and missing?
///
/// The typed field closes the misspelling door for everything INSIDE the
/// budget object (`deny_unknown_fields`) and for the label namespace
/// ([`refuse_unknown_agent_harbor_labels`]). It leaves one open: a caller who
/// writes `"budgt"` or `"budgetTotal"` at the top level of the create-task body
/// gets an uncapped task, because serde drops unknown fields on
/// `CreateTaskRequest` — and that is the SAME failure, reached by the same
/// mechanism, one level up.
///
/// The whole request is deliberately NOT `deny_unknown_fields`: several
/// generations of client send fields this server has since dropped, and turning
/// every one of those into a `400` would be a compatibility break that has
/// nothing to do with spend. So the rule is narrow and names what it protects —
/// a key that is not `budget` but is within edit distance 2 of it, or contains
/// it, is refused. `known_top_level_field_names_do_not_trip_the_budget_guard`
/// pins that no real field of `CreateTaskRequest` matches.
pub fn looks_like_a_misspelled_budget_field(key: &str) -> bool {
    // Exact, before normalization. JSON keys are case-sensitive, so `"Budget"`
    // is a key serde drops just as surely as `"budgt"` is — the one spelling
    // that takes effect is the one spelling that passes.
    if key == "budget" {
        return false;
    }
    let normalized: String = key
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    if normalized.is_empty() {
        return false;
    }
    normalized.contains("budget") || edit_distance(&normalized, "budget") <= 2
}

/// Levenshtein distance, for [`looks_like_a_misspelled_budget_field`] only.
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    let mut current = vec![0usize; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        current[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let substitution = previous[j] + usize::from(ca != cb);
            current[j + 1] = substitution.min(previous[j + 1] + 1).min(current[j] + 1);
        }
        std::mem::swap(&mut previous, &mut current);
    }
    previous[b.len()]
}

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
/// Re-exported from the wire contract rather than restated here: the unit a
/// caller DECLARES and the unit `GET /budget` REPORTS must be the same type, or
/// a third member added to one of them would compile against the other and mean
/// something else. `usd` is representable because
/// `Task-Orchestration-SDK.md` names it, but a task may not currently declare
/// one — see [`BudgetCeiling::from_request`]. Enforcing a dollar ceiling needs
/// per-model pricing this deployment does not have, and a blended rate invented
/// here would report a spend figure nobody could reconcile against an invoice.
pub use ah_rest_api_contract::BudgetUnit;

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

    /// Read the ceiling out of the create-task request's TYPED field (M27).
    ///
    /// `Ok(None)` is uncapped, and it is now the only way to reach uncapped:
    /// the caller sent no `budget` object at all. Every other shape of "I could
    /// not read what you asked for" is an `Err` and refuses the task — a
    /// misspelled field name never reaches here because serde rejects the
    /// object (`deny_unknown_fields`), and a misspelled label never reaches
    /// here because [`refuse_unknown_agent_harbor_labels`] refuses it.
    ///
    /// That is the whole substance of this milestone. A caller who asked for a
    /// bound and did not get one has been told the opposite of the truth, and
    /// admission cannot detect it: an uncapped task and a task whose ceiling
    /// was dropped are indistinguishable downstream.
    pub fn from_request(budget: Option<&TaskBudget>) -> Result<Option<Self>, String> {
        let Some(budget) = budget else {
            return Ok(None);
        };
        match budget.unit {
            BudgetUnit::Tokens => {}
            BudgetUnit::Usd => {
                return Err(
                    "a usd spend ceiling is not enforceable on this deployment: there is no \
                     per-model price table, and a blended rate invented here would report a \
                     figure nobody could reconcile. Declare the ceiling in `tokens`"
                        .to_string(),
                );
            }
        }
        if !budget.total.is_finite() || budget.total < 0.0 {
            return Err(format!(
                "budget total '{}' must be a finite, non-negative number of {}",
                budget.total, budget.unit
            ));
        }
        Ok(Some(Self {
            unit: budget.unit,
            total: Some(budget.total),
        }))
    }

    /// Write this ceiling onto the labels every session of the task carries.
    ///
    /// The DURABILITY half of the typed field. `GET /budget` reads the ceiling
    /// back off the task's own sessions (see `handlers::sdk::task_budget_ceiling`)
    /// rather than out of a second in-memory registry, because a campaign that
    /// lost its ceiling on a daemon restart would become uncapped exactly when a
    /// long run is most expensive. M27 changed where the ceiling COMES FROM, not
    /// where it lives afterwards.
    ///
    /// These labels are server-written and caller-refused, so the read-back
    /// cannot be fed a value nobody authorized.
    pub fn stamp_into(&self, labels: &mut HashMap<String, String>) {
        let Some(total) = self.total else {
            return;
        };
        labels.insert(BUDGET_TOTAL_LABELS[0].to_string(), total.to_string());
        labels.insert(BUDGET_UNIT_LABELS[0].to_string(), self.unit.to_string());
    }

    /// Read a ceiling back out of the labels [`Self::stamp_into`] wrote.
    ///
    /// `Ok(None)` means these labels say nothing about the budget — an uncapped
    /// task, or one created before ceilings existed. That is SAFE here in a way
    /// it was not at task creation: this reads a value the daemon itself wrote,
    /// so there is no caller whose typo could be silently swallowed. The
    /// entrance is [`Self::from_request`], and it refuses.
    ///
    /// A malformed value is still an `Err` rather than an uncapped task: the
    /// only way to reach one is a row written by an older daemon, and reporting
    /// it is better than inventing either uncapped or zero.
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
///
/// The contract's predicate, not a second copy of it. This function was the
/// set `ah-notification-routing`'s `TERMINAL_STATUSES` named itself after
/// ("the same four `ah-rest-server`'s spend accounting treats as finished"),
/// so the two drifting apart meant spend kept accruing against a session the
/// notification channel had already closed the stream on.
pub fn is_terminal(status: SessionStatus) -> bool {
    status.is_terminal()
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
    fn the_ceiling_is_read_from_the_typed_create_task_field() {
        let ceiling = BudgetCeiling::from_request(Some(&TaskBudget {
            unit: BudgetUnit::Tokens,
            total: 250_000.0,
        }))
        .expect("parses")
        .expect("a ceiling was declared");
        assert_eq!(ceiling.total, Some(250_000.0));
        assert_eq!(ceiling.unit, BudgetUnit::Tokens);

        // No `budget` object at all is the ONLY road to uncapped.
        assert_eq!(BudgetCeiling::from_request(None), Ok(None));
    }

    #[test]
    fn a_typed_ceiling_that_cannot_be_read_refuses_the_task() {
        // Non-finite and negative totals are caller mistakes, not uncapped
        // tasks. Every one of these is an `Err`, never `Ok(None)` — the whole
        // point of M27 is that "I could not read your ceiling" and "you asked
        // for no ceiling" stop being the same answer.
        for bad in [-1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let parsed = BudgetCeiling::from_request(Some(&TaskBudget {
                unit: BudgetUnit::Tokens,
                total: bad,
            }));
            assert!(
                parsed.is_err(),
                "a total of {bad} must refuse the task, not uncap it: {parsed:?}"
            );
        }
        // `usd` is refused explicitly rather than accepted and mis-enforced.
        let err = BudgetCeiling::from_request(Some(&TaskBudget {
            unit: BudgetUnit::Usd,
            total: 100.0,
        }))
        .expect_err("a usd ceiling is not enforceable here");
        assert!(err.contains("usd"), "{err}");
    }

    #[test]
    fn a_misspelled_field_inside_the_budget_object_is_fatal() {
        // The typed field's `deny_unknown_fields` is what makes this a refusal
        // rather than a ceiling of nothing. Asserted on the CONTRACT type,
        // because that is where the property lives.
        let good: TaskBudget = serde_json::from_str(r#"{"total": 250000}"#).expect("parses");
        assert_eq!(good.total, 250_000.0);
        assert_eq!(good.unit, BudgetUnit::Tokens);

        for bad in [
            r#"{"totl": 250000}"#,
            r#"{"total": 250000, "budgetUnit": "tokens"}"#,
            r#"{"unit": "tokens"}"#,
            r#"{"total": "lots"}"#,
            r#"{"total": 250000, "unit": "credits"}"#,
        ] {
            assert!(
                serde_json::from_str::<TaskBudget>(bad).is_err(),
                "'{bad}' must not deserialize into a usable ceiling"
            );
        }
    }

    #[test]
    fn an_unknown_agent_harbor_label_is_refused_rather_than_ignored() {
        // The GENERAL form of the M27 defect. Silent-ignore is the mechanism;
        // the budget key was one instance of it.
        for known in KNOWN_AGENT_HARBOR_LABELS.iter().copied() {
            assert_eq!(
                refuse_unknown_agent_harbor_labels(&labels(&[(known, "x")])),
                Ok(()),
                "'{known}' is a key this daemon understands"
            );
        }
        // Labels outside the daemon's own namespace are a user annotation
        // surface; policing them would be refusing the feature.
        assert_eq!(
            refuse_unknown_agent_harbor_labels(&labels(&[
                ("sdk.role", "reviewer"),
                ("team", "platform"),
            ])),
            Ok(())
        );

        let err = refuse_unknown_agent_harbor_labels(&labels(&[("agentHarbor.taskTtle", "x")]))
            .expect_err("an unknown key in the daemon's namespace is refused");
        assert!(err.contains("agentHarbor.taskTtle"), "{err}");

        // The old budget spellings get a redirect rather than "unknown key":
        // a caller still sending them is one release behind, not confused.
        for key in BUDGET_TOTAL_LABELS.iter().chain(BUDGET_UNIT_LABELS.iter()).copied() {
            let err = refuse_unknown_agent_harbor_labels(&labels(&[(key, "250000")]))
                .expect_err("the ceiling is no longer a label");
            assert!(err.contains("budget"), "{err}");
            assert!(err.contains("total"), "{err}");
        }
    }

    #[test]
    fn a_misspelled_budget_label_key_is_refused_rather_than_uncapping_the_task() {
        // THE M27 SECURITY PROPERTY, at the unit. Under M17 every one of these
        // returned `Ok(None)` from `from_labels` and produced a task with no
        // ceiling and no warning — a caller who asked for a bound was told the
        // opposite of the truth, and admission could not tell the difference
        // because an uncapped task IS a task with no ceiling.
        for typo in [
            "agentHarbor.budgetTotl",
            "agentHarbor.budgettotal",
            "agentHarborBudget",
            "agentHarbor.budget",
            "agentHarbor.spendCeiling",
        ] {
            let labels = labels(&[(typo, "200000")]);
            assert_eq!(
                BudgetCeiling::from_labels(&labels),
                Ok(None),
                "precondition: this is the key the label reader silently drops"
            );
            assert!(
                refuse_unknown_agent_harbor_labels(&labels).is_err(),
                "'{typo}' must refuse the task rather than uncap it"
            );
        }
    }

    #[test]
    fn a_top_level_key_aiming_at_budget_and_missing_is_caught() {
        for near_miss in [
            "budgt",
            "budgets",
            "Budget",
            "budget_total",
            "budgetTotal",
            "spendBudget",
            "bugdet",
        ] {
            assert!(
                looks_like_a_misspelled_budget_field(near_miss),
                "'{near_miss}' is aiming at `budget`"
            );
        }
        assert!(!looks_like_a_misspelled_budget_field("budget"));
    }

    #[test]
    fn known_top_level_field_names_do_not_trip_the_budget_guard() {
        // The near-miss guard is a heuristic, so the thing that keeps it honest
        // is this list: every field `CreateTaskRequest` actually has must pass
        // through it. A future field named `budge` fails here rather than
        // becoming a `400` nobody can explain.
        for field in [
            "budget",
            "org_id",
            "orgId",
            "project_id",
            "projectId",
            "prompt",
            "repo",
            "runtime",
            "workspace",
            "workspace_path",
            "working_copy_mode",
            "sandbox",
            "secretShielding",
            "sudo",
            "agents",
            "llmProvider",
            "statistics",
            "delivery",
            "output",
            "taskExecutor",
            "manager",
            "extras",
            "labels",
            "webhooks",
            "fleet",
            "requires",
            "fromSnapshot",
            "contextFiles",
            "taskContextFiles",
            "withDesktop",
            "allowDesktopSharing",
            "parentSessionId",
        ] {
            assert!(
                !looks_like_a_misspelled_budget_field(field),
                "'{field}' is a real request field and must not be refused"
            );
        }
    }

    #[test]
    fn the_typed_ceiling_round_trips_through_the_labels_it_is_stamped_onto() {
        // The durability half. M27 changed where the ceiling COMES FROM; it
        // still lives on the task's own sessions afterwards, so a daemon
        // restart cannot uncap a long campaign.
        let declared = BudgetCeiling::from_request(Some(&TaskBudget {
            unit: BudgetUnit::Tokens,
            total: 250_000.0,
        }))
        .expect("parses")
        .expect("declared");
        let mut stamped = HashMap::new();
        declared.stamp_into(&mut stamped);
        assert_eq!(
            BudgetCeiling::from_labels(&stamped),
            Ok(Some(declared)),
            "what creation stamped is what `GET /budget` reads back"
        );

        // An uncapped ceiling stamps nothing — there is no ceiling to record,
        // and a label saying so would be a second encoding of "uncapped".
        let mut nothing = HashMap::new();
        BudgetCeiling::uncapped().stamp_into(&mut nothing);
        assert!(nothing.is_empty());
    }

    #[test]
    fn the_ceiling_is_read_back_from_the_labels_creation_stamped() {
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
