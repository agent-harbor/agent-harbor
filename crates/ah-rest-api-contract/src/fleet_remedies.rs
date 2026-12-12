// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The remedy record (`specs/Fleet-Balance/Remedies.md` § The remedy record):
//! the body of `GET /api/v1/fleet/remedies/{id}` and the items of
//! `GET /api/v1/fleet/remedies` (Remedies.md § REST), milestone FBAL-M4 of
//! `milestones/2026-11-18-Fleet-Balance-Feed.milestones.org`.
//!
//! **Status: proposed.** Remedies.md lists the record's fields in a text
//! block, not a schema; this module gives them a wire shape in the style of
//! [`crate::fleet_balance`]:
//!
//! - every struct is `#[serde(deny_unknown_fields)]`;
//! - enumerations are enums, so an unknown spelling fails at the boundary
//!   instead of falling through every `match` as "something else";
//! - a field that may be `null` is an `Option` that always serializes, as an
//!   explicit `null`, and must be present when read (`required_nullable`).
//!
//! Wire choices the spec leaves open, each provisional (agent-upgrades
//! 2026-12-09; awaiting the operator):
//!
//! - `time_to_effect` is `time_to_effect_seconds`, a unit suffix as the
//!   snapshot's durations have (`horizon_hours`, `oldest_wait_seconds`);
//! - a price is an object with an `amount` that is `null` while the price is
//!   unknown ("price on the provider's page", Remedies.md § Prices); a free
//!   option's `price` is `null`, its one spelling (the field is required);
//! - `accepted_option` records which option was accepted (`{"option": 0}` of
//!   `POST …/accept`), which verification needs (Remedies.md § Lifecycle,
//!   Verification: "the chosen option's `effect_sessions`");
//! - `accepted_at` records when, the baseline of verification
//!   (agent-upgrades 2026-12-10);
//! - `accepted_by` is `{"kind": "person" | "policy", "id": …}`;
//! - `evidence` items are `{"kind": …, "id": …}`.
//!
//! Structural rules that serde cannot express (1–2 options, an action named
//! after its kind, an accepted option that exists) are checked by
//! [`Remedy::validate`].

use std::fmt;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::fleet_balance::required_nullable;

/// The remedies list (Remedies.md § REST).
pub const FLEET_REMEDIES_PATH: &str = "/api/v1/fleet/remedies";

/// The prefix of every remedy id (`rem_<ulid>`).
pub const REMEDY_ID_PREFIX: &str = "rem_";

/// The Crockford base-32 alphabet ULIDs are written in
/// (<https://github.com/ulid/spec#encoding>).
const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// A remedy id: `rem_` and a ULID (<https://github.com/ulid/spec>), 26
/// Crockford base-32 characters holding a 48-bit millisecond timestamp and 80
/// bits of entropy. Ids sort by creation time.
///
/// Construction takes the entropy as a parameter, so this crate and the pure
/// model stay deterministic; the server draws it from its random source when
/// it stores a new record.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RemedyId(String);

/// A string that is not `rem_<ulid>`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("remedy id {0:?} is not rem_ followed by 26 Crockford base-32 characters")]
pub struct InvalidRemedyId(pub String);

impl RemedyId {
    /// The id of a remedy created at `timestamp_ms` (Unix milliseconds) with
    /// the 80 bits `entropy`. A timestamp outside `0..2^48` is clamped, since
    /// a ULID cannot carry it.
    pub fn from_parts(timestamp_ms: i64, entropy: [u8; 10]) -> Self {
        let timestamp = timestamp_ms.clamp(0, (1i64 << 48) - 1) as u128;
        let mut value = timestamp << 80;
        for (index, byte) in entropy.iter().enumerate() {
            value |= u128::from(*byte) << (8 * (9 - index));
        }
        let mut text = String::with_capacity(REMEDY_ID_PREFIX.len() + 26);
        text.push_str(REMEDY_ID_PREFIX);
        for index in 0..26 {
            let shift = 5 * (25 - index);
            text.push(char::from(CROCKFORD[((value >> shift) & 0x1f) as usize]));
        }
        Self(text)
    }

