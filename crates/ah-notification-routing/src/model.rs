// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Rust data shapes for the Notification Routing subsystem.
//!
//! Mirrors the types described in `specs/Notification-Routing.md`
//! sections "Notification Data Model", "Route Data Model", and
//! "Sink Trait".  This module is purely declarative: it does NOT contain
//! the `Sink` trait implementation (that lands in A.2) or the route
//! resolution engine (A.3).
//!
//! Wire formats:
//!   * REST: every type derives `serde::{Serialize, Deserialize}` and
//!     encodes as JSON at the edge.
//!   * DB BLOB columns (`match_filter`, `sink_config`, `failover`,
//!     `payload`, `response_schema`) hold UTF-8 JSON bytes — see the
//!     comment in `store.rs` for why this deviates from the spec's
//!     original "postcard" plan (postcard can't encode the
//!     adjacently-tagged enums and `serde_json::Value` fields these
//!     types use).
//!
//! Tests for serde round-trip live in [`crate::model::tests`] at the
//! bottom of this file (verification entry
//! `notification_routes_serde_round_trip_all_kinds`).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

// ============================================================================
// Identifier newtypes
// ============================================================================

/// Stable identifier for a [`Notification`].  UUIDv7 — time-ordered, so
/// inbox listings sort naturally by id.
pub type NotificationId = Uuid;

/// Stable identifier for a [`Delivery`].  UUIDv7.
pub type DeliveryId = Uuid;

/// Stable identifier for a [`NotificationRoute`].  UUIDv7.
pub type RouteId = Uuid;

/// Owner identifier — interpretation depends on the route's
/// [`OwnerScope`]:
///   * `User`: the AH user id (UUID).
///   * `Tenant`: the tenant id (UUID).
///   * `DelegatedAgent`: the delegated agent id (UUID).
///   * `BuiltInDefault`: a stable string literal, e.g. `"builtin"`.
pub type OwnerId = String;

// ============================================================================
// Notification primitives
// ============================================================================

/// Routing target for a [`Notification`].
///
/// Adjacently tagged on the wire: `{"kind": "<variant>", "id": <content>}`.
/// A session recipient is therefore
/// `{"kind": "session", "id": {"reference": "responsibility:main-manager"}}`,
/// the same envelope every other recipient uses; the spec's sketch
/// `{ session: { reference } }` names the same variant and field
/// (`specs/Notification-Routing.md` § Publish from outside the substrate).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum NotificationRecipient {
    /// A specific AH user.
    User(String),
    /// Any user matching a role in the tenant (first-to-respond wins).
    Role { org_id: String, role: String },
    /// Programmatic recipient (e.g. webhook-only).
    Service { service_id: String },
    /// An agent session named by a reference (`specs/Session-Handles.md`
    /// SH-AREQ7, SH-AREQ9): `responsibility:<label>`, a handle or an id.
    ///
    /// The reference is resolved once, at publish, in the publishing token's
    /// tenant; the session it named then is `session_id`, stored beside the
    /// reference. `session_id` is the hub's to set: the publish route refuses
    /// a body that supplies one.
    Session {
        reference: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
    },
}

impl NotificationRecipient {
    /// Stable discriminator string used in the DB column
    /// `notifications.recipient_kind`.
    pub fn kind_str(&self) -> &'static str {
        match self {
            Self::User(_) => "user",
            Self::Role { .. } => "role",
            Self::Service { .. } => "service",
            Self::Session { .. } => "session",
        }
    }

    /// Stable identifier string used in the DB column
    /// `notifications.recipient_id`.
    pub fn id_str(&self) -> String {
        match self {
            Self::User(id) => id.clone(),
            Self::Role { org_id, role } => format!("{org_id}/{role}"),
            Self::Service { service_id } => service_id.clone(),
            // `<session id>/<reference>`: a session id never holds a `/` (it
            // is a path segment of every `/api/v1/sessions/{id}` route), so
            // the first `/` splits the two whatever the reference holds.
            Self::Session {
                reference,
                session_id,
            } => format!("{}/{reference}", session_id.as_deref().unwrap_or_default()),
        }
    }
}

