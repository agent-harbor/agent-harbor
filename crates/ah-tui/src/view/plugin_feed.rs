// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **live** plugin surface feed for the `ah-tui` dashboard (Plugin-Framework
//! **X8b**, EXPERIMENTAL).
//!
//! Behind `experimental.plugins`, the dashboard subscribes to the running plugin
//! host's `panel/tui/frame` + `slot/frame` stream — served by the same
//! `ah-rest-server` the TUI already talks to on `GET /api/v1/plugin/tui-frames`
//! (X8a spawns + supervises that host). As frames arrive this feed:
//!
//!   - lazily **attaches** an [`AnalyticsPluginSurface`] to the Analytics
//!     [`AnalyticsViewModel`] (the surface stays `None` until a real live frame
//!     arrives — nothing the test set),
//!   - opens the streamed contribution and stores its latest ANSI frame so the
//!     Analytics screen re-composites it through the frozen VT compositor (X7c),
//!     and places the streamed status-bar slot via the frozen host slot placer,
//!   - routes the focused panel's **key** back to the host as a
//!     `contribution/event` (POST `/api/v1/plugin/events`) and each panel's real
//!     **box** (its drawn content rect, after its first frame and on every
//!     change) as a `contribution/resize` (POST `/api/v1/plugin/resize`) —
//!     closing the LiveView round-trip so a `refresh`/resize re-renders in the
//!     host.
//!
//! Everything is gated: the feed is only ever constructed when the flag is on, so
//! with the flag off no surface is attached and the dashboard is byte-identical.

use std::net::SocketAddr;

use ah_plugin_protocol::container::Scope;
use ah_plugin_protocol::messages::{
    ContributionEventParams, ContributionResizeParams, SlotFrameParams, SlotUpsertParams,
};
use ah_plugin_protocol::relay::{
    HOST_STATE_EVENT, HostStatePayload, SLOT_FRAME_EVENT, SLOT_UPSERT_EVENT, SlotFramePayload,
    TUI_FRAME_EVENT, TuiFramePayload, VIEWER_INTENT_EVENT,
};
use ah_plugin_protocol::slot::place_slot;
use crossbeam_channel as chan;
use ratatui::layout::Rect;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::view::plugin_panel::{AnalyticsPluginSurface, LivePluginPanels};
use crate::view_model::analytics_model::AnalyticsViewModel;

/// The SSE path the dashboard subscribes to for live TUI panel + slot frames.
const TUI_FRAMES_PATH: &str = "/api/v1/plugin/tui-frames";
/// The events POST path (the key round-trip back to the host).
const EVENTS_PATH: &str = "/api/v1/plugin/events";
/// The resize POST path (the panel-resize round-trip back to the host).
const RESIZE_PATH: &str = "/api/v1/plugin/resize";

/// Where a session viewer tells the host it shows a status row widget, with
/// the session and the view (protocol 1.4, `specs/Plugin-Framework.md`
/// § Per-viewer slot content).
const OPEN_PATH: &str = "/api/v1/plugin/open";

/// Where a session viewer tells the host it stopped showing a widget.
const CLOSE_PATH: &str = "/api/v1/plugin/close";

/// Where a session viewer sends a contributed widget's `intent` action
/// (protocol 1.5, `specs/Intents.md` § A status row widget's `intent`
/// action); the reply is the layer's `intent/result`.
const INTENT_PATH: &str = "/api/v1/plugin/intent";
/// Scope/time-range/theme the live panel container is created with (matches the
/// Analytics screen's global scope).
const FEED_SCOPE: Scope = Scope::Global;
const FEED_TIME_RANGE: &str = "24h";
const FEED_THEME: &str = "dark";

/// One demuxed message read off the live TUI feed.
enum FeedMsg {
    /// A `panel/tui/frame`: the ANSI frame for a contribution's TUI panel box.
    TuiFrame {
        contribution_id: String,
        ansi: String,
    },
    /// A `slot/frame`: a host-managed inline slot to place + clamp.
    Slot(SlotFrameParams),
    /// A `slot/upsert` (protocol 1.1): a status row widget's typed content.
    SlotUpsert(SlotUpsertParams),
    /// The plugin host's state: up with its plugins' declared widgets, or
    /// down.
    HostState(HostStatePayload),
    /// The intents layer's answer to a widget's `intent` action this viewer
    /// sent ([`StatusWidgetFeed::post_intent`]).
    IntentResult {
        contribution_id: String,
        ok: bool,
        code: Option<String>,
    },
    /// A granted intent of the `viewed` path, sent to this viewer by the
    /// server (`specs/Intents.md` § Where the layer runs). Addressed to
    /// `viewer`; [`StatusWidgetFeed::drain`] keeps only this viewer's.
    ViewerIntent {
        viewer: String,
        intent: ah_core::dashboard_wire::ViewerIntent,
    },
    /// The frame stream (re)connected: the server answered the SSE request
    /// with `200`. Sent before the connection's first event.
    Connected,
}

