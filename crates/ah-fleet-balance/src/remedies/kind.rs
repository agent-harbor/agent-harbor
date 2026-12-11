// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What one catalogue action supplies ([`RemedyKind`]), and the rules every
//! action shares: building a new record ([`propose`]), its autonomy level
//! ([`resolve_autonomy`]), verification (Remedies.md § Lifecycle,
//! Verification; [`verify`]), the unverified ranking penalty
//! ([`unverified_penalty`]) and when an action may be offered again after a
//! record ended ([`reoffer_after`]).

use ah_rest_api_contract::fleet_remedies::{
    InvalidRemedy, Remedy, RemedyAutonomy, RemedyCategory, RemedyId, RemedyOption, RemedyStatus,
};
use chrono::{DateTime, Duration, Utc};

use super::RemedyConfig;
use super::lifecycle::RemedyEvent;

/// Which verify window an action uses (Remedies.md § Lifecycle,
/// Verification).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VerifyWindowClass {
    /// `fleet.balance.verify-window`, 2 hours by default.
    Standard,
    /// Campaigns, 24 hours by default.
    Campaign,
    /// Operator remedies, 7 days by default.
    Operator,
}

impl VerifyWindowClass {
    /// The window's length under `config`.
    pub fn window(self, config: &RemedyConfig) -> Duration {
        match self {
            Self::Standard => config.verify_window,
            Self::Campaign => config.verify_window_campaign,
            Self::Operator => config.verify_window_operator,
        }
    }
}

/// What an action's own verification concluded (Remedies.md § Lifecycle,
/// Verification: "An action's catalogue may define its own verification
/// instead").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OwnVerdict {
    /// Not judged yet; check again later.
    Pending,
    /// The action did what it should.
    Verified,
    /// The window ended and the action did not do it.
    Unverified,
    /// The window ended and the evidence cannot judge the action
    /// (Away-Hours.md § Lifecycle; approved by the operator 2026-12-10).
    Inconclusive,
}

/// The verify window of one record: from `done` for the action's window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifyWindow {
    /// When the record became `done`.
    pub starts_at: DateTime<Utc>,
    /// When the window ends.
    pub ends_at: DateTime<Utc>,
}

/// One catalogue action (`compute.rent_managed`, `operator.away_work`, …):
/// what it supplies to the shared remedy rules. Each action is implemented
/// by its own later plan; this crate implements none.
pub trait RemedyKind {
    /// What the action reads to build its offer and judge its artifact: the
    /// deficit, the catalogue, the fleet's accounts or executors, … Each
    /// action chooses its own.
    type Facts;

    /// The catalogue name, `<category>.<name>`.
    fn action(&self) -> &str;

    /// The summary line, outcome first (Remedies.md § The summary line):
    /// "Get more throughput by renting a managed 16-core machine for 4h".
    /// No price, at most about 100 characters.
    fn summary(&self, facts: &Self::Facts) -> String;

    /// One or two options sized to the deficit (Remedies.md § Sizing).
    fn options(&self, facts: &Self::Facts) -> Vec<RemedyOption>;

    /// Whether the record's artifact exists: "an account in rotation, an
    /// executor that has run a session, or ready work that has been
    /// counted" (Remedies.md § Lifecycle, Verification).
    fn artifact_exists(&self, remedy: &Remedy, facts: &Self::Facts) -> bool;

    /// The highest autonomy level the action supports (Remedies.md
    /// § Autonomy).
    fn highest_autonomy(&self) -> RemedyAutonomy;

    /// The level it runs at when the operator sets none; the highest unless
    /// the catalogue declares a lower default: the 2026-12-01 amendment of
    /// Remedies.md § Autonomy, approved by the operator 2026-12-10.
    fn default_autonomy(&self) -> RemedyAutonomy {
        self.highest_autonomy()
    }

    /// Which verify window applies: the operator window for `operator.*`
    /// actions, otherwise the standard one. A campaign overrides this.
    fn verify_window_class(&self) -> VerifyWindowClass {
        if RemedyCategory::of_action(self.action()) == Some(RemedyCategory::Operator) {
            VerifyWindowClass::Operator
        } else {
            VerifyWindowClass::Standard
        }
    }

