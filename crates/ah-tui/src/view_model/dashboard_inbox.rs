// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The server's inbox on the TUI dashboard (`specs/Inbox-Prioritization.md`
//! § "TUI dashboard"; milestone M7).
//!
//! The dashboard renders the order the server's next-item selector computed
//! (`GET /api/v1/inbox`) and never computes one of its own: the waiting
//! sessions' cards lead in the server's order, each with its priority chip,
//! its warmth indicator and its one-line explanation, and the other cards
//! follow in their own order. The chips and the live countdown are worded as
//! the WebUI words them (`webui/shared/src/viewmodel/inbox-vm.ts`), so the
//! two surfaces say the same thing about the same item.
//!
//! [`InboxApi`] is where the dashboard reads the inbox, changes a session's
//! priority (`PATCH /api/v1/sessions/{id}`) and sends the focused card's
//! viewing heartbeat (`PUT /api/v1/sessions/{id}/viewing`): the remote server's
//! REST API, or the local daemon's, which merges its fleet's inboxes into its
//! own.

use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_domain_types::SessionPriority;
use ah_rest_api_contract::{
    CacheWarmthConfidence, CacheWarmthState, InboxItem, InboxResponse, SessionCacheWarmth,
};
use async_trait::async_trait;
use chrono::{DateTime, Utc};

/// Where the dashboard reads the inbox, changes a session's priority and
/// says which session the operator is looking at.
#[async_trait]
pub trait InboxApi: Send + Sync {
    /// The items waiting for the operator, in the server's order.
    async fn inbox(&self) -> Result<InboxResponse, String>;

    /// Set `session_id`'s user-set priority.
    async fn set_priority(&self, session_id: &str, priority: SessionPriority)
    -> Result<(), String>;

    /// Send `session_id`'s viewing heartbeat (`PUT /api/v1/sessions/{id}/viewing`,
    /// `specs/REST-Service/API.md` § Viewing heartbeat): the operator is
    /// looking at the session's waiting item, so the Manager holds it.
    async fn viewing(&self, session_id: &str) -> Result<(), String>;

    /// The client attention reporter's transport (UI-Broker M1a), when this
    /// source reaches a server. `None` for sources that do not (fixtures).
    fn attention_api(&self) -> Option<Arc<dyn crate::attention::AttentionApi>> {
        None
    }
}

#[async_trait]
impl InboxApi for ah_rest_client::RestClient {
    async fn inbox(&self) -> Result<InboxResponse, String> {
        self.get_inbox().await.map_err(|error| error.to_string())
    }

    async fn set_priority(
        &self,
        session_id: &str,
        priority: SessionPriority,
    ) -> Result<(), String> {
        self.update_session_priority(session_id, priority)
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    async fn viewing(&self, session_id: &str) -> Result<(), String> {
        self.put_session_viewing(session_id).await.map_err(|error| error.to_string())
    }

    fn attention_api(&self) -> Option<Arc<dyn crate::attention::AttentionApi>> {
        Some(Arc::new(self.clone()))
    }
}

/// The dashboard's handle on an [`InboxApi`].
pub type InboxSource = Arc<dyn InboxApi>;

/// The level the keys `1`–`4` set, `urgent` to `low`, as in the WebUI inbox
/// (`specs/Inbox-Prioritization.md` § "Surfaces").
pub fn priority_for_key(ch: char) -> Option<SessionPriority> {
    match ch {
        '1' => Some(SessionPriority::Urgent),
        '2' => Some(SessionPriority::High),
        '3' => Some(SessionPriority::Normal),
        '4' => Some(SessionPriority::Low),
        _ => None,
    }
}

/// The priority chip's text, or `None` for `normal`: cards show a chip for
/// every level except `normal`.
pub fn priority_chip(level: SessionPriority) -> Option<&'static str> {
    match level {
        SessionPriority::Urgent => Some("Urgent"),
        SessionPriority::High => Some("High"),
        SessionPriority::Normal => None,
        SessionPriority::Low => Some("Low"),
    }
}

/// How a warmth chip is coloured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarmthTone {
    Warm,
    Expiring,
    Cold,
}