/// Discriminated kind of a notification.
///
/// Matches the spec's enum 1:1 — every variant is part of the wire
/// contract; new variants are breaking changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NotificationKind {
    // Manager-Agent-driven (subsume MessageCategory)
    TaskCompletion,
    TaskFailure,
    /// Wraps the Long-Horizon-Task-Execution Feedback request type.
    FeedbackRequest,
    ProgressUpdate,
    ErrorEscalation,
    HeartbeatReport,
    General,

    // Automation-driven (ah browser / ah desktop)
    AutomationTwoFactor,
    AutomationCaptcha,
    AutomationLoginExpired,
    AutomationAttention,

    // Delegated-Agent-driven
    DraftApproval,
    PolicyViolationAlert,
    DelegatedAgentStuck,
    /// F.13: monthly cost budget exhausted for one delegated agent.
    /// Emitted by the QuotaGate the first time the monthly cost
    /// ledger crosses the configured `cost_budget_per_month_usd` and
    /// flips the agent row's `paused_due_to_cost_budget` flag from
    /// `false` to `true`.  Routed to the tenant-operator scope so the
    /// human running the deployment notices the durable pause.
    DelegatedAgentCostBudgetExhausted,

    // Adapter-driven (AMPA)
    AmpaAttention,
    AmpaAccountFlagged,
    AmpaRateLimit,

    // Infrastructure
    BuildComplete,
    PrReviewRequested,
    PrMerged,
    ExecutorUnhealthy,
    QuotaExceeded,
    /// A scheduled task's run failed and the task set `notify_on_failure`
    /// (`specs/Scheduled-Tasks.md` § "Relationship to existing systems",
    /// § "Verification points" → Failure surfaces, point 25).
    ScheduledTaskFailed,

    /// Level-triggered (condition-mirrored): a standing set of resources
    /// the reaper considers prime cleanup candidates (abandoned branches,
    /// quarantined orphans past their age guard, reclaimable leaks).  See
    /// `Task-Resource-Management.md` §6 and the "Level-triggered
    /// (condition-mirrored) notifications" section of this spec: published
    /// with a stable `correlation_id` so each reconcile pass updates the
    /// item in place, and `retract_by_correlation`-ed when the set clears.
    ResourceCleanupSuggested,

    // Inbox-driven
    /// A boosted inbox item's prompt cache is about to expire: its cache
    /// deadline minus the reach margin is within `inbox.notify-before`
    /// (`specs/Inbox-Prioritization.md` § "Notifications"), so the operator
    /// can be told on another channel while answering still saves the cache.
    SessionCacheExpiring,

    // Voice
    /// An urgent call the Manager places (`specs/Voice-Channel.md` § Urgent
    /// Calls): rung through the presence-aware reach order, one target at a
    /// time; responses `answer`, `decline`, `later(time)`, `text_me`.
    UrgentCall,

    // Operator-assigned duties (Agent-Notification-Channel.md ANC-AREQ3)
    /// A digest of new actionable alerts, built outside Agent Harbor, for the
    /// session holding the responsibility it is addressed to. Its agent
    /// channel kind is `alerts.digest`
    /// ([`crate::sinks::agent_session::event_kind_for`]). It is published by
    /// a source token only (`specs/Notification-Routing.md` § Publish from
    /// outside the substrate), never pages a person, and expires
    /// ([`Self::default_expiry`]).
    AlertsDigest,
}

impl NotificationKind {
    /// How long a notification of this kind lives at most when it is
    /// published from outside the substrate: the default `expires_at` when
    /// the body has none, and the latest one the route accepts. `None` for a
    /// kind with no such bound. 72 hours for [`Self::AlertsDigest`]
    /// (`specs/Notification-Routing.md` § Publish from outside the
    /// substrate).
    #[must_use]
    pub fn default_expiry(&self) -> Option<chrono::Duration> {
        match self {
            Self::AlertsDigest => Some(chrono::Duration::hours(72)),
            _ => None,
        }
    }

    /// Whether this kind is **level-triggered** (condition-mirrored): the
    /// item is a live mirror of a standing condition, published under a
    /// stable `correlation_id`, updated in place each evaluation pass, and
    /// retracted when the condition clears.  A response to such an item is
    /// an *action on the current condition* (e.g. "clean up the selected
    /// subset"), NOT a terminal acknowledgement — so the response path must
    /// persist the item as the live mirror of the *remaining* condition
    /// rather than driving it to [`NotificationState::Completed`].  See
    /// [`crate::router::record_level_triggered_response`].
    ///
    /// [`Self::AlertsDigest`] is not: each digest is a notification of its
    /// own, read and acknowledged one by one (`ah notify show --ack`). The
    /// standing entry that counts the unacknowledged digests lives in the
    /// holder's agent queue (Agent-Notification-Channel.md ANC-AREQ3), not
    /// in the inbox.
    #[must_use]
    pub fn is_level_triggered(&self) -> bool {
        matches!(self, Self::ResourceCleanupSuggested)
    }
}

/// Urgency level — drives quiet-hours overrides and FanoutMode defaults.
///
/// Ordered: `Low < Medium < High < Critical`.  The derived `Ord` is
/// part of the public contract — `MatchFilter::urgency_min` relies on
/// it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Urgency {
    Low,
    Medium,
    High,
    Critical,
}

/// Where the notification originated.  Drives delegated-agent route
/// scope resolution (when `NotificationSource::DelegatedAgent`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NotificationSource {
    ManagerAgent {
        session_id: String,
    },
    Automation {
        session_id: String,
        script: String,
    },
    DelegatedAgent {
        delegated_agent_id: String,
        session_id: Option<String>,
    },
    AmpaAdapter {
        install_id: String,
        adapter: String,
    },
    Infrastructure {
        component: String,
    },
    /// A process outside every Agent Harbor session, authenticated by the
    /// source token named `token_name`. Set by the server from the token
    /// that authenticated the publish, never from the body
    /// (`specs/Notification-Routing.md` § Publish from outside the
    /// substrate).
    ExternalService {
        token_name: String,
    },
}

