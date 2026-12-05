// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Budget approval: raising a tripped spend ceiling and resuming the sessions
//! it paused (`specs/Spend-Circuit-Breakers.md` § "Resuming via CLI, REST, and
//! WebUI" and § "Authority Check and Audit Trail"; milestone M5).
//!
//! `POST /api/v1/sessions/{id}/approve-budget` and
//! `POST /api/v1/tasks/{taskId}/approve-budget` take an
//! [`ApproveBudgetRequest`] and answer an [`ApproveBudgetResponse`], or a
//! refusal whose body is a [`SpendApprovalErrorBody`] naming one of the codes
//! below. `ah session resume <id> --approve-budget <delta>` writes the request
//! from the CLI's delta grammar ([`ApproveBudgetRequest::from_delta`]).
//!
//! Amounts are the ledger's integers, as in
//! [`crate::BudgetPauseState`]: microdollars for `usd`, tokens for `tokens`.

use serde::{Deserialize, Serialize};

use crate::SessionStatus;

/// The caller does not hold `spend.approve` for the session's organization,
/// or could not be authenticated as anyone who might (`403`).
pub const SPEND_APPROVAL_FORBIDDEN: &str = "spend_approval_forbidden";
/// The caller holds `spend.approve`, but this month's approvals plus the
/// top-up exceed their `[org.spend]` envelope (`403`).
pub const SPEND_ENVELOPE_EXCEEDED: &str = "spend_envelope_exceeded";
/// The session (or every session of the task) is not paused by budget
/// (`409`).
pub const NOT_PAUSED_BY_BUDGET: &str = "not_paused_by_budget";
/// The task's paused sessions stand on more than one tripped ceiling; approve
/// each session's instead (`409`).
pub const SPEND_APPROVAL_AMBIGUOUS: &str = "spend_approval_ambiguous";
/// The tripped ceiling was already raised since it tripped (`409`).
pub const SPEND_PAUSE_ALREADY_APPROVED: &str = "spend_pause_already_approved";
/// The top-up is not one the tripped ceiling can take: another unit, a zero
/// or lowering amount, or one that leaves the window still tripped (`422`).
pub const SPEND_TOP_UP_INVALID: &str = "spend_top_up_invalid";
/// A message or a plain resume reached a session paused by budget: only an
/// approval resumes it (`409`).
pub const SESSION_PAUSED_BY_BUDGET: &str = "session_paused_by_budget";
/// Raising the tripped ceiling alone would leave other ceilings of the
/// session at their hard threshold, so the resumed session would be paused
/// again on its next turn: approve again with an explicit top-up of each
/// level, at least the minimum the refusal's
/// [`SpendApprovalErrorBody::top_up_gaps`] names (`409`). The other ceilings
/// are an ancestor level's (campaign, role, department, org), a narrower
/// level's (for example the session's own when the campaign tripped) and
/// another window of the tripped level (the organization's month when its
/// day tripped). The code keeps its round D name, from when only ancestors
/// were checked.
pub const SPEND_ANCESTOR_TOP_UP_REQUIRED: &str = "spend_ancestor_top_up_required";
/// An explicit top-up ([`ApproveBudgetRequest::top_ups`]) names a level, in
/// a unit, that does not need one: the session has no ceiling of that level
/// in that unit other than the tripped one, or none of them would trip
/// again (`422`).
pub const SPEND_TOP_UP_NOT_REQUIRED: &str = "spend_top_up_not_required";

/// The workspace's circuit breaker window named by an approval of it is not
/// tripped: it has no ceiling, or its ceiling in force is above its spend
/// (`409`; `specs/Spend-Circuit-Breakers.md` § "Workspace-Template Circuit
/// Breaker", item 11).
pub const BREAKER_NOT_TRIPPED: &str = "breaker_not_tripped";

/// The unit of a top-up; it must be the tripped ceiling's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum BudgetTopUpUnit {
    /// Microdollars.
    Usd,
    /// Tokens.
    Tokens,
}

