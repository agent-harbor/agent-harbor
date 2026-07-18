// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The dashboard Input-Required inbox host model for `inbox-item` contributions
//! (X3, OSS tier).
//!
//! A plugin upserts **actionable** items — "a PR is waiting for your review", "an
//! incident was opened" — into the same attention surface that today holds agent
//! sessions needing input (`webui/shared/src/components/common/FeedbackInbox.tsx`,
//! `InputRequiredModal.tsx`). The host owns ordering, grouping, and the card
//! render, and **attributes** each item to its source so plugin items are visibly
//! distinct from agent task cards. This is a UI-surface contribution, **not** a
//! Notification-Routing sink/source.
//!
//! ## The `actions[]` vocabulary (the X3 UX resolution)
//!
//! [`InboxActionKind`] is a small **closed** set — the previously-deferred design
//! decision (`Plugin-Framework.md` "Still open"). Each kind carries fixed
//! semantics the host enforces:
//!
//! | kind      | semantics | link? | confirm? | terminal state |
//! |-----------|-----------|-------|----------|----------------|
//! | `open`    | navigate to a link target | **yes** (`href`) | no | — (non-terminal) |
//! | `approve` | affirm / accept | no | optional | → `done` |
//! | `snooze`  | defer, resurface later | no | no | — (stays `pending`) |
//! | `dismiss` | reject / close | no | optional | → `dismissed` |
//!
//! `open`/`snooze` are **non-terminal** (the item stays actionable); `approve`/
//! `dismiss` are **terminal** and resolve the item's [`state`](InboxItemState).
//! Every click is delivered to the plugin as a `contribution/event` of type
//! `action` (the host may *additionally* follow an `open` action's link), so the
//! plugin remains the source of truth and can push an updated item.
//!
//! ## Coexistence with agent task cards
//!
//! The inbox is a **single unified list** so it is the user's whole-work-life
//! command center, but every item declares a [`ItemSource`]: `Agent` (a session
//! needing input — the existing task cards) or `Plugin { plugin_id }` (attributed,
//! visibly distinct). Ordering is deterministic:
//! `(urgency desc, source: agent-before-plugin, ts asc)`. So the most urgent items
//! lead; within an urgency band the agent's own task cards stay ahead of external
//! plugin items; oldest-first breaks the final tie. Retracted or terminal items
//! drop out of the rendered list.

use crate::messages::{ContributionEventParams, EventPayload, InboxItem};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// The closed `inbox-item` action vocabulary (the X3 UX resolution).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboxActionKind {
    /// Navigate to a link target. Non-terminal; carries an `href`.
    Open,
    /// Affirm/accept. Terminal → [`InboxItemState::Done`]; may require confirm.
    Approve,
    /// Defer and resurface later. Non-terminal; the item stays `pending`.
    Snooze,
    /// Reject/close. Terminal → [`InboxItemState::Dismissed`]; may require confirm.
    Dismiss,
}

impl InboxActionKind {
    /// Parse an action `kind` string; unknown kinds are rejected (closed set).
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "open" => Some(InboxActionKind::Open),
            "approve" => Some(InboxActionKind::Approve),
            "snooze" => Some(InboxActionKind::Snooze),
            "dismiss" => Some(InboxActionKind::Dismiss),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            InboxActionKind::Open => "open",
            InboxActionKind::Approve => "approve",
            InboxActionKind::Snooze => "snooze",
            InboxActionKind::Dismiss => "dismiss",
        }
    }

    /// Whether this action carries link (navigation) semantics.
    pub fn is_link(self) -> bool {
        matches!(self, InboxActionKind::Open)
    }

    /// The terminal state this action resolves the item to, if any.
    pub fn terminal_state(self) -> Option<InboxItemState> {
        match self {
            InboxActionKind::Approve => Some(InboxItemState::Done),
            InboxActionKind::Dismiss => Some(InboxItemState::Dismissed),
            InboxActionKind::Open | InboxActionKind::Snooze => None,
        }
    }
}

/// The lifecycle state of an inbox item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InboxItemState {
    Pending,
    Done,
    Dismissed,
}

impl InboxItemState {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "pending" => Some(InboxItemState::Pending),
            "done" => Some(InboxItemState::Done),
            "dismissed" => Some(InboxItemState::Dismissed),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            InboxItemState::Pending => "pending",
            InboxItemState::Done => "done",
            InboxItemState::Dismissed => "dismissed",
        }
    }
    /// Whether the item should still show in the inbox (only `pending` does).
    pub fn is_active(self) -> bool {
        matches!(self, InboxItemState::Pending)
    }
}

