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
    /// The sessions paused on this ceiling that the approval resumed.
    pub resumed: Vec<BudgetResumedSession>,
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
    /// One of the codes of this module ([`SPEND_ENVELOPE_EXCEEDED`], ...).
    pub error: String,
    /// One human sentence saying why and what to do.
    pub detail: String,
    /// Who to ask instead, for an authority or envelope refusal in an
    /// organization whose chain has a next role.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_approver: Option<SpendNextApprover>,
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
}