    /// Parses `rem_` and exactly 26 upper-case Crockford base-32 characters,
    /// the first at most `7` (a ULID is 128 bits).
    pub fn parse(value: &str) -> Result<Self, InvalidRemedyId> {
        let well_formed = value.strip_prefix(REMEDY_ID_PREFIX).is_some_and(|ulid| {
            ulid.len() == 26
                && ulid.bytes().all(|byte| CROCKFORD.contains(&byte))
                && ulid.as_bytes()[0] <= b'7'
        });
        if well_formed {
            Ok(Self(value.to_string()))
        } else {
            Err(InvalidRemedyId(value.to_string()))
        }
    }

    /// The id's text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RemedyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for RemedyId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for RemedyId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Self::parse(&value).map_err(serde::de::Error::custom)
    }
}

/// The record's `kind`: the resource a remedy grows, or `release`
/// (Remedies.md § The remedy record). Called a category here because a
/// *remedy kind* in the model is one catalogue action's behaviour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemedyCategory {
    /// Grows the inference supply (Inference-Remedies.md).
    Inference,
    /// Grows the compute supply (Compute-Remedies.md).
    Compute,
    /// Grows the backlog supply (Backlog-Remedies.md).
    Backlog,
    /// Reduces what the fleet needs of the operator (Operator-Remedies.md).
    Operator,
    /// Gives back capacity nothing uses (Remedies.md § The remedy record).
    Release,
}

impl RemedyCategory {
    /// Every category.
    pub const ALL: [Self; 5] = [
        Self::Inference,
        Self::Compute,
        Self::Backlog,
        Self::Operator,
        Self::Release,
    ];

    /// The wire spelling, which is also the prefix of its actions' names.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Inference => "inference",
            Self::Compute => "compute",
            Self::Backlog => "backlog",
            Self::Operator => "operator",
            Self::Release => "release",
        }
    }

    /// The category an action belongs to: catalogue names are
    /// `<category>.<name>` (`compute.rent_managed`). `None` for a name with
    /// no known category or no `.<name>` part.
    pub fn of_action(action: &str) -> Option<Self> {
        let (prefix, name) = action.split_once('.')?;
        if name.is_empty() {
            return None;
        }
        Self::ALL.into_iter().find(|category| category.as_str() == prefix)
    }
}

impl fmt::Display for RemedyCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A remedy's status (Remedies.md § Lifecycle).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemedyStatus {
    /// Generated, not among the top offers.
    Proposed,
    /// Among the top `fleet.balance.remedies.offer-count`.
    Offered,
    /// A person accepted it, or a policy admitted it.
    Accepted,
    /// Being carried out.
    InProgress,
    /// Parked on a request only a person can complete.
    WaitingOnPerson,
    /// Every step finished; verification pending.
    Done,
    /// The pool's supply moved (or the action's own verification passed).
    Verified,
    /// The verification window passed without the move.
    Unverified,
    /// The action's own verification could not judge (Remedies.md
    /// § Lifecycle, Verification, amended 2026-12-05).
    Inconclusive,
    /// It could not be carried out.
    Failed,
    /// A person dismissed or declined it.
    Dismissed,
    /// Its condition cleared before it was accepted.
    Expired,
}

impl RemedyStatus {
    /// Every status, in lifecycle order.
    pub const ALL: [Self; 12] = [
        Self::Proposed,
        Self::Offered,
        Self::Accepted,
        Self::InProgress,
        Self::WaitingOnPerson,
        Self::Done,
        Self::Verified,
        Self::Unverified,
        Self::Inconclusive,
        Self::Failed,
        Self::Dismissed,
        Self::Expired,
    ];

