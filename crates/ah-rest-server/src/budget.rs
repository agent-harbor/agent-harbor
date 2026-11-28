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

use crate::error::ServerResult;
use crate::state::AppState;
use ah_config_types::spend::SpendPolicyConfig;
use ah_org_context::spend_policy::SpendPins;
use ah_org_context::spend_policy::{
    EffectiveSpendPolicy, SpendLayer, SpendLayerPolicy, resolve_spend_policy,
};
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
/// something else. A `usd` ceiling is enforced from the versioned price table
/// (EP14): spend is each request's cost at that table's rates, never a blended
/// rate, and work on a model the table does not price is refused admission
/// (see [`role_estimate`] and [`session_spend`]).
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
            Some("usd") => BudgetUnit::Usd,
            Some(other) => {
                return Err(format!(
                    "unknown budget unit '{other}'; the spend ceiling is declared in `tokens` or `usd`"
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
    /// Sessions whose spend could not be priced under a `usd` ceiling (EP14).
    /// Their cost is not in `spent`; while any exist the task admits nothing,
    /// because spend that cannot be priced cannot be bounded.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub unpriced_sessions: usize,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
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
        if self.unpriced_sessions > 0 {
            return false;
        }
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
            scope: None,
            window: None,
            limit: None,
            spent: None,
            remaining: self.remaining.unwrap_or_default(),
            reserved: self.reserved,
            available: self.available().unwrap_or_default(),
            required,
            detail: if self.unpriced_sessions > 0 {
                format!(
                    "{what} cannot be admitted: {count} session(s) of this task spent on a model \
                     the price table does not price, so the task's usd spend cannot be bounded",
                    count = self.unpriced_sessions,
                )
            } else {
                format!(
                    "{what} needs {required} {unit} and this task has {available} {unit} \
                     available ({remaining} remaining, {reserved} reserved for work already \
                     admitted). The ceiling is set at task creation; ask the user to raise it via \
                     feedback.ask",
                    unit = self.unit,
                    available = self.available().unwrap_or_default(),
                    remaining = self.remaining.unwrap_or_default(),
                    reserved = self.reserved,
                )
            },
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
    /// The hierarchical scope that tripped (`role:<id>`, `department:<id>`,
    /// `campaign`, `org`), when the refusal comes from a spend cap rather than
    /// the task's own ceiling (`specs/Spend-Circuit-Breakers.md` §"Boundary 2").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// The window of the tripped cap (`daily`, `weekly`, `monthly`, `per_campaign`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    /// The tripped cap, in the unit of `unit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<f64>,
    /// The committed spend of the tripped cap, in the unit of `unit`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spent: Option<f64>,
}

impl BudgetRefusal {
    /// The refusal as the typed error of the graph and operation contract
    /// (`budget_exhausted`, with the shortfall in the refusal's unit).
    pub fn contract_error(&self) -> ah_rest_api_contract::workflow::ContractError {
        ah_rest_api_contract::workflow::ContractError::new(
            ah_rest_api_contract::workflow::ContractErrorCode::BudgetExhausted,
            self.detail.clone(),
        )
        .with_budget(ah_rest_api_contract::workflow::BudgetShortfall {
            unit: self.unit.to_string(),
            remaining: Some(self.remaining),
            reserved: self.reserved,
            available: Some(self.available),
            required: self.required,
        })
    }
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
    /// What it has already spent, read off its event log, in the ceiling's unit.
    pub actual: f64,
    /// What it is expected to spend in all, in the ceiling's unit: the role
    /// estimate, priced at its model's rates under a `usd` ceiling (see
    /// [`role_estimate`]). Held as a reservation while the session runs.
    pub estimate: f64,
    /// Spend that could not be priced: under a `usd` ceiling, usage on a model
    /// the price table does not price. Such spend is unbounded, so a task
    /// carrying any admits nothing more (see [`BudgetSnapshot::admits`]).
    pub unpriced: bool,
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
        // An operation's execution session runs a script or a registered
        // command, never a model: it reserves nothing and is charged only what
        // its own event log measures (nothing).
        "script" | "workflow" => 0.0,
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

/// The share of a role's token estimate reserved at the OUTPUT rate under a
/// `usd` ceiling; the rest is reserved at the base (uncached) input rate.
///
/// A reservation is an estimate, and like [`role_estimate_tokens`] it errs
/// generous: it assumes no cache reads at all (agents re-send their context
/// every turn, so most real input is a cheap cache read) and an output share
/// above what coding agents typically produce. Settlement on completion
/// replaces it with the session's priced actual spend.
pub const USD_ESTIMATE_OUTPUT_SHARE: f64 = 0.1;

/// The price table `usd` ceilings are enforced from: the versioned table built
/// into this binary (`crates/ah-llm-cost/data/price-table.toml`).
pub fn price_table() -> Result<&'static ah_llm_cost::PriceTable, String> {
    static TABLE: std::sync::OnceLock<Result<ah_llm_cost::PriceTable, String>> =
        std::sync::OnceLock::new();
    TABLE
        .get_or_init(|| ah_llm_cost::PriceTable::builtin().map_err(|error| error.to_string()))
        .as_ref()
        .map_err(|error| format!("the built-in price table is unusable: {error}"))
}

/// The refusal for work on a model the price table does not price.
pub fn unpriced_model_refusal(model: &str, what: &str) -> String {
    let version = price_table().map(|table| table.version.clone()).unwrap_or_default();
    format!(
        "{what} runs model '{model}', which the price table (version {version}) does not price, \
         so under a usd ceiling its spend could not be bounded. Name a priced model (a full model \
         id such as 'claude-opus-5-5' or 'gpt-5.5'; agent aliases like 'sonnet' are not priced \
         because what they resolve to depends on the agent's version), or declare the ceiling \
         in tokens"
    )
}

/// What a session of `role` on `model` is expected to spend, in `unit`.
///
/// `Err` (with the refusal text) when the ceiling is in `usd` and the table
/// does not price `model`: work whose cost cannot be bounded is not admitted
/// under a dollar ceiling.
///
/// A role that reserves no tokens (an operation's execution session, which
/// runs no model) reserves nothing in either unit without consulting the price
/// table: zero tokens cost zero at any rate, and the placeholder agent such a
/// session records names a model it never runs, so pricing it would refuse —
/// or mark unpriced — work that spends nothing.
pub fn role_estimate(unit: BudgetUnit, role: &str, model: &str) -> Result<f64, String> {
    let tokens = role_estimate_tokens(role);
    if tokens == 0.0 {
        return Ok(0.0);
    }
    match unit {
        BudgetUnit::Tokens => Ok(tokens),
        BudgetUnit::Usd => {
            let table = price_table()?;
            let today = chrono::Utc::now().date_naive();
            let output = tokens * USD_ESTIMATE_OUTPUT_SHARE;
            let input = tokens - output;
            let rates = table
                .rates(model, input as u64, Some(today))
                .ok_or_else(|| unpriced_model_refusal(model, &format!("a '{role}' session")))?;
            Ok((input * rates.input + output * rates.output) / 1_000_000.0)
        }
    }
}

/// A session's spend read off its event log, in `unit`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SessionSpendReading {
    pub actual: f64,
    /// Some of the usage could not be priced (see [`SessionSpend::unpriced`]).
    pub unpriced: bool,
}

/// A session's spend in the ceiling's unit.
///
/// Tokens: [`session_tokens`]. Usd: each `LlmRequest` is priced at its own
/// model's rates, cache reads and writes by tier included. A request whose
/// capture names no model, and a `turn_complete` (which never names one), are
/// priced at the session's model. A request on a model the table does not
/// price is NOT re-priced at the session's model — that would be a rate
/// invented for it — so it marks the reading `unpriced`, as does any usage
/// that no row prices, rather than being dropped or guessed.
pub fn session_spend(
    unit: BudgetUnit,
    events: &[SessionEvent],
    session_model: &str,
) -> SessionSpendReading {
    if unit == BudgetUnit::Tokens {
        return SessionSpendReading {
            actual: session_tokens(events) as f64,
            unpriced: false,
        };
    }
    let Ok(table) = price_table() else {
        return SessionSpendReading {
            actual: 0.0,
            unpriced: true,
        };
    };
    let mut actual = 0.0;
    let mut unpriced = false;
    for event in events {
        let (model, tokens, day) = match event {
            SessionEvent::LlmRequest(request) => {
                let Some(usage) = request.usage.as_ref() else {
                    continue;
                };
                let tokens = ah_llm_cost::UsageBreakdown::from_usage(
                    &ah_domain_types::TokenUsage::from(usage.as_ref()),
                );
                let captured = String::from_utf8_lossy(&request.model).trim().to_string();
                let day = chrono::DateTime::from_timestamp(request.timestamp as i64, 0)
                    .map(|at| at.date_naive());
                let model = if captured.is_empty() {
                    session_model.to_string()
                } else {
                    captured
                };
                (model, tokens, day)
            }
            SessionEvent::TurnComplete(turn) => (
                session_model.to_string(),
                ah_llm_cost::UsageBreakdown {
                    uncached_input: turn.input_tokens,
                    output: turn.output_tokens,
                    ..Default::default()
                },
                None,
            ),
            _ => continue,
        };
        if tokens == ah_llm_cost::UsageBreakdown::default() {
            continue;
        }
        match table.cost(&model, &tokens, day) {
            Some((_, cost)) => actual += cost.total(),
            None => unpriced = true,
        }
    }
    SessionSpendReading { actual, unpriced }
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
    let mut unpriced_sessions = 0;

    for session in sessions {
        if session.unpriced {
            unpriced_sessions += 1;
        }
        if session.role == ASK_ROLE {
            asks += session.actual;
        } else {
            session_spend += session.actual;
        }
        if !session.terminal {
            reserved += (session.estimate - session.actual).max(0.0);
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
        unpriced_sessions,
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
    #[serial_test::parallel(env)]
    fn a_task_with_no_budget_label_is_uncapped() {
        assert_eq!(BudgetCeiling::from_labels(&labels(&[])), Ok(None));
        // Uncapped admits anything, including work larger than any total.
        let snapshot = snapshot(&BudgetCeiling::uncapped(), &[]);
        assert_eq!(snapshot.total, None);
        assert_eq!(snapshot.remaining, None);
        assert!(snapshot.admits(f64::MAX));
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
        // EP14: a `usd` ceiling is enforced from the price table, so it is a
        // ceiling like any other — and a non-finite one is refused the same way.
        let usd = BudgetCeiling::from_request(Some(&TaskBudget {
            unit: BudgetUnit::Usd,
            total: 100.0,
        }))
        .expect("a usd ceiling parses")
        .expect("declared");
        assert_eq!(usd.unit, BudgetUnit::Usd);
        assert!(
            BudgetCeiling::from_request(Some(&TaskBudget {
                unit: BudgetUnit::Usd,
                total: f64::NAN,
            }))
            .is_err()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
            "extensions",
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
        // EP14: a stamped `usd` ceiling reads back as one.
        let usd = BudgetCeiling::from_labels(&labels(&[
            ("agentHarbor.budgetTotal", "100"),
            ("agentHarbor.budgetUnit", "usd"),
        ]))
        .expect("a usd ceiling reads back")
        .expect("declared");
        assert_eq!(usd.unit, BudgetUnit::Usd);
        assert_eq!(usd.total, Some(100.0));
        assert!(
            BudgetCeiling::from_labels(&labels(&[
                ("agentHarbor.budgetTotal", "100"),
                ("agentHarbor.budgetUnit", "credits"),
            ]))
            .is_err()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn reserved_holds_a_per_role_estimate_and_settles_to_actual() {
        let ceiling = BudgetCeiling {
            unit: BudgetUnit::Tokens,
            total: Some(500_000.0),
        };
        let running = SessionSpend {
            role: "implementation".to_string(),
            terminal: false,
            actual: 0.0,
            estimate: role_estimate_tokens("implementation"),
            unpriced: false,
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
                estimate: role_estimate_tokens("implementation"),
                unpriced: false,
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
    #[serial_test::parallel(env)]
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
                estimate: role_estimate_tokens("reviewer"),
                unpriced: false,
            }],
        );
        assert_eq!(over.reserved, 0.0, "the estimate is spent; nothing is held");
        assert_eq!(over.spent, role_estimate_tokens("reviewer") * 2.0);
    }

    #[test]
    #[serial_test::parallel(env)]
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
                estimate: role_estimate_tokens("reviewer"),
                unpriced: false,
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
    #[serial_test::parallel(env)]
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
                    estimate: role_estimate_tokens(ASK_ROLE),
                    unpriced: false,
                },
                SessionSpend {
                    role: "reviewer".to_string(),
                    terminal: true,
                    actual: 7_000.0,
                    estimate: role_estimate_tokens("reviewer"),
                    unpriced: false,
                },
            ],
        );
        assert_eq!(snapshot.breakdown.asks, 50_000.0);
        assert_eq!(snapshot.breakdown.sessions, 7_000.0);
        assert_eq!(snapshot.spent, 57_000.0);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_usd_reservation_is_priced_at_the_sessions_model_and_an_unpriced_one_refused() {
        // 40k reviewer tokens: 36k at Opus 5.5's $4 input, 4k at its $20 output.
        let estimate =
            role_estimate(BudgetUnit::Usd, "reviewer", "claude-opus-5-5").expect("priced");
        assert!((estimate - (36_000.0 * 4.0 + 4_000.0 * 20.0) / 1_000_000.0).abs() < 1e-12);
        // Tokens are untouched by the price table.
        assert_eq!(
            role_estimate(BudgetUnit::Tokens, "reviewer", "sonnet"),
            Ok(40_000.0)
        );
        // An agent alias is not a priced model.
        let refusal = role_estimate(BudgetUnit::Usd, "reviewer", "sonnet").expect_err("unpriced");
        assert!(refusal.contains("'sonnet'"), "{refusal}");
        assert!(refusal.contains("price table"), "{refusal}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_execution_role_reserves_nothing_in_either_unit_on_any_model() {
        // An operation's execution session records a placeholder agent whose
        // model it never runs. Under a usd ceiling that model may be unpriced;
        // the zero reservation must not consult the table, or a running script
        // would refuse admission (and mark the task's spend unpriced) for a
        // model nothing runs.
        for role in ["script", "workflow"] {
            for unit in [BudgetUnit::Tokens, BudgetUnit::Usd] {
                assert_eq!(
                    role_estimate(unit, role, "sonnet"),
                    Ok(0.0),
                    "{role} {unit:?}"
                );
            }
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn usd_spend_prices_each_request_by_tier_and_flags_what_it_cannot_price() {
        let request = |model: &str, usage: ah_rest_api_contract::TokenUsage| {
            SessionEvent::LlmRequest(ah_rest_api_contract::SessionLlmRequestEvent {
                model: model.as_bytes().to_vec(),
                message_count: 1,
                response_summary: Vec::new(),
                has_tool_calls: false,
                usage: Some(usage.into()),
                serving_credential_account: None,
                is_session_tied: true,
                timestamp: 1_800_000_000,
                capture: None,
            })
        };
        let anthropic = ah_rest_api_contract::TokenUsage {
            input_tokens: Some(1_000),
            output_tokens: Some(100),
            cache_read_input_tokens: Some(10_000),
            cache_creation_input_tokens: Some(3_000),
            cache_creation_ephemeral_5m_input_tokens: Some(1_000),
            cache_creation_ephemeral_1h_input_tokens: Some(2_000),
            ..Default::default()
        };
        let reading = session_spend(
            BudgetUnit::Usd,
            &[request("claude-opus-5-5", anthropic.clone())],
            "claude-opus-5-5",
        );
        // 1000 x $4 + 10000 x $0.20 + 1000 x $5 + 2000 x $8 + 100 x $20, per million.
        let expected = (4_000.0 + 2_000.0 + 5_000.0 + 16_000.0 + 2_000.0) / 1_000_000.0;
        assert!((reading.actual - expected).abs() < 1e-12, "{reading:?}");
        assert!(!reading.unpriced);

        // A capture that names no model is priced at the session's model.
        let fallback = session_spend(
            BudgetUnit::Usd,
            &[request("", anthropic.clone())],
            "claude-opus-5-5",
        );
        assert!((fallback.actual - expected).abs() < 1e-12);
        assert!(!fallback.unpriced);
        // A captured model the table does not price is NOT re-priced at the
        // session's model: the reading says so instead of guessing.
        let unpriced = session_spend(
            BudgetUnit::Usd,
            &[request("unknown-model", anthropic.clone())],
            "claude-opus-5-5",
        );
        assert!(unpriced.unpriced, "{unpriced:?}");
        assert_eq!(unpriced.actual, 0.0);
        let unpriced = session_spend(BudgetUnit::Usd, &[request("", anthropic)], "sonnet");
        assert!(unpriced.unpriced);

        let snapshot = snapshot(
            &BudgetCeiling {
                unit: BudgetUnit::Usd,
                total: Some(100.0),
            },
            &[SessionSpend {
                role: "reviewer".to_string(),
                terminal: true,
                actual: 0.0,
                estimate: 0.0,
                unpriced: true,
            }],
        );
        assert!(
            !snapshot.admits(0.0),
            "spend that cannot be priced cannot be bounded, so nothing more is admitted"
        );
    }
}

// ---------------------------------------------------------------------------
// Hierarchical spend policy: `GET` / `PUT /api/v1/spend/policies`
// ---------------------------------------------------------------------------
//
// The authored `[spend]` sections are merged by `ah_org_context::spend_policy`,
// which enforces the monotonic rule: a pinned ancestor ceiling bounds every
// less-trusted layer. The routes project that result with the pinning layer per
// key. `ah config --explain spend` reads the same file layers through
// [`spend_file_layers`], so the CLI and the REST view cannot disagree.
//
// The org and team database layers hold a `spend` named fragment, written by
// [`put_spend_policies`] through the existing fragment store. Each subsystem owns
// its own fragment (`specs/Configuration.md` §"Named fragments"), so the document
// is `{ "spend": { ... } }` and never touches `org` or `extensions`.

use ah_config_types::org::OrgRole;
use ah_local_db::{ConfigFragmentsStore, FragmentScope, NewConfigFragment, TeamContext};

/// The fragment name the spend subsystem owns in a database layer.
pub const SPEND_FRAGMENT_NAME: &str = "spend";

/// Refuse a layer document whose spend sections hold an unknown or misspelled
/// key: `[spend]` (and so `[spend.departments.*]`, whose typed children reject
/// unknown keys too) and `[[org.roles]]` budgets.
///
/// The error names the offending key. A layer that fails here is refused whole,
/// never read as "no policy", because a silently dropped cap is an uncapped task.
pub fn refuse_misspelled_spend_sections(document: &serde_json::Value) -> Result<(), String> {
    if let Some(spend) = document.get("spend") {
        serde_json::from_value::<SpendPolicyConfig>(spend.clone())
            .map_err(|error| format!("[spend]: {error}"))?;
    }
    if let Some(roles) = document.pointer("/org/roles").and_then(|v| v.as_array()) {
        for role in roles {
            // `OrgRole` is the typed `[[org.roles]]` entry, and its `budget` is a
            // `RoleBudgetConfig`, so an unknown budget key is reported here by name.
            serde_json::from_value::<OrgRole>(role.clone())
                .map_err(|error| format!("[org.roles.*.budget]: {error}"))?;
        }
    }
    Ok(())
}

/// Normalise one layer document into [`SpendLayerPolicy`]: its `[spend]` section
/// and the spend keys its top-level `enforced` list pins.
///
/// `Ok(None)` when the layer has no `[spend]` section. A section that does not
/// deserialize (an unknown or misspelled key) or fails value validation is an
/// `Err`: the layer is refused, never read as "no policy".
pub fn spend_layer_from_document(
    layer: SpendLayer,
    document: &serde_json::Value,
) -> Result<Option<SpendLayerPolicy>, String> {
    let Some(section) = document.get("spend") else {
        return Ok(None);
    };
    let pins = SpendPins::from_enforced(
        document
            .get("enforced")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str),
    );
    let policy: SpendPolicyConfig = serde_json::from_value(section.clone())
        .map_err(|error| format!("{}: {error}", layer.label()))?;
    let ceilings = policy.ceilings().map_err(|error| format!("{}: {error}", layer.label()))?;
    Ok(Some(SpendLayerPolicy {
        layer,
        ceilings,
        pins,
    }))
}

/// Read the `[spend]` section of each file layer that exists.
///
/// Returns the normalised layers and one note per layer, naming what was read,
/// absent, or refused. A layer that fails to load is reported, not skipped, so a
/// broken file never looks like "no policy here". The database org and team
/// layers and the repo-user layer are not part of this function.
pub fn spend_file_layers(
    paths: &config_core::paths::Paths,
) -> (Vec<SpendLayerPolicy>, Vec<String>) {
    let (documents, mut notes) = spend_file_documents(paths);
    let mut layers = Vec::new();
    for (layer, document) in documents {
        match spend_layer_from_document(layer, &document) {
            Ok(Some(policy)) => layers.push(policy),
            Ok(None) => {}
            Err(error) => notes.push(format!("{}: NOT READ ({error})", layer.label())),
        }
    }
    (layers, notes)
}

/// The raw document of every file layer that exists and parses, with the
/// layer it belongs to, and one note per layer read. The dispatch gate reads
/// `[spend]` and `[[org.roles]]` out of these documents
/// ([`crate::spend_dispatch`]).
pub fn spend_file_documents(
    paths: &config_core::paths::Paths,
) -> (Vec<(SpendLayer, serde_json::Value)>, Vec<String>) {
    use config_core::Scope;

    let candidates = [
        (
            Scope::System,
            Some(paths.system.as_path()),
            SpendLayer::System,
        ),
        (Scope::User, Some(paths.user.as_path()), SpendLayer::User),
        (Scope::Repo, paths.repo.as_deref(), SpendLayer::Repo),
        (
            Scope::CliConfig,
            paths.cli_config.as_deref(),
            SpendLayer::Cli,
        ),
    ];
    let mut documents = Vec::new();
    let mut notes = Vec::new();
    for (scope, path, layer) in candidates {
        let Some(path) = path.filter(|p| p.exists()) else {
            continue;
        };
        match config_core::loader::read_layer(path, scope) {
            Ok(loaded) => {
                notes.push(format!("{}: {}", layer.label(), path.display()));
                documents.push((layer, loaded.json));
            }
            Err(error) => notes.push(format!("{}: NOT READ ({error:?})", layer.label())),
        }
    }
    notes.push(
        "org-db, team-db: not read by the file-layer walk (the REST route adds them)".to_string(),
    );
    notes.push("repo-user: not read by this command".to_string());
    (documents, notes)
}

/// The body of `GET` and `PUT /api/v1/spend/policies`: the effective ceilings and
/// the layer that set and pinned each one, plus the layers that were read.
#[derive(Debug, Serialize)]
pub struct SpendPolicyResponse {
    /// The merged policy, with `set_by` and `pinned_by` for each key.
    pub effective: EffectiveSpendPolicy,
    /// One note per layer: read, absent, refused, or not read by this route.
    pub layers: Vec<String>,
}

/// Query for `GET /api/v1/spend/policies`. `team` selects the team database layer
/// to merge over the org layer; omitted, only the org layer is read.
#[derive(Debug, Default, Deserialize)]
pub struct SpendPolicyQuery {
    /// The team slug whose database layer to include.
    pub team: Option<String>,
}

/// Which database layer a `PUT` writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SpendPolicyScope {
    /// The organization layer (pin-trust: binds every team and file layer below it).
    Org,
    /// One team's layer (binds to the org layer's pins).
    Team,
}

/// The body of `PUT /api/v1/spend/policies`. Unknown keys are rejected by the
/// typed extractor before the handler runs, so a misspelled cap is a `422`, not
/// an uncapped policy.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpendPolicyWriteRequest {
    /// Which database layer to write.
    pub scope: SpendPolicyScope,
    /// The team slug. Required when `scope` is `team`, refused otherwise.
    #[serde(default)]
    pub team_key: Option<String>,
    /// The policy to store, as the `[spend]` section itself.
    pub policy: SpendPolicyConfig,
    /// The layer's pins: dotted paths such as `spend` or `spend.monthly_usd`.
    /// Replaces the fragment's pins. A pin is a declared key, not a value.
    #[serde(default)]
    pub enforced: Vec<String>,
}

/// Build the effective spend policy for one organization from the file layers
/// and the database org (and, when named, team) layers.
async fn load_spend_policy(
    state: &AppState,
    org_id: &str,
    team_key: Option<&str>,
) -> ServerResult<SpendPolicyResponse> {
    let paths = config_core::paths::discover_paths(None);
    let (mut layers, mut layer_notes) = spend_file_layers(&paths);

    let selectors = crate::config::DbLayerSelectors {
        org_id,
        team_key,
        workspace_key: None,
        repo_key: None,
    };
    let injected = crate::config::assemble_db_injected_layers(&state.db, &selectors).await?;
    for db_layer in injected {
        let layer = match db_layer.scope {
            config_core::Scope::DbOrg => SpendLayer::OrgDb,
            config_core::Scope::DbTeam => SpendLayer::TeamDb,
            _ => continue,
        };
        match spend_layer_from_document(layer, &db_layer.json) {
            Ok(Some(policy)) => {
                layer_notes.push(format!("{}: database", layer.label()));
                layers.push(policy);
            }
            Ok(None) => {}
            Err(error) => layer_notes.push(format!("{}: NOT READ ({error})", layer.label())),
        }
    }

    Ok(SpendPolicyResponse {
        effective: resolve_spend_policy(&layers),
        layers: layer_notes,
    })
}

/// Refuse a spend-policy write from anyone who is not an administrator. Uses the
/// same gate as the config reload route, so the two cannot disagree on who may
/// change configuration.
pub fn require_spend_admin(
    principal: &crate::middleware::tenant::AuthenticatedTenantPrincipal,
) -> crate::error::ServerResult<()> {
    if crate::handlers::config_reload::principal_is_admin(principal) {
        Ok(())
    } else {
        Err(crate::error::ServerError::Forbidden(
            "spend policy changes require an administrator".to_string(),
        ))
    }
}

/// `GET /api/v1/spend/policies`: the caller's organization's effective spend policy.
pub async fn get_spend_policies(
    axum::Extension(tenant_ctx): axum::Extension<ah_local_db::TenantContext>,
    axum::extract::State(state): axum::extract::State<crate::state::AppState>,
    axum::extract::Query(query): axum::extract::Query<SpendPolicyQuery>,
) -> crate::error::ServerResult<axum::Json<SpendPolicyResponse>> {
    let org_id = tenant_ctx.org_id().as_str().to_string();
    Ok(axum::Json(
        load_spend_policy(&state, &org_id, query.team.as_deref()).await?,
    ))
}

/// Remove `null` members recursively. `Option` fields that are unset serialize as
/// `null`, and a stored fragment should carry only the keys the author set.
fn strip_nulls(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(map) => {
            map.retain(|_, v| !v.is_null());
            map.values_mut().for_each(strip_nulls);
        }
        serde_json::Value::Array(items) => items.iter_mut().for_each(strip_nulls),
        _ => {}
    }
}

