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
//! See `specs/Plugin-Framework.md` §"The Frame Protocol".

use std::collections::{BTreeMap, HashMap};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use ah_local_db::TenantContext;
use ah_plugin_protocol::activity::ActivityFeed;
use ah_plugin_protocol::inbox::InboxModel;
use ah_plugin_protocol::messages::{
    PanelTuiFrameParams, PanelWebFrameParams, SlotFrameParams, SlotUpsertParams,
};
use ah_plugin_protocol::relay::{
    HostPlugin, HostStatePayload, SLOT_UPSERT_EVENT, SseEvent, VIEWER_INTENT_EVENT,
    activity_state_to_sse, host_state_to_sse, inbox_state_to_sse, slot_frame_to_sse,
    slot_upsert_to_sse, tui_frame_to_sse,
};
use axum::{
    Extension, Json, Router,
    extract::Query,
    http::{HeaderMap, StatusCode},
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

/// The default tenant a single-tenant (pre-X9b) caller resolves to when no tenant
/// is supplied on the route (header/query) or on an emitted frame. Kept in lockstep
/// with the host's `DEFAULT_TENANT` (`js-libs/plugin-host/src/serve.ts`) so the
/// existing single-tenant deployed path is byte-identical: the flag-off product is
/// unaffected and the X8/X9a callers keep landing on this one tenant's channel.
pub const DEFAULT_TENANT: &str = "t1";

/// The HTTP header a request may carry to select its tenant on the plugin SSE
/// routes (X9b-2). In production the tenant is derived from the authenticated
/// viewer; for tests + headless callers this header (or the `?tenant=` query) picks
/// it explicitly. Absent ⇒ [`DEFAULT_TENANT`].
pub const TENANT_HEADER: &str = "X-AH-Tenant";

/// The tenant a client explicitly requested on the route: the `X-AH-Tenant`
/// header first, then the `?tenant=` query. `None` when neither is present (or
/// both are empty).
fn explicit_tenant(headers: &HeaderMap, query: &HashMap<String, String>) -> Option<String> {
    headers
        .get(TENANT_HEADER)
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| query.get("tenant").filter(|s| !s.is_empty()).cloned())
}

/// The genuinely-AUTHENTICATED tenant carried by the request, if any.
///
/// The tenant middleware injects a [`TenantContext`] into every non-exempt
/// request: `TenantContext::default()` (tenant zero, [`ah_local_db::DEFAULT_TENANT_ID`])
/// for single-user / unauthenticated / exempt requests, and a real org-scoped
/// context only when a JWT / hosted session actually resolved a tenant. A live
/// multi-tenant org is never the nil UUID, so "context present AND not tenant
/// zero" is exactly "resolved from a real session". Returns `None` when the
/// context is absent (routes mounted without the middleware — e.g. tests /
/// headless) or is the single-user default, so those callers fall back to the
/// header/query/default path unchanged.
fn authenticated_tenant(tenant_ctx: Option<&TenantContext>) -> Option<String> {
    let id = tenant_ctx?.org_id().as_str();
    if id == ah_local_db::DEFAULT_TENANT_ID {
        None
    } else {
        Some(id.to_string())
    }
}

/// A foreign-tenant rejection: an authenticated viewer asked for a tenant other
/// than their own session's. Rendered as a `403` by [`foreign_tenant_forbidden`]
/// at the call site (kept as a tiny marker so the authorize helpers don't carry a
/// large `Response` in their `Err` variant).
struct ForeignTenant;

/// The `403` returned for a [`ForeignTenant`] rejection.
fn foreign_tenant_forbidden() -> Response {
    (
        StatusCode::FORBIDDEN,
        "requested tenant is not authorized for the authenticated session",
    )
        .into_response()
}

/// Authorize + resolve the effective tenant for a plugin route.
///
/// When the request carries a genuinely [`authenticated_tenant`], THAT tenant is
/// authoritative: a client that additionally supplied a *different* tenant via
/// header/query is rejected (`Err(ForeignTenant)` ⇒ `403`) — a viewer must never
/// be able to subscribe to (or post into) another tenant's channel by supplying a
/// foreign `?tenant=` / `X-AH-Tenant`. When there is no authenticated tenant, the
/// result is the client's [`explicit_tenant`] (or `None`), i.e. the unchanged
/// header/query/default fallback the single-tenant deployment relies on.
fn authorize_tenant_opt(
    tenant_ctx: Option<&TenantContext>,
    headers: &HeaderMap,
    query: &HashMap<String, String>,
) -> Result<Option<String>, ForeignTenant> {
    match authenticated_tenant(tenant_ctx) {
        Some(session_tenant) => {
            if let Some(requested) = explicit_tenant(headers, query) {
                if requested != session_tenant {
                    return Err(ForeignTenant);
                }
            }
            Ok(Some(session_tenant))
        }
        None => Ok(explicit_tenant(headers, query)),
    }
}

/// [`authorize_tenant_opt`] for the SSE GET routes, which always subscribe to a
/// concrete tenant: the authenticated / explicit tenant when present, else
/// [`DEFAULT_TENANT`] (byte-identical to the pre-authorization header/query/default
/// fallback on the unauthenticated path).
fn authorize_tenant(
    tenant_ctx: Option<&TenantContext>,
    headers: &HeaderMap,
    query: &HashMap<String, String>,
) -> Result<String, ForeignTenant> {
    authorize_tenant_opt(tenant_ctx, headers, query)
        .map(|opt| opt.unwrap_or_else(|| DEFAULT_TENANT.to_string()))
}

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
    /// The tenant this event belongs to (X9b-2). The supervisor forwards it to the
    /// host so the event lands on the right per-tenant consumer worker; absent ⇒
    /// the host routes to any live consumer for the plugin (single-tenant default).
    #[serde(default)]
    pub tenant: Option<String>,
}

/// A `contribution/resize` posted back by the `ah-tui` dashboard with a plugin
/// panel's real box, after the panel's first frame and whenever the box changes
/// (X8b; PF-AREQ3, `specs/Plugin-Framework.md` § Box size). The server buffers
/// it and the supervisor forwards it to the host as a `contribution/resize` so
/// the plugin can re-render for the box; the hub also keeps the last box per
/// tenant and contribution to replay to a new host generation.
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
    /// The tenant the box belongs to, stamped by the route like an event's
    /// (an authenticated or explicitly requested tenant, else the default
    /// tenant). The supervisor tags the forwarded line with it so the host
    /// routes the box to that tenant's worker. The route always stamps one;
    /// a record built without (the hub's own tests) is kept under the default
    /// tenant and forwarded untagged.
    #[serde(default)]
    pub tenant: Option<String>,
}

/// The most `(tenant, contribution)` boxes the hub keeps for replay. A report
/// for a new key beyond it evicts the least recently reported box, so a client
/// posting endless contribution ids (or, on the unauthenticated path, tenants)
/// cannot grow the store without bound.
pub const MAX_KEPT_BOXES: usize = 1024;

/// The most `contribution/resize` reports buffered for forwarding. The buffer
/// is drained every supervisor tick once the host has said `hello`; before
/// that (or with no host) the oldest reports are dropped beyond this, which
/// loses nothing a host needs, as the handshake replays the kept boxes.
pub const MAX_BUFFERED_RESIZES: usize = 1024;

/// The longest contribution id a `contribution/resize` may name, in bytes.
pub const MAX_CONTRIBUTION_ID_LEN: usize = 256;

impl ContributionResizeRecord {
    /// Whether the record names a contribution and a box a plugin can lay
    /// out for: a non-empty, bounded contribution id and at least one column
    /// and one row (the `u16` sides already bound it from above).
    pub fn is_valid(&self) -> bool {
        !self.contribution_id.is_empty()
            && self.contribution_id.len() <= MAX_CONTRIBUTION_ID_LEN
            && self.box_w > 0
            && self.box_h > 0
    }

    /// The key the hub keeps the last box under: the tenant (the default
    /// tenant when none is named, the channel such a viewer reads) and the
    /// contribution.
    fn box_key(&self) -> (String, String) {
        (
            self.tenant.clone().unwrap_or_else(|| DEFAULT_TENANT.to_string()),
            self.contribution_id.clone(),
        )
    }
}

/// The most `(tenant, viewer, widget)` opens the hub keeps (protocol 1.4,
/// `specs/Plugin-Framework.md` § Per-viewer slot content). An open beyond it
/// evicts the least recently opened one.
pub const MAX_KEPT_OPENS: usize = 1024;

/// The most viewer-addressed `slot/upsert`s the hub keeps per tenant for a
/// stream that connects later; beyond it the least recently sent is dropped.
pub const MAX_KEPT_ADDRESSED: usize = 1024;

/// The most viewer opens and closes buffered for forwarding to the host (as
/// for boxes, the handshake replays the kept opens, so dropping the oldest
/// beyond it loses nothing a new host generation needs).
pub const MAX_BUFFERED_VIEWER_LINES: usize = 1024;

/// The longest session id a viewer's open may name, in bytes.
pub const MAX_SESSION_ID_LEN: usize = 256;

