// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The one-line explanation of an item's place
//! (`specs/Inbox-Prioritization.md` § "Explanation").
//!
//! The line is the level ("High priority", ", raised" when a boost lifted
//! it), then what places the item, joined by " · ": the cache's state, and
//! how long ago the agent stopped while that still boosts it. An item with
//! neither says how long it has waited. It never mentions money or the
//! stake: the stake only ranks.

use ah_llm_cost::{WarmthConfidence, WarmthState};
use chrono::{DateTime, Utc};

use crate::selector::{BoostReason, RankedItem};

/// The explanation of `item` at `now`, for example "High priority · cache
/// warm, 3:12 left" or "Normal priority, raised · stopped 2 minutes ago".
///
/// An item no agent waits on ([`crate::InboxItemKind::awaits_no_agent`]: a
/// call's verdict, a rough note) is explained by how long it has waited
/// alone ("waiting 2 hours"): the server names the item before it ("Note ·
/// <its transcript's start>").
pub fn explanation(item: &RankedItem, now: DateTime<Utc>) -> String {
    if item.candidate.kind.awaits_no_agent() {
        return format!("waiting {}", span(now - item.candidate.entered_at));
    }
    let mut line = String::new();
    if item.candidate.live_blocking {
        // Why it leads the order whatever its level (rule 0).
        line.push_str("Running agent blocked on it · ");
    }
    line.push_str(&format!(
        "{} priority",
        capitalized(item.candidate.priority.as_str())
    ));
    if item.raised() {
        line.push_str(", raised");
    }
    let mut reasons = Vec::new();
    if let Some(cache) = cache_reason(item, now) {
        reasons.push(cache);
    }
    let recent = item.boosts.iter().any(|boost| boost.reason == BoostReason::Recent);
    if recent {
        reasons.push(format!("stopped {}", ago(now - item.candidate.entered_at)));
    }
    if reasons.is_empty() {
        reasons.push(if item.candidate.kind.agent_stopped() {
            format!("waiting {}", span(now - item.candidate.entered_at))
        } else {
            "agent still working".to_string()
        });
    }
    for reason in reasons {
        line.push_str(" · ");
        line.push_str(&reason);
    }
    line
}

/// What the cache contributes, when there is anything to say: nothing for an
/// unknown surface, nor for an agent that is working (its cache is not at
/// risk).
fn cache_reason(item: &RankedItem, now: DateTime<Utc>) -> Option<String> {
    if !item.candidate.kind.agent_stopped() {
        return None;
    }
    let warmth = item.candidate.warmth.as_ref()?;
    match item.cache_state? {
        WarmthState::Warm => Some(match (warmth.confidence, warmth.deadline) {
            // A learned lifetime is a fit, not a timer: no seconds.
            (WarmthConfidence::Learned, _) | (_, None) => "cache likely warm".to_string(),
            (_, Some(deadline)) => format!("cache warm, {} left", countdown(deadline - now)),
        }),
        WarmthState::Expiring => Some("cache likely to expire before you finish".to_string()),
        WarmthState::Cold => Some("cache cold".to_string()),
        WarmthState::Neutral => Some("request-billed plan, timing does not matter".to_string()),
        WarmthState::Unknown => None,
    }
}

fn capitalized(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// `m:ss` below an hour, `h:mm:ss` from one.
fn countdown(left: chrono::Duration) -> String {
    let secs = left.num_seconds().max(0);
    let (hours, minutes, seconds) = (secs / 3600, secs / 60 % 60, secs % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// "just now", "1 minute ago", "5 minutes ago", "2 hours ago".
fn ago(elapsed: chrono::Duration) -> String {
    if elapsed.num_seconds() < 60 {
        "just now".to_string()
    } else {
        format!("{} ago", span(elapsed))
    }
}

/// "less than a minute", "1 minute", "5 minutes", "1 hour", "4 hours",
/// "2 days", in whole units (rounded down).
fn span(elapsed: chrono::Duration) -> String {
    let secs = elapsed.num_seconds().max(0);
    let (count, unit) = match secs {
        0..60 => return "less than a minute".to_string(),
        60..3600 => (secs / 60, "minute"),
        3600..86_400 => (secs / 3600, "hour"),
        _ => (secs / 86_400, "day"),
    };
    if count == 1 {
        format!("1 {unit}")
    } else {
        format!("{count} {unit}s")
    }
}