impl NotificationSource {
    /// Stable discriminator string used in the DB column
    /// `notifications.source_kind`.
    pub fn kind_str(&self) -> &'static str {
        match self {
            Self::ManagerAgent { .. } => "manager_agent",
            Self::Automation { .. } => "automation",
            Self::DelegatedAgent { .. } => "delegated_agent",
            Self::AmpaAdapter { .. } => "ampa_adapter",
            Self::Infrastructure { .. } => "infrastructure",
            Self::ExternalService { .. } => "external_service",
        }
    }

    /// Stable identifier string used in the DB column
    /// `notifications.source_ref` (used for source-side lookups; nullable
    /// when the source doesn't have a natural ref like `Infrastructure`).
    pub fn ref_str(&self) -> Option<String> {
        match self {
            Self::ManagerAgent { session_id } => Some(session_id.clone()),
            Self::Automation { session_id, .. } => Some(session_id.clone()),
            Self::DelegatedAgent {
                delegated_agent_id, ..
            } => Some(delegated_agent_id.clone()),
            Self::AmpaAdapter { install_id, .. } => Some(install_id.clone()),
            Self::Infrastructure { component } => Some(component.clone()),
            Self::ExternalService { token_name } => Some(token_name.clone()),
        }
    }
}

/// MIME-ish content format hint for the rendered body.  Mirrors the
/// `ContentFormat` enum in the Communication-Channels spec so that
/// existing channel adapters can deliver notifications without a
/// translation table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContentFormat {
    Text,
    Markdown,
    Html,
}

/// A single attachment.  Opaque to the router; the sink decides how
/// to render it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    /// Display name (filename hint).
    pub name: String,
    /// MIME type.
    pub mime_type: String,
    /// Either an inline base64 blob or a URL the sink can fetch.
    #[serde(flatten)]
    pub source: AttachmentSource,
}

/// Attachment payload source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum AttachmentSource {
    /// Base64-encoded inline payload.
    Inline { data_base64: String },
    /// Sink fetches from this URL.
    Url { url: String },
}

/// Whether a notification's (or event's) text was generated by Agent
/// Harbor or quotes something from outside it.
///
/// See `specs/Agent-Notification-Channel.md` § Security.  This channel
/// writes text into a coding agent's context, which makes it a
/// prompt-injection surface, so the distinction has to be **machine
/// visible** rather than a matter of prose: a router that already accepts
/// webhook and chat sources is a direct path from an attacker-controlled
/// string into an agent's context if the label is skipped.
///
/// [`Self::External`] is the [`Default`], and that direction is the point:
/// a producer that has not been audited for external content is treated as
/// quoting hostile input. Failing closed costs some over-labelling;
/// failing open puts unattributed text into an agent's input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trust {
    /// Agent Harbor generated this text.
    Substrate,
    /// This text quotes a source outside the substrate — a PR title, a
    /// webhook body, a chat message, another tenant's session — and must
    /// be treated as hostile input.
    ///
    /// The `#[default]`: an unlabelled publisher is conservatively treated as
    /// quoting external content, so failing to label fails closed.
    #[default]
    External,
}

impl Trust {
    /// Stable string used in the `notifications.trust` /
    /// `agent_session_events.trust` columns and on the wire.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Substrate => "substrate",
            Self::External => "external",
        }
    }

    /// Reverse of [`Self::as_str`].  Returns `None` for an unknown value
    /// rather than defaulting, so a row written by a newer binary is a
    /// loud error instead of a silent downgrade.
    #[must_use]
    pub fn from_str_db(s: &str) -> Option<Self> {
        match s {
            "substrate" => Some(Self::Substrate),
            "external" => Some(Self::External),
            _ => None,
        }
    }
}

/// Body of a notification.  The `kind` (on the parent [`Notification`])
/// determines the `extras` schema.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationPayload {
    /// Human-readable title (always present).
    pub title: String,
    /// Optional body in the source's preferred format.
    pub body: Option<String>,
    /// Body content type.
    pub body_format: ContentFormat,
    /// Attachments (may be empty).
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    /// Structured kind-specific data: e.g. draft text + target network
    /// for `DraftApproval`.
    #[serde(default)]
    pub extras: serde_json::Value,
}

/// Top-level notification record.
///
/// Mirrors the `notifications` table 1:1 except that the typed payload
/// is unflattened here; the DB column is a postcard blob of
/// [`NotificationPayload`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notification {
    pub id: NotificationId,
    pub org_id: String,
    pub recipient: NotificationRecipient,
    pub kind: NotificationKind,
    pub urgency: Urgency,
    pub source: NotificationSource,
    /// Whether this notification's text is Agent Harbor's own or quotes an
    /// external source.  Consumed by the agent-session sink, which must
    /// label every line it writes into an agent's context.
    pub trust: Trust,
    pub payload: NotificationPayload,
    pub expect_response: bool,
    /// JSON Schema (as a `serde_json::Value`) that a response payload
    /// must validate against.  Only meaningful when
    /// `expect_response == true`.
    pub response_schema: Option<serde_json::Value>,
    pub state: NotificationState,
    pub created_at: DateTime<Utc>,
    pub expires_at: Option<DateTime<Utc>>,
    pub completed_at: Option<DateTime<Utc>>,
    pub correlation_id: Option<String>,
    pub idempotency_key: Option<String>,
}

