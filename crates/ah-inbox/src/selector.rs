// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The order (crate docs) and the types it is computed over.

use std::cmp::{Ordering, Reverse};
use std::time::Duration;

use ah_domain_types::SessionPriority;
use ah_llm_cost::{CacheWarmth, ReachMargin, Stake, WarmthState, deadline_state};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// `inbox.boost-threshold`: the minimum stake, in base-input-token
/// equivalents, for a cache-warm boost.
pub const DEFAULT_BOOST_THRESHOLD: u64 = 25_000;
/// `inbox.local-boost-threshold`: the minimum expected prefill time, in
/// seconds, for a cache-warm boost on local inference.
pub const DEFAULT_LOCAL_BOOST_THRESHOLD_SECS: u64 = 10;
/// `inbox.recency-window`: how long a session that just stopped stays
/// boosted, in seconds.
pub const DEFAULT_RECENCY_WINDOW_SECS: u64 = 600;

/// What an inbox item waits on (`specs/Inbox-Prioritization.md`
/// § "Inbox Items"). Serialized in snake case, the spelling of
/// `ah inbox list --kind` and of the REST `kind` field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxItemKind {
    /// The agent asked a question and waits on the answer.
    BlockedQuestion,
    /// The agent's turn ended and it waits for instructions.
    EndedTurn,
    /// The agent waits on a permission decision.
    PermissionGate,
    /// The agent waits on a login.
    LoginRequest,
    /// The agent's own login expired, which ended its turn; the item goes to
    /// credential rotation (NI-AREQ3). The agent is stopped.
    LoginExpired,
    /// The agent waits on a person's approval of an irreversible outward step.
    ApprovalRequest,
    /// The agent asked for feedback and keeps working.
    AsyncFeedback,
    /// A hard spend circuit-breaker paused the session and a budget approval
    /// is needed (`specs/Spend-Circuit-Breakers.md` § "Smart Inbox
    /// Escalation & Notification Routing"). The session is parked, so its
    /// cache ages and the item can be boosted.
    BudgetApprovalRequired,
    /// A sudo or egress gate stopped one of the agent's commands: the agent
    /// is stopped on the gate.
    SecurityApproval,
    /// An AREQ the Manager proposed waits on a person's approval. The
    /// Manager's session keeps running, so no cache ages.
    AreqApproval,
    /// A command the agent started waits on a terminal prompt and was
    /// handed to a person.
    InteractiveCommand,
    /// A call's verdict the user has not yet confirmed or discarded. No
    /// agent waits on it, so no cache ages.
    CallVerdict,
    /// A rough note the user has not reviewed yet. No agent waits on it, so
    /// no cache ages, and no session raised it.
    UnreviewedNote,
}

impl InboxItemKind {
    /// Every kind, in the table's order.
    pub const ALL: [InboxItemKind; 13] = [
        InboxItemKind::BlockedQuestion,
        InboxItemKind::EndedTurn,
        InboxItemKind::PermissionGate,
        InboxItemKind::LoginRequest,
        InboxItemKind::LoginExpired,
        InboxItemKind::ApprovalRequest,
        InboxItemKind::AsyncFeedback,
        InboxItemKind::BudgetApprovalRequired,
        InboxItemKind::SecurityApproval,
        InboxItemKind::AreqApproval,
        InboxItemKind::InteractiveCommand,
        InboxItemKind::CallVerdict,
        InboxItemKind::UnreviewedNote,
    ];

    /// Whether the agent is stopped while the item waits. Only a stopped
    /// session lets its cache age (a working agent keeps refreshing its
    /// prefix), so only these items can be boosted
    /// (`specs/Inbox-Prioritization.md` § Inbox Items, "Cache at risk").
    pub fn agent_stopped(self) -> bool {
        !matches!(
            self,
            InboxItemKind::AsyncFeedback
                | InboxItemKind::AreqApproval
                | InboxItemKind::CallVerdict
                | InboxItemKind::UnreviewedNote
        )
    }

    /// Whether the item is something the user keeps, not an agent's wait:
    /// no agent waits on it at all (a call's verdict, a rough note). Its
    /// explanation says only how long it has waited; the server names the
    /// item before it (`specs/Inbox-Prioritization.md` § Inbox Items, "What
    /// it shows").
    pub fn awaits_no_agent(self) -> bool {
        matches!(
            self,
            InboxItemKind::CallVerdict | InboxItemKind::UnreviewedNote
        )
    }