/// The data of a `plugin.viewer.intent` event: the viewer it is addressed to
/// and the decided intent.
#[derive(serde::Deserialize)]
struct ViewerIntentPayload {
    viewer: String,
    intent: ah_core::dashboard_wire::ViewerIntent,
}

/// The first wait before the dashboard's feed reconnects after its stream
/// ended or failed; each failed attempt doubles it up to
/// [`RECONNECT_MAX_DELAY`], and a successful connection resets it.
const RECONNECT_MIN_DELAY: std::time::Duration = std::time::Duration::from_millis(250);
/// The longest wait between reconnection attempts.
const RECONNECT_MAX_DELAY: std::time::Duration = std::time::Duration::from_secs(5);

/// The live plugin surface feed. Owns the background SSE subscription task and the
/// server address it POSTs key/resize round-trips back to.
pub struct PluginSurfaceFeed {
    rx: chan::Receiver<FeedMsg>,
    addr: SocketAddr,
    /// The viewer's tenant, sent as `X-AH-Tenant` on the SSE GET and the
    /// event/resize POSTs so per-tenant deployments route this dashboard's frames
    /// to the right tenant channel. `None` on the single-tenant/default path, in
    /// which case the header is omitted entirely (byte-identical to before).
    tenant: Option<String>,
    task: tokio::task::JoinHandle<()>,
}

impl PluginSurfaceFeed {
    /// Subscribe to the live `panel/tui/frame` + `slot/frame` stream on `addr`
    /// (the `ah-rest-server` the dashboard already talks to). Spawns a background
    /// task that demuxes the SSE stream into this feed's queue. `tenant` scopes the
    /// subscription to the viewer's tenant (omitted when `None`). The caller only
    /// ever constructs this behind `experimental.plugins`.
    ///
    /// The subscription reconnects whenever its stream ends or fails (an
    /// `ah-rest-server` restart, a dropped connection), with a backoff from
    /// [`RECONNECT_MIN_DELAY`] to [`RECONNECT_MAX_DELAY`]; each new connection
    /// makes the dashboard report every panel's box again (see
    /// [`apply_pending`](Self::apply_pending)).
    pub fn connect(addr: SocketAddr, tenant: Option<String>) -> Self {
        let (tx, rx) = chan::unbounded::<FeedMsg>();
        let stream_tenant = tenant.clone();
        let task = tokio::spawn(async move {
            let mut delay = RECONNECT_MIN_DELAY;
            loop {
                let mut connected = false;
                if let Err(err) = stream_tui_frames_once(
                    addr,
                    TUI_FRAMES_PATH,
                    stream_tenant.as_deref(),
                    &tx,
                    &mut connected,
                )
                .await
                {
                    tracing::debug!(target: "plugin_feed", "tui-frames stream failed: {err}");
                } else {
                    tracing::debug!(target: "plugin_feed", "tui-frames stream ended");
                }
                delay = if connected {
                    RECONNECT_MIN_DELAY
                } else {
                    (delay * 2).min(RECONNECT_MAX_DELAY)
                };
                tokio::time::sleep(delay).await;
            }
        });
        Self {
            rx,
            addr,
            tenant,
            task,
        }
    }