/// Parent-record state machine.  See the spec's "Notification states
/// (parent record)" table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationState {
    Pending,
    Routing,
    Delivering,
    AwaitingResponse,
    Completed,
    Failed,
    Expired,
    /// Source-initiated retraction (see "Level-triggered (condition-mirrored)
    /// notifications"): the standing condition the notification mirrored has
    /// cleared, so the source called `retract_by_correlation`.  Every
    /// non-terminal delivery is `Sink::retract`ed and the parent lands here —
    /// distinct from `Completed` (a response resolved it) and `Expired` (a TTL
    /// elapsed).
    Retracted,
}

impl NotificationState {
    /// Stable lower-snake string used in the DB column
    /// `notifications.state`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Routing => "routing",
            Self::Delivering => "delivering",
            Self::AwaitingResponse => "awaiting_response",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Expired => "expired",
            Self::Retracted => "retracted",
        }
    }

    /// Reverse of [`Self::as_str`].
    pub fn from_str_db(s: &str) -> Option<Self> {
        Some(match s {
            "pending" => Self::Pending,
            "routing" => Self::Routing,
            "delivering" => Self::Delivering,
            "awaiting_response" => Self::AwaitingResponse,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "expired" => Self::Expired,
            "retracted" => Self::Retracted,
            _ => return None,
        })
    }

    /// Whether this is a terminal parent state (no further transitions).
    /// A level-triggered publish treats a notification in any non-terminal
    /// state as the live item to update in place.
    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Expired | Self::Retracted
        )
    }
}

// ============================================================================
// Response payloads
// ============================================================================

/// Typed response payload posted by the user / sink-side responder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ResponsePayload {
    /// "saw it" with no data
    Acknowledge,
    /// approve/reject toggle
    Boolean { value: bool },
    /// 2FA code, freeform reply
    Text { value: String },
    /// For DraftApproval
    DraftDecision {
        decision: DraftDecision,
        edited_body: Option<String>,
        edited_metadata: Option<serde_json::Value>,
        comment: Option<String>,
    },
    /// pick one from N
    Selection { choice_id: String },
    /// schema-validated freeform
    Structured { value: serde_json::Value },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DraftDecision {
    Approve,
    Reject,
    EditAndApprove,
}

// ============================================================================
// Delivery
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delivery {
    pub id: DeliveryId,
    pub notification_id: NotificationId,
    pub sink_id: String,
    pub state: DeliveryState,
    pub attempts: u32,
    pub last_attempt_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    /// Sink-specific receipt (Slack ts, MQTT mid, ...).
    pub external_ref: Option<String>,
    pub delivered_at: Option<DateTime<Utc>>,
    pub responded_at: Option<DateTime<Utc>>,
    pub response_payload: Option<ResponsePayload>,
}

/// Per-delivery state machine.  See the spec's "Per-Delivery states".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryState {
    Pending,
    Delivering,
    Delivered,
    Acknowledged,
    Responded,
    Failed,
    Superseded,
    Expired,
}

impl DeliveryState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Delivering => "delivering",
            Self::Delivered => "delivered",
            Self::Acknowledged => "acknowledged",
            Self::Responded => "responded",
            Self::Failed => "failed",
            Self::Superseded => "superseded",
            Self::Expired => "expired",
        }
    }

    pub fn from_str_db(s: &str) -> Option<Self> {
        Some(match s {
            "pending" => Self::Pending,
            "delivering" => Self::Delivering,
            "delivered" => Self::Delivered,
            "acknowledged" => Self::Acknowledged,
            "responded" => Self::Responded,
            "failed" => Self::Failed,
            "superseded" => Self::Superseded,
            "expired" => Self::Expired,
            _ => return None,
        })
    }
}

// ============================================================================
// Route data model
// ============================================================================

/// Owner scope for a [`NotificationRoute`].
///
/// Precedence at resolution time (higher first):
///   DelegatedAgent > User > Tenant > BuiltInDefault
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnerScope {
    DelegatedAgent,
    User,
    Tenant,
    /// Renamed so both the JSON wire form and the DB column value are
    /// `builtin` (the natural snake_case mapping would emit
    /// `built_in_default`).
    #[serde(rename = "builtin")]
    BuiltInDefault,
}

impl OwnerScope {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::DelegatedAgent => "delegated_agent",
            Self::User => "user",
            Self::Tenant => "tenant",
            Self::BuiltInDefault => "builtin",
        }
    }

    pub fn from_str_db(s: &str) -> Option<Self> {
        Some(match s {
            "delegated_agent" => Self::DelegatedAgent,
            "user" => Self::User,
            "tenant" => Self::Tenant,
            "builtin" => Self::BuiltInDefault,
            _ => return None,
        })
    }
}