impl BudgetTopUpUnit {
    /// The unit's spelling in [`crate::BudgetPauseState::unit`].
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Usd => "usd",
            Self::Tokens => "tokens",
        }
    }
}

/// Whether [`ApproveBudgetRequest::amount`] is added to the tripped ceiling or
/// is the new ceiling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum BudgetTopUpMode {
    /// `+$50`: raise the ceiling by the amount.
    Add,
    /// `$150`: the amount is the new ceiling, which must be above the current
    /// one and above what was spent.
    Set,
}

impl BudgetTopUpMode {
    /// [`Self::Add`]: the mode of a top-up that names none.
    pub fn add() -> Self {
        Self::Add
    }

    /// Whether this is [`Self::Add`].
    pub fn is_add(&self) -> bool {
        *self == Self::Add
    }
}

/// A level of the spend hierarchy whose ceilings an approval tops up
/// explicitly ([`BudgetAncestorTopUp`]). The hierarchy, broadest first, is
/// the organization, the department, the role, the campaign and the branch
/// (session). Round D took top-ups of the levels above the tripped ceiling
/// only, hence the type's name; since round D2 any level with a ceiling
/// that would trip again takes one, the branch and the tripped level itself
/// (for its other windows) included.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum BudgetAncestorLevel {
    /// The branch: the session itself.
    Branch,
    /// The campaign (task) the session belongs to.
    Campaign,
    /// The role the session runs as.
    Role,
    /// The department (team) the campaign belongs to.
    Department,
    /// The organization.
    Org,
}

impl BudgetAncestorLevel {
    /// Every level, narrowest first, in the order the CLI names them.
    pub const ALL: [Self; 5] = [
        Self::Branch,
        Self::Campaign,
        Self::Role,
        Self::Department,
        Self::Org,
    ];

    /// The level's spelling: `branch`, `campaign`, `role`, `department`,
    /// `org`, the spelling of the scope names of
    /// [`crate::BudgetPauseState::scope`].
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Branch => "branch",
            Self::Campaign => "campaign",
            Self::Role => "role",
            Self::Department => "department",
            Self::Org => "org",
        }
    }

    /// The level a spelling names.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|level| level.as_str() == text)
    }
}

/// An explicit top-up of one level, in one unit
/// (`--top-up <level>=<delta>`): it raises each of that level's ceilings in
/// that unit, other than the tripped one, that would otherwise trip again on
/// the resumed session's next turn, each by the same amount and with its own
/// `spend_budget_overrides` row.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BudgetAncestorTopUp {
    /// The level.
    pub level: BudgetAncestorLevel,
    /// The unit of [`Self::amount`]: the unit of the level's ceiling.
    pub unit: BudgetTopUpUnit,
    /// Whether [`Self::amount`] is added to the ceiling (`add`, the default
    /// when the field is absent, as round D sent it) or is the new ceiling
    /// (`set`, USD only). A new ceiling must be above both the window's
    /// spend and the ceiling in force, is recorded as the difference, and
    /// is refused when the level has more than one ceiling in the unit that
    /// would trip again.
    #[serde(
        default = "BudgetTopUpMode::add",
        skip_serializing_if = "BudgetTopUpMode::is_add"
    )]
    pub mode: BudgetTopUpMode,
    /// Microdollars for `usd`, tokens for `tokens`. Positive.
    pub amount: u64,
}

/// The body of `POST /api/v1/sessions/{id}/approve-budget` and
/// `POST /api/v1/tasks/{taskId}/approve-budget`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApproveBudgetRequest {
    /// The unit of [`Self::amount`].
    pub unit: BudgetTopUpUnit,
    /// Whether the amount is a top-up or the new ceiling.
    pub mode: BudgetTopUpMode,
    /// Microdollars for `usd`, tokens for `tokens`.
    pub amount: u64,
    /// The approver's note, kept in the audit row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Explicit top-ups of the session's other ceilings, at most one per
    /// level and unit. Required for every level with a ceiling, other than
    /// the tripped one, that would otherwise trip again on the resumed
    /// session's next turn ([`SPEND_ANCESTOR_TOP_UP_REQUIRED`]), and refused
    /// for any other ([`SPEND_TOP_UP_NOT_REQUIRED`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub top_ups: Vec<BudgetAncestorTopUp>,
}