    /// The kind's wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            InboxItemKind::BlockedQuestion => "blocked_question",
            InboxItemKind::EndedTurn => "ended_turn",
            InboxItemKind::PermissionGate => "permission_gate",
            InboxItemKind::LoginRequest => "login_request",
            InboxItemKind::LoginExpired => "login_expired",
            InboxItemKind::ApprovalRequest => "approval_request",
            InboxItemKind::AsyncFeedback => "async_feedback",
            InboxItemKind::BudgetApprovalRequired => "budget_approval_required",
            InboxItemKind::SecurityApproval => "security_approval",
            InboxItemKind::AreqApproval => "areq_approval",
            InboxItemKind::InteractiveCommand => "interactive_command",
            InboxItemKind::CallVerdict => "call_verdict",
            InboxItemKind::UnreviewedNote => "unreviewed_note",
        }
    }
}

/// One item waiting for the operator, as the caller collected it.
#[derive(Debug, Clone, PartialEq)]
pub struct InboxCandidate {
    /// The item's id, stable while it waits.
    pub id: String,
    /// The session the item belongs to; `None` for an item no session
    /// raised (an unreviewed note).
    pub session_id: Option<String>,
    pub kind: InboxItemKind,
    /// The session's user-set level.
    pub priority: SessionPriority,
    /// When the item entered the inbox. For an item whose agent is stopped
    /// this is when the agent stopped, which the recency boost measures
    /// from; for an async feedback request, when it was asked.
    pub entered_at: DateTime<Utc>,
    /// The session's warmth estimate, stake included; `None` when nothing
    /// was observed to estimate from.
    pub warmth: Option<CacheWarmth>,
    /// A question a running agent is blocked on now (a `blocked_question`
    /// whose agent process is live). Such items come before every other item,
    /// whatever their level: answering one unblocks a running agent
    /// (`specs/Inbox-Prioritization.md` § "Live blocking questions").
    pub live_blocking: bool,
}

/// The selector's options (`specs/Inbox-Prioritization.md`
/// § "Configuration", the `inbox.*` keys).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectorConfig {
    /// `inbox.cache-boost`: apply the cache-warm boost at all.
    pub cache_boost: bool,
    /// `inbox.boost-threshold`, in base-input-token equivalents.
    pub boost_threshold: u64,
    /// `inbox.local-boost-threshold`: the prefill time local inference needs
    /// for a cache-warm boost.
    pub local_boost_threshold: Duration,
    /// `inbox.recency-window`; `None` when `off`.
    pub recency_window: Option<Duration>,
    /// `inbox.reach-margin`.
    pub reach_margin: ReachMargin,
}

impl Default for SelectorConfig {
    fn default() -> Self {
        Self {
            cache_boost: true,
            boost_threshold: DEFAULT_BOOST_THRESHOLD,
            local_boost_threshold: Duration::from_secs(DEFAULT_LOCAL_BOOST_THRESHOLD_SECS),
            recency_window: Some(Duration::from_secs(DEFAULT_RECENCY_WINDOW_SECS)),
            reach_margin: ReachMargin::Auto,
        }
    }
}

/// Why an item is boosted. Serialized in snake case (`cache_warm`,
/// `recent`), the REST `boost.reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BoostReason {
    /// The cache is warm and the stake is at or above the threshold.
    CacheWarm,
    /// The agent stopped within the recency window.
    Recent,
}

/// One reason an item is boosted, and when it ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Boost {
    pub reason: BoostReason,
    /// When the boost ends: the cache deadline minus the reach margin, or the
    /// stop time plus the recency window. `None` for a cache boost on a
    /// `capacity` surface (local inference), which has no deadline: it lasts
    /// until another session uses the model.
    pub until: Option<DateTime<Utc>>,
}

/// An item in its place in the order.
#[derive(Debug, Clone, PartialEq)]
pub struct RankedItem {
    pub candidate: InboxCandidate,
    /// 1-based position in the order.
    pub position: usize,
    /// The level the item is ordered at: its priority, raised one step while
    /// boosted, never to `urgent`.
    pub effective_priority: SessionPriority,
    /// Every reason the item is boosted now; empty when it is not.
    pub boosts: Vec<Boost>,
    /// The cache's state at the selector's `now` under its reach margin;
    /// `None` when there is no estimate.
    pub cache_state: Option<WarmthState>,
    /// The one-line explanation of the item's place.
    pub explanation: String,
}