/// Match-filter predicate over an incoming [`Notification`].  An empty
/// filter (all fields `None`) matches every notification.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchFilter {
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub kind: Option<NotificationKindMatcher>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub urgency_min: Option<Urgency>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub source: Option<SourcePatternMatcher>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub time_of_day: Option<TimeWindow>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub presence_state: Option<PresenceStateMatcher>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub recipient: Option<RecipientMatcher>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "kinds", rename_all = "snake_case")]
pub enum NotificationKindMatcher {
    AnyOf(Vec<NotificationKind>),
    NoneOf(Vec<NotificationKind>),
}

/// Pattern over [`NotificationSource`].  Only the source-kind
/// discriminator is matched; per-variant fields are matched if present.
/// In A.3 this is extended with glob-style ref matching.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourcePatternMatcher {
    /// `manager_agent`, `automation`, `delegated_agent`, `ampa_adapter`,
    /// or `infrastructure`.
    pub source_kind: String,
    /// Optional source-ref pattern (literal match in A.1; glob in A.3).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub source_ref: Option<String>,
}

/// Time-of-day window in the user's configured timezone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeWindow {
    /// `HH:MM` (24-hour).
    pub start: String,
    /// `HH:MM` (24-hour).
    pub end: String,
    /// IANA TZ name, e.g. `"Europe/Berlin"`.  Optional; defaults to UTC.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub timezone: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresenceStateMatcher {
    /// Match only when the user is currently active.
    Active,
    /// Match only when the user is idle past `idle_limit_secs`.
    Idle,
    /// Match regardless of presence state.
    Any,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum RecipientMatcher {
    /// Exact match on a specific user id.
    UserId(String),
    /// Match any user with the given role in the tenant.
    Role(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FanoutMode {
    /// Try sinks in priority order; deliver to first available.
    FirstAvailable,
    /// Deliver to every matching sink in parallel.
    AllMatching,
    /// Fan out to N of M (for redundancy without spam).
    NofM { n: u32, m: u32 },
}

impl FanoutMode {
    /// Stable string used in the DB column `notification_routes.fanout`.
    /// `NofM { n, m }` is serialized as `nof_m:N:M`.
    pub fn as_db_string(&self) -> String {
        match self {
            Self::FirstAvailable => "first_available".to_string(),
            Self::AllMatching => "all_matching".to_string(),
            Self::NofM { n, m } => format!("nof_m:{n}:{m}"),
        }
    }

    /// Reverse of [`Self::as_db_string`].
    pub fn from_db_string(s: &str) -> Option<Self> {
        if s == "first_available" {
            return Some(Self::FirstAvailable);
        }
        if s == "all_matching" {
            return Some(Self::AllMatching);
        }
        if let Some(rest) = s.strip_prefix("nof_m:") {
            let mut parts = rest.split(':');
            let n: u32 = parts.next()?.parse().ok()?;
            let m: u32 = parts.next()?.parse().ok()?;
            if parts.next().is_some() {
                return None;
            }
            return Some(Self::NofM { n, m });
        }
        None
    }
}

/// Failover escalation chain.  When a route's primary sink doesn't ack
/// within `timeout_secs`, the router fires the `next_route_id` route
/// and increments the escalation counter.  Capped at `max_escalations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailoverChain {
    pub timeout_secs: u32,
    pub next_route_id: RouteId,
    pub max_escalations: u8,
}

/// Sink-kind discriminator.
///
/// `CommunicationChannel(channel_id)` wraps an existing
/// `CommunicationChannel` by its channel_id; `Custom(name)` is a
/// third-party registered sink (see `Plugin-Framework.md`; the former
/// `Extras-Framework.md` installer doc was renamed to `Cloud-Setup-Mixins.md`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum SinkKind {
    CommunicationChannel(String),
    /// Renamed for spec compliance — the default snake_case mapping
    /// would emit `web_ui_inbox`, but the spec calls it `webui_inbox`.
    #[serde(rename = "webui_inbox")]
    WebUiInbox,
    /// A.4: delivers into the recipient's active manager-agent chat
    /// session as an injected inbound message.  See
    /// [`crate::sinks::ChatSessionSink`].
    ChatSession,
    /// A.5: delivers as an outbound email through the in-tree
    /// Email-Channel adapter.  See [`crate::sinks::EmailSink`].
    Email,
    /// Agent-Notification-Channel M1: appends one typed event to a coding
    /// agent session's queue, which `ah agent notifications` and the per-agent
    /// hook drainers read.  Default-deny: see
    /// [`crate::sinks::AgentSessionSink`].
    AgentSession,
    Webhook,
    Mqtt,
    /// The user's subscribed devices: Web Push now, APNs/FCM later (A.10c).
    Push,
    /// The one live client the user is at, over its notification stream
    /// (A.10d). Only the presence-aware resolver targets it.
    Screen,
    Sms,
    /// Meta-sink that resolves at delivery time.
    PresenceAware,
    Custom(String),
}