/// Whether `viewer` is a viewer id of the shape the protocol allows: 1 to 64
/// characters of `A`–`Z`, `a`–`z`, `0`–`9`, `-` and `_` (the viewer draws at
/// least 128 random bits).
pub fn is_viewer_id(viewer: &str) -> bool {
    (1..=64).contains(&viewer.len())
        && viewer.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A viewer's `contribution/open` of a status row widget (protocol 1.4,
/// `specs/Plugin-Framework.md` § Per-viewer slot content), posted by the
/// session viewer when it starts showing the widget and again whenever the
/// viewed session or the view changes. The hub keeps it per tenant, viewer
/// and widget (replayed to a new host generation after its handshake) and
/// the supervisor forwards it to the host as `contribution/open`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewerOpenRecord {
    /// The widget's slot, `<plugin-id>:<slot-id>`.
    pub contribution_id: String,
    /// The viewer's id (see [`is_viewer_id`]).
    pub viewer: String,
    /// The id of the session the viewer shows.
    pub session: String,
    /// The view it shows it in, one of [`ah_plugin_protocol::messages::SLOT_VIEWS`].
    pub view: String,
    /// The status row's width when the open was sent (the box is one row).
    pub box_w: u16,
    /// The tenant, stamped by the route as for a box.
    #[serde(default)]
    pub tenant: Option<String>,
}

impl ViewerOpenRecord {
    /// Whether the open names a bounded widget, a viewer id, a bounded
    /// non-empty session id, one of the three views and a box of a column at
    /// least.
    pub fn is_valid(&self) -> bool {
        !self.contribution_id.is_empty()
            && self.contribution_id.len() <= MAX_CONTRIBUTION_ID_LEN
            && is_viewer_id(&self.viewer)
            && !self.session.is_empty()
            && self.session.len() <= MAX_SESSION_ID_LEN
            && ah_plugin_protocol::messages::SLOT_VIEWS.contains(&self.view.as_str())
            && self.box_w > 0
    }

    fn key(&self) -> (String, String, String) {
        (
            self.tenant.clone().unwrap_or_else(|| DEFAULT_TENANT.to_string()),
            self.viewer.clone(),
            self.contribution_id.clone(),
        )
    }
}

/// A viewer's `contribution/close` of a status row widget (protocol 1.4):
/// it stopped showing the widget.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ViewerCloseRecord {
    /// The widget's slot, `<plugin-id>:<slot-id>`.
    pub contribution_id: String,
    /// The viewer's id.
    pub viewer: String,
    /// The tenant, stamped by the route.
    #[serde(default)]
    pub tenant: Option<String>,
}

impl ViewerCloseRecord {
    /// Whether the close names a bounded widget and a viewer id.
    pub fn is_valid(&self) -> bool {
        !self.contribution_id.is_empty()
            && self.contribution_id.len() <= MAX_CONTRIBUTION_ID_LEN
            && is_viewer_id(&self.viewer)
    }
}

/// One viewer line the supervisor forwards to the host, in the order the
/// viewers sent them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewerLine {
    /// A viewer opened a widget, or its session or view changed.
    Open(ViewerOpenRecord),
    /// A viewer closed a widget.
    Close(ViewerCloseRecord),
}

/// The viewer a TUI frame stream event is addressed to: the `viewer` of a
/// `slot/upsert` that names one (protocol 1.4), else `None` (every viewer of
/// the tenant receives it).
pub fn addressed_viewer(event: &SseEvent) -> Option<String> {
    if event.event != SLOT_UPSERT_EVENT && event.event != VIEWER_INTENT_EVENT {
        return None;
    }
    serde_json::from_str::<serde_json::Value>(&event.data)
        .ok()?
        .get("viewer")?
        .as_str()
        .map(str::to_string)
}

/// Whether the TUI frame stream of `viewer` (`None`: a stream that names no
/// viewer, such as the dashboard's) is sent `event`: every unaddressed event,
/// and an addressed one only when it names this stream's viewer.
pub fn tui_event_is_for(event: &SseEvent, viewer: Option<&str>) -> bool {
    match addressed_viewer(event) {
        None => true,
        Some(addressed) => viewer == Some(addressed.as_str()),
    }
}

/// A verified inbound forge webhook the server forwards to the running plugin host
/// (F3). After `plugin_webhook::handle_plugin_webhook` verifies the HMAC signature
/// AND resolves the exact tenant the signing secret belongs to, it records one of
/// these; the supervisor drains it and writes a `webhook/deliver` line to the host
/// stdin, tagged with `tenant`, so ONLY that tenant's provider subscription
/// consumes it. The routing is the security boundary — a delivery is minted only
/// for the tenant whose per-`(tenant, plugin)` secret verified the payload, so it
/// can never fan to a tenant that did not subscribe (see `plugin_webhook.rs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WebhookDeliveryRecord {
    /// The plugin whose provider subscription should consume the payload.
    pub plugin: String,
    /// The tenant the signing secret was resolved to (the delivery's ONLY target).
    pub tenant: String,
    /// The forge event-type header (e.g. GitHub's `X-GitHub-Event`, `pull_request`).
    pub event: String,
    /// The raw webhook JSON payload (the exact bytes whose HMAC was verified).
    pub payload: serde_json::Value,
}

/// The per-tenant SSE channels a subscriber for one tenant reads from. Each tenant
/// gets its own broadcast fan-out per surface, so a frame is delivered ONLY to the
/// tenants it was produced/enabled for — tenant B's receiver is a different channel
/// than tenant A's, so B can never observe A's tenant-tier frames (X9b-2).
struct TenantChannels {
    web: broadcast::Sender<SseEvent>,
    tui: broadcast::Sender<SseEvent>,
    /// Last TUI panel/slot frame per `(event kind, contribution)`. The plugin
    /// host emits its initial state as soon as it starts, which can precede a
    /// dashboard's SSE subscription. Retaining the current state lets a late
    /// dashboard render immediately instead of waiting forever for a change.
    latest_tui: BTreeMap<(String, String), SseEvent>,
    /// The latest viewer-addressed `slot/upsert` per `(widget, viewer)`
    /// (protocol 1.4), stamped with a sequence number so the least recently
    /// sent can be dropped beyond [`MAX_KEPT_ADDRESSED`]. A stream that
    /// connects is sent its own viewer's content in place of the unaddressed
    /// content of the widget.
    latest_addressed: BTreeMap<(String, String), (u64, SseEvent)>,
    addressed_seq: u64,
    /// The plugins of the host's latest `hello` for this tenant, kept while
    /// the host is down so its state still names them.
    host_plugins: Option<Vec<HostPlugin>>,
    inbox: broadcast::Sender<SseEvent>,
    activity: broadcast::Sender<SseEvent>,
}

impl TenantChannels {
    fn new() -> Self {
        let (web, _w) = broadcast::channel(1024);
        let (tui, _t) = broadcast::channel(1024);
        let (inbox, _i) = broadcast::channel(1024);
        let (activity, _a) = broadcast::channel(1024);
        Self {
            web,
            tui,
            latest_tui: BTreeMap::new(),
            latest_addressed: BTreeMap::new(),
            addressed_seq: 0,
            host_plugins: None,
            inbox,
            activity,
        }
    }

    /// The TUI state a stream of `viewer` is sent when it connects: every
    /// retained event, with each widget's unaddressed content replaced by the
    /// viewer's own when there is some, then the viewer's content of widgets
    /// that have no unaddressed content.
    fn tui_snapshot_for(&self, viewer: Option<&str>) -> Vec<SseEvent> {
        let own = |contribution: &str| {
            viewer.and_then(|v| {
                self.latest_addressed
                    .get(&(contribution.to_string(), v.to_string()))
                    .map(|(_, event)| event.clone())
            })
        };
        let mut out: Vec<SseEvent> = self
            .latest_tui
            .iter()
            .map(|((event, contribution), sse)| {
                if event == SLOT_UPSERT_EVENT {
                    own(contribution).unwrap_or_else(|| sse.clone())
                } else {
                    sse.clone()
                }
            })
            .collect();
        if let Some(v) = viewer {
            for ((contribution, addressed), (_, event)) in &self.latest_addressed {
                if addressed == v
                    && !self
                        .latest_tui
                        .contains_key(&(SLOT_UPSERT_EVENT.to_string(), contribution.clone()))
                {
                    out.push(event.clone());
                }
            }
        }
        out
    }

    /// Keep a viewer-addressed upsert, dropping the least recently sent one
    /// beyond [`MAX_KEPT_ADDRESSED`].
    fn keep_addressed(&mut self, contribution: &str, viewer: &str, event: SseEvent) {
        let key = (contribution.to_string(), viewer.to_string());
        if !self.latest_addressed.contains_key(&key)
            && self.latest_addressed.len() >= MAX_KEPT_ADDRESSED
        {
            let oldest = self
                .latest_addressed
                .iter()
                .min_by_key(|(_, (seq, _))| *seq)
                .map(|(k, _)| k.clone());
            if let Some(oldest) = oldest {
                self.latest_addressed.remove(&oldest);
            }
        }
        self.addressed_seq += 1;
        self.latest_addressed.insert(key, (self.addressed_seq, event));
    }
}

/// The process-wide plugin frame fan-out, now **partitioned by tenant** (X9b-2): a
/// per-tenant broadcast of `panel/web/frame` (and TUI/inbox/activity) SSE events to
/// the browsers subscribed AS that tenant, plus a buffer of inbound
/// `contribution/event`s. Kept out of `AppState` (which has many construction
/// sites) as a single shared hub the routes and the supervisor's frame pump reach.
///
/// **Isolation.** A tenant-tier frame produced for tenant A is pushed to tenant A's
/// channel only; a subscriber for tenant B holds a receiver on B's separate channel
/// and therefore never receives it. A shared-tier frame is fanned to the channels
/// of exactly the tenants the plugin is enabled for (the supervisor supplies that
/// list from the host). Tenant channels are created lazily, on first subscribe or
/// first push.
pub struct PluginFrameHub {
    tenants: Mutex<HashMap<String, TenantChannels>>,
    events: Mutex<Vec<ContributionEventRecord>>,
    resizes: Mutex<Vec<ContributionResizeRecord>>,
    /// The last box reported per `(tenant, contribution)`: the box a new host
    /// generation is told after its handshake. The last report wins, from
    /// whichever viewer sent it (`specs/Plugin-Framework.md` § Box size,
    /// "Several viewers").
    last_boxes: Mutex<KeptBoxes>,
    /// The open status row widgets per `(tenant, viewer, widget)` (protocol
    /// 1.4): what a new host generation is told after its handshake.
    opens: Mutex<KeptOpens>,
    /// Viewer opens and closes waiting to be forwarded to the host.
    viewer_lines: Mutex<Vec<ViewerLine>>,
    webhooks: Mutex<Vec<WebhookDeliveryRecord>>,
}