/// A warmth indicator: "warm 12m", "likely warm", "expiring", "cold".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WarmthChip {
    pub tone: WarmthTone,
    pub label: String,
}

/// `m:ss` below an hour, `h:mm:ss` from one; never negative.
pub fn format_countdown(left: chrono::Duration) -> String {
    let secs = left.num_seconds().max(0);
    let (hours, minutes, seconds) = (secs / 3600, (secs / 60) % 60, secs % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// `12m`, or `1h05m` from an hour, for the compact card indicator.
pub fn format_minutes_left(left: chrono::Duration) -> String {
    let minutes = left.num_minutes().max(0);
    if minutes < 60 {
        format!("{minutes}m")
    } else {
        format!("{}h{:02}m", minutes / 60, minutes % 60)
    }
}

/// The warmth chip at the server's `server_now`, or `None` when there is
/// nothing to say (no estimate, a neutral or unknown surface).
///
/// `compact` gives a card's indicator ("warm 12m"); otherwise the countdown
/// ("warm 3:12"). An `exact` or `estimated` deadline counts down; a `learned`
/// one is a fitted lifetime, not a timer, and shows no time left.
pub fn warmth_chip(
    warmth: Option<&SessionCacheWarmth>,
    server_now: DateTime<Utc>,
    compact: bool,
) -> Option<WarmthChip> {
    let warmth = warmth?;
    let left = warmth
        .deadline
        .filter(|_| warmth.confidence != CacheWarmthConfidence::Learned)
        .map(|deadline| deadline - server_now);
    let chip = |tone, label: String| Some(WarmthChip { tone, label });
    // The server's state was computed when it ordered the inbox; past the
    // deadline the cache is cold whatever it said.
    let timed_out = left.is_some_and(|left| left <= chrono::Duration::zero());
    match warmth.state {
        CacheWarmthState::Warm | CacheWarmthState::Expiring if timed_out => {
            chip(WarmthTone::Cold, "cold".to_string())
        }
        CacheWarmthState::Warm => match left {
            None => chip(WarmthTone::Warm, "likely warm".to_string()),
            Some(left) if compact => chip(
                WarmthTone::Warm,
                format!("warm {}", format_minutes_left(left)),
            ),
            Some(left) => chip(WarmthTone::Warm, format!("warm {}", format_countdown(left))),
        },
        CacheWarmthState::Expiring => match left {
            Some(left) if !compact => chip(
                WarmthTone::Expiring,
                format!("expiring {}", format_countdown(left)),
            ),
            _ => chip(WarmthTone::Expiring, "expiring".to_string()),
        },
        CacheWarmthState::Cold => chip(WarmthTone::Cold, "cold".to_string()),
        CacheWarmthState::Neutral | CacheWarmthState::Unknown => None,
    }
}

/// The item's explanation with its countdown brought to `server_now`: the
/// server wrote "cache warm, 4:40 left" when it ordered the inbox, and the
/// line must not stand still while it is shown.
pub fn live_explanation(item: &InboxItem, server_now: DateTime<Utc>) -> String {
    let Some(warmth) = item.cache_warmth.as_ref() else {
        return item.explanation.clone();
    };
    let Some(deadline) = warmth.deadline else {
        return item.explanation.clone();
    };
    if warmth.confidence == CacheWarmthConfidence::Learned {
        return item.explanation.clone();
    }
    const LEAD: &str = "cache warm, ";
    const TAIL: &str = " left";
    let Some(start) = item.explanation.find(LEAD) else {
        return item.explanation.clone();
    };
    let countdown_start = start + LEAD.len();
    let rest = &item.explanation[countdown_start..];
    let Some(countdown_len) = rest.find(TAIL) else {
        return item.explanation.clone();
    };
    let countdown = &rest[..countdown_len];
    if countdown.is_empty() || !countdown.chars().all(|ch| ch.is_ascii_digit() || ch == ':') {
        return item.explanation.clone();
    }
    let left = deadline - server_now;
    let replacement = if left > chrono::Duration::zero() {
        format!("{LEAD}{}{TAIL}", format_countdown(left))
    } else {
        "cache cold".to_string()
    };
    let end = countdown_start + countdown_len + TAIL.len();
    format!(
        "{}{replacement}{}",
        &item.explanation[..start],
        &item.explanation[end..]
    )
}

/// What a waiting session's card shows of its inbox item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardInboxView {
    /// The item's place in the server's order (1-based).
    pub position: u32,
    /// The level its priority chip shows; `None` for `normal`, which shows
    /// no chip ([`priority_chip`] gives the text).
    pub priority: Option<SessionPriority>,
    /// The compact warmth indicator.
    pub warmth: Option<WarmthChip>,
    /// The explanation with its countdown live.
    pub explanation: String,
}

/// The last inbox the server sent, and when it arrived.
#[derive(Debug, Clone)]
pub struct DashboardInbox {
    response: InboxResponse,
    received_at: Instant,
}

impl DashboardInbox {
    /// `response` as received at `received_at` (by the dashboard's clock).
    pub fn new(mut response: InboxResponse, received_at: Instant) -> Self {
        response.items.sort_by_key(|item| item.position);
        Self {
            response,
            received_at,
        }
    }

    /// Every item, in the server's order.
    pub fn items(&self) -> &[InboxItem] {
        &self.response.items
    }

    /// The server's now, by the dashboard's clock at `now`: the response's
    /// `generatedAt` plus the time since it arrived, so countdowns count from
    /// the server's clock rather than this host's.
    pub fn server_now(&self, now: Instant) -> DateTime<Utc> {
        let elapsed = now.saturating_duration_since(self.received_at);
        self.response.generated_at
            + chrono::Duration::from_std(elapsed).unwrap_or(chrono::Duration::zero())
    }

    /// Whether any item shows a running countdown (a warm or expiring cache
    /// with an `exact` or `estimated` deadline), so the cards change each
    /// second.
    pub fn has_countdown(&self) -> bool {
        self.response.items.iter().any(|item| {
            item.cache_warmth.as_ref().is_some_and(|warmth| {
                warmth.deadline.is_some()
                    && warmth.confidence != CacheWarmthConfidence::Learned
                    && matches!(
                        warmth.state,
                        CacheWarmthState::Warm | CacheWarmthState::Expiring
                    )
            })
        })
    }

    /// How long after `now` the order or an explanation changes on its own
    /// (the response's `nextChangeAt`), when anything is timed.
    pub fn next_change_in(&self, now: Instant) -> Option<Duration> {
        let next = self.response.next_change_at?;
        Some((next - self.server_now(now)).to_std().unwrap_or(Duration::ZERO))
    }

    /// The first item, in the server's order, of any of `session_ids`. Only
    /// this server's own items: one relayed from a connected server
    /// (`item.server`) is a session no card here shows.
    pub fn item_for<'a>(&'a self, session_ids: &[&str]) -> Option<&'a InboxItem> {
        self.response.items.iter().find(|item| {
            item.server.is_none()
                && item
                    .session
                    .as_ref()
                    .is_some_and(|session| session_ids.contains(&session.id.as_str()))
        })
    }

    /// What a card of `session_ids` shows of its item at `now`.
    pub fn card_view(&self, session_ids: &[&str], now: Instant) -> Option<CardInboxView> {
        let item = self.item_for(session_ids)?;
        let server_now = self.server_now(now);
        Some(CardInboxView {
            position: item.position,
            priority: priority_chip(item.priority).map(|_| item.priority),
            warmth: warmth_chip(item.cache_warmth.as_ref(), server_now, true),
            explanation: live_explanation(item, server_now),
        })
    }
}

/// `indices` with the cards that have an item first, in the items' order,
/// and the others after them in their own order. `position` gives a card's
/// item position, if it has one.
pub fn inbox_order(indices: &mut [usize], position: impl Fn(usize) -> Option<u32>) {
    // A stable sort: the cards without an item keep their relative order.
    indices.sort_by_key(|&index| match position(index) {
        Some(position) => (0, position),
        None => (1, 0),
    });
}

#[cfg(test)]
#[path = "dashboard_inbox_tests.rs"]
mod tests;
