// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Typed Plugin Protocol messages.
//!
//! Every params struct carries a `#[serde(flatten)] extra` catch-all so that
//! **unknown fields are preserved** rather than dropped or rejected. This is the
//! AMPA manifest discipline: a plugin built against a newer minor version of the
//! protocol can send fields an older host does not understand, and those fields
//! survive a deserialize/serialize round-trip untouched.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// A JSON-RPC-style Plugin Protocol message envelope.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Message {
    /// Optional request id for request/response methods; absent for notifications.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<Value>,
    /// The method name (e.g. `hello`, `panel/web/frame`).
    pub method: String,
    /// Method-specific parameters.
    pub params: Value,
}

impl Message {
    /// Parse the params as a specific typed params struct.
    pub fn params_as<T: for<'de> Deserialize<'de>>(&self) -> Result<T, serde_json::Error> {
        serde_json::from_value(self.params.clone())
    }
}

/// `hello` — host↔core handshake params.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HelloParams {
    /// Protocol version the sender speaks (e.g. `"1"` or `"1.3"`).
    pub protocol: String,
    /// The plugins the host has loaded.
    pub plugins: Vec<PluginManifest>,
    /// Unknown, forward-compatible fields, preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A single plugin's static manifest, as relayed in `hello`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PluginManifest {
    pub id: String,
    pub version: String,
    /// Unknown, forward-compatible fields (e.g. a newer minor's manifest keys),
    /// preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A `panel` contribution declaration.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PanelContribution {
    pub id: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `panels/register` params.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PanelsRegisterParams {
    pub plugin_id: String,
    pub panel: PanelContribution,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `panel/web/frame` params — a WebUI HTML fragment for a contribution box.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PanelWebFrameParams {
    pub contribution_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewer: Option<String>,
    pub html: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub morph: Option<String>,
    /// The contribution's placement hint (protocol 1.2), copied by the host from
    /// the panel declaration: `"row"` asks the WebUI for the whole row of its
    /// plugin-panel grid. Kept as raw JSON rather than a string or an enum so a
    /// value from a newer minor (a column count, say) is carried, not rejected:
    /// a typed field would fail the whole frame's deserialization on it. Only
    /// the browser interprets it; the TUI never reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `panel/tui/frame` params — an ANSI terminal frame for a contribution box.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PanelTuiFrameParams {
    pub contribution_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewer: Option<String>,
    /// A raw ANSI terminal byte stream (mutually exclusive with `cells`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ansi: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A host-allocated box size, in surface-native units (cells on TUI, a grid
/// cell on web). Carries a catch-all so newer-minor fields survive.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct BoxSize {
    pub w: u16,
    pub h: u16,
}

impl BoxSize {
    pub fn new(w: u16, h: u16) -> Self {
        Self { w, h }
    }
}

/// `contribution/open` — Core→Host: open a contribution into a host-allocated
/// box, carrying the container's current scope, time range, and theme.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ContributionOpenParams {
    pub contribution_id: String,
    /// `"web"` or `"tui"`.
    pub surface: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewer: Option<String>,
    #[serde(rename = "box")]
    pub box_size: BoxSize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "timeRange")]
    pub time_range: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    /// Protocol 1.4: the id of the session a status row widget's viewer shows
    /// (`specs/Plugin-Framework.md` § Per-viewer slot content).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Protocol 1.4: the view that viewer shows it in, one of [`SLOT_VIEWS`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// The views a status row widget is opened in (protocol 1.4,
/// `contribution/open`'s `view`): the native live recorder, the native
/// post-record viewer (and the `.ahr` replay viewer), and the Agent Activity
/// view, named as the per-view template keys name them.
pub const SLOT_VIEWS: [&str; 3] = ["native-live", "post-record", "activity"];

