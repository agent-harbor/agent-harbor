// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The experimental plugin **panel frame** transport: `GET /api/v1/plugin/frames`
//! (SSE) and `POST /api/v1/plugin/events`.
//!
//! This is the real `ah-rest-server` route the browser's mini-LiveView runtime
//! subscribes to. A plugin's `panel/web/frame` is turned into a single
//! Server-Sent Event — keyed by `contributionId` — over the existing SSE/WS
//! fan-out, so the browser can **demux** the shared stream and morph each frame
//! into the right contribution box. The frame → SSE conversion is the frozen
//! [`crate::plugin_frame_relay`] seam (delegating to [`ah_plugin_protocol::relay`]);
//! this module mounts it on an actual axum route and adds the inbound
//! `contribution/event` endpoint that closes the LiveView round-trip.
//!
//! Everything is gated on `experimental.plugins`: when the framework is disabled
//! the routes return `404` (revealing no plugin surface), so on the default
//! (flag-off) product no plugin frame is ever relayed to any client.
//!
//! See `specs/Public/Plugin-Framework.md` §"The Frame Protocol".

use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use ah_plugin_protocol::activity::ActivityFeed;
use ah_plugin_protocol::inbox::InboxModel;
use ah_plugin_protocol::messages::{PanelTuiFrameParams, PanelWebFrameParams, SlotFrameParams};
use ah_plugin_protocol::relay::{
    SseEvent, activity_state_to_sse, inbox_state_to_sse, slot_frame_to_sse, tui_frame_to_sse,
};
use axum::{
    Json, Router,
    http::StatusCode,
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, post},
};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use tokio_stream::wrappers::BroadcastStream;

/// A `contribution/event` posted back by the browser runtime (mirrors the JS
/// `RuntimeEvent` the mini-LiveView client sends for a `data-ah-action` /
/// `data-ah-model` binding).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContributionEventRecord {
    /// The contribution the event targets (the demux key).
    pub contribution_id: String,
    /// The originating surface (`web`).
    #[serde(default)]
    pub surface: Option<String>,
    /// The event kind (`action` / `input`).
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
    /// The binding name (`refresh`, `range`, …).
    #[serde(default)]
    pub name: Option<String>,
    /// The optional bound value (for `input` events).
    #[serde(default)]
    pub value: Option<serde_json::Value>,
    /// For inbox action clicks (X7b): the item the action targets.
    #[serde(default)]
    pub item_id: Option<String>,
    /// For inbox action clicks (X7b): the action id clicked.
    #[serde(default)]
    pub action_id: Option<String>,
}

/// A `contribution/resize` posted back by the `ah-tui` dashboard when a plugin
/// panel's host-allocated box changes size (X8b). The server buffers it and the
/// supervisor forwards it to the host as a `contribution/resize` so the plugin can
/// re-render to the new box.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContributionResizeRecord {
    /// The contribution whose box changed.
    pub contribution_id: String,
    /// The originating surface (`tui`).
    #[serde(default)]
    pub surface: Option<String>,
    /// The new box width, in cells.
    pub box_w: u16,
    /// The new box height, in cells.
    pub box_h: u16,
}

/// The process-wide plugin frame fan-out: a broadcast of `panel/web/frame` SSE
/// events to every subscribed browser, plus a buffer of inbound
/// `contribution/event`s. Kept out of `AppState` (which has many construction
/// sites) as a single shared hub the route and any frame producer reach.
pub struct PluginFrameHub {
    tx: broadcast::Sender<SseEvent>,
    tui_tx: broadcast::Sender<SseEvent>,
    inbox_tx: broadcast::Sender<SseEvent>,
    activity_tx: broadcast::Sender<SseEvent>,
    events: Mutex<Vec<ContributionEventRecord>>,
    resizes: Mutex<Vec<ContributionResizeRecord>>,
}

impl PluginFrameHub {
    fn new() -> Self {
        let (tx, _rx) = broadcast::channel(256);
        let (tui_tx, _trx) = broadcast::channel(256);
        let (inbox_tx, _irx) = broadcast::channel(256);
        let (activity_tx, _arx) = broadcast::channel(256);
        Self {
            tx,
            tui_tx,
            inbox_tx,
            activity_tx,
            events: Mutex::new(Vec::new()),
            resizes: Mutex::new(Vec::new()),
        }
    }

    /// Subscribe a new browser to the frame fan-out.
    pub fn subscribe(&self) -> broadcast::Receiver<SseEvent> {
        self.tx.subscribe()
    }