/// `PUT /api/v1/spend/policies`: store an org or team spend policy in its
/// database layer's `spend` fragment.
///
/// Administrators only. The policy is validated first. A team write is then
/// checked against the org layer's pins: a team value that the org layer pins
/// tighter is refused with `409`, and the org pin is not widened. The request's
/// `enforced` list replaces the fragment's pins, so a PUT without one clears them. An org write is not
/// pin-checked, because no database layer sits above the org layer.
pub async fn put_spend_policies(
    axum::Extension(tenant_ctx): axum::Extension<ah_local_db::TenantContext>,
    axum::Extension(principal): axum::Extension<
        crate::middleware::tenant::AuthenticatedTenantPrincipal,
    >,
    axum::extract::State(state): axum::extract::State<crate::state::AppState>,
    axum::Json(body): axum::Json<SpendPolicyWriteRequest>,
) -> crate::error::ServerResult<axum::Json<SpendPolicyResponse>> {
    require_spend_admin(&principal)?;
    body.policy
        .ceilings()
        .map_err(|error| crate::error::ServerError::UnprocessableEntity(error.to_string()))?;

    let org_id = tenant_ctx.org_id().as_str().to_string();
    let (fragment_scope, scope_key) = match (body.scope, body.team_key.as_deref()) {
        (SpendPolicyScope::Org, None) => (FragmentScope::Org, String::new()),
        (SpendPolicyScope::Org, Some(_)) => {
            return Err(crate::error::ServerError::UnprocessableEntity(
                "team_key is only valid when scope is \"team\"".to_string(),
            ));
        }
        (SpendPolicyScope::Team, Some(team)) if !team.trim().is_empty() => {
            (FragmentScope::Team, team.to_string())
        }
        (SpendPolicyScope::Team, _) => {
            return Err(crate::error::ServerError::UnprocessableEntity(
                "team_key is required when scope is \"team\"".to_string(),
            ));
        }
    };

    if fragment_scope == FragmentScope::Team {
        // Pin rule: the org layer bounds the team layer. Resolve the org pin and
        // the candidate team value together; a team value the org pins tighter
        // is a diagnostic for the team layer, and the write is refused.
        let org_only = assemble_org_only_spend(&state, &org_id).await?;
        let candidate = SpendLayerPolicy {
            layer: SpendLayer::TeamDb,
            ceilings: body.policy.ceilings().map_err(|error| {
                crate::error::ServerError::UnprocessableEntity(error.to_string())
            })?,
            pins: SpendPins::from_enforced(body.enforced.iter().map(String::as_str)),
        };
        let mut layers = org_only;
        layers.push(candidate);
        let refused: Vec<String> = resolve_spend_policy(&layers)
            .diagnostics
            .into_iter()
            .filter(|d| d.layer == SpendLayer::TeamDb)
            .map(|d| {
                format!(
                    "{} requested {} but the {} layer pins {}",
                    d.field,
                    d.requested,
                    d.pinned_by.label(),
                    d.kept
                )
            })
            .collect();
        if !refused.is_empty() {
            return Err(crate::error::ServerError::Conflict(format!(
                "team spend policy is refused by the org pin: {}",
                refused.join("; ")
            )));
        }
    }

    let store = ConfigFragmentsStore::for_database(&state.db);
    // The layer's pins come from the request. They are declared keys, so they are
    // stored as the fragment's `enforced` list and are not inferred from values.
    let enforced = body.enforced.clone();

    let mut section = serde_json::to_value(&body.policy)
        .map_err(|error| crate::error::ServerError::Internal(error.to_string()))?;
    strip_nulls(&mut section);
    let document = serde_json::json!({ "spend": section });

    store
        .upsert_fragment(
            &org_id,
            &NewConfigFragment {
                scope: fragment_scope,
                scope_key: scope_key.clone(),
                fragment_name: SPEND_FRAGMENT_NAME.to_string(),
                document,
                enforced,
                updated_by: principal.user_id.clone(),
            },
        )
        .await?;

    let team = (fragment_scope == FragmentScope::Team).then_some(scope_key.as_str());
    Ok(axum::Json(load_spend_policy(&state, &org_id, team).await?))
}