    /// How long a dismissal suppresses the action for the pool;
    /// `fleet.balance.remedies.snooze` unless the catalogue says otherwise
    /// (Away-Hours.md: 7 days for `operator.away_work`).
    fn snooze(&self, config: &RemedyConfig) -> Duration {
        config.snooze
    }

    /// Whether the popup can accept it in place (Fleet-Summary.md, G5).
    fn runs_inline(&self) -> bool {
        false
    }

    /// The action's own verification, when its catalogue defines one;
    /// `None` (the default) applies the generic supply rule. The hook and its
    /// `inconclusive` end are the 2026-12-05 amendment, approved by the
    /// operator 2026-12-10.
    fn own_verification(
        &self,
        remedy: &Remedy,
        facts: &Self::Facts,
        window: VerifyWindow,
        now: DateTime<Utc>,
    ) -> Option<OwnVerdict> {
        let _ = (remedy, facts, window, now);
        None
    }
}

/// Why [`propose`] could not build a record.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum ProposeError {
    /// The action's name has no category.
    #[error("action {0:?} is not <category>.<name>")]
    Action(String),
    /// The record the action built breaks a rule of the record.
    #[error(transparent)]
    Invalid(#[from] InvalidRemedy),
    /// The operator's level is above the action's highest.
    #[error(transparent)]
    Autonomy(#[from] AutonomyRefused),
}

/// A level above the action's highest (Remedies.md § Autonomy: "a level
/// above the highest is refused").
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{action} supports at most {highest:?}; {configured:?} is refused")]
pub struct AutonomyRefused {
    /// The action.
    pub action: String,
    /// The operator's `fleet.balance.remedies.<action>.autonomy`.
    pub configured: RemedyAutonomy,
    /// The action's highest level.
    pub highest: RemedyAutonomy,
}

/// The level an action runs at: the operator's
/// `fleet.balance.remedies.<action>.autonomy` when set, refused above the
/// action's highest; otherwise the action's default (Remedies.md
/// § Autonomy). Whether an `execute` action may actually run unattended
/// (free or under a policy, reversible, granted) is decided when it is
/// admitted, not here.
pub fn resolve_autonomy<K: RemedyKind + ?Sized>(
    kind: &K,
    configured: Option<RemedyAutonomy>,
) -> Result<RemedyAutonomy, AutonomyRefused> {
    let highest = kind.highest_autonomy();
    match configured {
        Some(level) if level > highest => Err(AutonomyRefused {
            action: kind.action().to_string(),
            configured: level,
            highest,
        }),
        Some(level) => Ok(level),
        None => Ok(kind.default_autonomy().min(highest)),
    }
}

/// What the server knows of the place a new record goes.
#[derive(Debug, Clone)]
pub struct NewRemedy {
    /// The id, drawn by the caller (`RemedyId::from_parts`).
    pub id: RemedyId,
    /// The pool it serves.
    pub pool: String,
    /// The correlation id of what it answers.
    pub condition: String,
    /// The operator's level for the action, if set.
    pub configured_autonomy: Option<RemedyAutonomy>,
}

/// A new `proposed` record of `kind` (Remedies.md § The remedy record),
/// with the summary and options the action supplies, validated.
pub fn propose<K: RemedyKind + ?Sized>(
    kind: &K,
    facts: &K::Facts,
    new: NewRemedy,
    now: DateTime<Utc>,
) -> Result<Remedy, ProposeError> {
    let action = kind.action().to_string();
    let category =
        RemedyCategory::of_action(&action).ok_or_else(|| ProposeError::Action(action.clone()))?;
    let autonomy = resolve_autonomy(kind, new.configured_autonomy)?;
    let remedy = Remedy {
        id: new.id,
        kind: category,
        action,
        pool: new.pool,
        condition: new.condition,
        options: kind.options(facts),
        autonomy,
        status: RemedyStatus::Proposed,
        accepted_by: None,
        accepted_option: None,
        accepted_at: None,
        evidence: Vec::new(),
        created_at: now,
        updated_at: now,
        summary: kind.summary(facts),
        runs_inline: kind.runs_inline(),
        href: None,
    };
    remedy.validate()?;
    Ok(remedy)
}

/// The pool's supply at one sample, for the generic rule.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SupplySample {
    /// When it was sampled.
    pub at: DateTime<Utc>,
    /// The pool's supply of the resource the remedy grows, in sustainable
    /// sessions.
    pub supply: f64,
}