    /// Drain every pending live frame into the Analytics surface, attaching the
    /// surface on the first frame. Returns whether anything changed (so the caller
    /// can request a redraw). No-op returning `false` when nothing is pending.
    pub fn apply_pending(&self, vm: &mut AnalyticsViewModel) -> bool {
        let mut changed = false;
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                FeedMsg::TuiFrame {
                    contribution_id,
                    ansi,
                } => {
                    let surface = ensure_surface(vm);
                    // Open the streamed contribution the first time we see it, then
                    // store its latest ANSI frame (re-composited on the next render).
                    if !surface
                        .panels
                        .container()
                        .panels()
                        .iter()
                        .any(|p| p.contribution_id == contribution_id)
                    {
                        surface.panels.open(contribution_id.clone());
                    }
                    surface.panels.set_frame(contribution_id, ansi.into_bytes());
                    changed = true;
                }
                FeedMsg::Slot(params) => {
                    if let Some(placed) = place_slot(&params) {
                        let surface = ensure_surface(vm);
                        surface.status_slot = Some(placed);
                        changed = true;
                    }
                }
                // A new connection may be to a new server process, which
                // holds no box for this dashboard's panels: report each box
                // again (deduplicated again from here on). Before the first
                // frame there is no surface and nothing to report.
                FeedMsg::Connected => {
                    if let Some(surface) = vm.plugin_surface_mut() {
                        surface.panels.forget_box_reports();
                        surface.panels.forget_theme_events();
                    }
                }
                // The session viewer's status row widgets are not the
                // dashboard's ([`StatusWidgetFeed`]).
                FeedMsg::SlotUpsert(_)
                | FeedMsg::HostState(_)
                | FeedMsg::IntentResult { .. }
                | FeedMsg::ViewerIntent { .. } => {}
            }
        }
        changed
    }

    /// Route the focused panel's key back to the host as a `contribution/event`
    /// (surface `tui`). No-op when no surface / no focused panel consumes the key.
    pub fn route_key(&self, vm: &AnalyticsViewModel, key: &str) {
        let Some(surface) = vm.plugin_surface() else {
            return;
        };
        let Some(ev) = surface.panels.on_key(key) else {
            return;
        };
        self.post_event(&ev);
    }

    /// Tell the host each open panel's real box as `contribution/resize`
    /// (`specs/Plugin-Framework.md` § Box size): the content rect the Analytics
    /// screen last drew the panel into, once after its first frame and again
    /// whenever it changed (a terminal resize, a change of the band or of the
    /// tab strip). An unchanged box is not resent. Called after each frame;
    /// no-op when no surface is attached.
    ///
    /// It also sends each panel the `theme` contribution event
    /// (`{ base, depth, glyphs }`, `specs/Design-System/UI-Kit.md`
    /// § "`ah-tui-kit`: the TUI side") the screen last drew it with: once
    /// after its first frame, again when the theme changes, and again on a
    /// new connection.
    pub fn report_boxes(&self, vm: &mut AnalyticsViewModel) {
        let Some(surface) = vm.plugin_surface_mut() else {
            return;
        };
        for rz in surface.panels.take_box_reports() {
            self.post_resize(&rz);
        }
        for ev in surface.panels.take_theme_events() {
            self.post_event(&ev);
        }
    }

    /// POST a `contribution/event` back to the host (fire-and-forget).
    fn post_event(&self, ev: &ContributionEventParams) {
        let body = serde_json::json!({
            "contributionId": ev.contribution_id,
            "surface": "tui",
            "type": ev.event.event_type,
            "name": ev.event.name,
            "value": ev.event.value,
        });
        self.post(EVENTS_PATH, body.to_string());
    }

    /// POST a `contribution/resize` back to the host (fire-and-forget).
    fn post_resize(&self, rz: &ContributionResizeParams) {
        let body = serde_json::json!({
            "contributionId": rz.contribution_id,
            "surface": "tui",
            "boxW": rz.box_size.w,
            "boxH": rz.box_size.h,
        });
        self.post(RESIZE_PATH, body.to_string());
    }

    /// Fire a best-effort HTTP POST to `path` with `body` on a spawned task.
    fn post(&self, path: &'static str, body: String) {
        let addr = self.addr;
        let tenant = self.tenant.clone();
        tokio::spawn(async move {
            let _ = http_post(addr, path, &body, tenant.as_deref()).await;
        });
    }
}

impl Drop for PluginSurfaceFeed {
    /// Stop the subscription: it reconnects forever otherwise.
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Attach an empty [`AnalyticsPluginSurface`] if none is present yet, returning a
/// mutable handle to it. Called only from the feed (which exists only behind the
/// flag), so this never runs on the default product.
fn ensure_surface(vm: &mut AnalyticsViewModel) -> &mut AnalyticsPluginSurface {
    if vm.plugin_surface().is_none() {
        // The placeholder area is irrelevant: the Analytics screen `place()`s the
        // container into its real host-allocated Rect at render time.
        let panels = LivePluginPanels::new(
            Rect::new(0, 0, 1, 1),
            FEED_SCOPE,
            FEED_TIME_RANGE,
            FEED_THEME,
        );
        vm.attach_plugin_surface(AnalyticsPluginSurface::new(panels));
    }
    vm.plugin_surface_mut().expect("surface just attached")
}

/// The `X-AH-Tenant` request line (with trailing CRLF) for `tenant`, or an empty
/// string when no tenant is configured — so the emitted request is byte-identical
/// to the pre-tenant path on the single-tenant/default deployment.
fn tenant_header_line(tenant: Option<&str>) -> String {
    match tenant.filter(|t| !t.is_empty()) {
        Some(t) => format!("X-AH-Tenant: {t}\r\n"),
        None => String::new(),
    }
}

/// Open the SSE connection and demux `panel/tui/frame` + `slot/frame` events into
/// `tx` until the stream ends: one connection to the stream's plain path. The
/// dashboard reconnects through [`stream_tui_frames_once`] and the session
/// viewer's [`StatusWidgetFeed`] names its viewer in the path, so only the
/// request-shape tests below use this.
#[cfg(test)]
async fn stream_tui_frames(
    addr: SocketAddr,
    tenant: Option<String>,
    tx: chan::Sender<FeedMsg>,
) -> std::io::Result<()> {
    let mut connected = false;
    stream_tui_frames_once(
        addr,
        TUI_FRAMES_PATH,
        tenant.as_deref(),
        &tx,
        &mut connected,
    )
    .await
}

/// One SSE connection: send the request, and once the server answers `200`
/// set `connected` and enqueue [`FeedMsg::Connected`], then demux events into
/// `tx` until the stream ends. A non-`200` answer ends it without either.
async fn stream_tui_frames_once(
    addr: SocketAddr,
    path: &str,
    tenant: Option<&str>,
    tx: &chan::Sender<FeedMsg>,
    connected: &mut bool,
) -> std::io::Result<()> {
    let mut stream = TcpStream::connect(addr).await?;
    let tenant_line = tenant_header_line(tenant);
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nAccept: text/event-stream\r\n{tenant_line}\r\n"
    );
    stream.write_all(req.as_bytes()).await?;

