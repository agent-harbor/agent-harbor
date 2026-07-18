// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Relaying a plugin's WebUI HTML frame over the existing SSE / WS fan-out.
//!
//! `ah-rest-server` already multiplexes a single SSE/WS connection to every
//! browser client. A plugin `panel/web/frame` is turned into one SSE event whose
//! payload is keyed by `contributionId`, so the browser runtime can **demux** the
//! stream and route each frame to the right contribution box. In X0 the frame is
//! static; the live morph is X1. Keeping this as a pure function lets the giant
//! `ah-rest-server` crate call it without embedding any plugin logic.

use crate::activity::ActivityFeed;
use crate::inbox::{InboxActionKind, InboxModel};
use crate::messages::PanelWebFrameParams;
use serde::{Deserialize, Serialize};

/// The SSE event name used for plugin web frames on the shared fan-out.
pub const WEB_FRAME_EVENT: &str = "plugin.panel.web.frame";

/// The SSE event name carrying a host-ordered inbox card **snapshot** (X7b). The
/// browser renders the cards in the given order — the host owns ordering + the
/// card render; the plugin only ever supplied typed item data.
pub const INBOX_STATE_EVENT: &str = "plugin.inbox.state";

/// The SSE event name carrying a host-ordered, host-sanitized activity card
/// **snapshot** (X7b, commercial-tier). Never emitted on an OSS deployment.
pub const ACTIVITY_STATE_EVENT: &str = "plugin.activity.state";

/// A single Server-Sent Event ready to be written to the shared fan-out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SseEvent {
    /// The SSE `event:` field — clients subscribe/dispatch by this name.
    pub event: String,
    /// The SSE `data:` field — a JSON payload demuxed by `contributionId`.
    pub data: String,
}

/// The demux payload carried in the SSE `data:` field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebFramePayload {
    /// The contribution whose box this frame targets (the demux key).
    pub contribution_id: String,
    /// The HTML fragment to morph into that box.
    pub html: String,
    /// How to morph: `outer` (default) or `inner`.
    pub morph: String,
}

/// Relay a `panel/web/frame` into an SSE event for the shared fan-out.
pub fn web_frame_to_sse(params: &PanelWebFrameParams) -> SseEvent {
    let payload = WebFramePayload {
        contribution_id: params.contribution_id.clone(),
        html: params.html.clone(),
        morph: params.morph.clone().unwrap_or_else(|| "outer".to_string()),
    };
    SseEvent {
        event: WEB_FRAME_EVENT.to_string(),
        data: serde_json::to_string(&payload).expect("web frame payload serializes"),
    }
}

/// A single resolved inbox action button in a snapshot card (typed, host-owned).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InboxCardAction {
    pub id: String,
    pub label: String,
    /// The resolved closed-vocabulary kind (`open`/`approve`/`snooze`/`dismiss`).
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub href: Option<String>,
}

/// A single host-owned inbox card in a snapshot. The browser renders the card
/// from these typed fields — never from plugin markup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InboxCard {
    pub key: String,
    pub contribution_id: String,
    pub item_id: String,
    /// `agent` or the attributed plugin id (keeps plugin items visibly distinct).
    pub source: String,
    pub is_plugin: bool,
    pub kind: String,
    pub title: String,
    pub urgency: String,
    pub actions: Vec<InboxCardAction>,
}

/// The demux payload carried by an [`INBOX_STATE_EVENT`]: a host-ordered snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxSnapshot {
    pub items: Vec<InboxCard>,
}

/// Render a host-ordered inbox snapshot from the frozen [`InboxModel`] — the
/// same ordering (urgency desc, agent-before-plugin, ts asc) and closed action
/// vocabulary the X3 model owns.
pub fn inbox_state_to_sse(model: &InboxModel) -> SseEvent {
    let items = model
        .rendered()
        .into_iter()
        .map(|held| {
            let actions = held
                .item
                .actions
                .iter()
                .filter_map(|a| {
                    InboxActionKind::parse(&a.kind).map(|kind| InboxCardAction {
                        id: a.id.clone(),
                        label: a.label.clone(),
                        kind: kind.as_str().to_string(),
                        href: a.href.clone(),
                    })
                })
                .collect();
            InboxCard {
                key: format!("{}:{}", held.contribution_id, held.item.id),
                contribution_id: held.contribution_id.clone(),
                item_id: held.item.id.clone(),
                source: held.source.attribution(),
                is_plugin: held.source.is_plugin(),
                kind: held.item.kind.clone(),
                title: held.item.title.clone(),
                urgency: held.item.urgency.clone(),
                actions,
            }
        })
        .collect();
    let payload = InboxSnapshot { items };
    SseEvent {
        event: INBOX_STATE_EVENT.to_string(),
        data: serde_json::to_string(&payload).expect("inbox snapshot serializes"),
    }
}

/// A single host-sanitized activity card in a snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityCard {
    pub id: String,
    pub contribution_id: String,
    pub kind: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub body: String,
}

/// The demux payload carried by an [`ACTIVITY_STATE_EVENT`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivitySnapshot {
    pub items: Vec<ActivityCard>,
}

/// Render a host-ordered, host-sanitized activity snapshot from the frozen
/// [`ActivityFeed`] (already built commercial-only + sanitized + ordered).
pub fn activity_state_to_sse(feed: &ActivityFeed) -> SseEvent {
    let items = feed
        .items()
        .iter()
        .map(|it| ActivityCard {
            id: it.id.clone(),
            contribution_id: it.contribution_id.clone(),
            kind: it.kind.clone(),
            title: it.title.clone(),
            body: it.body.clone(),
        })
        .collect();
    let payload = ActivitySnapshot { items };
    SseEvent {
        event: ACTIVITY_STATE_EVENT.to_string(),
        data: serde_json::to_string(&payload).expect("activity snapshot serializes"),
    }
}