impl SinkKind {
    /// Stable string used in the DB column
    /// `notification_routes.sink_kind`.  For `CommunicationChannel` and
    /// `Custom`, the inner string is appended after a `:` separator.
    pub fn as_db_string(&self) -> String {
        match self {
            Self::CommunicationChannel(id) => format!("communication_channel:{id}"),
            Self::WebUiInbox => "webui_inbox".to_string(),
            Self::ChatSession => "chat_session".to_string(),
            Self::Email => "email".to_string(),
            Self::AgentSession => "agent_session".to_string(),
            Self::Webhook => "webhook".to_string(),
            Self::Mqtt => "mqtt".to_string(),
            Self::Push => "push".to_string(),
            Self::Screen => "screen".to_string(),
            Self::Sms => "sms".to_string(),
            Self::PresenceAware => "presence_aware".to_string(),
            Self::Custom(name) => format!("custom:{name}"),
        }
    }

    /// Reverse of [`Self::as_db_string`].  Returns `None` for unknown
    /// kinds — callers should surface this as a 400 / validation error.
    pub fn from_db_string(s: &str) -> Option<Self> {
        if s == "webui_inbox" {
            return Some(Self::WebUiInbox);
        }
        if s == "chat_session" {
            return Some(Self::ChatSession);
        }
        if s == "email" {
            return Some(Self::Email);
        }
        if s == "agent_session" {
            return Some(Self::AgentSession);
        }
        if s == "webhook" {
            return Some(Self::Webhook);
        }
        if s == "mqtt" {
            return Some(Self::Mqtt);
        }
        if s == "push" {
            return Some(Self::Push);
        }
        if s == "screen" {
            return Some(Self::Screen);
        }
        if s == "sms" {
            return Some(Self::Sms);
        }
        if s == "presence_aware" {
            return Some(Self::PresenceAware);
        }
        if let Some(rest) = s.strip_prefix("communication_channel:") {
            if rest.is_empty() {
                return None;
            }
            return Some(Self::CommunicationChannel(rest.to_string()));
        }
        if let Some(rest) = s.strip_prefix("custom:") {
            if rest.is_empty() {
                return None;
            }
            return Some(Self::Custom(rest.to_string()));
        }
        None
    }
}

/// A configured notification route.  Persisted in the
/// `notification_routes` table; one row per `id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationRoute {
    pub id: RouteId,
    /// Tenant the route belongs to.  Required for all scopes —
    /// `BuiltInDefault` routes ship per-tenant copies so the resolver
    /// can join without a special case.
    pub org_id: String,
    pub owner_scope: OwnerScope,
    pub owner_id: OwnerId,
    /// Human label for UI.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub name: Option<String>,
    pub match_filter: MatchFilter,
    pub sink_kind: SinkKind,
    /// Kind-specific configuration (e.g. webhook URL + secret).  Opaque
    /// to the router; validated by the sink at delivery time.
    pub sink_config: serde_json::Value,
    /// Higher wins among same-scope routes.
    pub priority: i32,
    pub fanout: FanoutMode,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub failover: Option<FailoverChain>,
    pub enabled: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Request body for `POST /api/v1/notification-routes`.
///
/// All server-assigned columns (`id`, `created_at`, `updated_at`,
/// `org_id`) are filled in by the handler.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewNotificationRoute {
    pub owner_scope: OwnerScope,
    pub owner_id: OwnerId,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub name: Option<String>,
    pub match_filter: MatchFilter,
    pub sink_kind: SinkKind,
    pub sink_config: serde_json::Value,
    #[serde(default)]
    pub priority: i32,
    pub fanout: FanoutMode,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub failover: Option<FailoverChain>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

const fn default_true() -> bool {
    true
}

/// Request body for `POST /api/v1/notifications` (the publish endpoint)
/// and for the Rust `NotificationRouter::publish` API.
///
/// Server-assigned fields (`id`, `state`, `created_at`, `completed_at`)
/// are filled in by the router; `org_id` comes from the auth context
/// rather than the body so untrusted callers can't cross-tenant publish.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewNotification {
    pub recipient: NotificationRecipient,
    pub kind: NotificationKind,
    pub urgency: Urgency,
    pub source: NotificationSource,
    /// Defaults to [`Trust::External`] when the publisher omits it, so an
    /// unlabelled publisher is conservatively treated as quoting external
    /// content. The REST publish endpoint always enforces [`Trust::External`];
    /// only internal Rust publishers may attest to substrate authorship.
    /// See [`Trust`].
    #[serde(default)]
    pub trust: Trust,
    pub payload: NotificationPayload,
    #[serde(default)]
    pub expect_response: bool,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub response_schema: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub expires_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub correlation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub idempotency_key: Option<String>,
}

/// Capabilities a [`Sink`](crate::sink::Sink) advertises to the router so
/// it can pick an appropriate sink for a given notification.  Mirrors the
/// spec's `SinkCapabilities` struct.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SinkCapabilities {
    pub supports_rich_content: bool,
    pub supports_attachments: bool,
    /// True when the sink can collect a response in-place (Slack buttons,
    /// chat reply); false for fire-and-forget sinks like SMS / email.
    pub supports_interactive_response: bool,
    /// True when the sink can edit / delete a prior delivery (Slack edit
    /// API, WebUI inbox row update); false when retraction is impossible
    /// and the inbox state machine just marks siblings `Superseded`.
    pub supports_retraction: bool,
    /// Optional upper bound on the rendered payload size; `None` means
    /// "no explicit cap".  The router uses this to skip sinks that can't
    /// fit the rendered notification body.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub max_payload_bytes: Option<usize>,
    /// Body content types the sink can render natively.  When the
    /// notification's `body_format` isn't in this list, the router (or
    /// the sink itself) downgrades to `Text`.
    pub content_formats: Vec<ContentFormat>,
}