    let mut acc = String::new();
    let mut buf = [0u8; 4096];
    let mut event_name: Option<String> = None;
    let mut data = String::new();
    let mut headers_done = false;

    loop {
        let n = stream.read(&mut buf).await?;
        if n == 0 {
            return Ok(());
        }
        acc.push_str(&String::from_utf8_lossy(&buf[..n]));

        // Skip the HTTP response headers exactly once; a status other than
        // `200` (the framework off: `404`) ends this connection.
        if !headers_done {
            if let Some(idx) = acc.find("\r\n\r\n") {
                let status_ok = acc.lines().next().and_then(|line| line.split_whitespace().nth(1))
                    == Some("200");
                if !status_ok {
                    return Ok(());
                }
                acc = acc[idx + 4..].to_string();
                headers_done = true;
                *connected = true;
                let _ = tx.send(FeedMsg::Connected);
            } else {
                continue;
            }
        }

        // Dispatch every complete SSE line (terminated by `\n`).
        while let Some(nl) = acc.find('\n') {
            let line = acc[..nl].trim_end_matches('\r').to_string();
            acc = acc[nl + 1..].to_string();
            if line.is_empty() {
                // End of one event: dispatch what we accumulated.
                if let Some(name) = event_name.take() {
                    dispatch_event(&name, &data, tx);
                }
                data.clear();
            } else if let Some(rest) = line.strip_prefix("event:") {
                event_name = Some(rest.trim().to_string());
            } else if let Some(rest) = line.strip_prefix("data:") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(rest.trim_start());
            }
            // `:`-prefixed keep-alive comments and other fields are ignored.
        }
    }
}

/// Decode one dispatched SSE event into a [`FeedMsg`] and enqueue it.
fn dispatch_event(name: &str, data: &str, tx: &chan::Sender<FeedMsg>) {
    match name {
        TUI_FRAME_EVENT => {
            if let Ok(payload) = serde_json::from_str::<TuiFramePayload>(data) {
                let _ = tx.send(FeedMsg::TuiFrame {
                    contribution_id: payload.contribution_id,
                    ansi: payload.ansi,
                });
            }
        }
        SLOT_FRAME_EVENT => {
            if let Ok(payload) = serde_json::from_str::<SlotFramePayload>(data) {
                let params = SlotFrameParams {
                    contribution_id: payload.contribution_id,
                    location: payload.location,
                    web: payload.web,
                    tui: payload.tui,
                    box_size: ah_plugin_protocol::messages::BoxSize::new(
                        payload.box_w,
                        payload.box_h,
                    ),
                    extra: Default::default(),
                };
                let _ = tx.send(FeedMsg::Slot(params));
            }
        }
        SLOT_UPSERT_EVENT => {
            if let Ok(params) = serde_json::from_str::<SlotUpsertParams>(data) {
                let _ = tx.send(FeedMsg::SlotUpsert(params));
            }
        }
        VIEWER_INTENT_EVENT => {
            if let Ok(payload) = serde_json::from_str::<ViewerIntentPayload>(data) {
                let _ = tx.send(FeedMsg::ViewerIntent {
                    viewer: payload.viewer,
                    intent: payload.intent,
                });
            }
        }
        HOST_STATE_EVENT => {
            if let Ok(state) = serde_json::from_str::<HostStatePayload>(data) {
                let _ = tx.send(FeedMsg::HostState(state));
            }
        }
        _ => {}
    }
}