impl PluginFrameHub {
    fn new() -> Self {
        Self {
            tenants: Mutex::new(HashMap::new()),
            events: Mutex::new(Vec::new()),
            resizes: Mutex::new(Vec::new()),
            last_boxes: Mutex::new(KeptBoxes::default()),
            opens: Mutex::new(KeptOpens::default()),
            viewer_lines: Mutex::new(Vec::new()),
            webhooks: Mutex::new(Vec::new()),
        }
    }

    /// Run `f` against a tenant's channels, creating them on first use.
    fn with_tenant<R>(&self, tenant: &str, f: impl FnOnce(&TenantChannels) -> R) -> R {
        let mut map = self.tenants.lock().expect("plugin frame hub tenants");
        let ch = map.entry(tenant.to_string()).or_insert_with(TenantChannels::new);
        f(ch)
    }

    /// Fan one already-built SSE event to a set of target tenants' channels via the
    /// `select` surface selector. Returns whether at least one channel accepted it.
    fn fan(
        &self,
        targets: &[String],
        select: impl Fn(&TenantChannels) -> &broadcast::Sender<SseEvent>,
        event: SseEvent,
    ) -> bool {
        let mut map = self.tenants.lock().expect("plugin frame hub tenants");
        let mut any = false;
        for tenant in targets {
            let ch = map.entry(tenant.clone()).or_insert_with(TenantChannels::new);
            if select(ch).send(event.clone()).is_ok() {
                any = true;
            }
        }
        any
    }

    /// Subscribe a new browser to `tenant`'s web frame fan-out.
    pub fn subscribe(&self, tenant: &str) -> broadcast::Receiver<SseEvent> {
        self.with_tenant(tenant, |c| c.web.subscribe())
    }

    /// Subscribe a new `ah-tui` dashboard to `tenant`'s TUI panel + slot frame
    /// fan-out (X8b). Carries both `plugin.panel.tui.frame` (ANSI panel frames) and
    /// `plugin.slot.frame` (host-managed inline slot frames), demuxed by the
    /// dashboard on the SSE `event:` name.
    pub fn subscribe_tui(&self, tenant: &str) -> broadcast::Receiver<SseEvent> {
        self.with_tenant(tenant, |c| c.tui.subscribe())
    }

    /// Atomically subscribe to future TUI frames and capture the current panel
    /// and slot state. Holding the tenant-map lock across both operations closes
    /// the publish-between-snapshot-and-subscribe race: every frame is returned
    /// either in `latest` or by `receiver` (and never missed by both).
    pub fn subscribe_tui_with_snapshot(
        &self,
        tenant: &str,
    ) -> (Vec<SseEvent>, broadcast::Receiver<SseEvent>) {
        self.subscribe_tui_for_viewer(tenant, None)
    }

    /// [`Self::subscribe_tui_with_snapshot`] for the stream of `viewer`
    /// (protocol 1.4): the snapshot carries the viewer's own content of each
    /// widget in place of the unaddressed content, and the stream passes the
    /// receiver's events through [`tui_event_is_for`] so a viewer never
    /// receives content addressed to another.
    pub fn subscribe_tui_for_viewer(
        &self,
        tenant: &str,
        viewer: Option<&str>,
    ) -> (Vec<SseEvent>, broadcast::Receiver<SseEvent>) {
        self.with_tenant(tenant, |c| (c.tui_snapshot_for(viewer), c.tui.subscribe()))
    }

    /// Subscribe a new browser to `tenant`'s inbox card snapshot fan-out (X7b).
    pub fn subscribe_inbox(&self, tenant: &str) -> broadcast::Receiver<SseEvent> {
        self.with_tenant(tenant, |c| c.inbox.subscribe())
    }

    /// Subscribe a new browser to `tenant`'s activity card snapshot fan-out (X7b).
    pub fn subscribe_activity(&self, tenant: &str) -> broadcast::Receiver<SseEvent> {
        self.with_tenant(tenant, |c| c.activity.subscribe())
    }

    /// Broadcast a host-ordered inbox card snapshot from the frozen [`InboxModel`]
    /// to `tenant`'s subscribers. The host owns ordering + the card render; the
    /// plugin only supplied typed item data.
    pub fn push_inbox(&self, tenant: &str, model: &InboxModel) -> bool {
        self.with_tenant(tenant, |c| c.inbox.send(inbox_state_to_sse(model)).is_ok())
    }

    /// Broadcast a host-ordered, host-sanitized activity snapshot from the frozen
    /// [`ActivityFeed`] (built commercial-only) to `tenant`'s subscribers. Never
    /// called on OSS.
    pub fn push_activity(&self, tenant: &str, feed: &ActivityFeed) -> bool {
        self.with_tenant(tenant, |c| {
            c.activity.send(activity_state_to_sse(feed)).is_ok()
        })
    }

    /// Relay a plugin web frame to the `targets` tenants' channels. Mounts the
    /// frozen [`crate::plugin_frame_relay`] seam: the frame becomes one SSE event
    /// keyed by `contributionId`. For a tenant-tier frame `targets` is the single
    /// producing tenant; for a shared-tier frame it is every enabled tenant, so ONE
    /// shared execution's frame reaches them all. Returns whether at least one
    /// tenant channel received it.
    pub fn push_web_frame(&self, targets: &[String], params: &PanelWebFrameParams) -> bool {
        match crate::plugin_frame_relay::relay_plugin_web_frame(true, params) {
            Some(event) => self.fan(targets, |c| &c.web, event),
            None => false,
        }
    }

    /// Relay a plugin TUI (ANSI) panel frame to the `targets` tenants' channels
    /// (X8b), keyed by `contributionId` on the frozen [`tui_frame_to_sse`] seam.
    pub fn push_tui_frame(&self, targets: &[String], params: &PanelTuiFrameParams) -> bool {
        self.fan_tui(
            targets,
            params.contribution_id.as_str(),
            tui_frame_to_sse(params),
        )
    }

    /// Relay a host-managed inline slot frame to the `targets` tenants' channels
    /// (X8b), keyed by `contributionId`. The dashboard reconstructs a
    /// `SlotFrameParams` and places + clamps it via the frozen host slot placer.
    pub fn push_slot_frame(&self, targets: &[String], params: &SlotFrameParams) -> bool {
        self.fan_tui(
            targets,
            params.contribution_id.as_str(),
            slot_frame_to_sse(params),
        )
    }

    /// Relay a `slot/upsert` (protocol 1.1), a status row widget's typed
    /// content, to the `targets` tenants' TUI channels, keyed by
    /// `contributionId` so a late viewer receives each widget's latest
    /// content. The session viewer sanitizes and rate-caps it.
    ///
    /// An upsert addressed to a viewer (protocol 1.4) is kept per widget and
    /// viewer instead, and only that viewer's stream passes it
    /// ([`tui_event_is_for`]). It is kept only while the viewer has the widget
    /// open: the host relays none for a viewer it was not told of, and one
    /// that races the viewer's close is dropped here.
    pub fn push_slot_upsert(&self, targets: &[String], params: &SlotUpsertParams) -> bool {
        let Some(viewer) = params.viewer.as_deref() else {
            return self.fan_tui(
                targets,
                params.contribution_id.as_str(),
                slot_upsert_to_sse(params),
            );
        };
        let event = slot_upsert_to_sse(params);
        let opens = self.opens.lock().expect("plugin viewer opens");
        let mut map = self.tenants.lock().expect("plugin frame hub tenants");
        let mut any = false;
        for tenant in targets {
            let key = (
                tenant.clone(),
                viewer.to_string(),
                params.contribution_id.clone(),
            );
            if !opens.opens.contains_key(&key) {
                continue;
            }
            let channels = map.entry(tenant.clone()).or_insert_with(TenantChannels::new);
            channels.keep_addressed(&params.contribution_id, viewer, event.clone());
            if channels.tui.send(event.clone()).is_ok() {
                any = true;
            }
        }
        any
    }

    /// Send a granted intent of the `viewed` path to `viewer`, the viewer that
    /// showed the widget it came from (`specs/Intents.md` § Where the layer
    /// runs). It reaches that viewer's stream alone. `false` when `tenant` holds
    /// no open of `viewer` or no stream is listening, so nothing was delivered.
    pub fn push_viewer_intent(
        &self,
        tenant: &str,
        viewer: &str,
        intent: &ah_core::dashboard_wire::ViewerIntent,
    ) -> bool {
        // The viewer must hold a widget open in this tenant: an intent is only
        // for a viewer that is showing one.
        let opens = self.opens.lock().expect("plugin viewer opens");
        if !opens.opens.keys().any(|(t, v, _)| t == tenant && v == viewer) {
            return false;
        }
        let event = SseEvent {
            event: VIEWER_INTENT_EVENT.to_string(),
            data: serde_json::json!({ "viewer": viewer, "intent": intent }).to_string(),
        };
        let mut map = self.tenants.lock().expect("plugin frame hub tenants");
        let channels = map.entry(tenant.to_string()).or_insert_with(TenantChannels::new);
        channels.tui.send(event).is_ok()
    }