/// The org layer's spend ceilings as stored, so a team write can be checked
/// against the org pin. Empty when the org has no spend fragment.
async fn assemble_org_only_spend(
    state: &AppState,
    org_id: &str,
) -> ServerResult<Vec<SpendLayerPolicy>> {
    let selectors = crate::config::DbLayerSelectors {
        org_id,
        team_key: None,
        workspace_key: None,
        repo_key: None,
    };
    let injected = crate::config::assemble_db_injected_layers(&state.db, &selectors).await?;
    let mut layers = Vec::new();
    for db_layer in injected {
        if db_layer.scope != config_core::Scope::DbOrg {
            continue;
        }
        if let Some(policy) = spend_layer_from_document(SpendLayer::OrgDb, &db_layer.json)
            .map_err(crate::error::ServerError::Internal)?
        {
            layers.push(policy);
        }
    }
    Ok(layers)
}

/// The task-creation spend gate: refuse the task if any configuration layer that
/// feeds the spend policy holds an unknown or misspelled key.
///
/// Config load already refuses such a layer, but a fragment can reach the
/// database from a path that does not validate it, and a task must not be
/// created under a policy the server cannot fully read. Checks every database
/// layer for the caller (org, and the active team when there is one) and every
/// file layer present on this host (system, user, `--config`). The repo layer
/// is not checked here, because the task's repository is not known until
/// admission.
pub async fn refuse_misspelled_spend_policy(
    state: &AppState,
    tenant_ctx: &ah_local_db::TenantContext,
    team_ctx: &TeamContext,
) -> ServerResult<()> {
    let org_id = tenant_ctx.org_id().as_str().to_string();
    let team_key = team_ctx.team().map(|team| team.as_str().to_string());
    let selectors = crate::config::DbLayerSelectors {
        org_id: &org_id,
        team_key: team_key.as_deref(),
        workspace_key: None,
        repo_key: None,
    };
    let refuse = |msg: String| {
        crate::error::ServerError::BadRequest(format!(
            "spend policy configuration refused at task creation: {msg}"
        ))
    };
    let injected = crate::config::assemble_db_injected_layers(&state.db, &selectors).await?;
    for db_layer in injected {
        refuse_misspelled_spend_sections(&db_layer.json).map_err(refuse)?;
    }
    let paths = config_core::paths::discover_paths(None);
    let file_layers = [
        (config_core::Scope::System, Some(paths.system.as_path())),
        (config_core::Scope::User, Some(paths.user.as_path())),
        (config_core::Scope::CliConfig, paths.cli_config.as_deref()),
    ];
    for (scope, path) in file_layers {
        let Some(path) = path.filter(|p| p.exists()) else {
            continue;
        };
        match config_core::loader::read_layer(path, scope) {
            Ok(layer) => refuse_misspelled_spend_sections(&layer.json).map_err(refuse)?,
            Err(error) => return Err(refuse(format!("{}: {error:?}", path.display()))),
        }
    }
    Ok(())
}

#[cfg(test)]
mod spend_policy_gate_tests {
    use super::*;
    use crate::middleware::tenant::AuthenticatedTenantPrincipal;

    fn principal(role: Option<&str>) -> AuthenticatedTenantPrincipal {
        AuthenticatedTenantPrincipal {
            user_id: Some("user-under-test".to_string()),
            role: role.map(str::to_string),
        }
    }

    /// The PUT gate refuses a principal with no role and admits an owner. Both
    /// outcomes are asserted on the real function, so a gate that always
    /// admits, or always refuses, fails here.
    #[test]
    fn only_an_administrator_may_write_a_spend_policy() {
        match require_spend_admin(&principal(None)) {
            Err(crate::error::ServerError::Forbidden(message)) => {
                assert_eq!(message, "spend policy changes require an administrator");
            }
            other => panic!("a roleless principal must be forbidden, got {other:?}"),
        }
        require_spend_admin(&principal(Some("owner"))).expect("an owner may write a spend policy");
    }
}