/// Urgency band, ranked so higher urgency sorts first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Urgency {
    Low,
    Normal,
    High,
    Critical,
}

impl Urgency {
    pub fn parse(s: &str) -> Self {
        match s {
            "critical" => Urgency::Critical,
            "high" => Urgency::High,
            "low" => Urgency::Low,
            _ => Urgency::Normal,
        }
    }
    /// Higher rank = more urgent = sorts first.
    fn rank(self) -> u8 {
        match self {
            Urgency::Low => 0,
            Urgency::Normal => 1,
            Urgency::High => 2,
            Urgency::Critical => 3,
        }
    }
}

/// Who contributed an inbox item — the attribution that keeps plugin items
/// visibly distinct from agent task cards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ItemSource {
    /// An agent session needing input (the existing task-card behavior).
    Agent,
    /// A plugin `inbox-item` contribution, attributed to its plugin id.
    Plugin { plugin_id: String },
}

impl ItemSource {
    /// Agent items sort ahead of plugin items within an urgency band.
    fn rank(&self) -> u8 {
        match self {
            ItemSource::Agent => 0,
            ItemSource::Plugin { .. } => 1,
        }
    }
    /// A stable attribution label for the card badge.
    pub fn attribution(&self) -> String {
        match self {
            ItemSource::Agent => "agent".to_string(),
            ItemSource::Plugin { plugin_id } => plugin_id.clone(),
        }
    }
    pub fn is_plugin(&self) -> bool {
        matches!(self, ItemSource::Plugin { .. })
    }
}

/// One item as the host holds it: the wire item plus its resolved source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldItem {
    pub contribution_id: String,
    pub source: ItemSource,
    pub item: InboxItem,
}

impl HeldItem {
    fn urgency(&self) -> Urgency {
        Urgency::parse(&self.item.urgency)
    }
    fn state(&self) -> InboxItemState {
        InboxItemState::parse(&self.item.state).unwrap_or(InboxItemState::Pending)
    }
    /// The sort key: urgency desc, agent-before-plugin, ts asc.
    fn sort_key(&self) -> (std::cmp::Reverse<u8>, u8, u64) {
        (
            std::cmp::Reverse(self.urgency().rank()),
            self.source.rank(),
            self.item.ts,
        )
    }
}

/// Derive the plugin id from a `{pluginId}:{contribId}` contribution id.
fn plugin_id_of(contribution_id: &str) -> &str {
    contribution_id.split(':').next().unwrap_or(contribution_id)
}

/// The dashboard inbox host model: upsert/retract, attribution, ordering, and
/// action-click → `contribution/event` translation. OSS-tier; the host owns all
/// of this so a plugin only ever supplies typed item data.
#[derive(Debug, Default, Clone)]
pub struct InboxModel {
    /// Keyed by `(contribution_id, item_id)` so an upsert replaces in place.
    items: BTreeMap<(String, String), HeldItem>,
}

impl InboxModel {
    pub fn new() -> Self {
        Self::default()
    }

    /// Upsert a plugin inbox item, attributing it to the plugin encoded in the
    /// contribution id. Replaces any existing item with the same id.
    pub fn upsert(&mut self, contribution_id: &str, item: InboxItem) {
        let source = ItemSource::Plugin {
            plugin_id: plugin_id_of(contribution_id).to_string(),
        };
        self.items.insert(
            (contribution_id.to_string(), item.id.clone()),
            HeldItem {
                contribution_id: contribution_id.to_string(),
                source,
                item,
            },
        );
    }

    /// Insert an agent task card (a session needing input) into the same inbox, so
    /// coexistence ordering can be exercised.
    pub fn upsert_agent_task(&mut self, item: InboxItem) {
        let key = ("agent".to_string(), item.id.clone());
        self.items.insert(
            key,
            HeldItem {
                contribution_id: "agent".to_string(),
                source: ItemSource::Agent,
                item,
            },
        );
    }

    /// Retract a previously-upserted item by `(contribution_id, item_id)`.
    pub fn retract(&mut self, contribution_id: &str, item_id: &str) {
        self.items.remove(&(contribution_id.to_string(), item_id.to_string()));
    }

    /// The rendered inbox: active (`pending`) items in host order
    /// (urgency desc, agent-before-plugin, ts asc). Terminal/retracted items are
    /// absent.
    pub fn rendered(&self) -> Vec<HeldItem> {
        let mut out: Vec<HeldItem> =
            self.items.values().filter(|h| h.state().is_active()).cloned().collect();
        out.sort_by_key(|h| h.sort_key());
        out
    }

