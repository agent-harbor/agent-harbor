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
    TUI_FRAME_EVENT, TuiFramePayload,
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
}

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
    _task: tokio::task::JoinHandle<()>,
}

impl PluginSurfaceFeed {
    /// Subscribe to the live `panel/tui/frame` + `slot/frame` stream on `addr`
    /// (the `ah-rest-server` the dashboard already talks to). Spawns a background
    /// task that demuxes the SSE stream into this feed's queue. `tenant` scopes the
    /// subscription to the viewer's tenant (omitted when `None`). The caller only
    /// ever constructs this behind `experimental.plugins`.
    pub fn connect(addr: SocketAddr, tenant: Option<String>) -> Self {
        let (tx, rx) = chan::unbounded::<FeedMsg>();
        let stream_tenant = tenant.clone();
        let task = tokio::spawn(async move {
            if let Err(err) = stream_tui_frames(addr, stream_tenant, tx).await {
                tracing::debug!(target: "plugin_feed", "tui-frames stream ended: {err}");
            }
        });
        Self {
            rx,
            addr,
            tenant,
            _task: task,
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
                // The session viewer's status row widgets are not the
                // dashboard's ([`StatusWidgetFeed`]).
                FeedMsg::SlotUpsert(_) | FeedMsg::HostState(_) => {}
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
    pub fn report_boxes(&self, vm: &mut AnalyticsViewModel) {
        let Some(surface) = vm.plugin_surface_mut() else {
            return;
        };
        for rz in surface.panels.take_box_reports() {
            self.post_resize(&rz);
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
/// `tx` until the stream ends.
async fn stream_tui_frames(
    addr: SocketAddr,
    tenant: Option<String>,
    tx: chan::Sender<FeedMsg>,
) -> std::io::Result<()> {
    let mut stream = TcpStream::connect(addr).await?;
    let tenant_line = tenant_header_line(tenant.as_deref());
    let req = format!(
        "GET {TUI_FRAMES_PATH} HTTP/1.1\r\nHost: {addr}\r\nAccept: text/event-stream\r\n{tenant_line}\r\n"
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

        // Skip the HTTP response headers exactly once.
        if !headers_done {
            if let Some(idx) = acc.find("\r\n\r\n") {
                acc = acc[idx + 4..].to_string();
                headers_done = true;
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
                    dispatch_event(&name, &data, &tx);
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
}

/// The session viewer's live feed of the status row widgets Extensions
/// contribute (`specs/Session-Viewer-Status-Bar.md` § Contributed widgets):
/// the same `GET /api/v1/plugin/tui-frames` stream the dashboard reads, of
/// which it takes the host's state, the `slot/upsert`s and the panel frames
/// (a widget's action may open its plugin's panel as a popup). Like the
/// dashboard's feed it exists only behind `experimental.plugins` with a host
/// address configured.
pub struct StatusWidgetFeed {
    rx: chan::Receiver<FeedMsg>,
    addr: SocketAddr,
    tenant: Option<String>,
    _task: tokio::task::JoinHandle<()>,
}

impl StatusWidgetFeed {
    /// Subscribe to the stream on `addr` for `tenant` (omitted when `None`).
    /// Must be called within a tokio runtime.
    pub fn connect(addr: SocketAddr, tenant: Option<String>) -> Self {
        let (tx, rx) = chan::unbounded::<FeedMsg>();
        let stream_tenant = tenant.clone();
        let task = tokio::spawn(async move {
            if let Err(err) = stream_tui_frames(addr, stream_tenant, tx).await {
                tracing::debug!(target: "plugin_feed", "status widget stream ended: {err}");
            }
        });
        Self {
            rx,
            addr,
            tenant,
            _task: task,
        }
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

    /// Every message that arrived since the last call, in order.
    pub fn drain(&self) -> Vec<StatusFeedEvent> {
        let mut events = Vec::new();
        while let Ok(msg) = self.rx.try_recv() {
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
                FeedMsg::Slot(_) => continue,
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
        let addr = self.addr;
        let tenant = self.tenant.clone();
        tokio::spawn(async move {
            let _ = http_post(addr, RESIZE_PATH, &body.to_string(), tenant.as_deref()).await;
        });
    }
}

/// Minimal best-effort HTTP/1.1 POST with a JSON body; the response is drained and
/// discarded. Used for the key/resize round-trips back to the host.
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
}