impl RankedItem {
    /// Whether any boost applies.
    pub fn boosted(&self) -> bool {
        !self.boosts.is_empty()
    }

    /// Whether the boost raised the item's level (it does not for `high`).
    pub fn raised(&self) -> bool {
        self.effective_priority != self.candidate.priority
    }

    /// The boost's deadline: the later end of its reasons (§ "Order": "a
    /// session with both reasons uses the later one"). `None` when the item
    /// is not boosted or a boost has no end.
    pub fn boost_deadline(&self) -> Option<DateTime<Utc>> {
        boost_deadline(&self.boosts)
    }
}

/// Order `candidates` at `now`.
pub fn rank(
    candidates: impl IntoIterator<Item = InboxCandidate>,
    config: &SelectorConfig,
    now: DateTime<Utc>,
) -> Vec<RankedItem> {
    let mut ranked: Vec<RankedItem> =
        candidates.into_iter().map(|candidate| place(candidate, config, now)).collect();
    ranked.sort_by(order);
    for (index, item) in ranked.iter_mut().enumerate() {
        item.position = index + 1;
        item.explanation = crate::explain::explanation(item, now);
    }
    ranked
}

/// The earliest instant after `now` at which the order or an explanation of
/// `ranked` changes on its own: a boost ends, a warm cache starts expiring, an
/// expiring one goes cold. `None` when nothing is timed.
///
/// Explanations also count minutes ("stopped 2 minutes ago") and seconds
/// ("3:12 left"); those are rendered by clients from the item's times and do
/// not count as changes here.
pub fn next_change(
    ranked: &[RankedItem],
    config: &SelectorConfig,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    let mut next = None::<DateTime<Utc>>;
    let mut consider = |at: DateTime<Utc>| {
        if at > now {
            next = Some(next.map_or(at, |next| next.min(at)));
        }
    };
    for item in ranked {
        // A recency boost ends at its end; a cache boost ends with the warm
        // state, which the cache branch below reports.
        for boost in &item.boosts {
            if let (BoostReason::Recent, Some(until)) = (boost.reason, boost.until) {
                consider(until);
            }
        }
        let Some(warmth) = &item.candidate.warmth else {
            continue;
        };
        let Some(deadline) = warmth.deadline else {
            continue;
        };
        match item.cache_state {
            Some(WarmthState::Warm) => {
                // It reads expiring from the first instant the margin is not
                // left (`deadline_state`).
                let margin = config.reach_margin.secs_for(warmth.ttl_secs.unwrap_or(0));
                consider(deadline - seconds(margin) + chrono::Duration::milliseconds(1));
            }
            Some(WarmthState::Expiring) => consider(deadline),
            _ => {}
        }
    }
    next
}

/// The later end of `boosts`; `None` when there is none or one is open.
fn boost_deadline(boosts: &[Boost]) -> Option<DateTime<Utc>> {
    if boosts.is_empty() || boosts.iter().any(|boost| boost.until.is_none()) {
        return None;
    }
    boosts.iter().filter_map(|boost| boost.until).max()
}

fn seconds(secs: u64) -> chrono::Duration {
    chrono::Duration::seconds(i64::try_from(secs).unwrap_or(i64::MAX))
}

fn chrono_duration(duration: Duration) -> chrono::Duration {
    chrono::Duration::from_std(duration).unwrap_or(chrono::Duration::MAX)
}

/// The cache's state at `now`: a warm or expiring estimate is re-read under
/// the selector's reach margin (the estimate was computed at another time);
/// the other states stand. A cache without a deadline (a `capacity`
/// surface) keeps the state it was estimated with.
fn cache_state(warmth: &CacheWarmth, margin: ReachMargin, now: DateTime<Utc>) -> WarmthState {
    match (warmth.state, warmth.deadline) {
        (WarmthState::Warm | WarmthState::Expiring, Some(deadline)) => {
            deadline_state(deadline, warmth.ttl_secs.unwrap_or(0), margin, now)
        }
        (state, _) => state,
    }
}