    /// Subscribe a new `ah-tui` dashboard to the TUI panel + slot frame fan-out
    /// (X8b). Carries both `plugin.panel.tui.frame` (ANSI panel frames) and
    /// `plugin.slot.frame` (host-managed inline slot frames), demuxed by the
    /// dashboard on the SSE `event:` name.
    pub fn subscribe_tui(&self) -> broadcast::Receiver<SseEvent> {
        self.tui_tx.subscribe()
    }

    /// Subscribe a new browser to the inbox card snapshot fan-out (X7b).
    pub fn subscribe_inbox(&self) -> broadcast::Receiver<SseEvent> {
        self.inbox_tx.subscribe()
    }

    /// Subscribe a new browser to the activity card snapshot fan-out (X7b).
    pub fn subscribe_activity(&self) -> broadcast::Receiver<SseEvent> {
        self.activity_tx.subscribe()
    }

    /// Broadcast a host-ordered inbox card snapshot from the frozen
    /// [`InboxModel`] to every subscriber. The host owns ordering + the card
    /// render; the plugin only supplied typed item data.
    pub fn push_inbox(&self, model: &InboxModel) -> bool {
        self.inbox_tx.send(inbox_state_to_sse(model)).is_ok()
    }

    /// Broadcast a host-ordered, host-sanitized activity snapshot from the frozen
    /// [`ActivityFeed`] (built commercial-only). Never called on OSS.
    pub fn push_activity(&self, feed: &ActivityFeed) -> bool {
        self.activity_tx.send(activity_state_to_sse(feed)).is_ok()
    }

    /// Relay a plugin web frame to every subscriber. Mounts the frozen
    /// [`crate::plugin_frame_relay`] seam: the frame becomes one SSE event keyed
    /// by `contributionId`. Returns whether at least one subscriber received it.
    pub fn push_web_frame(&self, params: &PanelWebFrameParams) -> bool {
        match crate::plugin_frame_relay::relay_plugin_web_frame(true, params) {
            Some(event) => self.tx.send(event).is_ok(),
            None => false,
        }
    }

    /// Relay a plugin TUI (ANSI) panel frame to every `ah-tui` subscriber (X8b),
    /// keyed by `contributionId` on the frozen [`tui_frame_to_sse`] seam. Returns
    /// whether at least one subscriber received it.
    pub fn push_tui_frame(&self, params: &PanelTuiFrameParams) -> bool {
        self.tui_tx.send(tui_frame_to_sse(params)).is_ok()
    }

    /// Relay a host-managed inline slot frame to every `ah-tui` subscriber (X8b),
    /// keyed by `contributionId`. The dashboard reconstructs a `SlotFrameParams`
    /// and places + clamps it via the frozen host slot placer.
    pub fn push_slot_frame(&self, params: &SlotFrameParams) -> bool {
        self.tui_tx.send(slot_frame_to_sse(params)).is_ok()
    }

    /// Record an inbound `contribution/event` (drained by a frame producer).
    pub fn record_event(&self, event: ContributionEventRecord) {
        self.events.lock().expect("plugin event buffer").push(event);
    }

    /// Take and clear the buffered `contribution/event`s.
    pub fn drain_events(&self) -> Vec<ContributionEventRecord> {
        std::mem::take(&mut *self.events.lock().expect("plugin event buffer"))
    }

    /// Record an inbound `contribution/resize` (drained by the supervisor and
    /// forwarded to the host stdin) — the X8b TUI resize round-trip.
    pub fn record_resize(&self, resize: ContributionResizeRecord) {
        self.resizes.lock().expect("plugin resize buffer").push(resize);
    }

    /// Take and clear the buffered `contribution/resize`s.
    pub fn drain_resizes(&self) -> Vec<ContributionResizeRecord> {
        std::mem::take(&mut *self.resizes.lock().expect("plugin resize buffer"))
    }
}

static HUB: LazyLock<PluginFrameHub> = LazyLock::new(PluginFrameHub::new);

/// The shared plugin frame hub.
pub fn plugin_frame_hub() -> &'static PluginFrameHub {
    &HUB
}

/// Whether the Plugin Framework is enabled. Resolves `experimental.plugins` from
/// the host's merged config exactly as the extras / webhook handlers do, with an
/// `AH_EXPERIMENTAL_PLUGINS=1` env override so a headless host (or a test) can
/// enable the transport without a config file. Inert (false) by default.
pub(crate) fn plugin_frames_enabled() -> bool {
    // When present, the env override is authoritative (used by a headless host
    // and by tests); otherwise fall back to the host's merged config.
    if let Ok(v) = std::env::var("AH_EXPERIMENTAL_PLUGINS") {
        return v == "1" || v.eq_ignore_ascii_case("true");
    }
    let paths = config_core::paths::discover_paths(None);
    let json = config_core::load_all(&paths, None)
        .map(|r| r.json)
        .unwrap_or(serde_json::Value::Null);
    ah_plugin_protocol::gate::plugins_enabled(&json)
}

