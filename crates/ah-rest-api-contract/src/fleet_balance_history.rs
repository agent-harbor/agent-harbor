// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The fleet balance history: the body of
//! `GET /api/v1/fleet/balance/history?from=&to=&step=&pool=`
//! (`specs/Fleet-Balance/Balance-Model.md`, Balance history and its choices
//! of 2026-12-11; Fleet-Summary.md, G3). The types mirror
//! `specs/Schemas/fleet-balance-history.v1.schema.json` in the style of
//! [`crate::fleet_balance`]: every struct denies unknown fields, and a field
//! the schema requires but allows to be `null` must be present when read.

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::fleet_balance::{BalanceState, OperatorVerdict, required_nullable};

/// The history route.
pub const FLEET_BALANCE_HISTORY_PATH: &str = "/api/v1/fleet/balance/history";

/// The most steps one response may hold.
pub const MAX_HISTORY_STEPS: i64 = 10_000;

/// The pool a history request reads when it names none.
pub const DEFAULT_HISTORY_POOL: &str = "any";

/// The range a history request reads when it names none: the last 24 hours.
pub const DEFAULT_HISTORY_SPAN_HOURS: i64 = 24;

/// The body of the history route.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FleetBalanceHistory {
    /// The start of the range, inclusive.
    pub from: DateTime<Utc>,
    /// The end of the range, exclusive.
    pub to: DateTime<Utc>,
    /// One sample's step: the requested one, or the sample interval when the
    /// raw samples are served.
    pub step_seconds: u64,
    /// The pool.
    pub pool: String,
    /// One per step with data, oldest first.
    pub samples: Vec<HistorySample>,
    /// The waste events of the range, oldest first.
    pub waste: Vec<WasteEvent>,
}

/// One sample of a pool, or the aggregate of a step's samples.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistorySample {
    /// When it was taken, or the start of its step.
    pub at: DateTime<Utc>,
    /// `C`.
    pub compute: f64,
    /// `I`.
    pub inference: f64,
    /// `B`; `null` while unknown.
    #[serde(deserialize_with = "required_nullable::deserialize")]
    pub backlog: Option<f64>,
    /// `O`; `null` while the verdict is unknown.
    #[serde(default)]
    pub operator: Option<f64>,
    /// The operator verdict.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_verdict: Option<OperatorVerdict>,
    /// `T`.
    pub throughput: f64,
    /// The pool's reported state.
    pub state: BalanceState,
    /// Running work; fleet-wide, so only the pool `any` carries it.
    #[serde(deserialize_with = "required_nullable::deserialize")]
    pub running: Option<f64>,
    /// Ready work; fleet-wide, so only the pool `any` carries it.
    #[serde(deserialize_with = "required_nullable::deserialize")]
    pub ready: Option<f64>,
    /// The sum of the snapshot's `waiting_on_operator` counts.
    pub waiting_on_operator: f64,
}

/// What a waste event measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WasteKind {
    /// Quota a window's reset left unused, in session-hours.
    QuotaExpired,
    /// Hours the backlog bound while the others had slack.
    BacklogStarved,
    /// Hours the operator bound while the others had slack.
    OperatorBound,
}

impl WasteKind {
    /// The wire spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::QuotaExpired => "quota_expired",
            Self::BacklogStarved => "backlog_starved",
            Self::OperatorBound => "operator_bound",
        }
    }

    /// The kind of a stored spelling.
    pub fn parse(value: &str) -> Option<Self> {
        [
            Self::QuotaExpired,
            Self::BacklogStarved,
            Self::OperatorBound,
        ]
        .into_iter()
        .find(|kind| kind.as_str() == value)
    }
}

/// Whether the operator was present while `operator_bound` held.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperatorPresence {
    /// The verdict was not `away`.
    Present,
    /// The verdict was `away`.
    Away,
}

impl OperatorPresence {
    /// The wire spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Present => "present",
            Self::Away => "away",
        }
    }
}