    /// The wire spelling (the `?status=` value).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Proposed => "proposed",
            Self::Offered => "offered",
            Self::Accepted => "accepted",
            Self::InProgress => "in_progress",
            Self::WaitingOnPerson => "waiting_on_person",
            Self::Done => "done",
            Self::Verified => "verified",
            Self::Unverified => "unverified",
            Self::Inconclusive => "inconclusive",
            Self::Failed => "failed",
            Self::Dismissed => "dismissed",
            Self::Expired => "expired",
        }
    }

    /// Whether the status is final: the diagram's edges to `[*]`. A terminal
    /// record never changes again; offering the action again makes a new
    /// record with a new id (decided by agent-upgrades 2026-12-09).
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Verified
                | Self::Unverified
                | Self::Inconclusive
                | Self::Failed
                | Self::Dismissed
                | Self::Expired
        )
    }

    /// Whether the remedy is still open: every status that is not terminal.
    pub const fn is_open(self) -> bool {
        !self.is_terminal()
    }
}

impl fmt::Display for RemedyStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How much Agent Harbor does itself (Remedies.md § Autonomy). The derived
/// order is the levels' order, so `a <= highest` compares them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemedyAutonomy {
    /// Names the action; the person does everything.
    Recommend,
    /// Every step up to the one that needs a person.
    Prepare,
    /// The whole action.
    Execute,
}

/// One concrete choice of a remedy (Remedies.md § The remedy record,
/// `options`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemedyOption {
    /// The expected change in the pool's supply, in sustainable sessions.
    pub effect_sessions: f64,
    /// The expected delay until the supply changes, in seconds.
    pub time_to_effect_seconds: u64,
    /// The seller's list price; `null` for a free option (Remedies.md
    /// § Prices). Required, so "free" has one spelling.
    #[serde(deserialize_with = "required_nullable::deserialize")]
    pub price: Option<RemedyPrice>,
    /// Action-specific detail (plan, machine class, campaign kind, …).
    pub detail: serde_json::Value,
}

/// A list price (Remedies.md § Prices). Only the remedy's offer page and
/// `ah fleet remedy show` print it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemedyPrice {
    /// The amount, in `currency`; `null` while unknown, which a presentation
    /// renders as "price on the provider's page".
    #[serde(deserialize_with = "required_nullable::deserialize")]
    pub amount: Option<f64>,
    /// ISO 4217 code (`USD`).
    pub currency: String,
    /// Where the price came from: a plan catalogue entry or the
    /// managed-executor price book.
    pub source: String,
    /// When it was read from `source`; `null` while the amount is unknown.
    #[serde(deserialize_with = "required_nullable::deserialize")]
    pub fetched_at: Option<DateTime<Utc>>,
}

/// Who accepted a remedy: a person, or the configuration policy it ran under
/// (Remedies.md § The remedy record, `accepted_by`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "id",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum AcceptedBy {
    /// The person's principal id.
    Person(String),
    /// The remedy policy's configuration key.
    Policy(String),
}

/// What a remedy's `evidence` id names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    /// A durable inbox request.
    Request,
    /// A session.
    Session,
    /// An account.
    Account,
    /// An executor.
    Executor,
    /// An issue.
    Issue,
    /// A fleet-manager conversation (Away-Hours.md, The request).
    Conversation,
}

/// One id of what a remedy produced (Remedies.md § The remedy record,
/// `evidence`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemedyEvidence {
    /// What the id names.
    pub kind: EvidenceKind,
    /// The id.
    pub id: String,
}