    /// Look up a held item (for action resolution / tests).
    pub fn get(&self, contribution_id: &str, item_id: &str) -> Option<&HeldItem> {
        self.items.get(&(contribution_id.to_string(), item_id.to_string()))
    }

    /// Resolve an action click into the `contribution/event` the host forwards to
    /// the plugin, applying the action's terminal-state semantics to the held item
    /// locally. Returns `None` when the item or the named action does not exist, or
    /// the action `kind` is outside the closed vocabulary.
    ///
    /// The event is `type: "action"`, `name: <action.id>`, with the item id and
    /// resolved action kind carried in `value` so the plugin can react precisely.
    pub fn on_action(
        &mut self,
        contribution_id: &str,
        item_id: &str,
        action_id: &str,
        surface: &str,
    ) -> Option<ActionOutcome> {
        let held = self.items.get_mut(&(contribution_id.to_string(), item_id.to_string()))?;
        let action = held.item.actions.iter().find(|a| a.id == action_id)?.clone();
        let kind = InboxActionKind::parse(&action.kind)?;

        // Apply terminal semantics to the host's local copy so a resolved item
        // drops out of `rendered()` immediately (the plugin confirms via a fresh
        // upsert/retract).
        if let Some(state) = kind.terminal_state() {
            held.item.state = state.as_str().to_string();
        }

        let mut value = Map::new();
        value.insert("itemId".to_string(), Value::String(item_id.to_string()));
        value.insert(
            "actionKind".to_string(),
            Value::String(kind.as_str().to_string()),
        );
        if let Some(href) = &action.href {
            value.insert("href".to_string(), Value::String(href.clone()));
        }

        let event = ContributionEventParams {
            contribution_id: contribution_id.to_string(),
            surface: surface.to_string(),
            event: EventPayload {
                event_type: "action".to_string(),
                name: Some(action.id.clone()),
                value: Some(Value::Object(value)),
                extra: Map::new(),
            },
            extra: Map::new(),
        };
        Some(ActionOutcome {
            kind,
            follow_link: if kind.is_link() {
                action.href.clone()
            } else {
                None
            },
            event,
        })
    }
}

/// The result of resolving an inbox action click.
#[derive(Debug, Clone, PartialEq)]
pub struct ActionOutcome {
    /// The resolved action kind.
    pub kind: InboxActionKind,
    /// For `open` actions, the link the host should additionally follow.
    pub follow_link: Option<String>,
    /// The `contribution/event` to forward to the plugin.
    pub event: ContributionEventParams,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::InboxAction;

    fn item(id: &str, urgency: &str, ts: u64, actions: Vec<InboxAction>) -> InboxItem {
        InboxItem {
            id: id.to_string(),
            kind: "pr.review-requested".to_string(),
            title: format!("item {id}"),
            body: String::new(),
            urgency: urgency.to_string(),
            actions,
            state: "pending".to_string(),
            links: Vec::new(),
            ts,
            extra: Map::new(),
        }
    }

    fn action(id: &str, kind: &str) -> InboxAction {
        InboxAction {
            id: id.to_string(),
            label: id.to_string(),
            kind: kind.to_string(),
            href: None,
            confirm: false,
            extra: Map::new(),
        }
    }

    #[test]
    fn upsert_replaces_and_retract_removes() {
        let mut m = InboxModel::new();
        m.upsert("repo-stats:review", item("a", "high", 1, vec![]));
        m.upsert("repo-stats:review", item("a", "critical", 1, vec![]));
        assert_eq!(m.rendered().len(), 1);
        assert_eq!(m.rendered()[0].urgency(), Urgency::Critical);
        m.retract("repo-stats:review", "a");
        assert!(m.rendered().is_empty());
    }

    #[test]
    fn ordering_agent_before_plugin_within_band() {
        let mut m = InboxModel::new();
        m.upsert("repo-stats:review", item("p", "high", 5, vec![]));
        m.upsert_agent_task(item("a", "high", 9, vec![]));
        let r = m.rendered();
        assert_eq!(r[0].source, ItemSource::Agent);
        assert!(r[1].source.is_plugin());
    }

    #[test]
    fn dismiss_is_terminal_and_drops_from_render() {
        let mut m = InboxModel::new();
        m.upsert(
            "repo-stats:review",
            item("a", "normal", 1, vec![action("d", "dismiss")]),
        );
        let outcome = m.on_action("repo-stats:review", "a", "d", "web").unwrap();
        assert_eq!(outcome.kind, InboxActionKind::Dismiss);
        assert!(m.rendered().is_empty());
    }
}
