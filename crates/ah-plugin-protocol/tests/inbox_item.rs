// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! X3 verification — `inbox-item` (OSS): a plugin inbox item appears in the
//! dashboard Input-Required inbox with its `actions[]` and source attribution,
//! visibly distinct from agent task cards, and an action click is delivered as a
//! `contribution/event` (Plugin-Framework.md §"Extension Points" — inbox-item).

use ah_plugin_protocol::extensions::{DeploymentTier, ExtensionPoint, Tier};
use ah_plugin_protocol::inbox::{InboxActionKind, InboxModel, ItemSource};
use ah_plugin_protocol::messages::{InboxAction, InboxItem, ItemLink};
use serde_json::Map;

fn action(id: &str, label: &str, kind: &str, href: Option<&str>, confirm: bool) -> InboxAction {
    InboxAction {
        id: id.to_string(),
        label: label.to_string(),
        kind: kind.to_string(),
        href: href.map(str::to_string),
        confirm,
        extra: Map::new(),
    }
}

/// A "PR waiting for your review" item, as `repo-stats` would upsert it: OPEN
/// (link) + SNOOZE (defer) + DISMISS (terminal) — the full X3 actions vocabulary.
fn pr_review_item() -> InboxItem {
    InboxItem {
        id: "pr-4821".to_string(),
        kind: "pr.review-requested".to_string(),
        title: "PR #4821 waiting for your review".to_string(),
        body: "open > 2 days".to_string(),
        urgency: "high".to_string(),
        actions: vec![
            action(
                "open",
                "Open PR",
                "open",
                Some("https://forge/pr/4821"),
                false,
            ),
            action("snooze", "Snooze", "snooze", None, false),
            action("dismiss", "Dismiss", "dismiss", None, false),
        ],
        state: "pending".to_string(),
        links: vec![ItemLink {
            label: "PR #4821".to_string(),
            href: "https://forge/pr/4821".to_string(),
            extra: Map::new(),
        }],
        ts: 100,
        extra: Map::new(),
    }
}

#[test]
fn test_inbox_item_actionable_and_attributed() {
    // inbox-item is an OSS-tier surface — admitted on every deployment (unlike
    // the commercial activity feed).
    assert_eq!(ExtensionPoint::InboxItem.tier(), Tier::Oss);
    assert!(DeploymentTier::oss().admits(ExtensionPoint::InboxItem));

    let mut inbox = InboxModel::new();

    // An agent task card (a session needing input) already occupies the inbox.
    inbox.upsert_agent_task(InboxItem {
        id: "sess-7".to_string(),
        kind: "agent.input-required".to_string(),
        title: "Session needs your input".to_string(),
        body: String::new(),
        urgency: "high".to_string(),
        actions: vec![],
        state: "pending".to_string(),
        links: vec![],
        ts: 90,
        extra: Map::new(),
    });

    // The plugin upserts its actionable item. Attribution comes from the
    // `{pluginId}:{contribId}` contribution id.
    inbox.upsert("repo-stats:review-waiting", pr_review_item());

    let rendered = inbox.rendered();
    assert_eq!(
        rendered.len(),
        2,
        "both the agent task and the plugin item show"
    );

    // (1) ATTRIBUTION + VISIBLE DISTINCTION. Exactly one item is agent-sourced and
    // one is plugin-sourced, attributed to `repo-stats`.
    let plugin_items: Vec<_> = rendered.iter().filter(|h| h.source.is_plugin()).collect();
    let agent_items: Vec<_> = rendered.iter().filter(|h| h.source == ItemSource::Agent).collect();
    assert_eq!(plugin_items.len(), 1);
    assert_eq!(agent_items.len(), 1);
    let plugin_item = plugin_items[0];
    assert_eq!(
        plugin_item.source,
        ItemSource::Plugin {
            plugin_id: "repo-stats".to_string()
        }
    );
    assert_eq!(plugin_item.source.attribution(), "repo-stats");

    // (2) COEXISTENCE ORDERING. Same urgency band → the agent task card sorts
    // ahead of the external plugin item; the plugin item is clearly separate.
    assert_eq!(rendered[0].source, ItemSource::Agent);
    assert!(rendered[1].source.is_plugin());

    // (3) ACTIONABLE. The item carries its full typed actions[] vocabulary.
    let kinds: Vec<InboxActionKind> = plugin_item
        .item
        .actions
        .iter()
        .map(|a| InboxActionKind::parse(&a.kind).expect("closed vocabulary"))
        .collect();
    assert_eq!(
        kinds,
        vec![
            InboxActionKind::Open,
            InboxActionKind::Snooze,
            InboxActionKind::Dismiss
        ]
    );

    // (4) ACTION CLICK → contribution/event. Clicking the OPEN action delivers an
    // `action` event to the plugin, carrying the item id + link (link semantics),
    // and — since open is non-terminal — the item stays in the inbox.
    let open = inbox
        .on_action("repo-stats:review-waiting", "pr-4821", "open", "web")
        .expect("open action resolves");
    assert_eq!(open.kind, InboxActionKind::Open);
    assert_eq!(open.event.event.event_type, "action");
    assert_eq!(open.event.event.name.as_deref(), Some("open"));
    assert_eq!(open.event.contribution_id, "repo-stats:review-waiting");
    // The event is a real, serializable contribution/event packet.
    let packet = serde_json::to_value(&open.event).unwrap();
    assert_eq!(packet["event"]["type"], "action");
    assert_eq!(packet["event"]["value"]["itemId"], "pr-4821");
    assert_eq!(packet["event"]["value"]["href"], "https://forge/pr/4821");
    assert_eq!(open.follow_link.as_deref(), Some("https://forge/pr/4821"));
    assert_eq!(
        inbox.rendered().len(),
        2,
        "open is non-terminal — item remains"
    );

    // (5) TERMINAL ACTION. Clicking DISMISS resolves the item to `dismissed`, so it
    // drops out of the rendered inbox (leaving only the agent task card). The event
    // is still delivered to the plugin.
    let dismiss = inbox
        .on_action("repo-stats:review-waiting", "pr-4821", "dismiss", "web")
        .expect("dismiss action resolves");
    assert_eq!(dismiss.kind, InboxActionKind::Dismiss);
    assert_eq!(dismiss.event.event.name.as_deref(), Some("dismiss"));
    let after = inbox.rendered();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].source, ItemSource::Agent);

    // (6) A retract also removes an item cleanly (the other half of the contract).
    inbox.upsert("repo-stats:review-waiting", pr_review_item());
    assert_eq!(inbox.rendered().len(), 2);
    inbox.retract("repo-stats:review-waiting", "pr-4821");
    assert_eq!(inbox.rendered().len(), 1);
}
