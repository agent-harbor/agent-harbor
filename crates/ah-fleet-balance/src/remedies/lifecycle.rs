// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Remedies.md § Lifecycle as one pure function, [`transition`]: the
//! current status, an event and the clock give the next status or a typed
//! refusal. [`apply`] runs it on a record and keeps the record's other
//! fields (`updated_at`, `accepted_by`, `accepted_option`) in step.
//!
//! The edges are the diagram's. Those added after the operator's approval
//! of 2026-11-26 were then approved by the operator on 2026-12-10
//! (Remedies.md, status note):
//!
//! - `offered → proposed`, ranking out under the same id (2026-11-30);
//! - `in_progress → dismissed` and `waiting_on_person → dismissed`, the
//!   person declining, and `waiting_on_person → failed` on a cancelled or
//!   expired request (2026-11-30);
//! - `done → inconclusive`, an action's own verification (2026-12-05).
//!
//! Still provisional (agent-upgrades 2026-12-09; awaiting the operator):
//!
//! - `proposed → expired`, a proposed remedy whose condition clears
//!   (2026-11-30, not among the approved amendments);
//! - `accepted → failed`, which the diagram lacks: provisioning can fail
//!   before any step starts (agent-upgrades 2026-12-09, question D).
//!
//! Also decided on 2026-12-09, provisional likewise (agent-upgrades
//! 2026-12-09; awaiting the operator): a condition that clears after
//! acceptance does not end the remedy (it runs to its end), and terminal
//! states stay terminal: offering the action again makes a new record
//! ([`super::kind::reoffer_after`]).

use ah_rest_api_contract::fleet_remedies::{AcceptedBy, Remedy, RemedyStatus};
use chrono::{DateTime, Utc};

/// What happens to a remedy (the labels of the § Lifecycle diagram).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemedyEvent {
    /// `proposed → offered`: ranked into the top offers.
    RankedIn,
    /// `offered → proposed`: ranked out of the top offers while its
    /// condition holds; it keeps its id (approved by the operator
    /// 2026-12-10).
    RankedOut,
    /// `proposed | offered → expired`: its condition clears. From
    /// `proposed`, and the refusal once accepted (an accepted remedy runs to
    /// its end), are provisional (agent-upgrades 2026-12-09; awaiting the
    /// operator).
    ConditionCleared,
    /// `offered → accepted`: a person accepts it, or a policy admits it.
    Accepted {
        /// Who accepted it.
        by: AcceptedBy,
        /// The index of the accepted option.
        option: u32,
    },
    /// `offered → dismissed`: a person dismisses the offer.
    Dismissed,
    /// `accepted → in_progress`: work on it starts.
    Started,
    /// `in_progress → waiting_on_person`: a step only a person can take
    /// raised a durable request.
    NeedsPerson,
    /// `waiting_on_person → in_progress`: the request completed.
    RequestCompleted,
    /// `in_progress | waiting_on_person → dismissed`: the person declines
    /// it, in the request or the conversation (approved by the operator
    /// 2026-12-10).
    Declined,
    /// `waiting_on_person → failed`: the request was cancelled (approved by
    /// the operator 2026-12-10).
    RequestCancelled,
    /// `waiting_on_person → failed`: the request expired (approved by the
    /// operator 2026-12-10).
    RequestExpired,
    /// `in_progress → done`: every step finished.
    StepsFinished,
    /// `accepted | in_progress → failed`. From `accepted` it is provisional
    /// (agent-upgrades 2026-12-09; awaiting the operator).
    Failed,
    /// `done → verified`: the pool's supply moved, or the action's own
    /// verification passed.
    Verified,
    /// `done → unverified`: the verification window passed without the
    /// move. Refused while `now` is before `window_ends_at`.
    WindowPassed {
        /// When the verification window ends.
        window_ends_at: DateTime<Utc>,
    },
    /// `done → inconclusive`: the action's own verification could not
    /// judge (approved by the operator 2026-12-10).
    Inconclusive,
}