/// The body of `POST /api/v1/workspaces/{id}/breaker/approve`: an approval
/// of one window of a workspace's tripped spend circuit breaker
/// (`specs/Spend-Circuit-Breakers.md` § "Workspace-Template Circuit
/// Breaker", item 11). The fields after [`Self::window`] are those of
/// [`ApproveBudgetRequest`] and mean the same; the breaker's ceilings are in
/// USD, so `unit` is `usd`, and its only other ceiling is its other window,
/// topped up as the `org` level.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApproveWorkspaceBreakerRequest {
    /// The tripped window: `daily` or `monthly`.
    pub window: String,
    /// The unit of [`Self::amount`]: `usd`.
    pub unit: BudgetTopUpUnit,
    /// Whether the amount is a top-up or the new ceiling.
    pub mode: BudgetTopUpMode,
    /// Microdollars.
    pub amount: u64,
    /// The approver's note, kept in the audit row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The explicit top-up of the breaker's other window, as the `org`
    /// level, when it would keep the breaker tripped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub top_ups: Vec<BudgetAncestorTopUp>,
}

impl ApproveWorkspaceBreakerRequest {
    /// The approval of `window` that `budget` (an [`ApproveBudgetRequest`],
    /// as the CLI's `--approve-budget` and `--top-up` grammar writes it)
    /// stands for.
    pub fn of_window(window: &str, budget: ApproveBudgetRequest) -> Self {
        Self {
            window: window.to_string(),
            unit: budget.unit,
            mode: budget.mode,
            amount: budget.amount,
            reason: budget.reason,
            top_ups: budget.top_ups,
        }
    }

    /// The top-up part of the request, as an [`ApproveBudgetRequest`].
    pub fn budget(&self) -> ApproveBudgetRequest {
        ApproveBudgetRequest {
            unit: self.unit,
            mode: self.mode,
            amount: self.amount,
            reason: self.reason.clone(),
            top_ups: self.top_ups.clone(),
        }
    }
}

/// The answer of a recorded approval of a workspace breaker's window.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ApproveWorkspaceBreakerResponse {
    /// The workspace (`ws_<ULID>`).
    pub workspace_id: String,
    /// The raised window: `daily` or `monthly`.
    pub window: String,
    /// The `spend_budget_overrides` audit row (of the organization's window).
    pub override_id: String,
    /// The top-up, microdollars (an absolute top-up's difference from the
    /// ceiling in force).
    pub delta: u64,
    /// The breaker window's ceiling in force after it, microdollars.
    pub new_limit: u64,
    /// What the organization's window has spent, microdollars.
    pub spent: u64,
    /// The approving `[[org.people]]` id, or the account (or `owner`) in a
    /// workspace with no organization context.
    pub approved_by: String,
    /// The window's breaker state recorded after the approval: `armed`.
    pub state: String,
    /// The breaker's other window, when the request topped it up.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ancestors: Vec<BudgetRaisedAncestor>,
    /// Sessions paused by budget on the same organization window that the
    /// approval resumed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resumed: Vec<BudgetResumedSession>,
}

/// Why a `--top-up <level>=<delta>` does not parse, or a set of them is not
/// one an approval takes.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BudgetTopUpFlagError {
    /// Not `<level>=<delta>`, or the level is not one of the five.
    #[error(
        "{0:?} is not a level top-up: write <level>=<delta>, where the level is branch, \
         campaign, role, department or org, for example campaign=+$50 or org=+2M-tokens"
    )]
    Level(String),
    /// The delta is not in the `--approve-budget` grammar.
    #[error(
        "{0:?} is not a level top-up: its delta is +$50, +$12.50 or +50usd to raise a USD \
         ceiling, $150 or 150usd to set it, or +2M-tokens, +500k-tokens or +20000t to raise a \
         token ceiling"
    )]
    Delta(String),
    /// The same level is topped up twice in one unit.
    #[error("the {level} level is topped up twice in {unit}: give one --top-up per level and unit")]
    Duplicate {
        /// The level.
        level: &'static str,
        /// The unit.
        unit: &'static str,
    },
}