/// One message of a [`StatusWidgetFeed`].
#[derive(Debug, Clone)]
pub enum StatusFeedEvent {
    /// The plugin host is up with these plugins' declared widgets, or down.
    HostState(HostStatePayload),
    /// A status row widget's typed content (`slot/upsert`), boxed: it is
    /// several times the size of the other events.
    SlotUpsert(Box<SlotUpsertParams>),
    /// A plugin panel's latest ANSI frame, for a widget's panel popup.
    PanelFrame {
        contribution_id: String,
        ansi: String,
    },
    /// The intents layer's answer to a widget's `intent` action: whether it
    /// ran, and the code of its refusal (`not-granted`, `invalid`,
    /// `unavailable`, `refused`) when it did not.
    IntentResult {
        contribution_id: String,
        ok: bool,
        code: Option<String>,
    },
    /// A granted popup or account switch of this viewer's own session, to be
    /// applied to the session the viewer shows (`specs/Intents.md`).
    ViewerIntent(ah_core::dashboard_wire::ViewerIntent),
}

/// The session viewer's live feed of the status row widgets Extensions
/// contribute (`specs/Session-Viewer-Status-Bar.md` § Contributed widgets):
/// the same `GET /api/v1/plugin/tui-frames` stream the dashboard reads, of
/// which it takes the host's state, the `slot/upsert`s and the panel frames
/// (a widget's action may open its plugin's panel as a popup). Like the
/// dashboard's feed it exists only behind `experimental.plugins` with a host
/// address configured.
///
/// Each feed is one viewer (protocol 1.4, `specs/Plugin-Framework.md`
/// § Per-viewer slot content): it draws a random viewer id when it connects,
/// names it on the stream (`?viewer=<id>`), so the server sends it the
/// content plugins address to it and no other viewer's, and tells the host
/// which widgets it shows with which session and view ([`Self::post_open`],
/// [`Self::post_close`]).
pub struct StatusWidgetFeed {
    rx: chan::Receiver<FeedMsg>,
    /// The stream's own sender, for the answers of the intents this viewer
    /// sends, so they arrive in [`Self::drain`] with the rest.
    tx: chan::Sender<FeedMsg>,
    addr: SocketAddr,
    tenant: Option<String>,
    viewer: String,
    _task: tokio::task::JoinHandle<()>,
}

/// A new viewer id: `v-` and 128 random bits in hex (the protocol allows
/// `A`–`Z`, `a`–`z`, `0`–`9`, `-` and `_`, at most 64 characters).
fn new_viewer_id() -> String {
    format!("v-{}", uuid::Uuid::new_v4().simple())
}

impl StatusWidgetFeed {
    /// Subscribe to the stream on `addr` for `tenant` (omitted when `None`)
    /// as a new viewer. Must be called within a tokio runtime.
    pub fn connect(addr: SocketAddr, tenant: Option<String>) -> Self {
        let (tx, rx) = chan::unbounded::<FeedMsg>();
        let stream_tenant = tenant.clone();
        let viewer = new_viewer_id();
        let path = format!("{TUI_FRAMES_PATH}?viewer={viewer}");
        let results = tx.clone();
        let task = tokio::spawn(async move {
            let mut connected = false;
            if let Err(err) =
                stream_tui_frames_once(addr, &path, stream_tenant.as_deref(), &tx, &mut connected)
                    .await
            {
                tracing::debug!(target: "plugin_feed", "status widget stream ended: {err}");
            }
        });
        Self {
            rx,
            tx: results,
            addr,
            tenant,
            viewer,
            _task: task,
        }
    }

    /// Send a contributed widget's `intent` action: `url`, with the plugin of
    /// `contribution_id` (`<plugin-id>:<slot-id>`) as the origin and this
    /// viewer named, so a grant scoped to the viewed session can be checked
    /// (protocol 1.5). The layer's answer arrives in [`Self::drain`] as
    /// [`StatusFeedEvent::IntentResult`]; no answer (the server unreachable, or
    /// a server of an older minor) is `unavailable`.
    pub fn post_intent(&self, contribution_id: &str, url: &str) {
        let body = serde_json::json!({
            "contributionId": contribution_id,
            "viewer": self.viewer,
            "url": url,
        })
        .to_string();
        let addr = self.addr;
        let tenant = self.tenant.clone();
        let tx = self.tx.clone();
        let contribution_id = contribution_id.to_string();
        tokio::spawn(async move {
            let reply = http_post_reading(addr, INTENT_PATH, &body, tenant.as_deref())
                .await
                .ok()
                .flatten()
                .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
            let ok = reply.as_ref().and_then(|v| v["ok"].as_bool()).unwrap_or(false);
            let code = if ok {
                None
            } else {
                Some(
                    reply
                        .as_ref()
                        .and_then(|v| v["error"]["code"].as_str())
                        .unwrap_or("unavailable")
                        .to_string(),
                )
            };
            let _ = tx.send(FeedMsg::IntentResult {
                contribution_id,
                ok,
                code,
            });
        });
    }

    /// This viewer's id, as it names itself to the server.
    pub fn viewer(&self) -> &str {
        &self.viewer
    }