/// The payload of a `contribution/event`: a typed interaction the container
/// forwards to a panel. `type` is one of `action`, `input`, `key`, `scope`,
/// `timeRange`, `theme`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EventPayload {
    #[serde(rename = "type")]
    pub event_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `contribution/event` — Core→Host: an interaction routed to a contribution.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ContributionEventParams {
    pub contribution_id: String,
    /// `"web"` or `"tui"`.
    pub surface: String,
    pub event: EventPayload,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `contribution/resize` — Core→Host: the host-allocated box changed size.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ContributionResizeParams {
    pub contribution_id: String,
    #[serde(rename = "box")]
    pub box_size: BoxSize,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `contribution/close` — Core→Host: the contribution box was removed.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ContributionCloseParams {
    pub contribution_id: String,
    /// Protocol 1.4: the session viewer that stopped showing a status row
    /// widget; absent when the contribution's box was removed for everyone.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewer: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `data/subscribe` — Host→Core: subscribe to streamed metric samples for a
/// contribution, scoped to the container's current scope + time range. The core
/// resolves the read against the **viewer's tenant** and streams `data/sample`
/// packets back. (X2 `data.read`.)
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DataSubscribeParams {
    /// The contribution box this subscription feeds.
    pub contribution_id: String,
    /// `"session"` | `"project"` | `"global"` — the container's current scope.
    pub scope: String,
    /// The scope identifier (session id / project id; empty for global).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The metrics to stream (analytics metric `sql_key`s, e.g. `tokens`).
    pub metrics: Vec<String>,
    /// Inclusive lower bound of the time range (unix seconds).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<u64>,
    /// Inclusive upper bound of the time range (unix seconds).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<u64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `data/query` — Host→Core: a one-shot scoped rollup read (counters + samples).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DataQueryParams {
    pub scope: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub metrics: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<u64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One streamed metric sample delivered by `data/sample` (Core→Host).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DataSamplePoint {
    /// The analytics metric `sql_key`.
    pub metric: String,
    /// The dimension bucket (e.g. `role=implementation`), empty when none.
    pub bucket: String,
    /// Unix timestamp (seconds).
    pub timestamp: u64,
    pub value: f64,
}

/// `data/sample` — Core→Host: streamed metric samples for a subscription,
/// confined to the viewer's tenant and the subscribed scope + range.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DataSampleParams {
    pub contribution_id: String,
    pub scope: String,
    pub samples: Vec<DataSamplePoint>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One point appended to a plugin-namespaced timeseries.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TimeseriesPoint {
    /// Free-form dimension labels (e.g. `{ "project": "core", "file": "a.rs" }`).
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub labels: Map<String, Value>,
    pub value: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    pub ts: u64,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `timeseries/append` — Host→Core: append points to a plugin-namespaced series.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TimeseriesAppendParams {
    pub series: String,
    pub points: Vec<TimeseriesPoint>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `timeseries/query` — Host→Core: query a plugin-namespaced series, rolled up to
/// the requested scope over a time range.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TimeseriesQueryParams {
    pub series: String,
    pub scope: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<u64>,
    /// Rollup function name (`sum` | `avg` | `raw`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rollup: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

// ---------------------------------------------------------------------------
// X3 — inbox-item, activity-feed, and slot extension-point messages.
// ---------------------------------------------------------------------------

/// A deep-link target carried by an inbox or activity item.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ItemLink {
    /// Human-readable label.
    pub label: String,
    /// The target href/route.
    pub href: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One typed, actionable button on an `inbox-item`.
///
/// The `kind` is drawn from the closed X3 `actions[]` vocabulary
/// (`open` / `approve` / `snooze` / `dismiss`); see
/// [`crate::inbox::InboxActionKind`] for the resolved semantics.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct InboxAction {
    /// A plugin-defined action id, echoed back in the `contribution/event`.
    pub id: String,
    /// The button label.
    pub label: String,
    /// The action kind (`open` | `approve` | `snooze` | `dismiss`).
    pub kind: String,
    /// For `open` actions: the link the host may follow (link semantics).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub href: Option<String>,
    /// Whether the host must show a confirm step before delivering the action
    /// (confirm semantics; typically set on `approve`/`dismiss`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub confirm: bool,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// An **actionable** dashboard inbox item, upserted by a plugin via `inbox/upsert`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct InboxItem {
    /// Stable per-contribution item id (the upsert/retract key).
    pub id: String,
    /// The plugin-defined item kind (e.g. `pr.review-requested`).
    pub kind: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub body: String,
    /// `low` | `normal` | `high` | `critical`.
    pub urgency: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<InboxAction>,
    /// `pending` | `done` | `dismissed`.
    pub state: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<ItemLink>,
    pub ts: u64,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `inbox/upsert` — Host→Core: upsert one actionable item into the dashboard
/// Input-Required inbox. Attribution is carried by `contributionId`
/// (`{pluginId}:{contribId}`) so plugin items stay visibly distinct from agent
/// task cards.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct InboxUpsertParams {
    pub contribution_id: String,
    pub item: InboxItem,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `inbox/retract` — Host→Core: retract a previously-upserted inbox item.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct InboxRetractParams {
    pub contribution_id: String,
    pub item_id: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// An optional size-limited per-item frame on an `activity-feed` item.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ActivityFrame {
    /// A size-limited HTML fragment (web) — sanitized by the host.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web: Option<String>,
    /// A size-limited ANSI terminal frame (TUI) — sanitized by the host.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tui: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// An **informational** per-user activity item, contributed via `activity/item`.
/// Commercial-tier only; the host owns ordering/virtualization and sanitizes the
/// text. The plugin never controls where the item sorts.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ActivityItem {
    /// Optional stable id (dedupe key); the host may synthesize one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// The plugin-defined activity kind (e.g. `review.performed`).
    pub kind: String,
    /// A host-honored ordering key (higher sorts later). The host owns final
    /// ordering — this is only a hint the host folds into `(sortKey, ts)`.
    pub sort_key: i64,
    pub ts: u64,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub body: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<ItemLink>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame: Option<ActivityFrame>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `activity/item` — Host→Core: contribute one informational activity item into
/// the per-user activity feed (commercial-tier).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ActivityItemParams {
    pub contribution_id: String,
    pub item: ActivityItem,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `slot/frame` — Host→Core: a tiny typed widget/frame for a host-managed inline
/// location (status bar, task-card badge, indicator). The host owns placement and
/// enforces the location's size limit.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SlotFrameParams {
    pub contribution_id: String,
    /// `status-bar` | `task-card-badge` | `indicator`.
    pub location: String,
    /// The web (HTML) content of the slot, if the plugin targets web.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web: Option<String>,
    /// The TUI (ANSI) content of the slot, if the plugin targets the TUI.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tui: Option<String>,
    /// The plugin's requested content size (the host clamps to the location max).
    #[serde(rename = "box")]
    pub box_size: BoxSize,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

// ---------------------------------------------------------------------------
// Protocol 1.1 — the `slot/upsert` method and the manifest's slot location.
// ---------------------------------------------------------------------------

/// One `slots[]` entry of a manifest's `contributes`: a slot the plugin fills,
/// and the host location it targets (`session-viewer.status-bar` for a status
/// row widget). Added in protocol 1.1.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SlotContribution {
    /// The slot's id within its plugin; a status row template names the widget
    /// `<plugin-id>.<id>`.
    pub id: String,
    /// The host-managed location the slot targets.
    pub location: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One form of a `slot/upsert` widget: a short text and an optional theme
/// role (`text`, `muted`, `accent`, `success`, `warning`, `error`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SlotForm {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub style: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// What a click on a `slot/upsert` widget does: `kind` is `panel` (open the
/// plugin's `panel` contribution `panel` as a popup above the widget),
/// `command` (run the plugin's input command `command`), `link` (open
/// `href`) or, from protocol 1.5, `intent` (send the `agent-harbor://` intent
/// `url` with the plugin's Extension as its origin, `specs/Intents.md` § A
/// status row widget's `intent` action).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SlotAction {
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub panel: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub href: Option<String>,
    /// The intent URL of an `intent` action (protocol 1.5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `slot/upsert` — Host→Core (protocol 1.1): a slot's typed content for a
/// host location that fits and degrades it like its own widgets (the session
/// viewer's status row): its forms widest first, whether it is shown, and
/// its action. `contributionId` is `<plugin-id>:<slot-id>`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SlotUpsertParams {
    pub contribution_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewer: Option<String>,
    pub visible: bool,
    pub forms: Vec<SlotForm>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub action: Option<SlotAction>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `plugin/options` — Core→Host (protocol 1.2): the resolved option values of
/// one plugin for one tenant changed after a configuration reload
/// (`specs/Plugin-Framework.md` § Plugin Options). `options` holds the values
/// configured under `extensions.<name>.options.<key>` for that tenant (an
/// empty object when none is set any more); the host checks them against the
/// plugin's declared `options`, fills in the defaults, and hands the result to
/// the plugin's `ctx.onOptionsChanged` handler without restarting its worker.
/// A host of an older minor drops the method as unknown.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PluginOptionsParams {
    /// The plugin id.
    pub plugin: String,
    /// The tenant whose values changed.
    pub tenant: String,
    /// The configured values, by option key.
    pub options: Map<String, Value>,
    /// Unknown, forward-compatible fields, preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

// ---------------------------------------------------------------------------
// Protocol 1.3 — the `sessions.read` capability's one-shot session query.
// ---------------------------------------------------------------------------

/// The Host→Core request method of the `sessions.read` capability (protocol
/// 1.3, `specs/Plugin-Framework.md` § Host Capabilities, "Sessions read").
pub const SESSIONS_QUERY_METHOD: &str = "sessions/query";
/// The Core→Host reply to a [`SESSIONS_QUERY_METHOD`] request (protocol 1.3).
pub const SESSIONS_RESULT_METHOD: &str = "sessions/result";

/// [`SessionsQueryError::code`]: the plugin was not granted `sessions.read`
/// (its manifest does not declare `"sessions": ["read"]`, or it is not
/// enabled for the tenant that asked).
pub const SESSIONS_ERROR_NOT_GRANTED: &str = "not-granted";
/// [`SessionsQueryError::code`]: the query came from a shared-tier execution,
/// which has no tenant whose sessions it could read.
pub const SESSIONS_ERROR_SHARED_TIER: &str = "shared-tier";
/// [`SessionsQueryError::code`]: the query is malformed (no request id or
/// plugin, or a status filter that is not a status word).
pub const SESSIONS_ERROR_INVALID: &str = "invalid";
/// [`SessionsQueryError::code`]: this core or host has no session source to
/// answer from (a host with no core, a core that keeps no sessions), or the
/// core did not answer in time (a core of an older minor drops the method).
pub const SESSIONS_ERROR_UNAVAILABLE: &str = "unavailable";
/// [`SessionsQueryError::code`]: the core has a session source but reading it
/// failed this time.
pub const SESSIONS_ERROR_FAILED: &str = "failed";

/// The most sessions one [`SessionsResultParams`] carries: the most recently
/// updated ones, with `truncated` set when more matched.
pub const SESSIONS_QUERY_MAX: usize = 1000;

/// `sessions/query` — Host→Core (protocol 1.3): a plugin granted
/// `sessions.read` asks for the sessions of the tenant it runs for. The
/// envelope's routing tag names that tenant (`scope: "tenant"`, `tenant`); a
/// shared-tier envelope is refused. The core answers with one
/// [`SessionsResultParams`] echoing `requestId`. Read-only: there is no write
/// method, and no session content (prompt, events, logs) is ever returned.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SessionsQueryParams {
    /// Chosen by the host, unique among its pending queries; echoed back.
    pub request_id: String,
    /// The plugin asking (its manifest `id`).
    pub plugin: String,
    /// Only the sessions in this status (`running`, `completed`, ...: the
    /// status word `GET /api/v1/sessions?status=` takes); absent means every
    /// status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Unknown, forward-compatible fields, preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One session as `sessions.read` shows it to a plugin (protocol 1.3): what
/// identifies it and whether it needs someone, nothing of its content.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PluginSession {
    /// The full session id.
    pub id: String,
    /// The one-line label the operator gave the launch (`--description`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// The session's status word (`running`, `completed`, ...).
    pub status: String,
    /// Whether the session waits for input.
    pub awaiting_input: bool,
    /// When the session record last changed (RFC 3339, UTC).
    pub updated_at: String,
    /// The host its workspace runs on, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Unknown, forward-compatible fields, preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Why a `sessions/query` was refused or failed (protocol 1.3).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SessionsQueryError {
    /// One of `not-granted`, `shared-tier`, `invalid`, `unavailable`,
    /// `failed` ([`SESSIONS_ERROR_NOT_GRANTED`] and the others); a newer
    /// minor may add codes, which a reader treats as `failed`.
    pub code: String,
    /// A sentence for a person, naming the plugin and the reason.
    pub message: String,
    /// Unknown, forward-compatible fields, preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `sessions/result` — Core→Host (protocol 1.3): the answer to one
/// [`SessionsQueryParams`]. Exactly one of `sessions` and `error` is set.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SessionsResultParams {
    /// The query's `requestId`.
    pub request_id: String,
    /// The query's `plugin`.
    pub plugin: String,
    /// The tenant's sessions matching the query, most recently updated first,
    /// at most [`SESSIONS_QUERY_MAX`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions: Option<Vec<PluginSession>>,
    /// Whether more sessions matched than `sessions` carries.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    /// Why the query was refused or failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<SessionsQueryError>,
    /// Unknown, forward-compatible fields, preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl SessionsResultParams {
    /// A successful answer.
    pub fn answered(
        query: &SessionsQueryParams,
        sessions: Vec<PluginSession>,
        truncated: bool,
    ) -> Self {
        Self {
            request_id: query.request_id.clone(),
            plugin: query.plugin.clone(),
            sessions: Some(sessions),
            truncated,
            error: None,
            extra: Map::new(),
        }
    }

    /// A refusal or failure with `code` and a message for a person.
    pub fn refused(request_id: &str, plugin: &str, code: &str, message: impl Into<String>) -> Self {
        Self {
            request_id: request_id.to_string(),
            plugin: plugin.to_string(),
            sessions: None,
            truncated: false,
            error: Some(SessionsQueryError {
                code: code.to_string(),
                message: message.into(),
                extra: Map::new(),
            }),
            extra: Map::new(),
        }
    }
}

/// Whether `status` can be a session status word: 1 to 32 ASCII lowercase
/// letters, digits, `_` or `-`. A query naming anything else is refused as
/// [`SESSIONS_ERROR_INVALID`] before any store is read.
pub fn is_status_word(status: &str) -> bool {
    !status.is_empty()
        && status.len() <= 32
        && status
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

// ---------------------------------------------------------------------------
// Protocol 1.5 — a plugin's intent request (`specs/Intents.md` § Capabilities,
// "Using", D5).
// ---------------------------------------------------------------------------

/// The Host→Core request method a plugin's `ctx.intents.run(url)` becomes
/// (protocol 1.5, `specs/Intents.md` § Capabilities, D5).
pub const INTENT_RUN_METHOD: &str = "intent/run";
/// The Core→Host reply to an [`INTENT_RUN_METHOD`] request (protocol 1.5).
pub const INTENT_RESULT_METHOD: &str = "intent/result";

/// [`IntentRunError::code`]: the Extension holds no grant covering the
/// intent, or the form is not offered to Extensions, or the request came from
/// a shared-tier execution (which holds no tenant's grants).
pub const INTENT_ERROR_NOT_GRANTED: &str = "not-granted";
/// [`IntentRunError::code`]: not a known intent form, or malformed.
pub const INTENT_ERROR_INVALID: &str = "invalid";
/// [`IntentRunError::code`]: the target surface or session is not there, or
/// the core does not answer intents (a core of an older minor drops the
/// method, and the host answers this itself).
pub const INTENT_ERROR_UNAVAILABLE: &str = "unavailable";
/// [`IntentRunError::code`]: the target refused it (for example a pinned
/// session's account switch).
pub const INTENT_ERROR_REFUSED: &str = "refused";

/// The longest intent URL a plugin may send, in bytes
/// (`specs/Intents.md` § A status row widget's `intent` action).
pub const INTENT_URL_MAX_BYTES: usize = 2048;

/// `intent/run` — Host→Core (protocol 1.5): a plugin asks the intents layer
/// to run `url`, with its Extension as the origin. The envelope's routing tag
/// names the tenant (`scope: "tenant"`, `tenant`); a shared-tier envelope is
/// refused. The core resolves the Extension from its installed record,
/// checks the grant for the URL's form and answers with one
/// [`IntentResultParams`] echoing `requestId`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IntentRunParams {
    /// Chosen by the host, unique among its pending requests; echoed back.
    pub request_id: String,
    /// The plugin asking (its manifest `id`).
    pub plugin: String,
    /// The `agent-harbor://` URL, at most [`INTENT_URL_MAX_BYTES`].
    pub url: String,
    /// The viewer the plugin acts for, when it acts for one it was told of in
    /// `contribution/open`: a `sessions: "viewed"` grant covers only the
    /// session that viewer shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewer: Option<String>,
    /// Unknown, forward-compatible fields, preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Why an `intent/run` was refused or failed (protocol 1.5).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct IntentRunError {
    /// One of `not-granted`, `invalid`, `unavailable`, `refused`
    /// ([`INTENT_ERROR_NOT_GRANTED`] and the others); a newer minor may add
    /// codes, which a reader treats as `refused`.
    pub code: String,
    /// A sentence for a person, naming the plugin and the reason.
    pub message: String,
    /// Unknown, forward-compatible fields, preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `intent/result` — Core→Host (protocol 1.5): the answer to one
/// [`IntentRunParams`]. `ok` is true exactly when `error` is absent.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IntentResultParams {
    /// The request's `requestId`.
    pub request_id: String,
    /// The request's `plugin`.
    pub plugin: String,
    /// Whether the intent ran.
    pub ok: bool,
    /// Why it did not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<IntentRunError>,
    /// Unknown, forward-compatible fields, preserved verbatim.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl IntentResultParams {
    /// The intent ran.
    pub fn ran(request: &IntentRunParams) -> Self {
        Self {
            request_id: request.request_id.clone(),
            plugin: request.plugin.clone(),
            ok: true,
            error: None,
            extra: Map::new(),
        }
    }

    /// A refusal or failure with `code` and a message for a person.
    pub fn refused(request_id: &str, plugin: &str, code: &str, message: impl Into<String>) -> Self {
        Self {
            request_id: request_id.to_string(),
            plugin: plugin.to_string(),
            ok: false,
            error: Some(IntentRunError {
                code: code.to_string(),
                message: message.into(),
                extra: Map::new(),
            }),
            extra: Map::new(),
        }
    }
}

impl Message {
    /// Build a Core→Host notification message from typed params.
    pub fn notification<T: Serialize>(method: &str, params: &T) -> Self {
        Message {
            id: None,
            method: method.to_string(),
            params: serde_json::to_value(params).expect("protocol params serialize"),
        }
    }
}

/// The protocol version this build of the contract implements.
pub const PROTOCOL_MAJOR: u32 = 1;
/// The highest minor of [`PROTOCOL_MAJOR`] this build understands: 8. Minor 1
/// is the `slot/upsert` method and the manifest's slot `location`
/// (`specs/Plugin-Framework.md` § Extension Points, `slot`); minor 2 is the
/// 2026-11-11 additions (§ Plugin Protocol): the optional `span` on `panels[]`
/// and `panel/web/frame`, the optional `options` in the manifest and in the
/// enablement projection, and the `plugin/options` notification
/// ([`PluginOptionsParams`]); minor 3 is the 2026-11-22 `sessions.read`
/// capability: the manifest's `capabilities.sessions` and the
/// `sessions/query` / `sessions/result` pair ([`SessionsQueryParams`],
/// [`SessionsResultParams`]); minor 4 is the 2026-11-23 per-viewer status row
/// content: `session` and `view` on [`ContributionOpenParams`] and `viewer`
/// on [`ContributionCloseParams`]; minor 5 is the 2026-11-25 intents layer
/// (`specs/Intents.md`): the `intent/run` / `intent/result` pair
/// ([`IntentRunParams`], [`IntentResultParams`]) and the `intent` kind of a
/// widget's [`SlotAction`] (`url`); minor 6 is the 2026-11-22 core providers: a
/// `service/invoke` whose provider is the core (`core:github`, the server's
/// own `forge.provider@1.1` for GitHub) travels Host→Core tagged with the
/// consumer's tenant and carries the calling `plugin` and the `provider`, and
/// the core answers with one `service/result` that echoes the `plugin` and
/// names a failure's `code` ([`crate::services::ServiceInvokeParams`],
/// [`crate::services::ServiceResultParams`]); minor 7 is the
/// `repositories.read` capability (RSF-M3, `specs/Repository-State-Fetcher.md`
/// § "Promotion monitor"): the manifest's `capabilities.repositories` and the
/// `repositories/query` / `repositories/result` pair
/// ([`crate::repositories::RepositoriesQueryParams`],
/// [`crate::repositories::RepositoriesResultParams`]); minor 8 is its
/// extension (RSF-M4, § "Promotion monitor, part two"): the query's optional
/// `branchPrefix`, the `repositories/compare` / `repositories/compare-result`
/// pair ([`crate::repositories::RepositoriesCompareParams`],
/// [`crate::repositories::RepositoriesCompareResultParams`]) and the
/// `repositories/changed` notification
/// ([`crate::repositories::RepositoriesChangedParams`]).
pub const PROTOCOL_MINOR: u32 = 8;

/// Parse a `major[.minor]` protocol string into `(major, minor)`.
fn parse_version(v: &str) -> Option<(u32, u32)> {
    let mut it = v.split('.');
    let major = it.next()?.trim().parse::<u32>().ok()?;
    let minor = match it.next() {
        Some(m) => m.trim().parse::<u32>().ok()?,
        None => 0,
    };
    Some((major, minor))
}

/// Outcome of negotiating a protocol version with a peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Negotiation {
    /// Agreed on this `major.minor` (the highest common minor of a shared major).
    Agreed { major: u32, minor: u32 },
    /// The peer's major version is incompatible with ours.
    Incompatible { peer_major: u32, host_major: u32 },
}

impl Negotiation {
    /// Render the agreed version as a `major.minor` string.
    pub fn as_version_string(&self) -> Option<String> {
        match self {
            Negotiation::Agreed { major, minor } => Some(format!("{}.{}", major, minor)),
            Negotiation::Incompatible { .. } => None,
        }
    }
}

/// Negotiate a protocol version against a peer's advertised version.
///
/// Same-major is required (breaking changes bump the major); the agreed minor is
/// the lower of the two, so a newer-minor peer transparently negotiates **down**
/// to the older host's minor. Unknown fields the peer sent alongside are handled
/// separately by [`HelloParams::extra`] — they are preserved, never rejected.
pub fn negotiate(peer: &str) -> Negotiation {
    match parse_version(peer) {
        // Agree on the lower of the peer's and the host's minor.
        Some((major, minor)) if major == PROTOCOL_MAJOR => Negotiation::Agreed {
            major,
            minor: minor.min(PROTOCOL_MINOR),
        },
        Some((major, _)) => Negotiation::Incompatible {
            peer_major: major,
            host_major: PROTOCOL_MAJOR,
        },
        None => Negotiation::Incompatible {
            peer_major: 0,
            host_major: PROTOCOL_MAJOR,
        },
    }
}