impl BudgetAncestorTopUp {
    /// The top-up a `--top-up <level>=<delta>` of the CLI stands for
    /// (`specs/Spend-Circuit-Breakers.md` § "CLI: `ah session resume <id>
    /// --approve-budget <delta>`"): a level (`branch`, `campaign`, `role`,
    /// `department`, `org`) and a delta in the `--approve-budget` grammar
    /// ([`ApproveBudgetRequest::from_delta`]): an addition (`+$50`, `+50usd`,
    /// `+2M-tokens`, ...) or a new USD ceiling (`$150`, `150usd`). The
    /// grammar has no absolute token ceiling, so `org=2M-tokens` is refused
    /// as `--approve-budget 2M-tokens` is.
    pub fn from_flag(flag: &str) -> Result<Self, BudgetTopUpFlagError> {
        let (level, delta) = flag
            .split_once('=')
            .ok_or_else(|| BudgetTopUpFlagError::Level(flag.to_string()))?;
        let level = BudgetAncestorLevel::parse(level.trim())
            .ok_or_else(|| BudgetTopUpFlagError::Level(flag.to_string()))?;
        let request = ApproveBudgetRequest::from_delta(delta, None)
            .map_err(|_| BudgetTopUpFlagError::Delta(flag.to_string()))?;
        Ok(Self {
            level,
            unit: request.unit,
            mode: request.mode,
            amount: request.amount,
        })
    }

    /// The top-ups `flags` stand for, refusing a level given twice in one
    /// unit.
    pub fn from_flags<S: AsRef<str>>(flags: &[S]) -> Result<Vec<Self>, BudgetTopUpFlagError> {
        let mut top_ups: Vec<Self> = Vec::with_capacity(flags.len());
        for flag in flags {
            let top_up = Self::from_flag(flag.as_ref())?;
            if top_ups
                .iter()
                .any(|earlier| earlier.level == top_up.level && earlier.unit == top_up.unit)
            {
                return Err(BudgetTopUpFlagError::Duplicate {
                    level: top_up.level.as_str(),
                    unit: top_up.unit.as_str(),
                });
            }
            top_ups.push(top_up);
        }
        Ok(top_ups)
    }
}

/// Why a `--approve-budget` delta does not parse.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "{0:?} is not a budget delta: write +$50, +$12.50 or +50usd to raise a USD ceiling, $150 or \
     150usd to set it, or +2M-tokens, +500k-tokens or +20000t to raise a token ceiling"
)]
pub struct BudgetDeltaError(pub String);