/// A remedy (Remedies.md § The remedy record).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Remedy {
    /// `rem_<ulid>`.
    pub id: RemedyId,
    /// The resource it grows, or `release`.
    pub kind: RemedyCategory,
    /// The catalogue name, `<kind>.<name>` (`compute.rent_managed`).
    pub action: String,
    /// The capacity pool it serves (Balance-Model.md § Capacity pools).
    pub pool: String,
    /// The correlation id of the deficit, perishable surplus or evidence it
    /// answers (`balance:deficit:any:backlog`).
    pub condition: String,
    /// One or two concrete choices.
    pub options: Vec<RemedyOption>,
    /// The level it runs at.
    pub autonomy: RemedyAutonomy,
    /// Where it is in its lifecycle.
    pub status: RemedyStatus,
    /// Who accepted it; `null` until accepted.
    #[serde(deserialize_with = "required_nullable::deserialize")]
    pub accepted_by: Option<AcceptedBy>,
    /// The index into `options` that was accepted; `null` until accepted.
    #[serde(deserialize_with = "required_nullable::deserialize")]
    pub accepted_option: Option<u32>,
    /// When it was accepted; `null` until accepted. Verification measures
    /// the pool's supply growth from this time (agent-upgrades 2026-12-10).
    #[serde(deserialize_with = "required_nullable::deserialize")]
    pub accepted_at: Option<DateTime<Utc>>,
    /// Ids of what it produced.
    pub evidence: Vec<RemedyEvidence>,
    /// When it was generated.
    pub created_at: DateTime<Utc>,
    /// When it last changed. A terminal record never changes, so for one
    /// this is when it ended.
    pub updated_at: DateTime<Utc>,
    /// One line in the operator's words, outcome first (Remedies.md § The
    /// summary line). Never carries a price.
    pub summary: String,
    /// Whether the popup can accept it in place (Fleet-Summary.md, G5).
    pub runs_inline: bool,
    /// Where a presentation opens it; `null` until the remedy page is
    /// specified, or a conversation link (`/c/<id>`, Away-Hours.md).
    #[serde(deserialize_with = "required_nullable::deserialize")]
    pub href: Option<String>,
}

/// A record that breaks a rule of Remedies.md § The remedy record.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum InvalidRemedy {
    /// `options` must hold one or two choices.
    #[error("a remedy has 1 or 2 options; {0} has {1}")]
    OptionCount(RemedyId, usize),
    /// The action's name is not `<kind>.<name>` for the record's kind.
    #[error("action {action:?} of {id} is not a {kind} action")]
    ActionKind {
        /// The record.
        id: RemedyId,
        /// Its action.
        action: String,
        /// Its kind.
        kind: RemedyCategory,
    },
    /// An option's effect is not a finite number.
    #[error("option {index} of {id} has a non-finite effect_sessions")]
    Effect {
        /// The record.
        id: RemedyId,
        /// The option.
        index: usize,
    },
    /// `accepted_option` does not index `options`.
    #[error("accepted_option {option} of {id} is not one of its {count} options")]
    AcceptedOption {
        /// The record.
        id: RemedyId,
        /// The index.
        option: u32,
        /// How many options there are.
        count: usize,
    },
    /// The summary is empty.
    #[error("{0} has an empty summary")]
    Summary(RemedyId),
}

impl Remedy {
    /// The most options a remedy offers (Remedies.md § Sizing: the smallest
    /// covering unit "plus at most one larger alternative").
    pub const MAX_OPTIONS: usize = 2;

    /// Checks the rules serde does not: one or two options with finite
    /// effects, an action named after the kind, an accepted option that
    /// exists, and a summary.
    pub fn validate(&self) -> Result<(), InvalidRemedy> {
        if self.options.is_empty() || self.options.len() > Self::MAX_OPTIONS {
            return Err(InvalidRemedy::OptionCount(
                self.id.clone(),
                self.options.len(),
            ));
        }
        if RemedyCategory::of_action(&self.action) != Some(self.kind) {
            return Err(InvalidRemedy::ActionKind {
                id: self.id.clone(),
                action: self.action.clone(),
                kind: self.kind,
            });
        }
        if let Some(index) =
            self.options.iter().position(|option| !option.effect_sessions.is_finite())
        {
            return Err(InvalidRemedy::Effect {
                id: self.id.clone(),
                index,
            });
        }
        if let Some(option) = self.accepted_option {
            if self.chosen_option().is_none() {
                return Err(InvalidRemedy::AcceptedOption {
                    id: self.id.clone(),
                    option,
                    count: self.options.len(),
                });
            }
        }
        if self.summary.trim().is_empty() {
            return Err(InvalidRemedy::Summary(self.id.clone()));
        }
        Ok(())
    }