/// Whether the deployment is on the **commercial** tier, which additionally gates
/// the `activity-feed` transport (mirrors the `commercialAnalytics` / `promptFeed`
/// capability gate: the payload is never fetched on OSS). Off by default; an
/// `AH_PLUGIN_COMMERCIAL=1` env override lets a headless host (or a test) enable
/// it without a hosted-platform config.
pub(crate) fn plugin_commercial_enabled() -> bool {
    if let Ok(v) = std::env::var("AH_PLUGIN_COMMERCIAL") {
        return v == "1" || v.eq_ignore_ascii_case("true");
    }
    false
}

/// `GET /api/v1/plugin/frames` — the multiplexed `panel/web/frame` SSE stream the
/// browser mini-LiveView runtime subscribes to. `404` when the framework is off.
pub async fn plugin_frames_sse() -> Response {
    if !plugin_frames_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let rx = plugin_frame_hub().subscribe();
    let stream = BroadcastStream::new(rx).filter_map(|result| async move {
        match result {
            Ok(event) => Some(Ok::<Event, std::convert::Infallible>(
                Event::default().event(event.event).data(event.data),
            )),
            // A lagged/closed receiver just yields nothing further.
            Err(_) => None,
        }
    });
    Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keep-alive"))
        .into_response()
}

/// `GET /api/v1/plugin/tui-frames` — the multiplexed `panel/tui/frame` +
/// `slot/frame` SSE stream the `ah-tui` dashboard subscribes to (X8b). `404` when
/// the framework is off (mirrors the X7a web frames route, so the flag-off TUI is
/// byte-identical: no plugin surface is ever exposed).
pub async fn plugin_tui_frames_sse() -> Response {
    if !plugin_frames_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let rx = plugin_frame_hub().subscribe_tui();
    let stream = BroadcastStream::new(rx).filter_map(|result| async move {
        match result {
            Ok(event) => Some(Ok::<Event, std::convert::Infallible>(
                Event::default().event(event.event).data(event.data),
            )),
            Err(_) => None,
        }
    });
    Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keep-alive"))
        .into_response()
}

/// `GET /api/v1/plugin/inbox` — the host-ordered inbox card snapshot SSE stream
/// the browser dashboard subscribes to (X7b). `404` when the framework is off.
pub async fn plugin_inbox_sse() -> Response {
    if !plugin_frames_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let rx = plugin_frame_hub().subscribe_inbox();
    let stream = BroadcastStream::new(rx).filter_map(|result| async move {
        match result {
            Ok(event) => Some(Ok::<Event, std::convert::Infallible>(
                Event::default().event(event.event).data(event.data),
            )),
            Err(_) => None,
        }
    });
    Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keep-alive"))
        .into_response()
}

/// `GET /api/v1/plugin/activity` — the host-ordered, host-sanitized activity card
/// snapshot SSE stream (X7b, **commercial-tier**). `404` unless the framework is
/// on AND the deployment is commercial, so on OSS the activity payload is never
/// fetched/loaded.
pub async fn plugin_activity_sse() -> Response {
    if !plugin_frames_enabled() || !plugin_commercial_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let rx = plugin_frame_hub().subscribe_activity();
    let stream = BroadcastStream::new(rx).filter_map(|result| async move {
        match result {
            Ok(event) => Some(Ok::<Event, std::convert::Infallible>(
                Event::default().event(event.event).data(event.data),
            )),
            Err(_) => None,
        }
    });
    Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keep-alive"))
        .into_response()
}

/// `POST /api/v1/plugin/events` — a `contribution/event` from the browser
/// runtime (the LiveView round-trip). `404` when the framework is off.
pub async fn post_plugin_event(Json(event): Json<ContributionEventRecord>) -> Response {
    if !plugin_frames_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    plugin_frame_hub().record_event(event);
    StatusCode::ACCEPTED.into_response()
}

/// `POST /api/v1/plugin/resize` — a `contribution/resize` from the `ah-tui`
/// dashboard (X8b): the plugin panel's host-allocated box changed size. `404`
/// when the framework is off.
pub async fn post_plugin_resize(Json(resize): Json<ContributionResizeRecord>) -> Response {
    if !plugin_frames_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    plugin_frame_hub().record_resize(resize);
    StatusCode::ACCEPTED.into_response()
}