/// The pool's supply around one record, for the generic rule: its samples
/// from before the record was accepted to now.
///
/// The growth is measured from the supply at acceptance (approved by
/// agent-upgrades 2026-12-10, Remedies.md § Ranking, "Choices made in
/// implementation"): the latest sample at or before the record's
/// `accepted_at` is the baseline ([`baseline`]), so supply an action adds
/// while it is still in progress counts towards it.
#[derive(Debug, Clone, PartialEq)]
pub struct SupplyEvidence {
    /// The samples, in any order.
    pub samples: Vec<SupplySample>,
}

/// The supply `evidence` shows at `accepted_at`: its latest sample at or
/// before that time, or `None` when it has none that early.
pub fn baseline(evidence: &SupplyEvidence, accepted_at: DateTime<Utc>) -> Option<f64> {
    evidence
        .samples
        .iter()
        .filter(|sample| sample.at <= accepted_at)
        .max_by_key(|sample| sample.at)
        .map(|sample| sample.supply)
}

/// What [`verify`] concluded about a `done` record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VerificationOutcome {
    /// Not judged yet: the window is open and the move has not been seen.
    Pending,
    /// `done → verified`.
    Verified,
    /// `done → unverified`.
    Unverified,
    /// `done → inconclusive`; only an action's own verification ends here.
    Inconclusive,
}

impl VerificationOutcome {
    /// The lifecycle event for this outcome; `None` while pending.
    pub fn event(self, window: VerifyWindow) -> Option<RemedyEvent> {
        match self {
            Self::Pending => None,
            Self::Verified => Some(RemedyEvent::Verified),
            Self::Unverified => Some(RemedyEvent::WindowPassed {
                window_ends_at: window.ends_at,
            }),
            Self::Inconclusive => Some(RemedyEvent::Inconclusive),
        }
    }
}

/// Why [`verify`] could not judge a record.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum VerifyError {
    /// Only a `done` record is verified.
    #[error("{id} is {status}, not done")]
    NotDone {
        /// The record.
        id: RemedyId,
        /// Its status.
        status: RemedyStatus,
    },
    /// The record names no accepted option, so the generic rule has no
    /// `effect_sessions` to measure against.
    #[error("{0} has no accepted option to verify")]
    NoChosenOption(RemedyId),
    /// The generic rule measures growth; an option that does not grow the
    /// supply (a `release`) needs its action's own verification.
    #[error("{0}'s accepted option does not grow the supply; it needs its own verification")]
    NoGrowthToMeasure(RemedyId),
    /// The record has no `accepted_at`, or the evidence no sample from
    /// before it, so there is no baseline to measure the growth from.
    #[error("{0} has no supply sample from its acceptance to measure from")]
    NoBaseline(RemedyId),
}

