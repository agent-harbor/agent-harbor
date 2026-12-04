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
use crate::messages::{
    PanelTuiFrameParams, PanelWebFrameParams, SlotFrameParams, SlotUpsertParams,
};
use serde::{Deserialize, Serialize};

/// The SSE event name used for plugin web frames on the shared fan-out.
pub const WEB_FRAME_EVENT: &str = "plugin.panel.web.frame";

/// The SSE event name used for plugin **TUI** (ANSI) panel frames on the shared
/// fan-out — the `ah-tui` dashboard demuxes these by `contributionId` and
/// re-composites each through the frozen VT compositor (X8b).
pub const TUI_FRAME_EVENT: &str = "plugin.panel.tui.frame";

/// The SSE event name used for host-managed inline **slot** frames on the shared
/// fan-out — the consuming surface (`ah-tui`) places + clamps each via
/// [`crate::slot::place_slot`] into its host-managed status-bar location (X8b).
pub const SLOT_FRAME_EVENT: &str = "plugin.slot.frame";

/// The SSE event name carrying a `slot/upsert` (protocol 1.1): a status row
/// widget's typed content, which the session viewer fits and degrades like its
/// own widgets. The payload is the [`SlotUpsertParams`] as the plugin sent them;
/// the viewer sanitizes and rate-caps them.
pub const SLOT_UPSERT_EVENT: &str = "plugin.slot.upsert";

/// The SSE `event:` name of a granted intent sent back to the viewer that
/// showed the widget it came from (`specs/Intents.md` § Where the layer runs,
/// the `viewed` path). The payload is `{"viewer": <id>, "intent": <ViewerIntent>}`
/// and is addressed to that viewer's stream alone, like a `slot/upsert` with a
/// `viewer`.
pub const VIEWER_INTENT_EVENT: &str = "plugin.viewer.intent";

/// The SSE event name carrying the plugin host's state: whether it is up, and
/// the status row widgets each of its plugins declares
/// ([`crate::slot::declared_status_bar_widgets`]) and the titles of its panels
/// ([`crate::slot::declared_panel_titles`]). While the host is down its
/// plugins are unhealthy and their widgets take no space.
pub const HOST_STATE_EVENT: &str = "plugin.host.state";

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
    /// The box's placement hint, passed through verbatim from the frame (absent
    /// when the frame has none). The browser's client runtime applies `"row"`
    /// and ignores any other value, so the relay does not filter it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<serde_json::Value>,
}

/// Relay a `panel/web/frame` into an SSE event for the shared fan-out.
pub fn web_frame_to_sse(params: &PanelWebFrameParams) -> SseEvent {
    let payload = WebFramePayload {
        contribution_id: params.contribution_id.clone(),
        html: params.html.clone(),
        morph: params.morph.clone().unwrap_or_else(|| "outer".to_string()),
        span: params.span.clone(),
    };
    SseEvent {
        event: WEB_FRAME_EVENT.to_string(),
        data: serde_json::to_string(&payload).expect("web frame payload serializes"),
    }
}

/// The demux payload carried by a [`TUI_FRAME_EVENT`]: an ANSI terminal frame
/// keyed by `contributionId` (the `ah-tui` dashboard re-composites it through
/// the frozen VT compositor).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TuiFramePayload {
    /// The contribution whose box this frame targets (the demux key).
    pub contribution_id: String,
    /// The raw ANSI terminal byte stream to composite into that box.
    pub ansi: String,
}

/// Relay a `panel/tui/frame` into an SSE event for the shared fan-out. The frame
/// is keyed by `contributionId` so the `ah-tui` dashboard demuxes the stream and
/// routes each ANSI frame to the right panel box.
pub fn tui_frame_to_sse(params: &PanelTuiFrameParams) -> SseEvent {
    let payload = TuiFramePayload {
        contribution_id: params.contribution_id.clone(),
        ansi: params.ansi.clone().unwrap_or_default(),
    };
    SseEvent {
        event: TUI_FRAME_EVENT.to_string(),
        data: serde_json::to_string(&payload).expect("tui frame payload serializes"),
    }
}