impl ApproveBudgetRequest {
    /// The request a `--approve-budget <delta>` of the CLI stands for
    /// (`specs/Spend-Circuit-Breakers.md` § "CLI: `ah session resume <id>
    /// --approve-budget <delta>`"):
    ///
    /// - `+$<amount>` or `+<amount>usd` (`+$50`, `+$12.50`, `+50usd`): a USD
    ///   top-up;
    /// - `$<amount>` or `<amount>usd`: the new USD ceiling;
    /// - `+<count>t`, `+<count>k-tokens`, `+<count>M-tokens`: a token top-up.
    ///
    /// Dollar amounts take at most six decimals (a microdollar), and are read
    /// as decimals, never through a float, so `+$12.50` is exactly
    /// 12,500,000 microdollars. `k` and `M` counts may carry decimals that
    /// resolve to whole tokens (`+1.5M-tokens`). A zero amount is refused.
    pub fn from_delta(delta: &str, reason: Option<String>) -> Result<Self, BudgetDeltaError> {
        let error = || BudgetDeltaError(delta.to_string());
        let text = delta.trim();
        let (add, rest) = match text.strip_prefix('+') {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        let mode = if add {
            BudgetTopUpMode::Add
        } else {
            BudgetTopUpMode::Set
        };
        let lower = rest.to_ascii_lowercase();
        let (unit, amount) = if let Some(dollars) = rest.strip_prefix('$') {
            (BudgetTopUpUnit::Usd, scaled(dollars, 6).ok_or_else(error)?)
        } else if let Some(dollars) = lower.strip_suffix("usd") {
            (BudgetTopUpUnit::Usd, scaled(dollars, 6).ok_or_else(error)?)
        } else if let Some(count) = rest.strip_suffix("M-tokens") {
            (
                BudgetTopUpUnit::Tokens,
                scaled_by(count, 1_000_000).ok_or_else(error)?,
            )
        } else if let Some(count) =
            rest.strip_suffix("k-tokens").or_else(|| rest.strip_suffix("K-tokens"))
        {
            (
                BudgetTopUpUnit::Tokens,
                scaled_by(count, 1_000).ok_or_else(error)?,
            )
        } else if let Some(count) = rest.strip_suffix('t') {
            (
                BudgetTopUpUnit::Tokens,
                scaled_by(count, 1).ok_or_else(error)?,
            )
        } else {
            return Err(error());
        };
        // The grammar has no absolute token ceiling.
        if unit == BudgetTopUpUnit::Tokens && !add {
            return Err(error());
        }
        if amount == 0 {
            return Err(error());
        }
        Ok(Self {
            unit,
            mode,
            amount,
            reason,
            top_ups: Vec::new(),
        })
    }
}

/// `digits` (a decimal with at most `places` fractional digits) times
/// `10^places`, exactly; `None` for anything else or on overflow.
fn scaled(digits: &str, places: u32) -> Option<u64> {
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    if whole.is_empty() && fraction.is_empty() {
        return None;
    }
    let all_digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    if !all_digits(whole) || !all_digits(fraction) || fraction.len() > places as usize {
        return None;
    }
    let whole: u64 = if whole.is_empty() {
        0
    } else {
        whole.parse().ok()?
    };
    let padded = format!("{fraction:0<width$}", width = places as usize);
    let fraction: u64 = if padded.is_empty() {
        0
    } else {
        padded.parse().ok()?
    };
    whole.checked_mul(10u64.checked_pow(places)?)?.checked_add(fraction)
}

/// `digits` times `multiplier` (a power of ten), exactly, as whole units:
/// `None` when the product has a fraction or overflows.
fn scaled_by(digits: &str, multiplier: u64) -> Option<u64> {
    let places = multiplier.checked_ilog10()?;
    let (_, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    if fraction.len() > places as usize {
        return None;
    }
    scaled(digits, places)
}

/// One session the approval resumed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BudgetResumedSession {
    /// The session.
    pub session_id: String,
    /// Its status after the approval: `running`, or `paused` when it had no
    /// live agent process and its continuation is being launched (it is
    /// `running` once that process starts).
    pub status: SessionStatus,
    /// Whether the waiting agent was handed its continuation.
    pub woken: bool,
    /// Why it was not, when it was not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// The answer of an approval that was recorded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ApproveBudgetResponse {
    /// The `spend_budget_overrides` audit row.
    pub override_id: String,
    /// The raised ceiling's scope (`campaign`, `role:<id>`, ...).
    pub scope: String,
    /// Its window.
    pub window: String,
    /// Its unit.
    pub unit: String,
    /// The top-up, in the unit's integer.
    pub delta: u64,
    /// The effective ceiling after it.
    pub new_limit: u64,
    /// What the window has spent.
    pub spent: u64,
    /// The approving `[[org.people]]` id, or the account (or `owner`) in a
    /// workspace with no organization context.
    pub approved_by: String,
    /// The sessions paused on this ceiling, or on a raised ancestor
    /// ceiling, that the approval resumed.
    pub resumed: Vec<BudgetResumedSession>,
    /// The other ceilings raised with it by the request's explicit top-ups
    /// (an ancestor level's, a narrower level's or another window of the
    /// tripped level), each with its own audit row. The field keeps its
    /// round D name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ancestors: Vec<BudgetRaisedAncestor>,
}

/// A ceiling other than the tripped one that an approval raised.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BudgetRaisedAncestor {
    /// Its `spend_budget_overrides` audit row.
    pub override_id: String,
    /// The level.
    pub level: BudgetAncestorLevel,
    /// The ceiling's scope (`branch`, `campaign`, `role:<id>`,
    /// `department:<id>`, `org`).
    pub scope: String,
    /// Its window.
    pub window: String,
    /// Its unit.
    pub unit: BudgetTopUpUnit,
    /// The top-up, in the unit's integer (an absolute top-up's difference
    /// from the ceiling in force).
    pub delta: u64,
    /// The effective ceiling after it.
    pub new_limit: u64,
    /// What the window has spent.
    pub spent: u64,
}

