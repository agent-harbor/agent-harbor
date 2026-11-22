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
    HostPlugin, HostStatePayload, SLOT_UPSERT_EVENT, SseEvent, activity_state_to_sse,
    host_state_to_sse, inbox_state_to_sse, slot_frame_to_sse, slot_upsert_to_sse, tui_frame_to_sse,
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
            host_plugins: None,
            inbox,
            activity,
        }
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
    webhooks: Mutex<Vec<WebhookDeliveryRecord>>,
}

impl PluginFrameHub {
    fn new() -> Self {
        Self {
            tenants: Mutex::new(HashMap::new()),
            events: Mutex::new(Vec::new()),
            resizes: Mutex::new(Vec::new()),
            last_boxes: Mutex::new(KeptBoxes::default()),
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
        self.with_tenant(tenant, |c| {
            (c.latest_tui.values().cloned().collect(), c.tui.subscribe())
        })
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
    pub fn push_slot_upsert(&self, targets: &[String], params: &SlotUpsertParams) -> bool {
        self.fan_tui(
            targets,
            params.contribution_id.as_str(),
            slot_upsert_to_sse(params),
        )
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

/// `GET /api/v1/plugin/tui-frames` — the multiplexed `panel/tui/frame` +
/// `slot/frame` SSE stream the `ah-tui` dashboard subscribes to (X8b). `404` when
/// the framework is off (mirrors the X7a web frames route, so the flag-off TUI is
/// byte-identical: no plugin surface is ever exposed).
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
    let (snapshot, rx) = plugin_frame_hub().subscribe_tui_with_snapshot(&tenant);
    let snapshot = futures::stream::iter(snapshot.into_iter().map(|event| {
        Ok::<Event, std::convert::Infallible>(Event::default().event(event.event).data(event.data))
    }));
    let live = BroadcastStream::new(rx).filter_map(|result| async move {
        match result {
            Ok(event) => Some(Ok::<Event, std::convert::Infallible>(
                Event::default().event(event.event).data(event.data),
            )),
            Err(_) => None,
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
}