    /// Tell the host this viewer shows the status row widget whose slot is
    /// `contribution_id` (`<plugin-id>:<slot-id>`), viewing `session` in
    /// `view`, on a row of `width` columns (`contribution/open`, protocol
    /// 1.4). Fire-and-forget.
    pub fn post_open(&self, contribution_id: &str, session: &str, view: &str, width: u16) {
        let body = serde_json::json!({
            "contributionId": contribution_id,
            "viewer": self.viewer,
            "session": session,
            "view": view,
            "boxW": width.max(1),
        });
        self.post(OPEN_PATH, body.to_string());
    }

    /// Tell the host this viewer stopped showing the widget
    /// (`contribution/close`, protocol 1.4). Fire-and-forget.
    pub fn post_close(&self, contribution_id: &str) {
        let body = serde_json::json!({
            "contributionId": contribution_id,
            "viewer": self.viewer,
        });
        self.post(CLOSE_PATH, body.to_string());
    }

    /// POST `body` to `path` on a spawned task, outside the render loop.
    fn post(&self, path: &'static str, body: String) {
        let addr = self.addr;
        let tenant = self.tenant.clone();
        tokio::spawn(async move {
            let _ = http_post(addr, path, &body, tenant.as_deref()).await;
        });
    }

    /// The feed the environment configures, as the dashboard's
    /// (`AH_EXPERIMENTAL_PLUGINS`, `AH_PLUGIN_TUI_FRAMES_ADDR`,
    /// `AH_PLUGIN_TENANT`); `None` when the framework is off, no host
    /// address is set, or there is no tokio runtime to run it on.
    pub fn from_env() -> Option<Self> {
        let enabled = std::env::var("AH_EXPERIMENTAL_PLUGINS")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        if !enabled {
            return None;
        }
        let addr: SocketAddr = std::env::var("AH_PLUGIN_TUI_FRAMES_ADDR").ok()?.parse().ok()?;
        tokio::runtime::Handle::try_current().ok()?;
        let tenant = std::env::var("AH_PLUGIN_TENANT").ok().filter(|t| !t.is_empty());
        Some(Self::connect(addr, tenant))
    }

    /// Every message that arrived since the last call, in order. Content
    /// addressed to another viewer is dropped: the server sends this viewer
    /// none, and the viewer does not draw it if one arrives anyway.
    pub fn drain(&self) -> Vec<StatusFeedEvent> {
        let mut events = Vec::new();
        while let Ok(msg) = self.rx.try_recv() {
            if let FeedMsg::SlotUpsert(params) = &msg {
                if params.viewer.as_deref().is_some_and(|v| v != self.viewer) {
                    continue;
                }
            }
            if let FeedMsg::ViewerIntent { viewer, .. } = &msg {
                if viewer != &self.viewer {
                    continue;
                }
            }
            events.push(match msg {
                FeedMsg::TuiFrame {
                    contribution_id,
                    ansi,
                } => StatusFeedEvent::PanelFrame {
                    contribution_id,
                    ansi,
                },
                FeedMsg::SlotUpsert(params) => StatusFeedEvent::SlotUpsert(Box::new(params)),
                FeedMsg::HostState(state) => StatusFeedEvent::HostState(state),
                FeedMsg::IntentResult {
                    contribution_id,
                    ok,
                    code,
                } => StatusFeedEvent::IntentResult {
                    contribution_id,
                    ok,
                    code,
                },
                FeedMsg::ViewerIntent { intent, .. } => StatusFeedEvent::ViewerIntent(intent),
                FeedMsg::Slot(_) | FeedMsg::Connected => continue,
            });
        }
        events
    }

    /// Tell the host a panel's popup box (`contribution/resize`), so its
    /// plugin renders the panel for it (`specs/Plugin-Framework.md`
    /// § Box size). Fire-and-forget.
    pub fn post_resize(&self, contribution_id: &str, width: u16, height: u16) {
        let body = serde_json::json!({
            "contributionId": contribution_id,
            "surface": "tui",
            "boxW": width,
            "boxH": height,
        });
        self.post(RESIZE_PATH, body.to_string());
    }
}

/// Minimal best-effort HTTP/1.1 POST with a JSON body; the response is drained and
/// discarded. Used for the key/resize round-trips back to the host.
/// [`http_post`], keeping the response: its body when the status is `2xx`
/// (`Ok(None)` for any other status). The reply is small and the connection
/// is closed after it, so it is read to its end.
async fn http_post_reading(
    addr: SocketAddr,
    path: &str,
    body: &str,
    tenant: Option<&str>,
) -> std::io::Result<Option<String>> {
    let mut stream = TcpStream::connect(addr).await?;
    let tenant_line = tenant_header_line(tenant);
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n{tenant_line}Content-Length: {len}\r\nConnection: close\r\n\r\n{body}",
        len = body.len(),
    );
    stream.write_all(req.as_bytes()).await?;
    stream.flush().await?;
    let mut reply = Vec::new();
    // A bounded read: an intent's result is a few hundred bytes.
    let mut limited = stream.take(64 * 1024);
    limited.read_to_end(&mut reply).await?;
    let reply = String::from_utf8_lossy(&reply);
    let Some((head, body)) = reply.split_once("\r\n\r\n") else {
        return Ok(None);
    };
    let success = head
        .lines()
        .next()
        .and_then(|status| status.split_whitespace().nth(1))
        .is_some_and(|code| code.starts_with('2'));
    Ok(success.then(|| body.to_string()))
}