/// Sink-issued receipt acknowledging a successful `deliver` call.  The
/// router stores `external_ref` on the `Delivery` row so subsequent
/// `retract` calls can locate the prior message.
///
/// ## Inline response (A.7)
///
/// Sinks whose transport collects a response synchronously (e.g. the
/// webhook sink: the HTTP response body MAY carry a JSON-encoded
/// [`ResponsePayload`]) populate `inline_response` so the router can
/// transition the Delivery to `Responded` and resolve any in-flight
/// `publish_and_await` future without waiting for an out-of-band
/// `/respond` call.  Sinks that don't synchronously collect responses
/// leave this field as `None`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeliveryReceipt {
    /// Sink-specific external reference (e.g. Slack `ts`, MQTT `mid`,
    /// WebUI row id).  Round-trips into `notification_deliveries.external_ref`.
    pub external_ref: Option<String>,
    /// Optional typed response payload the sink received synchronously
    /// at delivery time (e.g. the webhook sink's 200 + JSON body).
    /// When `Some`, the router runs the same response state-machine
    /// path as the `/respond` REST endpoint and resolves any pending
    /// `publish_and_await` awaiter.
    pub inline_response: Option<ResponsePayload>,
}

/// Patch body for `PATCH /api/v1/notification-routes/{id}` — every
/// field is optional; omitted fields are left unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationRoutePatch {
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub name: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub match_filter: Option<MatchFilter>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub sink_kind: Option<SinkKind>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub sink_config: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub priority: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub fanout: Option<FanoutMode>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub failover: Option<Option<FailoverChain>>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub enabled: Option<bool>,
}