/// A level with a ceiling, other than the tripped one, that would trip again
/// after an approval, with the smallest top-up that clears it
/// ([`SPEND_ANCESTOR_TOP_UP_REQUIRED`]). A level with several such ceilings
/// in the unit (the organization's week and month) is one gap: its minimum
/// is the largest of theirs, and one top-up of that amount raises each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SpendTopUpGap {
    /// The level.
    pub level: BudgetAncestorLevel,
    /// The unit of its ceiling, which its top-up is given in.
    pub unit: BudgetTopUpUnit,
    /// The smallest top-up, in the unit's integer (microdollars or tokens),
    /// that brings each of the level's re-tripping ceilings in the unit below
    /// its hard threshold: `spent * 100 < (ceiling + minimum) *
    /// hard_limit_percent` for every one of them.
    pub minimum: u64,
}

/// The people the caller can turn to instead: the next role of the
/// `[org.escalation]` `spend.approve` chain.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SpendNextApprover {
    /// The role.
    pub role: String,
    /// The `[[org.people]]` who hold it.
    pub people: Vec<String>,
}

/// The body of a refused approval.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SpendApprovalErrorBody {
    /// The refusal's code: `spend_approval_forbidden` or
    /// `spend_envelope_exceeded` (403); `not_paused_by_budget`,
    /// `spend_approval_ambiguous`, `spend_pause_already_approved`,
    /// `session_paused_by_budget`, `breaker_not_tripped` (the approval of a
    /// workspace breaker's window) or `spend_ancestor_top_up_required` (409,
    /// the last with [`Self::top_up_gaps`]); `spend_top_up_invalid` or
    /// `spend_top_up_not_required` (422).
    pub error: String,
    /// One human sentence saying why and what to do.
    pub detail: String,
    /// Who to ask instead, for an authority or envelope refusal in an
    /// organization whose chain has a next role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_approver: Option<SpendNextApprover>,
    /// For [`SPEND_ANCESTOR_TOP_UP_REQUIRED`]: every level with a ceiling,
    /// other than the tripped one, that would trip again, with its minimum
    /// top-up.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub top_up_gaps: Vec<SpendTopUpGap>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(delta: &str) -> Result<(BudgetTopUpUnit, BudgetTopUpMode, u64), BudgetDeltaError> {
        ApproveBudgetRequest::from_delta(delta, None)
            .map(|request| (request.unit, request.mode, request.amount))
    }

    #[test]
    fn the_spec_grammar_parses_to_ledger_units() {
        use BudgetTopUpMode::{Add, Set};
        use BudgetTopUpUnit::{Tokens, Usd};
        assert_eq!(parse("+$50"), Ok((Usd, Add, 50_000_000)));
        assert_eq!(parse("+$12.50"), Ok((Usd, Add, 12_500_000)));
        assert_eq!(parse("+50usd"), Ok((Usd, Add, 50_000_000)));
        assert_eq!(parse("+50USD"), Ok((Usd, Add, 50_000_000)));
        assert_eq!(parse("$150"), Ok((Usd, Set, 150_000_000)));
        assert_eq!(parse("150usd"), Ok((Usd, Set, 150_000_000)));
        assert_eq!(parse("+$0.000001"), Ok((Usd, Add, 1)));
        assert_eq!(parse("+2M-tokens"), Ok((Tokens, Add, 2_000_000)));
        assert_eq!(parse("+1.5M-tokens"), Ok((Tokens, Add, 1_500_000)));
        assert_eq!(parse("+500k-tokens"), Ok((Tokens, Add, 500_000)));
        assert_eq!(parse("+20000t"), Ok((Tokens, Add, 20_000)));
    }

    #[test]
    fn anything_else_is_refused() {
        for bad in [
            "",
            "+",
            "+$",
            "50",
            "+50",
            "+$-5",
            "+$1.0000001",
            "+$0",
            "+0t",
            "2M-tokens",
            "+1.5t",
            "+0.0001k-tokens",
            "+$1e3",
            "+$ 5",
            "+$5 usd",
            "+5eur",
        ] {
            assert!(parse(bad).is_err(), "{bad:?} must not parse");
        }
    }

    #[test]
    fn the_request_is_camel_case_and_strict() {
        let request =
            ApproveBudgetRequest::from_delta("+$50", Some("extra round".into())).expect("parses");
        let json = serde_json::to_value(&request).expect("serializes");
        assert_eq!(
            json,
            serde_json::json!({
                "unit": "usd", "mode": "add", "amount": 50_000_000, "reason": "extra round"
            })
        );
        let unknown = serde_json::json!({ "unit": "usd", "mode": "add", "amount": 1, "cap": 2 });
        assert!(serde_json::from_value::<ApproveBudgetRequest>(unknown).is_err());
    }

    /// Round D's test of the flag grammar, updated for round D2: `branch`
    /// is now a level (the session's own ceiling, a narrower level than a
    /// tripped campaign), and an absolute USD ceiling (`org=$150`,
    /// `org=150usd`) now parses, as the operator answered on 2026-11-18.
    /// Those three were refusals in round D; every other case is unchanged.
    #[test]
    fn a_top_up_flag_names_a_level_and_a_delta_in_the_approve_budget_grammar() {
        use BudgetAncestorLevel::{Branch, Campaign, Department, Org, Role};
        use BudgetTopUpMode::{Add, Set};
        use BudgetTopUpUnit::{Tokens, Usd};
        let parse = |flag: &str| {
            BudgetAncestorTopUp::from_flag(flag)
                .map(|top_up| (top_up.level, top_up.unit, top_up.mode, top_up.amount))
        };
        assert_eq!(parse("campaign=+$50"), Ok((Campaign, Usd, Add, 50_000_000)));
        assert_eq!(parse("role=+$12.50"), Ok((Role, Usd, Add, 12_500_000)));
        assert_eq!(
            parse("department=+20usd"),
            Ok((Department, Usd, Add, 20_000_000))
        );
        assert_eq!(parse("org=+2M-tokens"), Ok((Org, Tokens, Add, 2_000_000)));
        assert_eq!(parse("org=+500k-tokens"), Ok((Org, Tokens, Add, 500_000)));
        assert_eq!(parse("branch=+$5"), Ok((Branch, Usd, Add, 5_000_000)));
        // The absolute form: a new USD ceiling, exact to the microdollar.
        assert_eq!(parse("org=$150"), Ok((Org, Usd, Set, 150_000_000)));
        assert_eq!(parse("org=150usd"), Ok((Org, Usd, Set, 150_000_000)));
        assert_eq!(
            parse("campaign=$10.05"),
            Ok((Campaign, Usd, Set, 10_050_000))
        );
        assert_eq!(parse("branch=12.5USD"), Ok((Branch, Usd, Set, 12_500_000)));

        // A level that is not one of the five: the spelling is exact.
        for bad in [
            "Campaign=+$5",
            "session=+$5",
            "team=+$5",
            "=+$5",
            "campaign",
            "+$5",
        ] {
            assert!(
                matches!(parse(bad), Err(BudgetTopUpFlagError::Level(_))),
                "{bad:?}: {:?}",
                parse(bad)
            );
        }
        // A delta outside the grammar, which has no absolute token ceiling.
        for bad in [
            "org=",
            "org=+$0",
            "org=$0",
            "org=+5eur",
            "org=+$1.0000001",
            "org=$1.0000001",
            "org=2M-tokens",
            "org=500k-tokens",
            "org=20000t",
        ] {
            assert!(
                matches!(parse(bad), Err(BudgetTopUpFlagError::Delta(_))),
                "{bad:?}: {:?}",
                parse(bad)
            );
        }
    }

    #[test]
    fn a_level_is_topped_up_once_per_unit() {
        let top_ups =
            BudgetAncestorTopUp::from_flags(&["campaign=+$50", "org=+$20", "org=+1M-tokens"])
                .expect("distinct levels and units");
        assert_eq!(top_ups.len(), 3);
        assert_eq!(
            BudgetAncestorTopUp::from_flags(&["campaign=+$50", "org=+$20", "campaign=+$1"]),
            Err(BudgetTopUpFlagError::Duplicate {
                level: "campaign",
                unit: "usd"
            })
        );
        assert!(BudgetAncestorTopUp::from_flags::<&str>(&[]).expect("none").is_empty());
    }

    #[test]
    fn top_ups_and_gaps_are_camel_case_on_the_wire() {
        let mut request = ApproveBudgetRequest::from_delta("+$50", None).expect("parses");
        request.top_ups =
            BudgetAncestorTopUp::from_flags(&["campaign=+$50", "org=+$20"]).expect("parses");
        let json = serde_json::to_value(&request).expect("serializes");
        assert_eq!(
            json,
            serde_json::json!({
                "unit": "usd", "mode": "add", "amount": 50_000_000,
                "topUps": [
                    { "level": "campaign", "unit": "usd", "amount": 50_000_000 },
                    { "level": "org", "unit": "usd", "amount": 20_000_000 }
                ]
            })
        );
        assert_eq!(
            serde_json::from_value::<ApproveBudgetRequest>(json).expect("round-trips"),
            request
        );
        let unknown_level = serde_json::json!({
            "unit": "usd", "mode": "add", "amount": 1,
            "topUps": [{ "level": "planet", "unit": "usd", "amount": 1 }]
        });
        assert!(serde_json::from_value::<ApproveBudgetRequest>(unknown_level).is_err());

        let refusal = SpendApprovalErrorBody {
            error: SPEND_ANCESTOR_TOP_UP_REQUIRED.to_string(),
            detail: "campaign needs at least +$12.00".to_string(),
            next_approver: None,
            top_up_gaps: vec![SpendTopUpGap {
                level: BudgetAncestorLevel::Campaign,
                unit: BudgetTopUpUnit::Usd,
                minimum: 12_000_000,
            }],
        };
        assert_eq!(
            serde_json::to_value(&refusal).expect("serializes"),
            serde_json::json!({
                "error": "spend_ancestor_top_up_required",
                "detail": "campaign needs at least +$12.00",
                "topUpGaps": [{ "level": "campaign", "unit": "usd", "minimum": 12_000_000 }]
            })
        );
    }

    /// Round D2: a top-up's `mode` is `add` unless it says `set`, so a round
    /// D request (no `mode`) means what it meant; an addition is sent without
    /// the field, and a new ceiling with it.
    #[test]
    fn a_top_up_is_an_addition_unless_it_sets_the_ceiling() {
        let round_d: BudgetAncestorTopUp = serde_json::from_value(serde_json::json!({
            "level": "org", "unit": "usd", "amount": 5
        }))
        .expect("a round D top-up parses");
        assert_eq!(round_d.mode, BudgetTopUpMode::Add);
        assert_eq!(
            serde_json::to_value(round_d).expect("serializes"),
            serde_json::json!({ "level": "org", "unit": "usd", "amount": 5 })
        );
        let set = BudgetAncestorTopUp::from_flag("branch=$12").expect("parses");
        assert_eq!(
            serde_json::to_value(set).expect("serializes"),
            serde_json::json!({ "level": "branch", "unit": "usd", "mode": "set", "amount": 12_000_000 })
        );
        assert!(
            serde_json::from_value::<BudgetAncestorTopUp>(serde_json::json!({
                "level": "org", "unit": "usd", "mode": "multiply", "amount": 5
            }))
            .is_err()
        );
    }
}