/// Whether the stake is large enough for a cache-warm boost: the threshold
/// `cache-deadline` timing also gates on (`specs/Inbox-Prioritization.md`
/// § "Deadline-anchored timing").
pub fn stake_qualifies(stake: Option<Stake>, config: &SelectorConfig) -> bool {
    match stake {
        Some(Stake::TokenEquivalents(tokens)) => tokens >= config.boost_threshold,
        Some(Stake::PrefillSeconds(secs)) => {
            secs.is_finite() && secs >= config.local_boost_threshold.as_secs_f64()
        }
        None => false,
    }
}

/// The item's boosts and level at `now`, before it is placed in the order.
fn place(candidate: InboxCandidate, config: &SelectorConfig, now: DateTime<Utc>) -> RankedItem {
    let cache_state = candidate
        .warmth
        .as_ref()
        .map(|warmth| cache_state(warmth, config.reach_margin, now));
    let mut boosts = Vec::new();
    if candidate.kind.agent_stopped() {
        let qualifying = match (config.cache_boost, cache_state, candidate.warmth.as_ref()) {
            (true, Some(WarmthState::Warm), Some(warmth))
                if stake_qualifies(warmth.stake, config) =>
            {
                Some(warmth)
            }
            _ => None,
        };
        if let Some(warmth) = qualifying {
            let until = warmth.deadline.map(|deadline| {
                deadline - seconds(config.reach_margin.secs_for(warmth.ttl_secs.unwrap_or(0)))
            });
            // The boost holds exactly while the cache reads warm
            // (`deadline_state`), so the line and the boost never disagree;
            // it reads expiring from 1 ms after `until`.
            boosts.push(Boost {
                reason: BoostReason::CacheWarm,
                until,
            });
        }
        if let Some(window) = config.recency_window {
            let until = candidate.entered_at + chrono_duration(window);
            if now < until {
                boosts.push(Boost {
                    reason: BoostReason::Recent,
                    until: Some(until),
                });
            }
        }
    }
    let effective_priority = match (boosts.is_empty(), candidate.priority) {
        (false, SessionPriority::Low) => SessionPriority::Normal,
        (false, SessionPriority::Normal) => SessionPriority::High,
        // A boost never reaches urgent: high stays high, marked boosted.
        (_, level) => level,
    };
    RankedItem {
        candidate,
        position: 0,
        effective_priority,
        boosts,
        cache_state,
        explanation: String::new(),
    }
}

/// The stake as a total-order key: token equivalents first, then prefill
/// time (the two never mix on one surface; ordering them apart keeps the
/// comparison total).
fn stake_key(item: &RankedItem) -> (u64, u64) {
    match item.candidate.warmth.as_ref().and_then(|warmth| warmth.stake) {
        Some(Stake::TokenEquivalents(tokens)) => (tokens, 0),
        Some(Stake::PrefillSeconds(secs)) if secs.is_finite() && secs > 0.0 => {
            // Milliseconds of prefill, saturating.
            (0, (secs * 1000.0).min(u64::MAX as f64) as u64)
        }
        _ => (0, 0),
    }
}

/// The selector's order (crate docs, rules 0 and 2 to 6), then the item id so the
/// order is total and independent of the input order.
fn order(a: &RankedItem, b: &RankedItem) -> Ordering {
    // An open-ended boost sorts after every timed one.
    let deadline_key = |item: &RankedItem| {
        let deadline = item.boost_deadline();
        (deadline.is_none(), deadline)
    };
    b.candidate
        .live_blocking
        .cmp(&a.candidate.live_blocking)
        .then_with(|| b.effective_priority.cmp(&a.effective_priority))
        .then_with(|| b.boosted().cmp(&a.boosted()))
        .then_with(|| {
            if a.boosted() && b.boosted() {
                deadline_key(a).cmp(&deadline_key(b))
            } else {
                Ordering::Equal
            }
        })
        .then_with(|| b.candidate.kind.agent_stopped().cmp(&a.candidate.kind.agent_stopped()))
        .then_with(|| Reverse(stake_key(a)).cmp(&Reverse(stake_key(b))))
        .then_with(|| a.candidate.entered_at.cmp(&b.candidate.entered_at))
        .then_with(|| a.candidate.id.cmp(&b.candidate.id))
}