/// The demux payload carried by a [`SLOT_FRAME_EVENT`]: a host-managed inline
/// slot frame the consuming surface places + clamps via [`crate::slot::place_slot`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotFramePayload {
    /// The contribution the slot belongs to (the demux key).
    pub contribution_id: String,
    /// The host-managed inline location (`status-bar` / `task-card-badge` / …).
    pub location: String,
    /// The requested box width, in cells (clamped to the location's max by the host).
    pub box_w: u16,
    /// The requested box height, in cells.
    pub box_h: u16,
    /// The TUI (ANSI/plain-text) slot content, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tui: Option<String>,
    /// The web (HTML) slot content, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web: Option<String>,
}

/// Relay a `slot/frame` into an SSE event for the shared fan-out. The consuming
/// surface reconstructs a [`SlotFrameParams`] and calls [`crate::slot::place_slot`]
/// to clamp + sanitize it into its host-managed location.
pub fn slot_frame_to_sse(params: &SlotFrameParams) -> SseEvent {
    let payload = SlotFramePayload {
        contribution_id: params.contribution_id.clone(),
        location: params.location.clone(),
        box_w: params.box_size.w,
        box_h: params.box_size.h,
        tui: params.tui.clone(),
        web: params.web.clone(),
    };
    SseEvent {
        event: SLOT_FRAME_EVENT.to_string(),
        data: serde_json::to_string(&payload).expect("slot frame payload serializes"),
    }
}

/// Build the SSE event for a `slot/upsert`.
pub fn slot_upsert_to_sse(params: &SlotUpsertParams) -> SseEvent {
    SseEvent {
        event: SLOT_UPSERT_EVENT.to_string(),
        data: serde_json::to_string(params).expect("slot upsert serializes"),
    }
}

/// One plugin of a [`HostStatePayload`]: its id, the status row widgets
/// (slot ids) its manifest declares, and the titles it gives its panels,
/// which a widget's panel popup is titled with.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostPlugin {
    pub id: String,
    #[serde(default)]
    pub status_bar_widgets: Vec<String>,
    /// Panel id to its manifest title ([`crate::slot::declared_panel_titles`]).
    #[serde(default)]
    pub panel_titles: std::collections::BTreeMap<String, String>,
}

/// The payload of [`HOST_STATE_EVENT`]: whether the plugin host is up, and the
/// plugins of its latest `hello` for this tenant. A host that went down keeps
/// its plugin list, so a template naming their widgets stays valid while the
/// host restarts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostStatePayload {
    pub up: bool,
    pub plugins: Vec<HostPlugin>,
}

