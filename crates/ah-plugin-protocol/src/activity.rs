// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-user activity feed host model for `activity-feed` contributions
//! (X3, **commercial** tier).
//!
//! Commercial-tier plugins contribute **informational** per-user activity items —
//! "performed a code review", "created an issue" — into the per-user activity feed
//! (the commercial surface adjacent to the Prompt Feed;
//! `webui/shared/src/viewmodel/prompt-feed-view-vm.ts`,
//! `PromptFeedSection.tsx`). Two host-owned properties are enforced here:
//!
//! 1. **Tier gating.** The feed is built only on a commercial
//!    [`DeploymentTier`](crate::extensions::DeploymentTier). On OSS, the plugin's
//!    item producer is **never invoked** — the payload is never fetched, exactly as
//!    the WebUI never fetches the `promptFeed`/`commercialAnalytics` payload when
//!    the capability is off (`analytics/index.tsx`'s
//!    `createResource(commercialEnabled, …)`). This is the *never loaded/fetched*
//!    guarantee, not a hide-after-fetch.
//! 2. **Host-owned ordering + sanitization.** The plugin never controls where its
//!    item sorts; the host orders by `(sort_key, ts, id)` and **sanitizes** every
//!    item's text with [`crate::sanitize`], extending the `activity_feed_sanitization`
//!    discipline to plugin content. An optional size-limited per-item frame is
//!    clamped and sanitized too.

use crate::extensions::DeploymentTier;
use crate::messages::{ActivityItem, ItemLink};
use crate::sanitize::sanitize_item_text;
use crate::slot::clamp_frame_text;

/// Host limits for an activity item's text and optional frame.
#[derive(Debug, Clone, Copy)]
pub struct ActivityLimits {
    /// Max display width of the title.
    pub title_width: usize,
    /// Max display width of the body.
    pub body_width: usize,
    /// Max characters of an optional per-item frame (web or tui).
    pub frame_chars: usize,
}

impl Default for ActivityLimits {
    fn default() -> Self {
        Self {
            title_width: 120,
            body_width: 500,
            frame_chars: 2000,
        }
    }
}

/// One activity item after host sanitization + ordering resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedActivityItem {
    pub contribution_id: String,
    pub kind: String,
    /// Sanitized, safe-on-both-surfaces title.
    pub title: String,
    /// Sanitized body.
    pub body: String,
    pub links: Vec<ItemLink>,
    /// Sanitized + size-clamped web frame, if the plugin supplied one.
    pub frame_web: Option<String>,
    /// Sanitized + size-clamped TUI frame, if the plugin supplied one.
    pub frame_tui: Option<String>,
    pub sort_key: i64,
    pub ts: u64,
    pub id: String,
}

/// The built, host-ordered activity feed. `None` means the feed does not exist on
/// this deployment (OSS) — a distinct state from an empty commercial feed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityFeed {
    items: Vec<RenderedActivityItem>,
}

impl ActivityFeed {
    pub fn items(&self) -> &[RenderedActivityItem] {
        &self.items
    }
    pub fn len(&self) -> usize {
        self.items.len()
    }
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// Sanitize + resolve a single raw item (used by the builder). Public so a
/// consumer can sanitize one item without the whole feed.
pub fn sanitize_activity_item(
    contribution_id: &str,
    raw: &ActivityItem,
    limits: &ActivityLimits,
) -> RenderedActivityItem {
    let id = raw
        .id
        .clone()
        .unwrap_or_else(|| format!("{}:{}:{}", contribution_id, raw.kind, raw.ts));
    // The optional per-item frame is host-sanitized (escape/control/markup
    // neutralized) and size-clamped, just like the item text — a plugin frame is
    // never trusted raw markup/ANSI.
    let (frame_web, frame_tui) = match &raw.frame {
        Some(f) => (
            f.web
                .as_deref()
                .map(|w| clamp_frame_text(&sanitize_item_text(w, None), limits.frame_chars)),
            f.tui
                .as_deref()
                .map(|t| clamp_frame_text(&sanitize_item_text(t, None), limits.frame_chars)),
        ),
        None => (None, None),
    };
    RenderedActivityItem {
        contribution_id: contribution_id.to_string(),
        kind: raw.kind.clone(),
        title: sanitize_item_text(&raw.title, Some(limits.title_width)),
        body: sanitize_item_text(&raw.body, Some(limits.body_width)),
        links: raw.links.clone(),
        frame_web,
        frame_tui,
        sort_key: raw.sort_key,
        ts: raw.ts,
        id,
    }
}

/// Build the per-user activity feed for a deployment.
///
/// On a **commercial** deployment the `producer` is invoked to fetch the plugin's
/// items, which are then sanitized and ordered by the host. On an **OSS**
/// deployment the producer is **never called** and `None` is returned — the
/// payload is never fetched.
///
/// `producer` yields `(contribution_id, item)` pairs so attribution is preserved.
pub fn build_activity_feed<F>(
    deployment: DeploymentTier,
    limits: &ActivityLimits,
    producer: F,
) -> Option<ActivityFeed>
where
    F: FnOnce() -> Vec<(String, ActivityItem)>,
{
    // TIER GATE — mirrors `createResource(commercialEnabled, …)`: short-circuit
    // BEFORE the producer runs, so nothing is fetched on OSS.
    if !deployment.is_commercial() {
        return None;
    }
    let mut items: Vec<RenderedActivityItem> = producer()
        .iter()
        .map(|(cid, raw)| sanitize_activity_item(cid, raw, limits))
        .collect();
    // HOST-OWNED ORDERING — the plugin's sort_key is a hint folded into a total
    // order with ts and id as stable tiebreaks; the plugin never controls the slot.
    items.sort_by(|a, b| a.sort_key.cmp(&b.sort_key).then(a.ts.cmp(&b.ts)).then(a.id.cmp(&b.id)));
    Some(ActivityFeed { items })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::ActivityItem;
    use std::cell::Cell;

    fn item(kind: &str, sort_key: i64, ts: u64, title: &str) -> ActivityItem {
        ActivityItem {
            id: None,
            kind: kind.to_string(),
            sort_key,
            ts,
            title: title.to_string(),
            body: String::new(),
            links: Vec::new(),
            frame: None,
            extra: Default::default(),
        }
    }

    #[test]
    fn oss_never_fetches() {
        let fetched = Cell::new(false);
        let feed = build_activity_feed(DeploymentTier::oss(), &ActivityLimits::default(), || {
            fetched.set(true);
            vec![(
                "work-activity:feed".to_string(),
                item("review.performed", 0, 1, "x"),
            )]
        });
        assert!(feed.is_none());
        assert!(!fetched.get(), "OSS must never invoke the producer");
    }

    #[test]
    fn commercial_orders_and_sanitizes() {
        let feed = build_activity_feed(
            DeploymentTier::commercial(),
            &ActivityLimits::default(),
            || {
                vec![
                    ("wa:feed".to_string(), item("b", 5, 1, "second")),
                    (
                        "wa:feed".to_string(),
                        item("a", 1, 1, "\x1b[31m<b>first</b>\x07"),
                    ),
                ]
            },
        )
        .unwrap();
        assert_eq!(feed.len(), 2);
        // Host order by sort_key: the sort_key=1 item leads regardless of input order.
        assert_eq!(feed.items()[0].kind, "a");
        // Sanitized: no ESC/control/markup survives.
        assert!(!feed.items()[0].title.contains('\x1b'));
        assert!(!feed.items()[0].title.contains('<'));
    }
}