    /// The accepted option, when one was accepted and it exists.
    pub fn chosen_option(&self) -> Option<&RemedyOption> {
        let index = usize::try_from(self.accepted_option?).ok()?;
        self.options.get(index)
    }
}

/// The SSE event name of a remedy's state change on the fleet event stream
/// ([`crate::fleet_balance::FLEET_EVENTS_PATH`]; Remedies.md § REST). Its
/// data is the whole [`Remedy`] after the change.
pub const REMEDY_EVENT: &str = "remedy";

/// The `status` value that asks [`FLEET_REMEDIES_PATH`] for the popup
/// projection ([`OfferedRemedy`]) instead of the full records.
pub const OFFERED_STATUS: &str = "offered";

/// The body of `GET /api/v1/fleet/remedies`: `{"items": [...]}`, in rank
/// order. The items are [`OfferedRemedy`] for `?status=offered` and
/// [`Remedy`] otherwise.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemedyItems<T> {
    /// The remedies, highest rank first.
    pub items: Vec<T>,
}

/// One offered remedy as the Fleet popup and the WebUI list it
/// (`GET /api/v1/fleet/remedies?status=offered`; Fleet-Summary.md, gap G5;
/// the popup's fixtures `specs/Fleet-Balance/fixtures/*/fleet-remedies.*.json`).
///
/// Never a price (Remedies.md § Prices: prices appear only on the remedy's
/// offer page and in `ah fleet remedy show`), so the projection carries no
/// options at all.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OfferedRemedy {
    /// The remedy's id. A plain string, not a [`RemedyId`]: the server's
    /// own records are `rem_<ulid>`, but the shared popup fixtures use
    /// readable ids (`rem_delegate`), and a reader must take both.
    pub id: String,
    /// The resource it grows, or `release`.
    pub kind: RemedyCategory,
    /// The catalogue action.
    pub action: String,
    /// The capacity pool it serves.
    pub pool: String,
    /// The summary line.
    pub summary: String,
    /// Whether the popup can accept it in place.
    pub runs_inline: bool,
    /// Where a presentation opens it; `null` until the remedy page is
    /// specified (agent-upgrades 2026-12-09, question I).
    #[serde(deserialize_with = "required_nullable::deserialize")]
    pub href: Option<String>,
}

impl From<&Remedy> for OfferedRemedy {
    fn from(remedy: &Remedy) -> Self {
        Self {
            id: remedy.id.to_string(),
            kind: remedy.kind,
            action: remedy.action.clone(),
            pool: remedy.pool.clone(),
            summary: remedy.summary.clone(),
            runs_inline: remedy.runs_inline,
            href: remedy.href.clone(),
        }
    }
}

/// The body of `POST /api/v1/fleet/remedies/{id}/dismiss` (Remedies.md
/// § REST): `{"snooze": "24h"}`, `{"rule": true}`, or `{}` for the default
/// snooze (`fleet.balance.remedies.snooze`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DismissRemedyRequest {
    /// How long the same action stays unoffered for the same pool: a whole
    /// number and a unit, `s`, `m`, `h` or `d` (`24h`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snooze: Option<String>,
    /// "Don't suggest this again": a standing rule instead of a snooze.
    #[serde(default)]
    pub rule: bool,
}

/// The longest snooze a dismissal may ask for.
pub const MAX_SNOOZE_DAYS: i64 = 365;

/// A `snooze` that is not a positive whole number of `s`, `m`, `h` or `d`
/// up to [`MAX_SNOOZE_DAYS`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "snooze takes a positive whole number and s, m, h or d, at most {MAX_SNOOZE_DAYS}d; got {0:?}"
)]
pub struct InvalidSnooze(pub String);