/// The variant of a [`RemedyEvent`], without its data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RemedyEventKind {
    /// [`RemedyEvent::RankedIn`].
    RankedIn,
    /// [`RemedyEvent::RankedOut`].
    RankedOut,
    /// [`RemedyEvent::ConditionCleared`].
    ConditionCleared,
    /// [`RemedyEvent::Accepted`].
    Accepted,
    /// [`RemedyEvent::Dismissed`].
    Dismissed,
    /// [`RemedyEvent::Started`].
    Started,
    /// [`RemedyEvent::NeedsPerson`].
    NeedsPerson,
    /// [`RemedyEvent::RequestCompleted`].
    RequestCompleted,
    /// [`RemedyEvent::Declined`].
    Declined,
    /// [`RemedyEvent::RequestCancelled`].
    RequestCancelled,
    /// [`RemedyEvent::RequestExpired`].
    RequestExpired,
    /// [`RemedyEvent::StepsFinished`].
    StepsFinished,
    /// [`RemedyEvent::Failed`].
    Failed,
    /// [`RemedyEvent::Verified`].
    Verified,
    /// [`RemedyEvent::WindowPassed`].
    WindowPassed,
    /// [`RemedyEvent::Inconclusive`].
    Inconclusive,
}

impl RemedyEventKind {
    /// Every event kind.
    pub const ALL: [Self; 16] = [
        Self::RankedIn,
        Self::RankedOut,
        Self::ConditionCleared,
        Self::Accepted,
        Self::Dismissed,
        Self::Started,
        Self::NeedsPerson,
        Self::RequestCompleted,
        Self::Declined,
        Self::RequestCancelled,
        Self::RequestExpired,
        Self::StepsFinished,
        Self::Failed,
        Self::Verified,
        Self::WindowPassed,
        Self::Inconclusive,
    ];
}

impl RemedyEvent {
    /// The event's variant.
    pub fn kind(&self) -> RemedyEventKind {
        match self {
            Self::RankedIn => RemedyEventKind::RankedIn,
            Self::RankedOut => RemedyEventKind::RankedOut,
            Self::ConditionCleared => RemedyEventKind::ConditionCleared,
            Self::Accepted { .. } => RemedyEventKind::Accepted,
            Self::Dismissed => RemedyEventKind::Dismissed,
            Self::Started => RemedyEventKind::Started,
            Self::NeedsPerson => RemedyEventKind::NeedsPerson,
            Self::RequestCompleted => RemedyEventKind::RequestCompleted,
            Self::Declined => RemedyEventKind::Declined,
            Self::RequestCancelled => RemedyEventKind::RequestCancelled,
            Self::RequestExpired => RemedyEventKind::RequestExpired,
            Self::StepsFinished => RemedyEventKind::StepsFinished,
            Self::Failed => RemedyEventKind::Failed,
            Self::Verified => RemedyEventKind::Verified,
            Self::WindowPassed { .. } => RemedyEventKind::WindowPassed,
            Self::Inconclusive => RemedyEventKind::Inconclusive,
        }
    }
}

/// Why a transition was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TransitionRefused {
    /// The record is terminal; nothing changes it again.
    #[error("a {from} remedy is final; {event:?} cannot change it")]
    Terminal {
        /// Its status.
        from: RemedyStatus,
        /// The refused event.
        event: RemedyEventKind,
    },
    /// The lifecycle has no such edge from this status.
    #[error("{event:?} does not apply to a {from} remedy")]
    NotAllowed {
        /// Its status.
        from: RemedyStatus,
        /// The refused event.
        event: RemedyEventKind,
    },
    /// `WindowPassed` before the window ended.
    #[error("the verification window is open until {window_ends_at} (now {now})")]
    WindowOpen {
        /// When the window ends.
        window_ends_at: DateTime<Utc>,
        /// The clock.
        now: DateTime<Utc>,
    },
}