    /// The host said `hello` to the `targets` tenants with `plugins`: it is up,
    /// and these are the status row widgets each plugin declares. Retained
    /// for late subscribers like every TUI state frame.
    pub fn push_host_up(&self, targets: &[String], plugins: Vec<HostPlugin>) -> bool {
        let event = host_state_to_sse(&HostStatePayload {
            up: true,
            plugins: plugins.clone(),
        });
        {
            let mut map = self.tenants.lock().expect("plugin frame hub tenants");
            for tenant in targets {
                map.entry(tenant.clone()).or_insert_with(TenantChannels::new).host_plugins =
                    Some(plugins.clone());
            }
        }
        self.fan_tui(targets, "", event)
    }

    /// The host process is down (it crashed, or is being replaced): every
    /// tenant that heard its `hello` hears that it is down, with the same
    /// plugins, so their widgets take no space until the host is back
    /// (`specs/Session-Viewer-Status-Bar.md` § Contributed widgets). The
    /// widgets' retained content is dropped: a late viewer never draws a
    /// widget from a host generation that is gone.
    pub fn push_host_down(&self) {
        let mut map = self.tenants.lock().expect("plugin frame hub tenants");
        for channels in map.values_mut() {
            let Some(plugins) = channels.host_plugins.clone() else {
                continue;
            };
            channels.latest_tui.retain(|(event, _), _| event != SLOT_UPSERT_EVENT);
            channels.latest_addressed.clear();
            let event = host_state_to_sse(&HostStatePayload { up: false, plugins });
            channels.latest_tui.insert((event.event.clone(), String::new()), event.clone());
            let _ = channels.tui.send(event);
        }
    }