/// Parses a dismissal's `snooze` (`90m`, `24h`, `7d`).
pub fn parse_snooze(value: &str) -> Result<chrono::Duration, InvalidSnooze> {
    let invalid = || InvalidSnooze(value.to_string());
    let unit_at = value.len().checked_sub(1).ok_or_else(invalid)?;
    let (digits, unit) = value.split_at(unit_at);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid());
    }
    let amount: i64 = digits.parse().map_err(|_| invalid())?;
    let seconds_per_unit = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3_600,
        "d" => 86_400,
        _ => return Err(invalid()),
    };
    let seconds = amount.checked_mul(seconds_per_unit).ok_or_else(invalid)?;
    if seconds <= 0 || seconds > MAX_SNOOZE_DAYS * 86_400 {
        return Err(invalid());
    }
    Ok(chrono::Duration::seconds(seconds))
}

/// The filters of `GET /api/v1/fleet/remedies?status=&kind=`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RemedyQuery {
    /// Only this status.
    pub status: Option<RemedyStatus>,
    /// Only this kind.
    pub kind: Option<RemedyCategory>,
}

/// A query `GET /api/v1/fleet/remedies` refuses.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct InvalidRemedyQuery(pub String);

impl RemedyQuery {
    /// Parses the raw query string. Strict, as `detail` of the balance is:
    /// an unknown status or kind, an empty value or a repeated key is
    /// refused rather than ignored, so a misspelt filter is not read as "no
    /// remedies". Other keys are ignored.
    pub fn parse(raw_query: Option<&str>) -> Result<Self, InvalidRemedyQuery> {
        let mut query = Self::default();
        let mut seen_status = false;
        let mut seen_kind = false;
        for (key, value) in url::form_urlencoded::parse(raw_query.unwrap_or("").as_bytes()) {
            match key.as_ref() {
                "status" => {
                    if std::mem::replace(&mut seen_status, true) {
                        return Err(InvalidRemedyQuery("status is given more than once".into()));
                    }
                    query.status = Some(
                        RemedyStatus::ALL
                            .into_iter()
                            .find(|status| status.as_str() == value)
                            .ok_or_else(|| {
                                InvalidRemedyQuery(format!(
                                    "status {value:?} is not a remedy status"
                                ))
                            })?,
                    );
                }
                "kind" => {
                    if std::mem::replace(&mut seen_kind, true) {
                        return Err(InvalidRemedyQuery("kind is given more than once".into()));
                    }
                    query.kind = Some(
                        RemedyCategory::ALL
                            .into_iter()
                            .find(|kind| kind.as_str() == value)
                            .ok_or_else(|| {
                                InvalidRemedyQuery(format!("kind {value:?} is not a remedy kind"))
                            })?,
                    );
                }
                _ => {}
            }
        }
        Ok(query)
    }