/// One waste event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WasteEvent {
    /// What it measures.
    pub kind: WasteKind,
    /// The window's end, or the end of the UTC hour.
    pub at: DateTime<Utc>,
    /// `quota_expired` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_hours: Option<f64>,
    /// The hour kinds only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hours: Option<f64>,
    /// The account, or the pool.
    pub subject: String,
    /// `operator_bound` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<OperatorPresence>,
}

/// A history request's parameters, resolved against the clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryQuery {
    /// The start, inclusive.
    pub from: DateTime<Utc>,
    /// The end, exclusive.
    pub to: DateTime<Utc>,
    /// The requested step, when one was given.
    pub step: Option<Duration>,
    /// The pool.
    pub pool: String,
}

/// A request the history route refuses.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct InvalidHistoryQuery(pub String);

/// Parses a step: a positive whole number and `s`, `m`, `h` or `d` (`60s`,
/// `5m`, `1h`, `6h`), as the WebUI sends.
pub fn parse_step(value: &str) -> Result<Duration, InvalidHistoryQuery> {
    let invalid = || {
        InvalidHistoryQuery(format!(
            "step {value:?} is not a whole number and s, m, h or d"
        ))
    };
    let unit_at = value.len().checked_sub(1).ok_or_else(invalid)?;
    let (digits, unit) = value.split_at(unit_at);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid());
    }
    let amount: i64 = digits.parse().map_err(|_| invalid())?;
    let per_unit = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        _ => return Err(invalid()),
    };
    let seconds = amount.checked_mul(per_unit).filter(|s| *s > 0).ok_or_else(invalid)?;
    Duration::try_seconds(seconds).ok_or_else(invalid)
}

impl HistoryQuery {
    /// Parses the raw query string at `now`: `from` and `to` (RFC 3339),
    /// defaulting to the last 24 hours; `step`; and `pool`, defaulting to
    /// `any`. Strict: a repeated key, an empty or malformed value, or `from`
    /// not before `to` is refused. Other keys are ignored. The step count is
    /// checked by the server, which knows the sample interval.
    pub fn parse(raw_query: Option<&str>, now: DateTime<Utc>) -> Result<Self, InvalidHistoryQuery> {
        let mut from = None;
        let mut to = None;
        let mut step = None;
        let mut pool = None;
        for (key, value) in url::form_urlencoded::parse(raw_query.unwrap_or("").as_bytes()) {
            let slot = match key.as_ref() {
                "from" => &mut from,
                "to" => &mut to,
                "step" => &mut step,
                "pool" => &mut pool,
                _ => continue,
            };
            if slot.replace(value.into_owned()).is_some() {
                return Err(InvalidHistoryQuery(format!(
                    "{key} is given more than once"
                )));
            }
        }
        let time = |name: &str,
                    value: Option<String>|
         -> Result<Option<DateTime<Utc>>, InvalidHistoryQuery> {
            value
                .map(|value| {
                    DateTime::parse_from_rfc3339(&value).map(|at| at.with_timezone(&Utc)).map_err(
                        |_| {
                            InvalidHistoryQuery(format!("{name} {value:?} is not an RFC 3339 time"))
                        },
                    )
                })
                .transpose()
        };
        let to = time("to", to)?.unwrap_or(now);
        let from = time("from", from)?.unwrap_or(to - Duration::hours(DEFAULT_HISTORY_SPAN_HOURS));
        if from >= to {
            return Err(InvalidHistoryQuery("from must be before to".to_string()));
        }
        let step = step.as_deref().map(parse_step).transpose()?;
        let pool = match pool {
            Some(pool) if pool.is_empty() => {
                return Err(InvalidHistoryQuery("pool is empty".to_string()));
            }
            Some(pool) => pool,
            None => DEFAULT_HISTORY_POOL.to_string(),
        };
        Ok(Self {
            from,
            to,
            step,
            pool,
        })
    }
}