/// The plugin frame routes, mounted under `/api/v1` by the main router.
pub fn routes<S>() -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    Router::new()
        .route("/plugin/frames", get(plugin_frames_sse))
        .route("/plugin/tui-frames", get(plugin_tui_frames_sse))
        .route("/plugin/inbox", get(plugin_inbox_sse))
        .route("/plugin/activity", get(plugin_activity_sse))
        .route("/plugin/events", post(post_plugin_event))
        .route("/plugin/resize", post(post_plugin_resize))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_plugin_protocol::relay::WebFramePayload;

    fn sample() -> PanelWebFrameParams {
        PanelWebFrameParams {
            contribution_id: "repo-stats:repo-overview".to_string(),
            viewer: Some("viewer-1".to_string()),
            html: "<section><h3>Repository Stats</h3><p>Hello, Panel!</p></section>".to_string(),
            morph: Some("outer".to_string()),
            extra: Default::default(),
        }
    }

    #[test]
    fn push_web_frame_relays_demuxable_event_to_subscribers() {
        let hub = PluginFrameHub::new();
        let mut rx = hub.subscribe();
        assert!(hub.push_web_frame(&sample()));
        let event: SseEvent = rx.try_recv().expect("frame delivered");
        assert_eq!(event.event, ah_plugin_protocol::relay::WEB_FRAME_EVENT);
        let payload: WebFramePayload = serde_json::from_str(&event.data).unwrap();
        assert_eq!(payload.contribution_id, "repo-stats:repo-overview");
        assert!(payload.html.contains("Hello, Panel!"));
    }

    #[test]
    fn records_and_drains_contribution_events() {
        let hub = PluginFrameHub::new();
        hub.record_event(ContributionEventRecord {
            contribution_id: "repo-stats:repo-overview".to_string(),
            surface: Some("web".to_string()),
            kind: Some("action".to_string()),
            name: Some("refresh".to_string()),
            value: None,
            item_id: None,
            action_id: None,
        });
        let drained = hub.drain_events();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].name.as_deref(), Some("refresh"));
        assert!(hub.drain_events().is_empty());
    }

    #[test]
    fn push_inbox_relays_host_ordered_snapshot() {
        use ah_plugin_protocol::messages::{InboxAction, InboxItem};
        use ah_plugin_protocol::relay::{INBOX_STATE_EVENT, InboxSnapshot};

        let hub = PluginFrameHub::new();
        let mut rx = hub.subscribe_inbox();
        let mut model = InboxModel::new();
        // Agent task card + a plugin item at the same urgency band: the host
        // orders agent-before-plugin.
        model.upsert_agent_task(InboxItem {
            id: "sess-1".to_string(),
            kind: "agent.needs-input".to_string(),
            title: "Session needs input".to_string(),
            body: String::new(),
            urgency: "high".to_string(),
            actions: vec![],
            state: "pending".to_string(),
            links: vec![],
            ts: 9,
            extra: Default::default(),
        });
        model.upsert(
            "repo-stats:review-waiting",
            InboxItem {
                id: "review-github-102".to_string(),
                kind: "pr.review-requested".to_string(),
                title: "PR #102 waiting for review".to_string(),
                body: String::new(),
                urgency: "high".to_string(),
                actions: vec![InboxAction {
                    id: "snooze".to_string(),
                    label: "Snooze".to_string(),
                    kind: "snooze".to_string(),
                    href: None,
                    confirm: false,
                    extra: Default::default(),
                }],
                state: "pending".to_string(),
                links: vec![],
                ts: 5,
                extra: Default::default(),
            },
        );
        assert!(hub.push_inbox(&model));
        let event: SseEvent = rx.try_recv().expect("inbox snapshot delivered");
        assert_eq!(event.event, INBOX_STATE_EVENT);
        let snap: InboxSnapshot = serde_json::from_str(&event.data).unwrap();
        assert_eq!(snap.items.len(), 2);
        // Host order: agent card first, plugin card second (same urgency band).
        assert_eq!(snap.items[0].source, "agent");
        assert!(!snap.items[0].is_plugin);
        assert_eq!(snap.items[1].source, "repo-stats");
        assert!(snap.items[1].is_plugin);
        assert_eq!(snap.items[1].actions[0].kind, "snooze");
    }

    #[test]
    fn push_activity_relays_sanitized_ordered_snapshot() {
        use ah_plugin_protocol::activity::{ActivityLimits, build_activity_feed};
        use ah_plugin_protocol::extensions::DeploymentTier;
        use ah_plugin_protocol::messages::ActivityItem;
        use ah_plugin_protocol::relay::{ACTIVITY_STATE_EVENT, ActivitySnapshot};

        let hub = PluginFrameHub::new();
        let mut rx = hub.subscribe_activity();
        let feed = build_activity_feed(
            DeploymentTier::commercial(),
            &ActivityLimits::default(),
            || {
                vec![(
                    "work-activity:user-activity".to_string(),
                    ActivityItem {
                        id: Some("act-1".to_string()),
                        kind: "review.performed".to_string(),
                        sort_key: 1,
                        ts: 10,
                        title: "\x1b[31m<b>Performed a review</b>".to_string(),
                        body: String::new(),
                        links: vec![],
                        frame: None,
                        extra: Default::default(),
                    },
                )]
            },
        )
        .expect("commercial builds a feed");
        assert!(hub.push_activity(&feed));
        let event: SseEvent = rx.try_recv().expect("activity snapshot delivered");
        assert_eq!(event.event, ACTIVITY_STATE_EVENT);
        let snap: ActivitySnapshot = serde_json::from_str(&event.data).unwrap();
        assert_eq!(snap.items.len(), 1);
        // Host-sanitized: no ANSI/markup survives into the card.
        assert!(!snap.items[0].title.contains('\x1b'));
        assert!(!snap.items[0].title.contains('<'));
    }

    #[test]
    fn push_tui_frame_relays_ansi_event_to_tui_subscribers() {
        use ah_plugin_protocol::messages::PanelTuiFrameParams;
        use ah_plugin_protocol::relay::{TUI_FRAME_EVENT, TuiFramePayload};

        let hub = PluginFrameHub::new();
        let mut rx = hub.subscribe_tui();
        assert!(hub.push_tui_frame(&PanelTuiFrameParams {
            contribution_id: "repo-stats:repo-overview".to_string(),
            viewer: Some("v1".to_string()),
            ansi: Some("\u{1b}[1mRepository Stats\u{1b}[0m".to_string()),
            extra: Default::default(),
        }));
        let event: SseEvent = rx.try_recv().expect("tui frame delivered");
        assert_eq!(event.event, TUI_FRAME_EVENT);
        let payload: TuiFramePayload = serde_json::from_str(&event.data).unwrap();
        assert_eq!(payload.contribution_id, "repo-stats:repo-overview");
        assert!(payload.ansi.contains("Repository Stats"));
    }

    #[test]
    fn push_slot_frame_relays_slot_event_to_tui_subscribers() {
        use ah_plugin_protocol::messages::{BoxSize, SlotFrameParams};
        use ah_plugin_protocol::relay::{SLOT_FRAME_EVENT, SlotFramePayload};

        let hub = PluginFrameHub::new();
        let mut rx = hub.subscribe_tui();
        assert!(hub.push_slot_frame(&SlotFrameParams {
            contribution_id: "repo-stats:badge".to_string(),
            location: "status-bar".to_string(),
            web: None,
            tui: Some("repo-stats: 3 PRs".to_string()),
            box_size: BoxSize::new(24, 1),
            extra: Default::default(),
        }));
        let event: SseEvent = rx.try_recv().expect("slot frame delivered");
        assert_eq!(event.event, SLOT_FRAME_EVENT);
        let payload: SlotFramePayload = serde_json::from_str(&event.data).unwrap();
        assert_eq!(payload.location, "status-bar");
        assert_eq!((payload.box_w, payload.box_h), (24, 1));
        assert_eq!(payload.tui.as_deref(), Some("repo-stats: 3 PRs"));
    }

    #[test]
    fn records_and_drains_contribution_resizes() {
        let hub = PluginFrameHub::new();
        hub.record_resize(ContributionResizeRecord {
            contribution_id: "repo-stats:repo-overview".to_string(),
            surface: Some("tui".to_string()),
            box_w: 40,
            box_h: 12,
        });
        let drained = hub.drain_resizes();
        assert_eq!(drained.len(), 1);
        assert_eq!((drained[0].box_w, drained[0].box_h), (40, 12));
        assert_eq!(drained[0].surface.as_deref(), Some("tui"));
        assert!(hub.drain_resizes().is_empty(), "drain clears the buffer");
    }

    #[test]
    fn event_record_uses_the_runtime_wire_shape() {
        // The browser runtime posts `{contributionId, surface, type, name}`.
        let json = r#"{"contributionId":"repo-stats:repo-overview","surface":"web","type":"action","name":"refresh"}"#;
        let ev: ContributionEventRecord = serde_json::from_str(json).unwrap();
        assert_eq!(ev.contribution_id, "repo-stats:repo-overview");
        assert_eq!(ev.kind.as_deref(), Some("action"));
    }
}