/// The next status of a remedy in `current` on `event` at `now`
/// (Remedies.md § Lifecycle), or why there is none.
///
/// The clock judges the one time-bound edge: `done → unverified` is refused
/// until the verification window has ended.
pub fn transition(
    current: RemedyStatus,
    event: &RemedyEvent,
    now: DateTime<Utc>,
) -> Result<RemedyStatus, TransitionRefused> {
    use RemedyStatus as S;
    let kind = event.kind();
    if current.is_terminal() {
        return Err(TransitionRefused::Terminal {
            from: current,
            event: kind,
        });
    }
    let next = match (current, event) {
        (S::Proposed, RemedyEvent::RankedIn) => S::Offered,
        (S::Offered, RemedyEvent::RankedOut) => S::Proposed,
        (S::Proposed | S::Offered, RemedyEvent::ConditionCleared) => S::Expired,
        (S::Offered, RemedyEvent::Accepted { .. }) => S::Accepted,
        (S::Offered, RemedyEvent::Dismissed) => S::Dismissed,
        (S::Accepted, RemedyEvent::Started) => S::InProgress,
        (S::InProgress, RemedyEvent::NeedsPerson) => S::WaitingOnPerson,
        (S::WaitingOnPerson, RemedyEvent::RequestCompleted) => S::InProgress,
        (S::InProgress | S::WaitingOnPerson, RemedyEvent::Declined) => S::Dismissed,
        (S::WaitingOnPerson, RemedyEvent::RequestCancelled | RemedyEvent::RequestExpired) => {
            S::Failed
        }
        (S::InProgress, RemedyEvent::StepsFinished) => S::Done,
        (S::Accepted | S::InProgress, RemedyEvent::Failed) => S::Failed,
        (S::Done, RemedyEvent::Verified) => S::Verified,
        (S::Done, RemedyEvent::WindowPassed { window_ends_at }) => {
            if now < *window_ends_at {
                return Err(TransitionRefused::WindowOpen {
                    window_ends_at: *window_ends_at,
                    now,
                });
            }
            S::Unverified
        }
        (S::Done, RemedyEvent::Inconclusive) => S::Inconclusive,
        _ => {
            return Err(TransitionRefused::NotAllowed {
                from: current,
                event: kind,
            });
        }
    };
    Ok(next)
}

/// Why [`apply`] left a record unchanged.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ApplyRefused {
    /// The lifecycle refused the event.
    #[error(transparent)]
    Transition(#[from] TransitionRefused),
    /// `Accepted` named an option the remedy does not have.
    #[error("option {option} is not one of the remedy's {count} options")]
    NoSuchOption {
        /// The index.
        option: u32,
        /// How many there are.
        count: usize,
    },
    /// The clock is before the record's last change, so `updated_at` would
    /// go backwards.
    #[error("the clock {now} is before the remedy's last change {updated_at}")]
    ClockBehind {
        /// The clock.
        now: DateTime<Utc>,
        /// The record's `updated_at`.
        updated_at: DateTime<Utc>,
    },
}

/// Applies `event` to `remedy` at `now`: the status from [`transition`],
/// `updated_at = now`, and on acceptance `accepted_by`, `accepted_option`
/// and `accepted_at = now`. On a refusal the record is unchanged.
pub fn apply(
    remedy: &mut Remedy,
    event: &RemedyEvent,
    now: DateTime<Utc>,
) -> Result<RemedyStatus, ApplyRefused> {
    if now < remedy.updated_at {
        return Err(ApplyRefused::ClockBehind {
            now,
            updated_at: remedy.updated_at,
        });
    }
    let next = transition(remedy.status, event, now)?;
    if let RemedyEvent::Accepted { by, option } = event {
        let exists = usize::try_from(*option).is_ok_and(|index| index < remedy.options.len());
        if !exists {
            return Err(ApplyRefused::NoSuchOption {
                option: *option,
                count: remedy.options.len(),
            });
        }
        remedy.accepted_by = Some(by.clone());
        remedy.accepted_option = Some(*option);
        remedy.accepted_at = Some(now);
    }
    remedy.status = next;
    remedy.updated_at = now;
    Ok(next)
}