/// Build the SSE event for the host's state.
pub fn host_state_to_sse(payload: &HostStatePayload) -> SseEvent {
    SseEvent {
        event: HOST_STATE_EVENT.to_string(),
        data: serde_json::to_string(payload).expect("host state serializes"),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::BoxSize;

    /// `tui_frame_to_sse` emits the frozen TUI event name and a `contributionId`-
    /// keyed payload carrying the raw ANSI byte stream verbatim (X8b relay seam).
    #[test]
    fn tui_frame_to_sse_keys_by_contribution_and_carries_ansi() {
        let params = PanelTuiFrameParams {
            contribution_id: "repo-stats:repo-overview".to_string(),
            viewer: Some("v1".to_string()),
            ansi: Some("\u{1b}[1mRepository Stats\u{1b}[0m".to_string()),
            extra: Default::default(),
        };
        let ev = tui_frame_to_sse(&params);
        assert_eq!(ev.event, TUI_FRAME_EVENT);
        let payload: TuiFramePayload = serde_json::from_str(&ev.data).unwrap();
        assert_eq!(payload.contribution_id, "repo-stats:repo-overview");
        assert_eq!(payload.ansi, "\u{1b}[1mRepository Stats\u{1b}[0m");
    }

    /// A `panel/tui/frame` with no `ansi` relays an empty ANSI string (never a
    /// panic / missing field), so the compositor gets a clean empty frame.
    #[test]
    fn tui_frame_to_sse_defaults_absent_ansi_to_empty() {
        let params = PanelTuiFrameParams {
            contribution_id: "x:panel".to_string(),
            viewer: None,
            ansi: None,
            extra: Default::default(),
        };
        let payload: TuiFramePayload =
            serde_json::from_str(&tui_frame_to_sse(&params).data).unwrap();
        assert_eq!(payload.ansi, "");
    }

    fn web_frame(span: Option<serde_json::Value>) -> PanelWebFrameParams {
        PanelWebFrameParams {
            contribution_id: "promotion-monitor:promotions".to_string(),
            viewer: Some("fixed-viewer".to_string()),
            html: "<div class=\"ahpm\"></div>".to_string(),
            morph: Some("outer".to_string()),
            span,
            extra: Default::default(),
        }
    }

    /// The SSE relay carries a frame's `span` into the browser's payload beside
    /// `contributionId`, `html` and `morph` (PF-AREQ1): the browser never sees
    /// the manifest, so this field is the only way the hint reaches the box.
    #[test]
    fn web_frame_to_sse_carries_span() {
        let ev = web_frame_to_sse(&web_frame(Some(serde_json::json!("row"))));
        assert_eq!(ev.event, WEB_FRAME_EVENT);
        let data: serde_json::Value = serde_json::from_str(&ev.data).unwrap();
        assert_eq!(data["span"], "row", "payload: {}", ev.data);
        assert_eq!(data["contributionId"], "promotion-monitor:promotions");
        let payload: WebFramePayload = serde_json::from_str(&ev.data).unwrap();
        assert_eq!(payload.span, Some(serde_json::json!("row")));
    }

    /// A frame without `span` relays a payload without the key (not `null`), so
    /// the client runtime leaves the box in one cell.
    #[test]
    fn web_frame_to_sse_omits_absent_span() {
        let ev = web_frame_to_sse(&web_frame(None));
        let data: serde_json::Value = serde_json::from_str(&ev.data).unwrap();
        assert!(data.get("span").is_none(), "payload: {}", ev.data);
    }

    /// A value this minor does not understand is passed through, not dropped or
    /// rejected: the client runtime is the one consumer and ignores it, and a
    /// later minor's value reaches a browser that understands it unchanged.
    #[test]
    fn web_frame_to_sse_passes_unknown_span_through() {
        for span in [serde_json::json!("column"), serde_json::json!(2)] {
            let ev = web_frame_to_sse(&web_frame(Some(span.clone())));
            let data: serde_json::Value = serde_json::from_str(&ev.data).unwrap();
            assert_eq!(data["span"], span, "payload: {}", ev.data);
        }
    }

    /// `slot_frame_to_sse` emits the frozen slot event name and a payload carrying
    /// the host-managed location, the requested box size, and the tui/web content
    /// (with absent web omitted from the wire) — the X8b slot relay seam.
    #[test]
    fn slot_frame_to_sse_carries_location_box_and_content() {
        let params = SlotFrameParams {
            contribution_id: "repo-stats:badge".to_string(),
            location: "status-bar".to_string(),
            web: None,
            tui: Some("repo-stats: 3 PRs".to_string()),
            box_size: BoxSize::new(24, 1),
            extra: Default::default(),
        };
        let ev = slot_frame_to_sse(&params);
        assert_eq!(ev.event, SLOT_FRAME_EVENT);
        // Absent `web` must be omitted from the serialized payload.
        assert!(
            !ev.data.contains("\"web\""),
            "absent web omitted: {}",
            ev.data
        );
        let payload: SlotFramePayload = serde_json::from_str(&ev.data).unwrap();
        assert_eq!(payload.contribution_id, "repo-stats:badge");
        assert_eq!(payload.location, "status-bar");
        assert_eq!((payload.box_w, payload.box_h), (24, 1));
        assert_eq!(payload.tui.as_deref(), Some("repo-stats: 3 PRs"));
        assert_eq!(payload.web, None);
    }
}