    /// Store and fan out one TUI state frame. State is retained even when there
    /// are no live receivers, because that is precisely the host-before-dashboard
    /// startup order that late-subscriber replay must support.
    fn fan_tui(&self, targets: &[String], contribution_id: &str, event: SseEvent) -> bool {
        let mut map = self.tenants.lock().expect("plugin frame hub tenants");
        let mut any = false;
        for tenant in targets {
            let channels = map.entry(tenant.clone()).or_insert_with(TenantChannels::new);
            channels.latest_tui.insert(
                (event.event.clone(), contribution_id.to_string()),
                event.clone(),
            );
            if channels.tui.send(event.clone()).is_ok() {
                any = true;
            }
        }
        any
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
    /// forwarded to the host stdin) — the X8b TUI resize round-trip — and keep
    /// it as the contribution's last box for its tenant, replacing the one
    /// before it (the last viewer wins).
    /// Both stores are bounded ([`MAX_KEPT_BOXES`], [`MAX_BUFFERED_RESIZES`]).
    pub fn record_resize(&self, resize: ContributionResizeRecord) {
        self.last_boxes.lock().expect("plugin last boxes").keep(resize.clone());
        let mut buffer = self.resizes.lock().expect("plugin resize buffer");
        if buffer.len() >= MAX_BUFFERED_RESIZES {
            let excess = buffer.len() + 1 - MAX_BUFFERED_RESIZES;
            buffer.drain(..excess);
        }
        buffer.push(resize);
    }

    /// The last box reported for each `(tenant, contribution)`, in key order:
    /// what the supervisor replays to a new host generation after its
    /// handshake, so every plugin knows its box after a host restart.
    pub fn last_boxes(&self) -> Vec<ContributionResizeRecord> {
        self.last_boxes
            .lock()
            .expect("plugin last boxes")
            .boxes
            .values()
            .map(|(_, rz)| rz.clone())
            .collect()
    }

    /// Take and clear the buffered `contribution/resize`s.
    pub fn drain_resizes(&self) -> Vec<ContributionResizeRecord> {
        std::mem::take(&mut *self.resizes.lock().expect("plugin resize buffer"))
    }

    /// Record a viewer's open of a status row widget (protocol 1.4): kept per
    /// tenant, viewer and widget (bounded, [`MAX_KEPT_OPENS`]) and buffered
    /// for the supervisor to forward to the host as `contribution/open`.
    pub fn record_open(&self, open: ViewerOpenRecord) {
        self.opens.lock().expect("plugin viewer opens").keep(open.clone());
        self.buffer_viewer_line(ViewerLine::Open(open));
    }

    /// Record a viewer's close of a status row widget: forget its open and
    /// the content addressed to it, and buffer the close for the host. A
    /// close of a widget the viewer has not open is not forwarded.
    pub fn record_close(&self, close: ViewerCloseRecord) {
        let tenant = close.tenant.clone().unwrap_or_else(|| DEFAULT_TENANT.to_string());
        let was_open = self.opens.lock().expect("plugin viewer opens").opens.remove(&(
            tenant.clone(),
            close.viewer.clone(),
            close.contribution_id.clone(),
        ));
        self.with_tenant_mut(&tenant, |c| {
            c.latest_addressed
                .remove(&(close.contribution_id.clone(), close.viewer.clone()));
        });
        if was_open.is_some() {
            self.buffer_viewer_line(ViewerLine::Close(close));
        }
    }

    /// A viewer's TUI frame stream ended: close every widget it opened, so a
    /// viewer that exits without closing is forgotten (protocol 1.4).
    pub fn close_viewer(&self, tenant: &str, viewer: &str) {
        let closed: Vec<String> = self
            .opens
            .lock()
            .expect("plugin viewer opens")
            .opens
            .keys()
            .filter(|(t, v, _)| t == tenant && v == viewer)
            .map(|(_, _, contribution)| contribution.clone())
            .collect();
        for contribution_id in closed {
            self.record_close(ViewerCloseRecord {
                contribution_id,
                viewer: viewer.to_string(),
                tenant: Some(tenant.to_string()),
            });
        }
    }

    /// The kept opens, in key order: what the supervisor replays to a new
    /// host generation after its handshake.
    pub fn kept_opens(&self) -> Vec<ViewerOpenRecord> {
        self.opens
            .lock()
            .expect("plugin viewer opens")
            .opens
            .values()
            .map(|(_, open)| open.clone())
            .collect()
    }

    /// Take and clear the buffered viewer opens and closes, in order.
    pub fn drain_viewer_lines(&self) -> Vec<ViewerLine> {
        std::mem::take(&mut *self.viewer_lines.lock().expect("plugin viewer lines"))
    }

    fn buffer_viewer_line(&self, line: ViewerLine) {
        let mut buffer = self.viewer_lines.lock().expect("plugin viewer lines");
        if buffer.len() >= MAX_BUFFERED_VIEWER_LINES {
            let excess = buffer.len() + 1 - MAX_BUFFERED_VIEWER_LINES;
            buffer.drain(..excess);
        }
        buffer.push(line);
    }

    /// Run `f` against a tenant's channels mutably, creating them on first use.
    fn with_tenant_mut<R>(&self, tenant: &str, f: impl FnOnce(&mut TenantChannels) -> R) -> R {
        let mut map = self.tenants.lock().expect("plugin frame hub tenants");
        f(map.entry(tenant.to_string()).or_insert_with(TenantChannels::new))
    }

    /// Record a verified inbound forge webhook delivery (F3), tenant-resolved and
    /// drained by the supervisor into the host stdin as a `webhook/deliver`.
    pub fn record_webhook(&self, delivery: WebhookDeliveryRecord) {
        self.webhooks.lock().expect("plugin webhook buffer").push(delivery);
    }

    /// Take and clear the buffered webhook deliveries.
    pub fn drain_webhooks(&self) -> Vec<WebhookDeliveryRecord> {
        std::mem::take(&mut *self.webhooks.lock().expect("plugin webhook buffer"))
    }
}

/// The last box per `(tenant, contribution)`, each stamped with the sequence
/// number of its report so the least recently reported one can be evicted
/// once [`MAX_KEPT_BOXES`] are kept.
#[derive(Default)]
struct KeptBoxes {
    seq: u64,
    boxes: BTreeMap<(String, String), (u64, ContributionResizeRecord)>,
}

impl KeptBoxes {
    fn keep(&mut self, resize: ContributionResizeRecord) {
        let key = resize.box_key();
        if !self.boxes.contains_key(&key) && self.boxes.len() >= MAX_KEPT_BOXES {
            let oldest = self.boxes.iter().min_by_key(|(_, (seq, _))| *seq).map(|(k, _)| k.clone());
            if let Some(oldest) = oldest {
                self.boxes.remove(&oldest);
            }
        }
        self.seq += 1;
        self.boxes.insert(key, (self.seq, resize));
    }
}

/// The open status row widgets per `(tenant, viewer, widget)`, each stamped
/// with the sequence number of its open so the least recently opened one can
/// be evicted once [`MAX_KEPT_OPENS`] are kept.
#[derive(Default)]
struct KeptOpens {
    seq: u64,
    opens: BTreeMap<(String, String, String), (u64, ViewerOpenRecord)>,
}

impl KeptOpens {
    fn keep(&mut self, open: ViewerOpenRecord) {
        let key = open.key();
        if !self.opens.contains_key(&key) && self.opens.len() >= MAX_KEPT_OPENS {
            let oldest = self.opens.iter().min_by_key(|(_, (seq, _))| *seq).map(|(k, _)| k.clone());
            if let Some(oldest) = oldest {
                self.opens.remove(&oldest);
            }
        }
        self.seq += 1;
        self.opens.insert(key, (self.seq, open));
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
/// browser mini-LiveView runtime subscribes to, scoped to the caller's tenant
/// (`X-AH-Tenant` header / `?tenant=`; [`DEFAULT_TENANT`] when absent). `404` when
/// the framework is off.
pub async fn plugin_frames_sse(
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    tenant_ctx: Option<Extension<TenantContext>>,
) -> Response {
    if !plugin_frames_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let tenant = match authorize_tenant(tenant_ctx.as_ref().map(|e| &e.0), &headers, &query) {
        Ok(tenant) => tenant,
        Err(ForeignTenant) => return foreign_tenant_forbidden(),
    };
    let rx = plugin_frame_hub().subscribe(&tenant);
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

/// Closes a viewer's open widgets when its TUI frame stream ends (protocol
/// 1.4): held by the stream, so it runs when the response body is dropped,
/// whether the viewer closed the connection or the server is shutting down.
struct ViewerStreamGuard {
    tenant: String,
    viewer: String,
}

impl Drop for ViewerStreamGuard {
    fn drop(&mut self) {
        plugin_frame_hub().close_viewer(&self.tenant, &self.viewer);
    }
}

/// `GET /api/v1/plugin/tui-frames` — the multiplexed `panel/tui/frame` +
/// `slot/frame` SSE stream the `ah-tui` dashboard subscribes to (X8b). `404` when
/// the framework is off (mirrors the X7a web frames route, so the flag-off TUI is
/// byte-identical: no plugin surface is ever exposed).
///
/// A session viewer names itself with `?viewer=<id>` (protocol 1.4,
/// `specs/Plugin-Framework.md` § Per-viewer slot content): its stream is sent
/// the content addressed to it and no other viewer's, and when the stream
/// ends every widget the viewer opened is closed. A stream that names no
/// viewer is sent only unaddressed content. A viewer id of another shape is
/// refused (`400`).
pub async fn plugin_tui_frames_sse(
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    tenant_ctx: Option<Extension<TenantContext>>,
) -> Response {
    if !plugin_frames_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let tenant = match authorize_tenant(tenant_ctx.as_ref().map(|e| &e.0), &headers, &query) {
        Ok(tenant) => tenant,
        Err(ForeignTenant) => return foreign_tenant_forbidden(),
    };
    let viewer = match query.get("viewer") {
        None => None,
        Some(v) if is_viewer_id(v) => Some(v.clone()),
        Some(_) => return StatusCode::BAD_REQUEST.into_response(),
    };
    let (snapshot, rx) = plugin_frame_hub().subscribe_tui_for_viewer(&tenant, viewer.as_deref());
    let snapshot = futures::stream::iter(snapshot.into_iter().map(|event| {
        Ok::<Event, std::convert::Infallible>(Event::default().event(event.event).data(event.data))
    }));
    let guard = viewer.clone().map(|viewer| {
        std::sync::Arc::new(ViewerStreamGuard {
            tenant: tenant.clone(),
            viewer,
        })
    });
    let live = BroadcastStream::new(rx).filter_map(move |result| {
        // The guard lives as long as the stream: dropping the stream closes
        // the viewer's widgets.
        let _guard = guard.clone();
        let viewer = viewer.clone();
        async move {
            match result {
                Ok(event) if tui_event_is_for(&event, viewer.as_deref()) => {
                    Some(Ok::<Event, std::convert::Infallible>(
                        Event::default().event(event.event).data(event.data),
                    ))
                }
                _ => None,
            }
        }
    });
    Sse::new(snapshot.chain(live))
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keep-alive"))
        .into_response()
}

/// `GET /api/v1/plugin/inbox` — the host-ordered inbox card snapshot SSE stream
/// the browser dashboard subscribes to (X7b). `404` when the framework is off.
pub async fn plugin_inbox_sse(
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    tenant_ctx: Option<Extension<TenantContext>>,
) -> Response {
    if !plugin_frames_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let tenant = match authorize_tenant(tenant_ctx.as_ref().map(|e| &e.0), &headers, &query) {
        Ok(tenant) => tenant,
        Err(ForeignTenant) => return foreign_tenant_forbidden(),
    };
    let rx = plugin_frame_hub().subscribe_inbox(&tenant);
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
pub async fn plugin_activity_sse(
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    tenant_ctx: Option<Extension<TenantContext>>,
) -> Response {
    if !plugin_frames_enabled() || !plugin_commercial_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let tenant = match authorize_tenant(tenant_ctx.as_ref().map(|e| &e.0), &headers, &query) {
        Ok(tenant) => tenant,
        Err(ForeignTenant) => return foreign_tenant_forbidden(),
    };
    let rx = plugin_frame_hub().subscribe_activity(&tenant);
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
///
/// Tenant is authorized exactly like the SSE routes: an authenticated viewer
/// posting with a foreign `?tenant=` / `X-AH-Tenant` is rejected (`403`), and the
/// authoritative (authenticated or explicitly-requested) tenant is stamped onto
/// the recorded event so it lands on the right per-tenant consumer. On the
/// unauthenticated path with no explicit tenant the record is untouched
/// (byte-identical: a body-supplied `tenant` is preserved).
pub async fn post_plugin_event(
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    tenant_ctx: Option<Extension<TenantContext>>,
    Json(mut event): Json<ContributionEventRecord>,
) -> Response {
    if !plugin_frames_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    match authorize_tenant_opt(tenant_ctx.as_ref().map(|e| &e.0), &headers, &query) {
        Ok(Some(tenant)) => event.tenant = Some(tenant),
        Ok(None) => {}
        Err(ForeignTenant) => return foreign_tenant_forbidden(),
    }
    plugin_frame_hub().record_event(event);
    StatusCode::ACCEPTED.into_response()
}

/// `POST /api/v1/plugin/resize` — a `contribution/resize` from the `ah-tui`
/// dashboard (X8b; PF-AREQ3): a plugin panel's real box, sent after its first
/// frame and whenever it changes. `404` when the framework is off. Tenant is
/// authorized exactly like `POST /api/v1/plugin/events`: a foreign tenant from
/// an authenticated viewer is rejected `403`, and the authoritative tenant is
/// stamped onto the record, so the box reaches that tenant's worker and is
/// kept as that tenant's last box. On the unauthenticated path with no
/// explicit tenant, a body-supplied `tenant` is kept (as an event's is), and a
/// box naming none is the default tenant's ([`DEFAULT_TENANT`]): the route
/// resolution `specs/Plugin-Framework.md` § Shared and Tenant Tiers states
/// ("defaulting to `t1` when none is present"), the channel such a viewer's
/// TUI frame stream reads, and the key the box is kept under. Stamping it
/// means the host is never handed an untagged box, which it would deliver to
/// every tenant's worker of the plugin, laying out other tenants' frames for a
/// box no viewer of theirs reported.
pub async fn post_plugin_resize(
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    tenant_ctx: Option<Extension<TenantContext>>,
    Json(mut resize): Json<ContributionResizeRecord>,
) -> Response {
    if !plugin_frames_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    match authorize_tenant_opt(tenant_ctx.as_ref().map(|e| &e.0), &headers, &query) {
        Ok(Some(tenant)) => resize.tenant = Some(tenant),
        Ok(None) => {
            if resize.tenant.as_deref().is_none_or(str::is_empty) {
                resize.tenant = Some(DEFAULT_TENANT.to_string());
            }
        }
        Err(ForeignTenant) => return foreign_tenant_forbidden(),
    }
    // A box no plugin can lay out for (a zero side) or an unbounded
    // contribution id is refused, and neither forwarded nor kept.
    if !resize.is_valid() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    plugin_frame_hub().record_resize(resize);
    StatusCode::ACCEPTED.into_response()
}

/// The route's tenant for a viewer's open or close: the authenticated or
/// explicitly requested one, else the body's, else the default tenant, as for
/// a box ([`post_plugin_resize`]).
fn viewer_route_tenant(
    tenant_ctx: Option<&TenantContext>,
    headers: &HeaderMap,
    query: &HashMap<String, String>,
    body_tenant: Option<String>,
) -> Result<String, ForeignTenant> {
    Ok(match authorize_tenant_opt(tenant_ctx, headers, query)? {
        Some(tenant) => tenant,
        None => body_tenant
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| DEFAULT_TENANT.to_string()),
    })
}

/// `POST /api/v1/plugin/open` — a session viewer opened a status row widget,
/// or the session or view it shows changed (protocol 1.4,
/// `specs/Plugin-Framework.md` § Per-viewer slot content). `404` when the
/// framework is off; `403` for a foreign tenant; `400` for an open not of the
/// protocol's shape. The tenant is stamped as for a box.
pub async fn post_plugin_open(
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    tenant_ctx: Option<Extension<TenantContext>>,
    Json(mut open): Json<ViewerOpenRecord>,
) -> Response {
    if !plugin_frames_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    match viewer_route_tenant(
        tenant_ctx.as_ref().map(|e| &e.0),
        &headers,
        &query,
        open.tenant.take(),
    ) {
        Ok(tenant) => open.tenant = Some(tenant),
        Err(ForeignTenant) => return foreign_tenant_forbidden(),
    }
    if !open.is_valid() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    plugin_frame_hub().record_open(open);
    StatusCode::ACCEPTED.into_response()
}

/// `POST /api/v1/plugin/close` — a session viewer stopped showing a status
/// row widget (protocol 1.4). Authorized and validated like
/// [`post_plugin_open`].
pub async fn post_plugin_close(
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    tenant_ctx: Option<Extension<TenantContext>>,
    Json(mut close): Json<ViewerCloseRecord>,
) -> Response {
    if !plugin_frames_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    match viewer_route_tenant(
        tenant_ctx.as_ref().map(|e| &e.0),
        &headers,
        &query,
        close.tenant.take(),
    ) {
        Ok(tenant) => close.tenant = Some(tenant),
        Err(ForeignTenant) => return foreign_tenant_forbidden(),
    }
    if !close.is_valid() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    plugin_frame_hub().record_close(close);
    StatusCode::ACCEPTED.into_response()
}

/// A session viewer's request to run a contributed widget's `intent` action
/// (protocol 1.5, `specs/Intents.md` § A status row widget's `intent`
/// action).
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WidgetIntentRequest {
    /// The widget's slot, `<plugin-id>:<slot-id>`: its plugin is the origin.
    pub contribution_id: String,
    /// The viewer that showed the widget.
    pub viewer: String,
    /// The intent URL.
    pub url: String,
    /// The tenant, for a deployment that names it in the body.
    #[serde(default)]
    pub tenant: Option<String>,
}

/// `POST /api/v1/plugin/intent` — a click on a contributed widget's `intent`
/// action: the intents layer decides `url` with the widget's plugin's
/// Extension as the origin (`crate::plugin_intents`) and answers with the
/// `intent/result` params (`200`). `404` when the framework is off; `403` for
/// a foreign tenant; `400` for a request naming no plugin or viewer.
pub async fn post_plugin_intent(
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    tenant_ctx: Option<Extension<TenantContext>>,
    Json(mut request): Json<WidgetIntentRequest>,
) -> Response {
    if !plugin_frames_enabled() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let tenant = match viewer_route_tenant(
        tenant_ctx.as_ref().map(|e| &e.0),
        &headers,
        &query,
        request.tenant.take(),
    ) {
        Ok(tenant) => tenant,
        Err(ForeignTenant) => return foreign_tenant_forbidden(),
    };
    let plugin = request
        .contribution_id
        .split_once(':')
        .map(|(plugin, _)| plugin)
        .filter(|plugin| !plugin.is_empty());
    let viewer_ok = (1..=64).contains(&request.viewer.len())
        && request
            .viewer
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    let (Some(plugin), true) = (plugin, viewer_ok) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let params = serde_json::json!({
        "requestId": format!("{}:{}", request.viewer, request.contribution_id),
        "plugin": plugin,
        "url": request.url,
        "viewer": request.viewer,
    });
    match crate::plugin_intent_grants::decide_with_grants(
        crate::plugin_tenancy::current_plugin_db(),
        Some("tenant"),
        Some(&tenant),
        &params,
    )
    .await
    {
        crate::plugin_intents::IntentLine::Answer { result, .. } => Json(*result).into_response(),
        crate::plugin_intents::IntentLine::Deliver {
            viewer,
            intent,
            result,
            ..
        } => Json(crate::plugin_intents::answer_viewed(
            &tenant, &viewer, &intent, *result,
        ))
        .into_response(),
        crate::plugin_intents::IntentLine::DeliverSession {
            tenant,
            session_id,
            intent,
            result,
        } => Json(
            crate::plugin_intents::answer_session(&tenant, &session_id, &intent, *result).await,
        )
        .into_response(),
        crate::plugin_intents::IntentLine::SwitchAccount {
            tenant,
            session_id,
            account,
            result,
        } => {
            Json(crate::plugin_intents::answer_switch(&tenant, &session_id, account, *result).await)
                .into_response()
        }
        crate::plugin_intents::IntentLine::Drop => StatusCode::BAD_REQUEST.into_response(),
    }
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
        .route("/plugin/open", post(post_plugin_open))
        .route("/plugin/close", post(post_plugin_close))
        .route("/plugin/intent", post(post_plugin_intent))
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
            span: None,
            extra: Default::default(),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn push_web_frame_relays_demuxable_event_to_subscribers() {
        let hub = PluginFrameHub::new();
        let mut rx = hub.subscribe("t1");
        assert!(hub.push_web_frame(&["t1".to_string()], &sample()));
        let event: SseEvent = rx.try_recv().expect("frame delivered");
        assert_eq!(event.event, ah_plugin_protocol::relay::WEB_FRAME_EVENT);
        let payload: WebFramePayload = serde_json::from_str(&event.data).unwrap();
        assert_eq!(payload.contribution_id, "repo-stats:repo-overview");
        assert!(payload.html.contains("Hello, Panel!"));
    }

    /// The SSE relay carries a frame's placement hint to the browser (PF-AREQ1).
    /// The frame is parsed from the host's NDJSON params as the supervisor parses
    /// it, so the field survives the whole server path: a known value, a value a
    /// newer minor might send (a number must not fail the frame's parse), and a
    /// frame with none, whose payload then has no `span` key.
    #[test]
    #[serial_test::parallel(env)]
    fn push_web_frame_relays_span_to_subscribers() {
        let hub = PluginFrameHub::new();
        let mut rx = hub.subscribe("t1");
        for span in [
            Some(serde_json::json!("row")),
            Some(serde_json::json!(2)),
            None,
        ] {
            let mut params = serde_json::json!({
                "contributionId": "promotion-monitor:promotions",
                "viewer": "fixed-viewer",
                "html": "<div class=\"ahpm\"></div>",
                "morph": "outer",
            });
            if let Some(span) = &span {
                params["span"] = span.clone();
            }
            let frame: PanelWebFrameParams =
                serde_json::from_value(params).expect("host frame parses");
            assert!(hub.push_web_frame(&["t1".to_string()], &frame));
            let event: SseEvent = rx.try_recv().expect("frame delivered");
            let data: serde_json::Value = serde_json::from_str(&event.data).unwrap();
            assert_eq!(data.get("span"), span.as_ref(), "payload: {}", event.data);
        }
    }

    #[test]
    #[serial_test::parallel(env)]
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
            tenant: None,
        });
        let drained = hub.drain_events();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].name.as_deref(), Some("refresh"));
        assert!(hub.drain_events().is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn push_inbox_relays_host_ordered_snapshot() {
        use ah_plugin_protocol::messages::{InboxAction, InboxItem};
        use ah_plugin_protocol::relay::{INBOX_STATE_EVENT, InboxSnapshot};

        let hub = PluginFrameHub::new();
        let mut rx = hub.subscribe_inbox("t1");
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
        assert!(hub.push_inbox("t1", &model));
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
    #[serial_test::parallel(env)]
    fn push_activity_relays_sanitized_ordered_snapshot() {
        use ah_plugin_protocol::activity::{ActivityLimits, build_activity_feed};
        use ah_plugin_protocol::extensions::DeploymentTier;
        use ah_plugin_protocol::messages::ActivityItem;
        use ah_plugin_protocol::relay::{ACTIVITY_STATE_EVENT, ActivitySnapshot};

        let hub = PluginFrameHub::new();
        let mut rx = hub.subscribe_activity("t1");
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
        assert!(hub.push_activity("t1", &feed));
        let event: SseEvent = rx.try_recv().expect("activity snapshot delivered");
        assert_eq!(event.event, ACTIVITY_STATE_EVENT);
        let snap: ActivitySnapshot = serde_json::from_str(&event.data).unwrap();
        assert_eq!(snap.items.len(), 1);
        // Host-sanitized: no ANSI/markup survives into the card.
        assert!(!snap.items[0].title.contains('\x1b'));
        assert!(!snap.items[0].title.contains('<'));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn push_tui_frame_relays_ansi_event_to_tui_subscribers() {
        use ah_plugin_protocol::messages::PanelTuiFrameParams;
        use ah_plugin_protocol::relay::{TUI_FRAME_EVENT, TuiFramePayload};

        let hub = PluginFrameHub::new();
        let mut rx = hub.subscribe_tui("t1");
        assert!(hub.push_tui_frame(
            &["t1".to_string()],
            &PanelTuiFrameParams {
                contribution_id: "repo-stats:repo-overview".to_string(),
                viewer: Some("v1".to_string()),
                ansi: Some("\u{1b}[1mRepository Stats\u{1b}[0m".to_string()),
                extra: Default::default(),
            }
        ));
        let event: SseEvent = rx.try_recv().expect("tui frame delivered");
        assert_eq!(event.event, TUI_FRAME_EVENT);
        let payload: TuiFramePayload = serde_json::from_str(&event.data).unwrap();
        assert_eq!(payload.contribution_id, "repo-stats:repo-overview");
        assert!(payload.ansi.contains("Repository Stats"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn push_slot_frame_relays_slot_event_to_tui_subscribers() {
        use ah_plugin_protocol::messages::{BoxSize, SlotFrameParams};
        use ah_plugin_protocol::relay::{SLOT_FRAME_EVENT, SlotFramePayload};

        let hub = PluginFrameHub::new();
        let mut rx = hub.subscribe_tui("t1");
        assert!(hub.push_slot_frame(
            &["t1".to_string()],
            &SlotFrameParams {
                contribution_id: "repo-stats:badge".to_string(),
                location: "status-bar".to_string(),
                web: None,
                tui: Some("repo-stats: 3 PRs".to_string()),
                box_size: BoxSize::new(24, 1),
                extra: Default::default(),
            }
        ));
        let event: SseEvent = rx.try_recv().expect("slot frame delivered");
        assert_eq!(event.event, SLOT_FRAME_EVENT);
        let payload: SlotFramePayload = serde_json::from_str(&event.data).unwrap();
        assert_eq!(payload.location, "status-bar");
        assert_eq!((payload.box_w, payload.box_h), (24, 1));
        assert_eq!(payload.tui.as_deref(), Some("repo-stats: 3 PRs"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn late_tui_subscriber_receives_latest_panel_and_slot_without_duplicates() {
        use std::time::{SystemTime, UNIX_EPOCH};

        use ah_plugin_protocol::messages::{BoxSize, PanelTuiFrameParams, SlotFrameParams};
        use ah_plugin_protocol::relay::{SLOT_FRAME_EVENT, TUI_FRAME_EVENT, TuiFramePayload};

        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        let log_dir = std::env::temp_dir().join("ah-test-logs");
        std::fs::create_dir_all(&log_dir).expect("create plugin frame test log directory");
        let log_path = log_dir.join(format!(
            "plugin-tui-late-subscriber-{}-{stamp}.log",
            std::process::id()
        ));

        let hub = PluginFrameHub::new();
        let targets = ["tenant-late".to_string()];
        // Publish twice before any receiver exists. Replay must retain only the
        // current panel frame, plus the independently keyed slot frame.
        for title in ["Old Stats", "Current Stats"] {
            assert!(!hub.push_tui_frame(
                &targets,
                &PanelTuiFrameParams {
                    contribution_id: "repo-stats:repo-overview".to_string(),
                    viewer: Some("v1".to_string()),
                    ansi: Some(title.to_string()),
                    extra: Default::default(),
                }
            ));
        }
        assert!(!hub.push_slot_frame(
            &targets,
            &SlotFrameParams {
                contribution_id: "repo-stats:badge".to_string(),
                location: "status-bar".to_string(),
                web: None,
                tui: Some("repo-stats: 3 PRs".to_string()),
                box_size: BoxSize::new(24, 1),
                extra: Default::default(),
            }
        ));

        let (snapshot, mut live) = hub.subscribe_tui_with_snapshot("tenant-late");
        let live_result = live.try_recv();
        let details = format!("snapshot={snapshot:#?}\nlive={live_result:?}\n");
        std::fs::write(&log_path, details).expect("write plugin frame test log");

        assert_eq!(snapshot.len(), 2, "diagnostics: {}", log_path.display());
        assert!(
            live_result.is_err(),
            "pre-subscription state must not also be queued live; diagnostics: {}",
            log_path.display()
        );
        let panel = snapshot
            .iter()
            .find(|event| event.event == TUI_FRAME_EVENT)
            .expect("latest panel is replayed");
        let panel: TuiFramePayload = serde_json::from_str(&panel.data).unwrap();
        assert_eq!(
            panel.ansi,
            "Current Stats",
            "diagnostics: {}",
            log_path.display()
        );
        assert!(
            snapshot.iter().any(|event| event.event == SLOT_FRAME_EVENT),
            "slot state is independently replayed; diagnostics: {}",
            log_path.display()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn records_and_drains_contribution_resizes() {
        let hub = PluginFrameHub::new();
        hub.record_resize(ContributionResizeRecord {
            contribution_id: "repo-stats:repo-overview".to_string(),
            surface: Some("tui".to_string()),
            box_w: 40,
            box_h: 12,
            tenant: None,
        });
        let drained = hub.drain_resizes();
        assert_eq!(drained.len(), 1);
        assert_eq!((drained[0].box_w, drained[0].box_h), (40, 12));
        assert_eq!(drained[0].surface.as_deref(), Some("tui"));
        assert!(hub.drain_resizes().is_empty(), "drain clears the buffer");
    }

    /// PF-AREQ3: the hub keeps the last box per tenant and contribution, the
    /// last report replacing the one before it whichever viewer sent it, and a
    /// drain of the forwarding buffer leaves the kept boxes in place.
    #[test]
    #[serial_test::parallel(env)]
    fn keeps_the_last_box_per_tenant_and_contribution() {
        let hub = PluginFrameHub::new();
        let rz = |tenant: Option<&str>, id: &str, w: u16, h: u16| ContributionResizeRecord {
            contribution_id: id.to_string(),
            surface: Some("tui".to_string()),
            box_w: w,
            box_h: h,
            tenant: tenant.map(str::to_string),
        };
        assert!(hub.last_boxes().is_empty());
        hub.record_resize(rz(Some("org-a"), "p:panel", 118, 6));
        hub.record_resize(rz(Some("org-b"), "p:panel", 60, 6));
        hub.record_resize(rz(Some("org-a"), "p:other", 30, 4));
        // A second viewer of org A reports a smaller box: it wins.
        hub.record_resize(rz(Some("org-a"), "p:panel", 78, 6));
        // No tenant named: the default tenant's box.
        hub.record_resize(rz(None, "p:panel", 50, 6));
        assert_eq!(hub.drain_resizes().len(), 5, "every report is forwarded");

        let kept: Vec<_> = hub
            .last_boxes()
            .into_iter()
            .map(|r| (r.box_key(), (r.box_w, r.box_h)))
            .collect();
        assert_eq!(
            kept,
            vec![
                (("org-a".to_string(), "p:other".to_string()), (30, 4)),
                (("org-a".to_string(), "p:panel".to_string()), (78, 6)),
                (("org-b".to_string(), "p:panel".to_string()), (60, 6)),
                ((DEFAULT_TENANT.to_string(), "p:panel".to_string()), (50, 6)),
            ]
        );
    }

    /// The kept boxes and the forwarding buffer are bounded: beyond
    /// `MAX_KEPT_BOXES` keys the least recently reported box is evicted (a
    /// re-reported one survives), and the buffer keeps the newest reports.
    #[test]
    #[serial_test::parallel(env)]
    fn the_kept_boxes_and_the_buffer_are_bounded() {
        let hub = PluginFrameHub::new();
        let rz = |tenant: &str, id: String, w: u16| ContributionResizeRecord {
            contribution_id: id,
            surface: Some("tui".to_string()),
            box_w: w,
            box_h: 6,
            tenant: Some(tenant.to_string()),
        };
        hub.record_resize(rz("org-a", "p:panel".to_string(), 118));
        hub.record_resize(rz("org-b", "p:panel".to_string(), 60));
        for i in 0..MAX_KEPT_BOXES {
            // org-a's box is reported again part-way: it is then recent.
            if i == MAX_KEPT_BOXES / 2 {
                hub.record_resize(rz("org-a", "p:panel".to_string(), 78));
            }
            hub.record_resize(rz("org-hostile", format!("p:junk-{i}"), 10));
        }
        let kept = hub.last_boxes();
        assert_eq!(kept.len(), MAX_KEPT_BOXES);
        let find = |t: &str, id: &str| {
            kept.iter()
                .find(|r| r.tenant.as_deref() == Some(t) && r.contribution_id == id)
                .map(|r| r.box_w)
        };
        assert_eq!(find("org-a", "p:panel"), Some(78), "re-reported: kept");
        assert_eq!(find("org-b", "p:panel"), None, "least recent: evicted");
        assert_eq!(find("org-hostile", "p:junk-0"), None, "evicted");

        let buffered = hub.drain_resizes();
        assert_eq!(buffered.len(), MAX_BUFFERED_RESIZES);
        assert_eq!(
            buffered.last().map(|r| r.contribution_id.clone()),
            Some(format!("p:junk-{}", MAX_KEPT_BOXES - 1)),
            "the newest report is kept"
        );
    }

    /// A box with a zero side or a missing/oversized contribution id is not a
    /// box a plugin can be told.
    #[test]
    fn a_resize_record_is_valid_only_with_a_box_and_a_bounded_id() {
        let rz = |id: &str, w: u16, h: u16| ContributionResizeRecord {
            contribution_id: id.to_string(),
            surface: None,
            box_w: w,
            box_h: h,
            tenant: None,
        };
        assert!(rz("p:panel", 118, 6).is_valid());
        assert!(rz("p:panel", 1, 1).is_valid());
        assert!(rz("p:panel", u16::MAX, u16::MAX).is_valid());
        assert!(!rz("p:panel", 0, 6).is_valid());
        assert!(!rz("p:panel", 118, 0).is_valid());
        assert!(!rz("", 118, 6).is_valid());
        assert!(!rz(&"x".repeat(MAX_CONTRIBUTION_ID_LEN + 1), 118, 6).is_valid());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn event_record_uses_the_runtime_wire_shape() {
        // The browser runtime posts `{contributionId, surface, type, name}`.
        let json = r#"{"contributionId":"repo-stats:repo-overview","surface":"web","type":"action","name":"refresh"}"#;
        let ev: ContributionEventRecord = serde_json::from_str(json).unwrap();
        assert_eq!(ev.contribution_id, "repo-stats:repo-overview");
        assert_eq!(ev.kind.as_deref(), Some("action"));
    }

    // ----- Per-viewer slot content (protocol 1.4) -----------------------------

    const VIEWER_A: &str = "v-0123456789abcdef0123456789abcdef";
    const VIEWER_B: &str = "v-fedcba9876543210fedcba9876543210";

    fn open(tenant: &str, viewer: &str, session: &str, view: &str) -> ViewerOpenRecord {
        ViewerOpenRecord {
            contribution_id: "ci-status:ci".to_string(),
            viewer: viewer.to_string(),
            session: session.to_string(),
            view: view.to_string(),
            box_w: 120,
            tenant: Some(tenant.to_string()),
        }
    }

    fn upsert(viewer: Option<&str>, text: &str) -> SlotUpsertParams {
        serde_json::from_value(serde_json::json!({
            "contributionId": "ci-status:ci",
            "viewer": viewer,
            "visible": true,
            "forms": [{ "text": text }],
        }))
        .expect("an upsert")
    }

    /// The text of the `slot/upsert` events among `events`, with their viewer.
    fn upsert_texts(events: &[SseEvent]) -> Vec<(Option<String>, String)> {
        events
            .iter()
            .filter(|event| event.event == SLOT_UPSERT_EVENT)
            .map(|event| {
                let params: SlotUpsertParams = serde_json::from_str(&event.data).unwrap();
                (params.viewer, params.forms[0].text.clone())
            })
            .collect()
    }

    /// Content addressed to a viewer reaches that viewer's stream and no
    /// other: the live stream's filter and the snapshot a stream that
    /// connects later is sent. Unaddressed content reaches every stream, and
    /// a viewer's own content replaces it in that viewer's snapshot.
    #[test]
    fn an_addressed_upsert_reaches_only_its_viewers_stream() {
        let hub = PluginFrameHub::new();
        let tenant = "t-addressed".to_string();
        let targets = [tenant.clone()];
        hub.record_open(open(&tenant, VIEWER_A, "s-alpha", "native-live"));
        hub.record_open(open(&tenant, VIEWER_B, "s-beta", "post-record"));
        let (_, mut live) = hub.subscribe_tui_for_viewer(&tenant, Some(VIEWER_A));

        hub.push_slot_upsert(&targets, &upsert(None, "CI for everyone"));
        hub.push_slot_upsert(&targets, &upsert(Some(VIEWER_A), "CI s-alpha"));
        hub.push_slot_upsert(&targets, &upsert(Some(VIEWER_B), "CI s-beta"));

        let mut received = Vec::new();
        while let Ok(event) = live.try_recv() {
            received.push(event);
        }
        assert_eq!(received.len(), 3, "the receiver sees the tenant's events");
        let for_a: Vec<SseEvent> = received
            .iter()
            .filter(|event| tui_event_is_for(event, Some(VIEWER_A)))
            .cloned()
            .collect();
        assert_eq!(
            upsert_texts(&for_a),
            [
                (None, "CI for everyone".to_string()),
                (Some(VIEWER_A.to_string()), "CI s-alpha".to_string())
            ],
            "A's stream passes its own content and the unaddressed content"
        );
        let for_dashboard: Vec<SseEvent> =
            received.iter().filter(|event| tui_event_is_for(event, None)).cloned().collect();
        assert_eq!(
            upsert_texts(&for_dashboard),
            [(None, "CI for everyone".to_string())],
            "a stream naming no viewer passes no addressed content"
        );

        let snapshot =
            |viewer: Option<&str>| upsert_texts(&hub.subscribe_tui_for_viewer(&tenant, viewer).0);
        assert_eq!(
            snapshot(Some(VIEWER_A)),
            [(Some(VIEWER_A.to_string()), "CI s-alpha".to_string())]
        );
        assert_eq!(
            snapshot(Some(VIEWER_B)),
            [(Some(VIEWER_B.to_string()), "CI s-beta".to_string())]
        );
        assert_eq!(snapshot(None), [(None, "CI for everyone".to_string())]);
        assert_eq!(
            snapshot(Some("v-a-third-viewer")),
            [(None, "CI for everyone".to_string())],
            "a viewer with no content of its own is sent the unaddressed content"
        );
    }

    /// Negative control: content addressed to a viewer that has not opened
    /// the widget, or that closed it, reaches no stream and is not kept.
    #[test]
    fn an_upsert_for_a_viewer_without_the_widget_open_reaches_no_one() {
        let hub = PluginFrameHub::new();
        let tenant = "t-unopened".to_string();
        let targets = [tenant.clone()];
        let (_, mut live) = hub.subscribe_tui_for_viewer(&tenant, Some(VIEWER_A));
        assert!(!hub.push_slot_upsert(&targets, &upsert(Some(VIEWER_A), "never opened")));
        assert!(live.try_recv().is_err());

        hub.record_open(open(&tenant, VIEWER_A, "s-alpha", "activity"));
        // Another tenant's open of the same viewer id does not open it here.
        hub.record_open(open("t-elsewhere", VIEWER_B, "s-beta", "activity"));
        assert!(!hub.push_slot_upsert(&targets, &upsert(Some(VIEWER_B), "other tenant's viewer")));
        assert!(hub.push_slot_upsert(&targets, &upsert(Some(VIEWER_A), "opened")));
        assert_eq!(
            upsert_texts(&hub.subscribe_tui_for_viewer(&tenant, Some(VIEWER_A)).0),
            [(Some(VIEWER_A.to_string()), "opened".to_string())]
        );

        hub.record_close(ViewerCloseRecord {
            contribution_id: "ci-status:ci".to_string(),
            viewer: VIEWER_A.to_string(),
            tenant: Some(tenant.clone()),
        });
        assert!(
            upsert_texts(&hub.subscribe_tui_for_viewer(&tenant, Some(VIEWER_A)).0).is_empty(),
            "a close drops the viewer's kept content"
        );
        while live.try_recv().is_ok() {}
        assert!(!hub.push_slot_upsert(&targets, &upsert(Some(VIEWER_A), "after the close")));
        assert!(live.try_recv().is_err());
    }

    /// Opens and closes are forwarded in order, a close only of an open
    /// widget; the end of a viewer's stream closes each widget it opened;
    /// the kept opens are what a new host generation is told.
    #[test]
    fn opens_and_closes_are_forwarded_and_a_viewers_end_closes_its_widgets() {
        let hub = PluginFrameHub::new();
        let a = open("t-lines", VIEWER_A, "s-alpha", "native-live");
        let mut b = open("t-lines", VIEWER_B, "s-beta", "native-live");
        b.contribution_id = "ci-status:other".to_string();
        let mut b2 = b.clone();
        b2.contribution_id = "ci-status:ci".to_string();
        hub.record_open(a.clone());
        hub.record_open(b.clone());
        hub.record_open(b2.clone());
        assert_eq!(hub.kept_opens().len(), 3);

        hub.close_viewer("t-lines", VIEWER_B);
        // A second close of the same widgets forwards nothing.
        hub.close_viewer("t-lines", VIEWER_B);
        hub.record_close(ViewerCloseRecord {
            contribution_id: "ci-status:never-opened".to_string(),
            viewer: VIEWER_A.to_string(),
            tenant: Some("t-lines".to_string()),
        });
        let lines = hub.drain_viewer_lines();
        assert_eq!(lines.len(), 5, "{lines:#?}");
        assert_eq!(
            lines[..3],
            [
                ViewerLine::Open(a.clone()),
                ViewerLine::Open(b),
                ViewerLine::Open(b2)
            ]
        );
        let closed: Vec<(String, String)> = lines[3..]
            .iter()
            .map(|line| match line {
                ViewerLine::Close(close) => (close.viewer.clone(), close.contribution_id.clone()),
                other => panic!("not a close: {other:?}"),
            })
            .collect();
        assert_eq!(
            closed,
            [
                (VIEWER_B.to_string(), "ci-status:ci".to_string()),
                (VIEWER_B.to_string(), "ci-status:other".to_string())
            ]
        );
        assert_eq!(hub.kept_opens(), [a]);
        assert!(hub.drain_viewer_lines().is_empty());
    }

    /// The opens kept and the lines buffered are bounded.
    #[test]
    fn the_kept_opens_and_the_viewer_lines_are_bounded() {
        let hub = PluginFrameHub::new();
        for i in 0..(MAX_KEPT_OPENS + 10) {
            hub.record_open(open("t-bound", &format!("v-{i}"), "s", "activity"));
        }
        assert_eq!(hub.kept_opens().len(), MAX_KEPT_OPENS);
        assert!(
            !hub.kept_opens().iter().any(|o| o.viewer == "v-0"),
            "the least recently opened was evicted"
        );
        assert_eq!(hub.drain_viewer_lines().len(), MAX_BUFFERED_VIEWER_LINES);
    }

    /// The routes' shape checks: a viewer id, a bounded session id, one of
    /// the three views, a bounded widget and a box of a column at least.
    #[test]
    fn a_viewer_open_or_close_is_valid_only_in_the_protocols_shape() {
        let good = open("t", VIEWER_A, "s-alpha", "post-record");
        assert!(good.is_valid());
        for bad in [
            ViewerOpenRecord {
                viewer: "has space".into(),
                ..good.clone()
            },
            ViewerOpenRecord {
                viewer: "x".repeat(65),
                ..good.clone()
            },
            ViewerOpenRecord {
                viewer: String::new(),
                ..good.clone()
            },
            ViewerOpenRecord {
                session: String::new(),
                ..good.clone()
            },
            ViewerOpenRecord {
                session: "s".repeat(MAX_SESSION_ID_LEN + 1),
                ..good.clone()
            },
            ViewerOpenRecord {
                view: "sideways".into(),
                ..good.clone()
            },
            ViewerOpenRecord {
                contribution_id: String::new(),
                ..good.clone()
            },
            ViewerOpenRecord {
                box_w: 0,
                ..good.clone()
            },
        ] {
            assert!(!bad.is_valid(), "{bad:?}");
        }
        assert!(
            ViewerCloseRecord {
                contribution_id: "ci-status:ci".into(),
                viewer: VIEWER_A.into(),
                tenant: None
            }
            .is_valid()
        );
        assert!(
            !ViewerCloseRecord {
                contribution_id: "ci-status:ci".into(),
                viewer: "v/../x".into(),
                tenant: None
            }
            .is_valid()
        );
        // The route's body shape (camelCase, the tenant optional).
        let parsed: ViewerOpenRecord = serde_json::from_str(
            r#"{"contributionId":"ci-status:ci","viewer":"v-1","session":"s","view":"activity","boxW":80}"#,
        )
        .unwrap();
        assert!(parsed.is_valid());
        assert_eq!(parsed.tenant, None);
    }
}