/// Verifies a `done` record at `now` (Remedies.md § Lifecycle,
/// Verification). The verify window starts when the record became `done`,
/// which is its `updated_at`: a `done` record changes again only by its
/// verification, so the window cannot be shifted by the caller (verifier
/// finding F9).
///
/// An action with its own verification is judged by it alone: the supply
/// rule is not consulted, so an own verification that cannot judge ends
/// `inconclusive` even if the supply moved. Otherwise the generic rule: the
/// record is `verified` once its artifact exists and a sample inside the
/// window shows the supply grown by at least half the accepted option's
/// `effect_sessions` over the supply at acceptance ([`baseline`]);
/// `unverified` once the window has ended without that; `pending` before.
pub fn verify<K: RemedyKind + ?Sized>(
    kind: &K,
    remedy: &Remedy,
    facts: &K::Facts,
    supply: &SupplyEvidence,
    config: &RemedyConfig,
    now: DateTime<Utc>,
) -> Result<(VerificationOutcome, VerifyWindow), VerifyError> {
    if remedy.status != RemedyStatus::Done {
        return Err(VerifyError::NotDone {
            id: remedy.id.clone(),
            status: remedy.status,
        });
    }
    let done_at = remedy.updated_at;
    let window = VerifyWindow {
        starts_at: done_at,
        ends_at: done_at + kind.verify_window_class().window(config),
    };
    if let Some(verdict) = kind.own_verification(remedy, facts, window, now) {
        let outcome = match verdict {
            OwnVerdict::Pending => VerificationOutcome::Pending,
            OwnVerdict::Verified => VerificationOutcome::Verified,
            // `unverified` ends the window (the lifecycle refuses it
            // earlier): an own verification that says so before its window
            // ends is read as not judged yet.
            OwnVerdict::Unverified if now < window.ends_at => VerificationOutcome::Pending,
            OwnVerdict::Unverified => VerificationOutcome::Unverified,
            OwnVerdict::Inconclusive => VerificationOutcome::Inconclusive,
        };
        return Ok((outcome, window));
    }
    let option = remedy
        .chosen_option()
        .ok_or_else(|| VerifyError::NoChosenOption(remedy.id.clone()))?;
    if option.effect_sessions <= 0.0 {
        return Err(VerifyError::NoGrowthToMeasure(remedy.id.clone()));
    }
    let baseline = remedy
        .accepted_at
        .and_then(|accepted_at| baseline(supply, accepted_at))
        .ok_or_else(|| VerifyError::NoBaseline(remedy.id.clone()))?;
    let needed = option.effect_sessions / 2.0;
    let moved = supply.samples.iter().any(|sample| {
        sample.at >= window.starts_at
            && sample.at <= window.ends_at
            && sample.at <= now
            && sample.supply - baseline >= needed
    });
    let outcome = if moved && kind.artifact_exists(remedy, facts) {
        VerificationOutcome::Verified
    } else if now >= window.ends_at {
        VerificationOutcome::Unverified
    } else {
        VerificationOutcome::Pending
    };
    Ok((outcome, window))
}

/// Whether `action` is penalised in `pool`'s ranking (Remedies.md
/// § Lifecycle, Verification: "Unverified remedies lower the ranking of
/// their action for that pool until the next success"): its latest
/// verified-or-unverified record there ended `unverified`. `inconclusive`
/// is neither a failure nor a success and leaves the penalty as it was.
pub fn unverified_penalty(action: &str, pool: &str, history: &[Remedy]) -> bool {
    history
        .iter()
        .filter(|remedy| remedy.action == action && remedy.pool == pool)
        .filter(|remedy| {
            matches!(
                remedy.status,
                RemedyStatus::Verified | RemedyStatus::Unverified
            )
        })
        .max_by(|a, b| a.updated_at.cmp(&b.updated_at).then_with(|| a.id.cmp(&b.id)))
        .is_some_and(|latest| latest.status == RemedyStatus::Unverified)
}

/// When the same action may be offered again for the same pool after a
/// record, as a new record with a new id (agent-upgrades 2026-12-09:
/// terminal states stay terminal).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reoffer {
    /// The record is still open: no second record for its action and pool.
    WhileOpen,
    /// From this time on.
    From(DateTime<Utc>),
    /// A standing "Don't suggest this again" rule holds it back until the
    /// rule is removed.
    Never,
}

/// When a new record of `previous`'s action may be proposed for its pool.
///
/// A terminal record's `updated_at` is when it ended. The rules:
///
/// - `verified`, `failed`, `expired`, `unverified`: at once. An unverified
///   action is generated again (Away-Hours.md § Lifecycle) and ranks lower
///   through [`unverified_penalty`];
/// - `inconclusive`: one verify window after it ended ("offered again after
///   its window"; Away-Hours.md: "after the next span"). Provisional
///   (agent-upgrades 2026-12-09; awaiting the operator);
/// - `dismissed`: after `snooze` (Remedies.md § Delivery);
/// - whatever the end, never while a standing "Don't suggest this again"
///   rule for the action and pool holds.
pub fn reoffer_after(
    previous: &Remedy,
    window: Duration,
    snooze: Duration,
    standing_rule: bool,
) -> Reoffer {
    let ended = previous.updated_at;
    match previous.status {
        status if status.is_open() => Reoffer::WhileOpen,
        _ if standing_rule => Reoffer::Never,
        RemedyStatus::Dismissed => Reoffer::From(ended + snooze),
        RemedyStatus::Inconclusive => Reoffer::From(ended + window),
        _ => Reoffer::From(ended),
    }
}