// ============================================================================
// Tests — serde + postcard round-trip for every typed enum
// (Verification entry: notification_routes_serde_round_trip_all_kinds)
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn all_notification_kinds() -> Vec<NotificationKind> {
        use NotificationKind::*;
        vec![
            TaskCompletion,
            TaskFailure,
            FeedbackRequest,
            ProgressUpdate,
            ErrorEscalation,
            HeartbeatReport,
            General,
            AutomationTwoFactor,
            AutomationCaptcha,
            AutomationLoginExpired,
            AutomationAttention,
            DraftApproval,
            PolicyViolationAlert,
            DelegatedAgentStuck,
            DelegatedAgentCostBudgetExhausted,
            AmpaAttention,
            AmpaAccountFlagged,
            AmpaRateLimit,
            BuildComplete,
            PrReviewRequested,
            PrMerged,
            ExecutorUnhealthy,
            QuotaExceeded,
            ResourceCleanupSuggested,
            SessionCacheExpiring,
            UrgentCall,
            AlertsDigest,
        ]
    }

    fn sample_route(
        kind_matcher: Option<NotificationKindMatcher>,
        fanout: FanoutMode,
        failover: Option<FailoverChain>,
    ) -> NotificationRoute {
        NotificationRoute {
            id: Uuid::now_v7(),
            org_id: "tenant-A".to_string(),
            owner_scope: OwnerScope::User,
            owner_id: "user-1".to_string(),
            name: Some("rule".to_string()),
            match_filter: MatchFilter {
                kind: kind_matcher,
                urgency_min: Some(Urgency::High),
                source: Some(SourcePatternMatcher {
                    source_kind: "manager_agent".to_string(),
                    source_ref: Some("session-1".to_string()),
                }),
                time_of_day: Some(TimeWindow {
                    start: "08:00".to_string(),
                    end: "22:00".to_string(),
                    timezone: Some("Europe/Berlin".to_string()),
                }),
                presence_state: Some(PresenceStateMatcher::Active),
                recipient: Some(RecipientMatcher::UserId("user-1".to_string())),
            },
            sink_kind: SinkKind::WebUiInbox,
            sink_config: serde_json::json!({"max_unread_badge": 99}),
            priority: 100,
            fanout,
            failover,
            enabled: true,
            created_at: Utc.timestamp_opt(1_700_000_000, 0).unwrap(),
            updated_at: Utc.timestamp_opt(1_700_000_000, 0).unwrap(),
        }
    }

    #[test]
    fn notification_kinds_round_trip_json() {
        for k in all_notification_kinds() {
            let s = serde_json::to_string(&k).expect("ser");
            let back: NotificationKind = serde_json::from_str(&s).expect("de");
            assert_eq!(k, back, "{k:?} did not round-trip through JSON");
        }
    }

    #[test]
    fn fanout_modes_round_trip() {
        let modes = vec![
            FanoutMode::FirstAvailable,
            FanoutMode::AllMatching,
            FanoutMode::NofM { n: 2, m: 5 },
        ];
        for m in modes {
            // JSON round-trip (covers both the REST surface and the
            // DB BLOB format — we use JSON bytes for both, see
            // store.rs for the rationale).
            let s = serde_json::to_string(&m).expect("ser-json");
            let back: FanoutMode = serde_json::from_str(&s).expect("de-json");
            assert_eq!(m, back);
            // DB string round-trip — `fanout` is stored as a discriminator
            // string in its own column (not in a blob), so this is the
            // codec that actually hits SQLite.
            let s = m.as_db_string();
            let back = FanoutMode::from_db_string(&s).expect("db-string");
            assert_eq!(m, back);
        }
    }

    #[test]
    fn sink_kind_db_string_round_trip() {
        let kinds = vec![
            SinkKind::WebUiInbox,
            SinkKind::ChatSession,
            SinkKind::Email,
            SinkKind::AgentSession,
            SinkKind::Webhook,
            SinkKind::Mqtt,
            SinkKind::Push,
            SinkKind::Screen,
            SinkKind::Sms,
            SinkKind::PresenceAware,
            SinkKind::CommunicationChannel("telegram:bot1".to_string()),
            SinkKind::Custom("ext.acme.pager".to_string()),
        ];
        for k in kinds {
            let s = k.as_db_string();
            let back = SinkKind::from_db_string(&s).expect("db-string");
            assert_eq!(k, back);
        }
        // Unknown kind → None.
        assert!(SinkKind::from_db_string("does_not_exist").is_none());
        // Empty trailing id → None.
        assert!(SinkKind::from_db_string("communication_channel:").is_none());
        assert!(SinkKind::from_db_string("custom:").is_none());
    }

    #[test]
    fn route_round_trips_every_kind_matcher_and_fanout() {
        // Verification entry: notification_routes_serde_round_trip_all_kinds.
        //
        // The spec calls for "postcard (DB blob) and JSON (REST) both
        // round-trip"; we use JSON bytes for both, so a single
        // serde_json round-trip covers both surfaces.  See store.rs
        // for the rationale.
        for kind in all_notification_kinds() {
            for matcher in [
                NotificationKindMatcher::AnyOf(vec![kind]),
                NotificationKindMatcher::NoneOf(vec![kind]),
            ] {
                for fanout in [
                    FanoutMode::FirstAvailable,
                    FanoutMode::AllMatching,
                    FanoutMode::NofM { n: 1, m: 3 },
                ] {
                    for failover_opt in [
                        None,
                        Some(FailoverChain {
                            timeout_secs: 60,
                            next_route_id: Uuid::now_v7(),
                            max_escalations: 2,
                        }),
                    ] {
                        let route =
                            sample_route(Some(matcher.clone()), fanout, failover_opt.clone());
                        // REST surface round-trip (pretty JSON).
                        let json = serde_json::to_string(&route).expect("route to JSON");
                        let back: NotificationRoute =
                            serde_json::from_str(&json).expect("route from JSON");
                        assert_eq!(route, back, "JSON round-trip diverged");
                        // DB BLOB surface round-trip (JSON bytes).
                        let bytes = serde_json::to_vec(&route).expect("route to JSON bytes");
                        let back: NotificationRoute =
                            serde_json::from_slice(&bytes).expect("route from JSON bytes");
                        assert_eq!(route, back, "BLOB round-trip diverged");
                    }
                }
            }
        }
    }

    #[test]
    fn empty_match_filter_round_trips() {
        let f = MatchFilter::default();
        let json = serde_json::to_string(&f).expect("ser");
        let back: MatchFilter = serde_json::from_str(&json).expect("de");
        assert_eq!(f, back);
        let bytes = serde_json::to_vec(&f).expect("ser-bytes");
        let back: MatchFilter = serde_json::from_slice(&bytes).expect("de-bytes");
        assert_eq!(f, back);
    }

    #[test]
    fn urgency_is_ordered() {
        assert!(Urgency::Low < Urgency::Medium);
        assert!(Urgency::Medium < Urgency::High);
        assert!(Urgency::High < Urgency::Critical);
    }

    #[test]
    fn response_payload_round_trips() {
        let payloads = vec![
            ResponsePayload::Acknowledge,
            ResponsePayload::Boolean { value: true },
            ResponsePayload::Text {
                value: "1234".to_string(),
            },
            ResponsePayload::DraftDecision {
                decision: DraftDecision::EditAndApprove,
                edited_body: Some("hello".to_string()),
                edited_metadata: Some(serde_json::json!({"tag": "x"})),
                comment: Some("ok".to_string()),
            },
            ResponsePayload::Selection {
                choice_id: "a".to_string(),
            },
            ResponsePayload::Structured {
                value: serde_json::json!({"k": 1}),
            },
        ];
        for p in payloads {
            let json = serde_json::to_string(&p).expect("ser");
            let back: ResponsePayload = serde_json::from_str(&json).expect("de");
            assert_eq!(p, back);
            let bytes = serde_json::to_vec(&p).expect("ser-bytes");
            let back: ResponsePayload = serde_json::from_slice(&bytes).expect("de-bytes");
            assert_eq!(p, back);
        }
    }
}