    /// Whether the popup projection is asked for (`status=offered`).
    pub fn wants_offered_projection(&self) -> bool {
        self.status == Some(RemedyStatus::Offered)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn record() -> serde_json::Value {
        json!({
            "id": "rem_01JD0000000000000000000004",
            "kind": "compute",
            "action": "compute.rent_managed",
            "pool": "any",
            "condition": "balance:deficit:any:compute",
            "options": [
                {"effect_sessions": 4.0, "time_to_effect_seconds": 600,
                 "price": {"amount": 1.2, "currency": "USD", "source": "price-book",
                           "fetched_at": "2026-12-09T10:00:00Z"},
                 "detail": {"machine_class": "16-core"}},
                {"effect_sessions": 8.0, "time_to_effect_seconds": 600,
                 "price": {"amount": null, "currency": "USD", "source": "price-book",
                           "fetched_at": null},
                 "detail": {"machine_class": "32-core"}}
            ],
            "autonomy": "prepare",
            "status": "accepted",
            "accepted_by": {"kind": "person", "id": "user_1"},
            "accepted_option": 0,
            "accepted_at": "2026-12-09T10:05:00Z",
            "evidence": [{"kind": "executor", "id": "rent-01"}],
            "created_at": "2026-12-09T10:00:00Z",
            "updated_at": "2026-12-09T10:05:00Z",
            "summary": "Get more throughput by renting a managed 16-core machine for 4h",
            "runs_inline": false,
            "href": null
        })
    }

    #[test]
    fn a_record_round_trips_and_validates() {
        let value = record();
        let remedy: Remedy = serde_json::from_value(value.clone()).expect("record reads");
        remedy.validate().expect("record is valid");
        assert_eq!(remedy.chosen_option().map(|o| o.effect_sessions), Some(4.0));
        assert_eq!(serde_json::to_value(&remedy).expect("writes"), value);
    }

    #[test]
    fn nullable_fields_are_required_and_unknown_fields_refused() {
        for field in ["accepted_by", "accepted_option", "accepted_at", "href"] {
            let mut value = record();
            if let Some(object) = value.as_object_mut() {
                object.remove(field);
            }
            assert!(
                serde_json::from_value::<Remedy>(value).is_err(),
                "{field} must be present"
            );
        }
        let mut value = record();
        value["price"] = json!(10);
        assert!(serde_json::from_value::<Remedy>(value).is_err());
        let mut value = record();
        value["status"] = json!("snoozed");
        assert!(serde_json::from_value::<Remedy>(value).is_err());
    }

    #[test]
    fn remedy_ids_are_rem_ulids_ordered_by_time() {
        let early = RemedyId::from_parts(1_000, [0xff; 10]);
        let late = RemedyId::from_parts(2_000, [0; 10]);
        assert!(early < late);
        assert_eq!(RemedyId::parse(early.as_str()), Ok(early.clone()));
        assert_eq!(early.as_str().len(), 30);
        for bad in [
            "rem_01JD000000000000000000000",
            "rem_81JD0000000000000000000000",
            "rem_01JD000000000000000000000I",
            "01JD0000000000000000000004",
            "rem_01jd0000000000000000000004",
        ] {
            assert!(RemedyId::parse(bad).is_err(), "{bad} refused");
        }
    }

    #[test]
    fn validate_refuses_broken_records() {
        let base: Remedy = serde_json::from_value(record()).expect("record reads");
        let mut none = base.clone();
        none.options.clear();
        assert!(matches!(
            none.validate(),
            Err(InvalidRemedy::OptionCount(_, 0))
        ));
        let mut three = base.clone();
        // The record has two options; a third is one too many.
        three.options.push(three.options[0].clone());
        assert!(matches!(
            three.validate(),
            Err(InvalidRemedy::OptionCount(_, 3))
        ));
        let mut wrong_kind = base.clone();
        wrong_kind.kind = RemedyCategory::Inference;
        assert!(matches!(
            wrong_kind.validate(),
            Err(InvalidRemedy::ActionKind { .. })
        ));
        let mut no_option = base.clone();
        no_option.accepted_option = Some(2);
        assert!(matches!(
            no_option.validate(),
            Err(InvalidRemedy::AcceptedOption {
                option: 2,
                count: 2,
                ..
            })
        ));
        let mut nan = base.clone();
        nan.options[1].effect_sessions = f64::NAN;
        assert!(matches!(
            nan.validate(),
            Err(InvalidRemedy::Effect { index: 1, .. })
        ));
        let mut blank = base;
        blank.summary = "  ".into();
        assert!(matches!(blank.validate(), Err(InvalidRemedy::Summary(_))));
    }

    #[test]
    fn categories_follow_action_prefixes() {
        assert_eq!(
            RemedyCategory::of_action("operator.away_work"),
            Some(RemedyCategory::Operator)
        );
        assert_eq!(RemedyCategory::of_action("release."), None);
        assert_eq!(RemedyCategory::of_action("plan"), None);
        assert_eq!(RemedyCategory::of_action("disk.reclaim"), None);
    }

    /// Every key anywhere in `value`.
    fn keys_of(value: &serde_json::Value, out: &mut Vec<String>) {
        match value {
            serde_json::Value::Object(map) => {
                for (key, inner) in map {
                    out.push(key.clone());
                    keys_of(inner, out);
                }
            }
            serde_json::Value::Array(items) => items.iter().for_each(|item| keys_of(item, out)),
            _ => {}
        }
    }

    /// Remedies.md § Prices: "They never appear in the popup". The
    /// projection of a priced remedy has the popup's seven fields and no
    /// price, option, amount or currency anywhere.
    #[test]
    fn the_offered_projection_has_the_popup_fields_and_no_price() {
        let remedy: Remedy = serde_json::from_value(record()).expect("record reads");
        assert!(
            remedy.options.iter().any(|option| option.price.is_some()),
            "a priced remedy"
        );
        let offered = serde_json::to_value(OfferedRemedy::from(&remedy)).expect("writes");
        let top: Vec<&str> =
            offered.as_object().expect("object").keys().map(String::as_str).collect();
        assert_eq!(
            top,
            vec![
                "action",
                "href",
                "id",
                "kind",
                "pool",
                "runs_inline",
                "summary"
            ]
        );
        let mut keys = Vec::new();
        keys_of(&offered, &mut keys);
        for forbidden in [
            "price",
            "options",
            "amount",
            "currency",
            "source",
            "fetched_at",
        ] {
            assert!(
                !keys.iter().any(|key| key == forbidden),
                "{forbidden} in {offered}"
            );
        }
        assert!(!offered.to_string().contains("1.2"), "no amount: {offered}");
        assert_eq!(offered["href"], serde_json::Value::Null);
    }

    /// The popup fixtures' ids are readable (`rem_delegate`), not ULIDs; the
    /// projection reads them as they are.
    #[test]
    fn the_offered_projection_reads_the_popup_fixture_ids() {
        let item: OfferedRemedy = serde_json::from_value(json!({
            "id": "rem_delegate", "kind": "operator", "action": "operator.delegate",
            "pool": "any", "summary": "Make Agent Harbor more autonomous", "runs_inline": false,
            "href": "/settings"
        }))
        .expect("a fixture item reads");
        assert_eq!(item.id, "rem_delegate");
        assert!(
            RemedyId::parse(&item.id).is_err(),
            "and it is not a server id"
        );
    }

    #[test]
    fn a_free_option_has_one_spelling_and_accepted_by_is_strict() {
        let mut value = record();
        value["options"][0]["price"] = serde_json::Value::Null;
        let remedy: Remedy = serde_json::from_value(value.clone()).expect("a null price reads");
        assert_eq!(remedy.options[0].price, None);
        assert_eq!(
            serde_json::to_value(&remedy).expect("writes"),
            value,
            "null is written back"
        );
        if let Some(option) = value["options"][0].as_object_mut() {
            option.remove("price");
        }
        assert!(
            serde_json::from_value::<Remedy>(value).is_err(),
            "an absent price is refused"
        );
        assert!(
            serde_json::from_value::<AcceptedBy>(json!({"kind": "person", "id": "u", "x": 1}))
                .is_err(),
            "an unknown key of accepted_by is refused"
        );
    }

    #[test]
    fn snoozes_and_queries_are_strict() {
        assert_eq!(parse_snooze("24h"), Ok(chrono::Duration::hours(24)));
        assert_eq!(parse_snooze("7d"), Ok(chrono::Duration::days(7)));
        assert_eq!(parse_snooze("90m"), Ok(chrono::Duration::minutes(90)));
        for bad in [
            "",
            "h",
            "0h",
            "-1h",
            "24",
            "24H",
            "1.5h",
            "366d",
            "99999999999999999d",
        ] {
            assert!(parse_snooze(bad).is_err(), "{bad:?} refused");
        }
        assert_eq!(
            RemedyQuery::parse(Some("status=offered&kind=compute")),
            Ok(RemedyQuery {
                status: Some(RemedyStatus::Offered),
                kind: Some(RemedyCategory::Compute)
            })
        );
        assert_eq!(RemedyQuery::parse(None), Ok(RemedyQuery::default()));
        for bad in [
            "status=snoozed",
            "status=",
            "kind=disk",
            "status=offered&status=done",
        ] {
            assert!(RemedyQuery::parse(Some(bad)).is_err(), "{bad} refused");
        }
    }
}