async fn http_post(
    addr: SocketAddr,
    path: &str,
    body: &str,
    tenant: Option<&str>,
) -> std::io::Result<()> {
    let mut stream = TcpStream::connect(addr).await?;
    let tenant_line = tenant_header_line(tenant);
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\n{tenant_line}Content-Length: {len}\r\nConnection: close\r\n\r\n{body}",
        len = body.len(),
    );
    stream.write_all(req.as_bytes()).await?;
    stream.flush().await?;
    let mut sink = [0u8; 1024];
    // Read the (short) response so the server sees a well-behaved client.
    let _ = stream.read(&mut sink).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    /// Accept one connection on `listener` and return the raw request bytes it
    /// sent (up to the first read), then respond with a minimal `200` so the
    /// client's read completes.
    async fn capture_request(listener: TcpListener) -> String {
        let (mut sock, _) = listener.accept().await.expect("accept");
        let mut buf = [0u8; 4096];
        let n = sock.read(&mut buf).await.expect("read request");
        let req = String::from_utf8_lossy(&buf[..n]).into_owned();
        // Best-effort reply so the client side does not hang.
        let _ = sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await;
        req
    }

    #[test]
    fn tenant_header_line_included_when_configured_and_omitted_otherwise() {
        assert_eq!(
            tenant_header_line(Some("org-42")),
            "X-AH-Tenant: org-42\r\n"
        );
        // Empty / absent tenant emits nothing at all (byte-identical to before).
        assert_eq!(tenant_header_line(Some("")), "");
        assert_eq!(tenant_header_line(None), "");
    }

    #[tokio::test]
    async fn sse_get_carries_tenant_header_when_configured() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(capture_request(listener));

        let (tx, _rx) = chan::unbounded::<FeedMsg>();
        let client = tokio::spawn(stream_tui_frames(addr, Some("tenant-x".to_string()), tx));

        let req = server.await.unwrap();
        client.abort();

        assert!(
            req.starts_with(&format!("GET {TUI_FRAMES_PATH} HTTP/1.1")),
            "unexpected request line: {req:?}"
        );
        assert!(
            req.contains("X-AH-Tenant: tenant-x\r\n"),
            "configured tenant must be sent as X-AH-Tenant, got: {req:?}"
        );
    }

    #[tokio::test]
    async fn sse_get_omits_tenant_header_when_unset() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(capture_request(listener));

        let (tx, _rx) = chan::unbounded::<FeedMsg>();
        let client = tokio::spawn(stream_tui_frames(addr, None, tx));

        let req = server.await.unwrap();
        client.abort();

        assert!(
            !req.contains("X-AH-Tenant"),
            "no tenant header on the default path, got: {req:?}"
        );
    }

    #[tokio::test]
    async fn post_carries_tenant_header_when_configured() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(capture_request(listener));

        http_post(
            addr,
            EVENTS_PATH,
            r#"{"contributionId":"x"}"#,
            Some("tenant-x"),
        )
        .await
        .expect("post");

        let req = server.await.unwrap();
        assert!(
            req.starts_with(&format!("POST {EVENTS_PATH} HTTP/1.1")),
            "unexpected request line: {req:?}"
        );
        assert!(
            req.contains("X-AH-Tenant: tenant-x\r\n"),
            "configured tenant must be sent as X-AH-Tenant on POST, got: {req:?}"
        );
        assert!(
            req.contains(r#"{"contributionId":"x"}"#),
            "the JSON body must still be sent, got: {req:?}"
        );
    }

    #[tokio::test]
    async fn post_omits_tenant_header_when_unset() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(capture_request(listener));

        http_post(addr, EVENTS_PATH, r#"{"contributionId":"x"}"#, None)
            .await
            .expect("post");

        let req = server.await.unwrap();
        assert!(
            !req.contains("X-AH-Tenant"),
            "no tenant header on the default POST path, got: {req:?}"
        );
    }

    /// Read one HTTP request off `sock` (headers plus a `Content-Length` body).
    async fn read_request(sock: &mut tokio::net::TcpStream) -> String {
        let mut acc = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = sock.read(&mut buf).await.expect("read request");
            if n == 0 {
                break;
            }
            acc.extend_from_slice(&buf[..n]);
            let text = String::from_utf8_lossy(&acc).into_owned();
            if let Some(end) = text.find("\r\n\r\n") {
                let len = text[..end]
                    .lines()
                    .find_map(|l| l.strip_prefix("Content-Length: "))
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if acc.len() >= end + 4 + len {
                    return text;
                }
            }
        }
        String::from_utf8_lossy(&acc).into_owned()
    }

    /// Accept connections until one is a request for `path`, answering every
    /// other one `202`; returns the matching socket and its request.
    async fn accept_request(listener: &TcpListener, path: &str) -> (tokio::net::TcpStream, String) {
        loop {
            let (mut sock, _) =
                tokio::time::timeout(std::time::Duration::from_secs(20), listener.accept())
                    .await
                    .unwrap_or_else(|_| panic!("timed out waiting for a request for {path}"))
                    .expect("accept");
            let req = read_request(&mut sock).await;
            if req.contains(&format!(" {path} ")) {
                return (sock, req);
            }
            let _ = sock.write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n").await;
        }
    }

    /// Answer an SSE request `200` and send one `panel/tui/frame` for `id`.
    async fn serve_frame(sock: &mut tokio::net::TcpStream, id: &str) {
        let data = serde_json::json!({ "contributionId": id, "ansi": "frame" });
        let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n";
        let event = format!("event: {TUI_FRAME_EVENT}\ndata: {data}\n\n");
        sock.write_all(head.as_bytes()).await.expect("sse head");
        sock.write_all(event.as_bytes()).await.expect("sse event");
    }

    /// Drive the dashboard's half for `ticks` ticks: apply what the feed
    /// received, lay the panels out over a 118 x 7 band (so the content box is
    /// 118 x 6) and report the boxes, as `dashboard_loop.rs` does each tick.
    async fn tick(feed: &PluginSurfaceFeed, vm: &mut AnalyticsViewModel, ticks: usize) {
        for _ in 0..ticks {
            feed.apply_pending(vm);
            if let Some(surface) = vm.plugin_surface_mut() {
                surface.panels.place(Rect::new(1, 1, 118, 7));
            }
            feed.report_boxes(vm);
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }

    /// After the server restarts (its frame stream ends and a new process
    /// answers the reconnection), the dashboard tells it each panel's box
    /// again; within one connection an unchanged box is sent once.
    #[tokio::test]
    async fn the_box_is_resent_when_the_frame_feed_reconnects() {
        const ID: &str = "p:panel";
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let feed = PluginSurfaceFeed::connect(addr, None);
        let mut vm = AnalyticsViewModel::from_rollup(
            &ah_analytics::AnalyticsStore::new(),
            None,
            None,
            ah_analytics::SnapshotFootprintInput::default(),
        );

        // Connection 1: the panel's first frame, then its box, once.
        let (mut sse, _) = accept_request(&listener, TUI_FRAMES_PATH).await;
        serve_frame(&mut sse, ID).await;
        let report = tokio::spawn(async move {
            let (mut sock, req) = accept_request(&listener, RESIZE_PATH).await;
            let _ = sock.write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n").await;
            (listener, req)
        });
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
        while !report.is_finished() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "no box was reported"
            );
            tick(&feed, &mut vm, 1).await;
        }
        let (listener, first) = report.await.unwrap();
        assert!(
            first.contains(r#""boxW":118"#) && first.contains(r#""boxH":6"#),
            "{first:?}"
        );

        // Same connection, many ticks: nothing more (the reported box is
        // deduplicated), and no reconnection either.
        tick(&feed, &mut vm, 15).await;
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(200), listener.accept())
                .await
                .is_err(),
            "an unchanged box is not resent on the same connection"
        );

        // The server restarts: its stream ends, and the reconnection reaches
        // a server that never saw the box. It sends no new frame; the box is
        // reported again from the frame the dashboard still shows.
        drop(sse);
        let (mut sse2, _) = accept_request(&listener, TUI_FRAMES_PATH).await;
        sse2.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n")
            .await
            .unwrap();
        let report = tokio::spawn(async move {
            let (mut sock, req) = accept_request(&listener, RESIZE_PATH).await;
            let _ = sock.write_all(b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n").await;
            (listener, req)
        });
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
        while !report.is_finished() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the box was not resent after the feed reconnected"
            );
            tick(&feed, &mut vm, 1).await;
        }
        let (listener, again) = report.await.unwrap();
        assert!(
            again.contains(r#""boxW":118"#) && again.contains(r#""boxH":6"#),
            "{again:?}"
        );
        tick(&feed, &mut vm, 15).await;
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(200), listener.accept())
                .await
                .is_err(),
            "once per connection"
        );
        drop(sse2);
    }
}
