---
title: Notification Routing
status: Draft
last_updated: 2026-12-07
---

# Notification Routing

<!-- cspell:ignore webpush -->

## Summary

Notification Routing is the typed, persistent, REST-managed configuration
and inbox layer that sits on top of the [Communication Channels](Communication-Channels.md)
abstraction. It does **not** replace the `CommunicationChannel` trait or
the `ChannelRouter`; it extends them with:

- a database-backed, REST-exposed routing configuration (replacing the
  TOML-only preferences as the canonical source when a DB is present),
- a persistent **notification inbox** with a typed response/ack state
  machine,
- a pluggable `Sink` trait that lets new delivery targets register without
  modifying the channel trait (`webui_inbox`, `webhook`, `mqtt`, `push`,
  `sms`, and a `presence_aware` meta-sink),
- presence-aware delivery that consults the `PresenceTracker`
  (§ Whereabouts) to reach the user where they are now: the screen they are
  at, else their phone, else their chat channels, one target at a time in the
  order the user sets (§ Presence-Aware Resolution),
- per-delegated-agent override scopes so a marketing agent's draft
  approvals route differently from its operator's general notifications,
- failover and escalation chains for response-required notifications,
- a generalized **source** model so any subsystem — Manager Agent,
  `ah browser` / `ah desktop` (2FA, CAPTCHA, login-expired),
  [Delegated Agents](Delegated-Agent-Layer.md) (draft approvals), AMPA
  adapters (account-flagged, rate-limit warnings), build/PR events,
  executor health — publishes notifications through the same router.

The TOML `[communication.routing]` preferences continue to work as a
bootstrap default. When a user has DB-backed routes for a tenant, those
take precedence; otherwise the TOML defaults are used. This keeps the
single-user local-CLI path frictionless while platform-mode and
WebUI-edited preferences are fully expressive.

## Goals

- Make every notification configurable per-user, per-tenant, and
  per-source via REST APIs that the WebUI and Manager Agent can call.
- Persist notifications in a typed inbox so users see what they missed,
  even after channels were unavailable.
- Allow notifications to **expect a typed response** (approve/reject a
  draft, supply a 2FA code, choose a workspace) with a clear state
  machine and a single-point-of-truth for the response.
- Let new sink kinds (push notification providers, MQTT bridges, custom
  webhooks) register without touching the channel trait.
- Honor user presence (where they're active right now) when routing.
- Allow each [Delegated Agent](Delegated-Agent-Layer.md) to override the
  default user routing for its specific notifications (draft approvals,
  policy-violation alerts).
- Support failover (if an SMS sink's notification gets no response in 60s,
  escalate to email; then to WebUI inbox) and fan-out (a route the user
  configures with `AllMatching` delivers to several sinks simultaneously,
  with the first response retracting the siblings). Presence-aware delivery, Critical
  included, reaches the user one target at a time in their reach order
  (§ Presence-Aware Resolution).

## Non-Goals

- Replacing or modifying the existing
  [`CommunicationChannel`](Communication-Channels.md) trait or the
  per-channel `is_available()`/`send()`/`receive()` semantics.
- Ingesting rich UI presence (focused document, cursor, viewport); that is
  [UI-Introspection-and-Steering-Broker.md](UI-Introspection-and-Steering-Broker.md).
  Notification Routing owns the product `PresenceTracker`, which aggregates
  the broker's client attention reports into whereabouts (§ Whereabouts). The
  unified-E2E `PresenceTracker` in
  [CLI-Feature-Implementation.milestones.org](../milestones/CLI-Feature-Implementation.milestones.org)
  M28 is a test harness and is unrelated.
- Reinventing the Human Feedback REST API from
  [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md);
  feedback requests become one `NotificationKind` and feedback responses
  flow through the same Response APIs as other typed responses.
- Real-time streaming of agent stdout/stderr (still a session-level
  event-stream concern).
- Replacing AMPA's `attention_capability` declaration; AMPA describes how
  a network surfaces attention (mention, reply, slash command);
  Notification Routing describes where AH sends notifications to the
  user.

## Architecture

```
┌─────────────────────────────────────────────────────────────────────┐
│  Notification Sources                                                │
│                                                                       │
│  • Manager Agent      • ah browser / ah desktop                      │
│  • Delegated Agents   • AMPA adapters                                │
│  • Build / PR hooks   • Executor health monitor                      │
└────────────────────────────┬────────────────────────────────────────┘
                             │  notification_router.publish(Notification)
                             ▼
┌─────────────────────────────────────────────────────────────────────┐
│  Notification Router                                                  │
│                                                                       │
│   1. Collect candidate routes (DG override → user → tenant → TOML).  │
│   2. Evaluate match_filter against the Notification.                 │
│   3. Resolve presence_aware sinks via PresenceTracker.               │
│   4. Filter sinks by Sink::is_available().                           │
│   5. Apply quiet_hours unless urgency overrides.                     │
│   6. Persist Notification + Delivery rows (state: pending).          │
│   7. Hand off to selected Sinks.                                     │
└────────────────────────────┬────────────────────────────────────────┘
                             │
        ┌────────────────────┼────────────────────┬─────────────────┐
        │                    │                    │                  │
┌───────▼───────┐  ┌─────────▼─────────┐  ┌───────▼──────┐  ┌───────▼───────┐
│ CommChannel   │  │  WebUI Inbox      │  │  Webhook     │  │  SMS / Push   │
│ Sink Adapter  │  │  Sink             │  │  Sink        │  │  Sinks        │
│ (wraps any    │  │  (persistent      │  │              │  │               │
│  CommChannel) │  │   panel)          │  │              │  │               │
│               │  │                   │  │              │  │               │
└───────────────┘  └───────────────────┘  └──────────────┘  └───────────────┘
        │                    │                    │                  │
        └────────────────────┴────────────────────┴──────────────────┘
                             │  responses / acks
                             ▼
┌─────────────────────────────────────────────────────────────────────┐
│  Inbox State Machine                                                  │
│                                                                       │
│  pending → delivered{sink_id} → (acknowledged | responded |          │
│                                  expired | superseded)               │
│                                                                       │
│  First response on expect_response=true notifications retracts        │
│  sibling deliveries (cancellation messages sent where supported).    │
└──────────────────────────────────────────────────────────────────────┘
```

## Relationship to Existing Systems

| Existing system                   | Where defined                                                                                                 | How Notification Routing uses it                                                                                                                                                            |
| --------------------------------- | ------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `CommunicationChannel` trait      | [Communication-Channels.md](Communication-Channels.md)                                                        | Wrapped by `CommunicationChannelSink` so every channel is a valid sink without modification.                                                                                                |
| `ChannelRouter`                   | [Communication-Channels.md](Communication-Channels.md)                                                        | The Notification Router subsumes its role. `ChannelRouter` is renamed to `LegacyChannelRouter` and kept as a thin shim that publishes a default Notification on behalf of older call sites. |
| `MessageCategory`                 | [Communication-Channels.md](Communication-Channels.md)                                                        | Folded into `NotificationKind` (every existing category has a `Notification` equivalent).                                                                                                   |
| `PresenceTracker`                 | This spec, § Whereabouts                                                                                      | Owned here. Aggregates client attention reports into per-device whereabouts; queried by the `presence_aware` resolver and the `presence_state` match filter.                                |
| Client attention reports          | [UI-Introspection-and-Steering-Broker.md](UI-Introspection-and-Steering-Broker.md) § Client Attention Reports | The tracker's input. Notification Routing reads only the attention fields, never document or cursor data.                                                                                   |
| `chat_user_bindings.last_seen_at` | [External-Conversation-Routing.md](External-Conversation-Routing.md)                                          | Read by the presence resolver to find the chat channel the user last wrote from (`last_seen_channel`).                                                                                      |
| AMPA `attention_capability`       | [Agent-Messaging-and-Presence-Adapters.md](Agent-Messaging-and-Presence-Adapters.md)                          | Unchanged. AMPA describes the per-network surface; Notification Routing decides which channel AH sends to.                                                                                  |
| Human Feedback API                | [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md)                                                 | Wrapped: a `feedback_request` becomes a `NotificationKind::FeedbackRequest`, and the existing REST endpoint becomes one of the response-ingestion paths.                                    |
| Account menu presence sub-menu    | [WebUI-PRD.md](WebUI-PRD.md) lines 880-988                                                                    | Continues to display per-`(network, tenant)` presence. A new notification badge surfaces unread Notifications from the inbox.                                                               |

## Notification Data Model

```rust
/// A single notification flowing through the router.
pub struct Notification {
    pub id: NotificationId,
    pub tenant_id: TenantId,
    pub recipient: NotificationRecipient,
    pub kind: NotificationKind,
    pub urgency: Urgency,
    pub source: NotificationSource,
    pub payload: NotificationPayload,
    pub expect_response: bool,
    pub response_schema: Option<JsonSchema>,
    pub created_at: DateTime<Utc>,
    pub expires_at: Option<DateTime<Utc>>,
    pub correlation_id: Option<String>,
    pub idempotency_key: Option<String>,
}

pub enum NotificationRecipient {
    /// A specific AH user.
    User(AhUserId),
    /// Any user matching a role in the tenant (first-to-respond wins).
    Role { tenant_id: TenantId, role: RoleName },
    /// Programmatic recipient (e.g. webhook-only).
    Service { service_id: String },
    /// An agent session named by a reference (Session-Handles.md SH-REQ7,
    /// SH-REQ9): `responsibility:<label>`, a handle or an id. Resolved once,
    /// at publish, to the session holding it; the resolved id is stored
    /// beside the reference. Proposed with § Publish from outside the
    /// substrate.
    Session { reference: String },
}

pub enum NotificationKind {
    // Manager-Agent-driven (subsume MessageCategory)
    TaskCompletion,
    TaskFailure,
    FeedbackRequest,         // wraps Long-Horizon-Task-Execution Feedback
    ProgressUpdate,
    ErrorEscalation,
    HeartbeatReport,
    General,
    CallRequest,             // a prepared call offered to the user (Voice-Channel.md)
    UrgentCall,              // an urgent call the Manager places (Voice-Channel.md → Urgent Calls)

    // Automation-driven
    AutomationTwoFactor,     // ah browser/ah desktop 2FA prompt
    AutomationCaptcha,       // CAPTCHA challenge
    AutomationLoginExpired,  // session credentials need refresh
    AutomationAttention,     // generic "needs human" from a script

    // Delegated-Agent-driven
    DraftApproval,           // see Delegated-Agent-Layer.md
    PolicyViolationAlert,    // delegated agent attempted out-of-scope action
    DelegatedAgentStuck,     // session can't proceed without guidance

    // Adapter-driven
    AmpaAttention,           // AMPA adapter raised human_attention event
    AmpaAccountFlagged,      // network reports the bot account is flagged
    AmpaRateLimit,           // outbound throttled — operator should know

    // Infrastructure
    BuildComplete,
    PrReviewRequested,
    PrMerged,
    ExecutorUnhealthy,
    QuotaExceeded,
    ResourceCleanupSuggested, // level-triggered: a resource is a prime cleanup candidate (see Task-Resource-Management.md)
    CapacityRoom,             // level-triggered: an executor has room for more work (see Fleet-Capacity.md → Delivery)
    CapacityDiskPressure,     // level-triggered: an executor is full because of disk (see Fleet-Capacity.md → Delivery)

    // Inbox-driven
    SessionCacheExpiring,     // a boosted inbox item's cache deadline is within inbox.notify-before (see Inbox-Prioritization.md)

    // Operator-assigned duties (proposed; Agent-Notification-Channel.md ANC-REQ3)
    AlertsDigest,             // a digest of new actionable alerts for the session holding a responsibility
}

pub enum Urgency {
    Low,
    Medium,
    High,
    Critical,
}

pub enum NotificationSource {
    ManagerAgent { session_id: SessionId },
    Automation { session_id: AutomationSessionId, script: String },
    DelegatedAgent { delegated_agent_id: Uuid, session_id: Option<Uuid> },
    AmpaAdapter { install_id: ChatOrgInstallId, adapter: String },
    Infrastructure { component: String },
    /// Set by the server from the source token that authenticated the POST,
    /// never from the body (proposed; § Publish from outside the substrate).
    ExternalService { token_name: String },
}

pub struct NotificationPayload {
    /// Human-readable title (always present).
    pub title: String,
    /// Optional body in the source's preferred format.
    pub body: Option<String>,
    pub body_format: ContentFormat, // text|markdown|html (reuses Communication-Channels)
    pub attachments: Vec<Attachment>,
    /// Structured kind-specific data: e.g. draft text + target network for DraftApproval.
    pub extras: serde_json::Value,
}
```

The `kind` discriminator determines which `extras` schema applies. The
`response_schema` (when `expect_response` is true) is a JSON Schema that
the response payload must validate against; the sinks present this to
users in kind-appropriate ways (Slack interactive buttons, WebUI form,
chat reply parser).

### Response payload types

```rust
pub enum ResponsePayload {
    Acknowledge,                                  // "saw it" with no data
    Boolean(bool),                                // approve/reject
    Text(String),                                 // 2FA code, freeform reply
    DraftDecision {                               // for DraftApproval
        decision: DraftDecision,
        edited_body: Option<String>,
        edited_metadata: Option<serde_json::Value>,
        comment: Option<String>,
    },
    Selection { choice_id: String },              // pick one from N
    Structured(serde_json::Value),                // schema-validated freeform
}

pub enum DraftDecision { Approve, Reject, EditAndApprove }
```

**A bare `Acknowledge` is not an answer.**
🚧 ([gap](../issues/2026-12-07-respond-accepts-a-bare-acknowledge-as-the-answer-to-a-notification-that-expects-a-response.org)) On a notification with `expect_response=true`,
`/respond` refuses an `Acknowledge` payload (`400`) and records nothing: the
notification stays `awaiting_response`, its deliveries keep their state, and its
failover goes on. This holds for every `kind`, with or without a
`response_schema`, so no consumer reads `Acknowledge` as an approval. A
responder that has seen the notification and does not answer it calls
`/acknowledge` ([Notifications](#notifications)).

## Sink Trait

```rust
pub trait Sink: Send + Sync {
    fn sink_id(&self) -> &str;
    fn sink_kind(&self) -> SinkKind;
    fn capabilities(&self) -> SinkCapabilities;

    async fn deliver(
        &self,
        notif: &Notification,
        delivery: &Delivery,
    ) -> Result<DeliveryReceipt, SinkError>;

    /// Retract a previously-delivered notification when a sibling sink
    /// has already received a response (best-effort; sinks that cannot
    /// retract return `Ok(())` and rely on TTL).
    async fn retract(&self, delivery: &Delivery) -> Result<(), SinkError>;

    async fn is_available(&self) -> bool;
}

pub struct SinkCapabilities {
    pub supports_rich_content: bool,
    pub supports_attachments: bool,
    pub supports_interactive_response: bool, // can collect response in-place
    pub supports_retraction: bool,           // can edit/delete prior delivery
    pub max_payload_bytes: Option<usize>,
    pub content_formats: Vec<ContentFormat>,
}

pub enum SinkKind {
    CommunicationChannel(String), // wraps a CommunicationChannel by channel_id
    WebUiInbox,
    Screen,                        // the live client the user is at (§ Whereabouts)
    Webhook,
    Mqtt,
    Push,                          // the user's subscribed devices: Web Push now, APNs/FCM later
    Sms,
    PresenceAware,                 // meta-sink that resolves at delivery time
    AgentSession,                  // a live coding-agent session's monitor
    Custom(String),                // third-party-registered
}

pub struct SinkRegistry {
    sinks: HashMap<String, Arc<dyn Sink>>,
}

impl SinkRegistry {
    pub fn register(&mut self, sink: Arc<dyn Sink>);
    pub fn get(&self, sink_id: &str) -> Option<Arc<dyn Sink>>;
    pub fn list_kind(&self, kind: SinkKind) -> Vec<Arc<dyn Sink>>;
}
```

### Built-in Sinks

| Sink kind                 | Implementation                     | Notes                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| ------------------------- | ---------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `CommunicationChannel(*)` | `CommunicationChannelSink` adapter | One Sink per connected channel type of the server's shared `ChannelRouter` (sink id `communication_channel:<type>`, e.g. `communication_channel:telegram`); the adapter sends through the channel and retracts through its `retract`. It lives in `ah-rest-server` (`notification_reach.rs`), because this crate does not depend on `ah-core`, where the channels are.                                                                             |
| `WebUiInbox`              | `WebUiInboxSink`                   | Writes to the `notifications` table; surfaced by the WebUI notification panel and a new `GET /api/v1/notifications` endpoint.                                                                                                                                                                                                                                                                                                                      |
| `Screen`                  | `ScreenSink`                       | Rings or shows a notification on one live client over `GET /api/v1/notifications/stream`. Only the `PresenceAware` resolver targets it, with a `client_id` and `ring_secs` (the target's timeout). A response-required notification rings until `ring.until`; others are shown. A client with no open stream cannot ring: the delivery is `Unavailable` and the walk moves on at the target's deadline. Retraction is an event on the same stream. |
| `Webhook`                 | `WebhookSink`                      | HMAC-SHA256-signed POST to a configured URL; ack via `X-AH-Delivery-Ack` header or follow-up `/respond`.                                                                                                                                                                                                                                                                                                                                           |
| `Mqtt`                    | `MqttSink`                         | Publish to a configured topic; ack via configured reply topic.                                                                                                                                                                                                                                                                                                                                                                                     |
| `Push`                    | `PushSink`                         | Pluggable `PushProvider`s. Built in: Web Push (RFC 8030, encrypted per RFC 8291, VAPID per RFC 8292) for the PWA. APNs and FCM providers are planned for the native shell. Subscriptions live in `push_subscriptions` (§ Database Schema). See § Per-Sink Configuration Reference → Push.                                                                                                                                                          |
| `Sms`                     | `SmsSink`                          | Twilio / SNS pluggable provider.                                                                                                                                                                                                                                                                                                                                                                                                                   |
| `PresenceAware`           | `PresenceAwareSink`                | Meta-sink: walks the user's reach order (the screen they are at, their phone, their chat channels), one target at a time, against the `PresenceTracker`. See § Presence-Aware Resolution.                                                                                                                                                                                                                                                          |
| `AgentSession`            | `AgentSessionSink`                 | Streams newline-delimited events to a coding agent's session monitor (`ah agent notifications`). Availability is whether a monitor is attached, so an unattended session fails over to the operator's channels. See [Agent-Notification-Channel.md](Agent-Notification-Channel.md).                                                                                                                                                                |

Exception (proposed): a kind of
[Agent-Notification-Channel.md § 4](Agent-Notification-Channel.md#4-duties-the-operator-assigned-to-a-responsibility)
never fails over from `AgentSession` to the operator's channels. It stays
pending in the holder's queue until a reader of the session delivers it or it
expires (§ Publish from outside the substrate).

Third parties register custom sinks via the AH plugin loader (see
[Plugin-Framework.md](Plugin-Framework.md)). The registry is shared with
the WebUI route configuration form so newly-registered sink kinds appear
without code changes.

## Route Data Model

```rust
pub struct NotificationRoute {
    pub id: RouteId,
    pub owner_scope: OwnerScope,
    pub owner_id: OwnerId,
    pub name: Option<String>,           // human label for UI
    pub match_filter: MatchFilter,
    pub sink_kind: SinkKind,
    pub sink_config: serde_json::Value, // kind-specific
    pub priority: i32,                  // higher wins among same scope
    pub fanout: FanoutMode,
    pub failover: Option<FailoverChain>,
    pub enabled: bool,
}

pub enum OwnerScope {
    DelegatedAgent,   // overrides for one delegated agent's notifications
    User,             // a user's personal rules
    Tenant,           // tenant-wide default for all users
    BuiltInDefault,   // shipped defaults (lowest priority)
}

pub struct MatchFilter {
    pub kind: Option<NotificationKindMatcher>,
    pub urgency_min: Option<Urgency>,
    pub source: Option<SourcePatternMatcher>,
    pub time_of_day: Option<TimeWindow>,
    pub presence_state: Option<PresenceStateMatcher>,
    pub recipient: Option<RecipientMatcher>,
}

pub enum NotificationKindMatcher {
    AnyOf(Vec<NotificationKind>),
    NoneOf(Vec<NotificationKind>),
}

pub enum FanoutMode {
    FirstAvailable, // try sinks in priority order; deliver to first available
    AllMatching,    // deliver to every matching sink in parallel
    NofM { n: usize, m: usize }, // fan out to N of M (for redundancy without spam)
}

pub struct FailoverChain {
    /// If no response within `timeout_secs`, deliver to the next sink.
    pub timeout_secs: u32,
    pub next_route_id: RouteId,
    pub max_escalations: u8,
}
```

### Route resolution order

When the router picks routes for a `Notification`, it consults scopes in
order, **collecting** matching rules from each scope, then sorts by
priority and applies `FanoutMode`:

```
1. DelegatedAgent (if notif.source = DelegatedAgent { id })
   — only rules owned by that delegated agent's `approval_routing`.
2. User (recipient.user_id) — user's personal rules.
3. Tenant (recipient.tenant_id) — tenant-wide defaults.
4. BuiltInDefault — shipped fallback (e.g. urgency=Critical → the reach order
   with short per-target timeouts).
```

If a higher-precedence scope has any matching rule, it **terminates**
collection: a user who configures a rule for `DraftApproval` doesn't get
the tenant-wide default added on top. Rules within a scope are combined
by priority and `FanoutMode`.

The `BuiltInDefault` set ships in `ah-domain-types` and is the same
contents the TOML `[communication.routing]` table currently encodes
(translated into the new schema at startup if no DB rules are present
for that user).

### Match filter semantics

- Empty filter matches all notifications.
- All present fields must match (logical AND).
- `time_of_day` uses the user's configured timezone (from their profile);
  `quiet_hours` from `[communication.quiet_hours]` continues to override
  unless `urgency >= override_for`.
- `presence_state` allows rules like "if user is online on Telegram, send
  to Telegram; otherwise WebUI inbox" (a degenerate `PresenceAware` sink
  is the more idiomatic way; this matcher exists for cases where the rule
  itself depends on presence).

### Built-in defaults

```rust
pub fn builtin_routes() -> Vec<NotificationRoute> {
    vec![
        // Critical → the reach order with short per-target timeouts
        // (§ Presence-Aware Resolution); never every target at once
        NotificationRoute {
            match_filter: MatchFilter {
                urgency_min: Some(Urgency::Critical),
                ..Default::default()
            },
            sink_kind: SinkKind::PresenceAware,
            sink_config: json!({ "critical_step_timeout_secs": 20 }),
            priority: 1000,
            ..
        },
        // 2FA / login expired → presence-aware, immediate
        NotificationRoute {
            match_filter: MatchFilter {
                kind: Some(NotificationKindMatcher::AnyOf(vec![
                    NotificationKind::AutomationTwoFactor,
                    NotificationKind::AutomationLoginExpired,
                    NotificationKind::AutomationCaptcha,
                ])),
                ..
            },
            sink_kind: SinkKind::PresenceAware,
            failover: Some(FailoverChain {
                timeout_secs: 60,
                next_route_id: /* WebUiInbox + Sms */,
                max_escalations: 2,
            }),
            ..
        },
        // UrgentCall → ring the user's reach order one target at a time (the
        // screen they are at, their phone, their chat channel), then the
        // failover chain; the user's own route replaces it
        // (Voice-Channel.md → Urgent Calls)
        NotificationRoute {
            match_filter: MatchFilter {
                kind: Some(NotificationKindMatcher::AnyOf(vec![NotificationKind::UrgentCall])),
                ..
            },
            sink_kind: SinkKind::PresenceAware,
            sink_config: json!({
                "step_timeout_secs": 45,
                "critical_step_timeout_secs": 20,
                "idle_limit_secs": 120
            }),
            priority: 1100, // above the Critical rule: a Critical call keeps the call settings
            // No chain of its own: the reach order is the escalation. A user's
            // own UrgentCall route may add a failover after its last target.
            failover: None,
            ..
        },
        // Default: WebUI inbox + no-op other sinks
        NotificationRoute {
            match_filter: MatchFilter::default(), // matches everything
            sink_kind: SinkKind::WebUiInbox,
            fanout: FanoutMode::FirstAvailable,
            priority: 0,
            ..
        },
    ]
}
```

Urgent-call budgets are enforced by the Voice Channel before publication
([Voice-Channel.md → Urgent Calls](Voice-Channel.md#urgent-calls)), not by the router
(approved 2026-11-21 by ZK).

## Inbox State Machine

```
                         ┌─────────────┐
                         │   pending   │
                         └──────┬──────┘
                                │ Router selects sinks; one Delivery per sink.
                                ▼
                  ┌─────────────────────────────┐
                  │  delivered (per-Delivery)   │
                  └─────────────┬───────────────┘
                                │
   ┌────────────────────────────┼────────────────────────────────┐
   │                            │                                │
   ▼                            ▼                                ▼
┌────────────┐         ┌────────────────┐               ┌────────────────┐
│ acknowledged│ ◄─────│   responded    │               │    expired     │
│  (no data)  │       │ (with payload) │               │ (TTL elapsed)  │
└─────────────┘       └────────┬───────┘               └────────────────┘
                               │ if expect_response=true, all sibling
                               │ Deliveries transition to → superseded
                               ▼
                        ┌────────────────┐
                        │   superseded   │
                        │ (sibling acked)│
                        └────────────────┘
```

### Notification states (parent record)

| State               | Meaning                                                                                                             |
| ------------------- | ------------------------------------------------------------------------------------------------------------------- |
| `pending`           | Created, no delivery yet (transient, microseconds).                                                                 |
| `routing`           | Router is selecting sinks.                                                                                          |
| `delivering`        | At least one Delivery is in flight, or a delivered level-triggered item with `expect_response=false` is still open. |
| `awaiting_response` | All Deliveries succeeded; `expect_response=true`; no response yet.                                                  |
| `completed`         | A response was recorded (or `expect_response=false`, not level-triggered, and all Deliveries succeeded).            |
| `failed`            | All sinks failed and failover exhausted.                                                                            |
| `expired`           | `expires_at` reached before a response.                                                                             |
| `retracted`         | The source retracted it: the condition a level-triggered notification mirrored cleared.                             |

### Per-Delivery states

```rust
pub struct Delivery {
    pub id: DeliveryId,
    pub notification_id: NotificationId,
    pub sink_id: String,
    pub state: DeliveryState,
    pub attempts: u32,
    pub last_attempt_at: Option<DateTime<Utc>>,
    pub last_error: Option<String>,
    pub outcome_unknown: bool, // interrupted send (☐ not built)
    pub external_ref: Option<String>, // sink-specific receipt (Slack ts, MQTT mid)
    pub delivered_at: Option<DateTime<Utc>>,
    pub responded_at: Option<DateTime<Utc>>,
    pub response_payload: Option<ResponsePayload>,
}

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
```

**After a restart.** At startup the router sends every `Pending` delivery. A `Delivering` one was
interrupted while it was being sent, and nobody knows whether it arrived:

- A sink that takes an idempotency key gets it again under the same key.
- The WebUI inbox sends nothing outside Agent Harbor, so its delivery is completed (a detail
  added here).
- On any other sink the delivery is recorded `Failed` with `outcome_unknown`, and it is not sent
  again. The notification's failover goes on, as after any failed delivery.

No built-in sink takes such a key today. This is the rule that
[Communication-Channels.md § Delivery survives a restart](Communication-Channels.md#delivery-survives-a-restart)
has for feedback requests. _Design choice, 2026-12-27._ ☐ Not yet built.

### Retraction semantics

On first `Responded` of a `Notification` with `expect_response=true`:

1. The router marks the responded `Delivery` as `Responded` and the
   parent `Notification` as `completed`.
2. For each sibling `Delivery` not yet in a terminal state, the router
   calls `Sink::retract(delivery)`. Sinks that support edit-delete
   (Slack, Discord, Telegram) replace the message with a "Resolved by
   X at T" notice. Sinks that don't (SMS, email) leave the message in
   place; the inbox state still moves to `Superseded`. A `Screen` delivery
   is retracted by a `retracted` event on the client's stream, and a Web
   Push delivery by a `retract` push with the same `tag` (§ Per-Sink
   Configuration Reference → Push).

Informational notifications (`expect_response=false`), except
level-triggered ones (below), never retract;
all Deliveries proceed independently and reach `Delivered` /
`Acknowledged` terminal states.

### Level-triggered (condition-mirrored) notifications

Some notifications represent a **standing condition** rather than a one-time
event — e.g. "these resources are prime candidates for cleanup"
(`ResourceCleanupSuggested`; see
[Task-Resource-Management.md](Task-Resource-Management.md) §6). These are
**level-triggered**: the inbox item must mirror the _current_ condition, appear
while it holds, update as it changes, and disappear when it clears — never
accumulate one stale item per evaluation pass.

- **Stable `correlation_id` = idempotent update-in-place.** A level-triggered
  source republishes on every evaluation pass with a `correlation_id` derived
  from the condition's identity (e.g. `cleanup:<scope>`). The router treats a
  publish whose `correlation_id` matches a live notification as an **in-place
  update** of that notification's `payload`/`extras` — **not** a new delivery and
  **not** a re-alert. The recipient sees one item that stays current.
- **Source-initiated retraction on clear.** When the condition clears, the source
  calls `retract_by_correlation(correlation_id)` (a source-side counterpart to
  the response-driven retraction above). Every non-terminal `Delivery` is
  `Sink::retract`ed and the parent moves to `retracted`. Sinks with
  `supports_retraction` (e.g. `WebUiInbox`) remove the item; others rely on TTL.
- **Open until retracted.** A level-triggered notification with
  `expect_response=false` stays `delivering` once delivered, instead of
  `completed`, and an acknowledgement ends its delivery but not the
  notification. So a condition alerts once however long it holds, and again only
  when it returns after clearing. It does not escalate. (approved by policy:
  design-principles.md § How Principles Are Used Across the Lifecycle (07d76dbe),
  principles council 2026-12-27, q-20261224T150116-05f9e7)
- **Actionable + multi-select (batch).** A level-triggered notification MAY be
  actionable: its `response_schema` describes a **selection over the items listed
  in `extras`** plus an action, so the sink renders a checklist with, e.g., a
  "Clean up selected" button and per-item and select-all affordances. A response
  carries the chosen item ids + action; the source **executes the action on the
  selected subset only** and does **not** treat the notification as terminally
  `completed` — it remains the live mirror of the _remaining_ condition. The next
  evaluation pass drops the acted-upon items from `extras`; when the set becomes
  empty the source retracts (auto-clear). This is the key difference from an
  ordinary `expect_response` notification, whose first response completes it and
  retracts siblings.
- **One response at a time.** A response applies to the items shown when it was
  given. The first one counts: another one that arrives before the source has
  acted is refused with `409`, as for an answered ordinary notification. The
  source acts on a response once. When it has acted, or has failed to, it
  republishes the items that remain, and the item takes the next response.
  _Approved 2026-12-27 by the principles council (q-20261226T055600-40ed7d)._
  ☐ Not implemented yet
  ([gap](../issues/2026-12-26-a-cleanup-choice-is-carried-out-again-on-every-pass-and-blocks-the-next-choice.org)).
- **A response names what the client displayed.** An item changes in place, so a
  screen can be older than the item. A client therefore sends the chosen entries
  as it displayed them, for "select all" too: each with its id and with whatever
  else tells the thing it stands for from a later one that has the same id, such
  as its creation time. The server accepts only the entries that the item still
  lists with the same values, and the source acts on no others. An entry it
  doesn't accept stays in the item, if it is still listed there, and is asked
  for again.
  _Approved 2026-12-27 by the principles council (q-20261226T055600-40ed7d)._
  ☐ Not implemented yet
  ([gap](../issues/2026-12-26-a-cleanup-choice-is-carried-out-again-on-every-pass-and-blocks-the-next-choice.org)).

## Whereabouts

The `PresenceTracker` answers "where is the user now?" per user and tenant.
Its input is the **client attention reports** that every Agent Harbor client
sends while it runs
([UI-Introspection-and-Steering-Broker.md](UI-Introspection-and-Steering-Broker.md)
§ Client Attention Reports, built with milestone A.10a). Each report names a `client_id`, its `device_id`
and `surface` (`webui`, `gui`, `tui`, `pwa`, `native`), its `front_end_id`
(a front-end descriptor id, as
[Front-End Surfaces](../milestones/2026-11-03-Front-End-Surfaces.milestones.org)
FES-M0 defines it), whether the client is visible and focused, the time of its last user
input, where the client can tell whether the OS session is locked, and, when
the operator has turned it on for that device, its camera presence: the last
time its camera saw a face (`face` mode) or recognised the operator
(`operator` mode)
([UI-Introspection-and-Steering-Broker.md](UI-Introspection-and-Steering-Broker.md)
§ Client Attention Reports). A
report holds for its lease (60 s); a client re-reports every 20 s and at once
on any change.

`device_id` is a random identifier per install (a browser profile, a PWA
install, the desktop app's data directory, a TUI's state directory), and
`client_id` one per running client (a tab, a window, a TUI process). Neither
is derived from hardware identifiers or account names.

On a single-user daemon, which authenticates nobody, the operator's user id is
`local-user`. Reports that name no user count for it
([UI-Introspection-and-Steering-Broker.md](UI-Introspection-and-Steering-Broker.md)
§ Client Attention Reports, "Whose report"). Operator-facing publishers
address the user they act for, resolved at publish time rather than written
as a constant: an urgent call addresses `User(<the owning session's user
id>)`, which on a single-user daemon is `local-user`. Presence, push and the
reach order then find the operator's devices, and a multi-user daemon rings
the session's own user.
_Approved 2026-12-02 by ZK (notif-routing q5)._

The tracker derives, per device:

- **at the screen:** some client on the device is visible, the session is not
  known to be locked, and the device's most recent input is within
  `idle_limit`. Gaining focus counts as input, and so does camera presence:
  its `seen_at` stands in for input. It never overrides a locked session and
  never makes a hidden client visible;
- **reachable by push:** the device has a live `push_subscriptions` row;
- **away:** neither.

**Lock and idle from ah-background** (milestone A.12). ah-background, the
resident launcher, reports the OS login session's lock state and idle time as
a client attention report with `surface: "background"`; it is never itself a
screen. That report applies only to clients proven to be in the same OS login
session: ah-background hands its session id to the clients it can reach
locally (the desktop app; a TUI, only when it is not running over SSH; the
WebUI, only when the local daemon serves it), and they echo it in their
reports as `os_session_id`. For those clients a `locked: true` background
report makes the device away whatever they report, and the OS idle time
bounds their `last_input_at`. ah-background's camera presence applies to the
same linked clients. Like their own camera presence, it stands in for input
and is not bounded by OS idle time. A client that is not linked keeps its own
signals alone. Where the OS cannot report idle time reliably (Wayland
sessions, where it can read 0), idle counts as unknown, never as active: the
background report carries `last_input_at: null`, which gives no linked client
any input (approved 2026-12-04 by ZK, the ah-background owner's request).
Where it exposes no lock state (Linux without logind's `LockedHint`), the
lock counts as unknown, never as unlocked (approved 2026-12-04 by ZK, the
ah-background owner's A.12 condition).

_A.12 approved 2026-11-27 by ZK (notif-routing question 2).
Camera presence (milestone A.13) approved 2026-11-30 by ZK
(notif-routing question 6, revised)._

```rust
pub trait PresenceTracker: Send + Sync {
    /// Clients on devices the user is at now, most recent input first.
    fn present_screens(&self, user: &UserId, tenant: &TenantId, idle_limit: Duration) -> Vec<ScreenTarget>;
    /// Devices with a live push subscription, most recently active first.
    fn push_devices(&self, user: &UserId, tenant: &TenantId) -> Vec<DeviceId>;
    /// Seconds since the user's last input on any device; `None` if no client has reported.
    fn idle_secs(&self, user: &UserId, tenant: &TenantId) -> Option<u64>;
    /// The chat channel the user last wrote from (`chat_user_bindings.last_seen_at`).
    fn last_seen_channel(&self, user: &UserId, tenant: &TenantId) -> Option<(String, DateTime<Utc>)>;
}
```

Live client state is kept in memory. After a restart there are no present
screens until clients re-report, which they do within 20 s; push devices and
`last_seen_at` are in the database. The tracker stores no document, window
title or cursor data, even when a report carries it.

The `presence_state` match filter evaluates against the tracker: `Active` when
`present_screens` is non-empty under the route's `idle_limit_secs`, `Idle`
otherwise.

## Presence-Aware Resolution

The `PresenceAware` meta-sink reaches the user **one target at a time**, in
the user's **reach order**, so that two devices or two chat networks never
ring at once. A reach order is a list of targets:

| Target              | Resolves to                                                                                                       |
| ------------------- | ----------------------------------------------------------------------------------------------------------------- |
| `screen`            | a `Screen` delivery to the one client with the most recent input among the devices the user is at (§ Whereabouts) |
| `push`              | a `Push` delivery to the most recently active push device                                                         |
| `push:<device_id>`  | a `Push` delivery to that device                                                                                  |
| `last_seen_channel` | a `CommunicationChannel` delivery to the chat channel the user last wrote from                                    |
| `primary_channel`   | a `CommunicationChannel` delivery to the user's `primary_channel`                                                 |
| `channel:<id>`      | a `CommunicationChannel` delivery to that channel (e.g. `channel:telegram:bot1`, `channel:slack:acme`)            |

Each entry is a target name or `{ "target": "<name>", "timeout_secs": N }`.
The order comes from, first match wins: the route's `sink_config.reach_order`;
the user's preference (`GET`/`PUT /api/v1/notification-preferences`, stored in
`notification_preferences`); the TOML `[notification.routing] reach_order`;
the default `["screen", "push", "last_seen_channel"]`.

Walking the order:

1. A target with nothing to resolve to (no screen, no push device, no channel
   binding, an unavailable sink) is skipped at once, and so is one whose sink
   this notification was already delivered to: a sink is notified once per
   notification, and stays answerable. `primary_channel` resolves to nothing
   until a per-user primary-channel preference is stored.
2. An `expect_response` notification rings the target for its timeout (the
   entry's `timeout_secs`, else the route's `step_timeout_secs`, else
   `failover.timeout_secs`). Without a response it moves to the next target.
   Targets already notified stay answerable; only the one being tried rings.
3. An urgency-Critical notification walks the same order with
   `critical_step_timeout_secs` (default 20) instead of ringing everything at
   once.
4. An informational notification (`expect_response=false`) is delivered to
   the first target that resolves, and the walk ends.
5. `WebUiInbox` receives every notification as well, from the start, without
   ringing, so the item is never lost.
6. The first response, including a decline, retracts every other notified
   target (§ Retraction semantics) within 1 s for sinks that support
   retraction.
7. After the last target, the route's `failover` chain continues
   (§ Failover execution).

The walk's position (target index and deadline) is persisted in
`notification_escalations`, so a restart resumes at the target and deadline it
had reached.

Presence signals consulted, in order:

1. The `PresenceTracker`'s present screens (client attention reports).
2. Push subscriptions.
3. `chat_user_bindings.last_seen_at`.
4. The user's `primary_channel` from preferences.

`idle_limit_secs` defaults to 600 (10 minutes) and is configurable per route;
the built-in `UrgentCall` route uses 120.

_Approved 2026-11-27 by ZK (notif-routing question 1, with the
change that targets ring in turn in a user-set order)._

### Failover execution

A route's `FailoverChain` is executed by the router. When a response-required
notification has no response `timeout_secs` after its route's deliveries (for
a `PresenceAware` route, after its last target), the router delivers through
the route `next_route_id` names and counts one escalation, repeating along
that route's own `failover` up to `max_escalations`. Earlier deliveries stay
answerable. Pending escalations are persisted in `notification_escalations`
and resume on restart.

## Per-Delegated-Agent Override Scope

A [Delegated Agent](Delegated-Agent-Layer.md) record carries an
`approval_routing` field that holds `NotificationRoute` rows owned by
that agent (`owner_scope = DelegatedAgent`, `owner_id = delegated_agent_id`).
When the agent publishes a notification (e.g. `kind = DraftApproval`),
the router consults these rules first. Example:

```toml
# Marketing agent's approval routing: drafts go to operator's chat
[[delegated_agents.marketing-bot.approval_routing]]
match_filter = { kind = ["DraftApproval"] }
sink_kind = "PresenceAware"
fanout = "FirstAvailable"
priority = 100

# Policy violations always page the security team's Slack channel
[[delegated_agents.marketing-bot.approval_routing]]
match_filter = { kind = ["PolicyViolationAlert"], urgency_min = "High" }
sink_kind = "CommunicationChannel"
sink_config = { channel_id = "slack:security-alerts" }
fanout = "AllMatching"
priority = 1000
```

A delegated agent without any `approval_routing` rules falls through to
its operator's user-scope rules, then to tenant defaults.

## REST Surface

### Routes

```
GET    /api/v1/notification-routes               ?scope=user|tenant|delegated_agent_id
POST   /api/v1/notification-routes               body: NotificationRoute
GET    /api/v1/notification-routes/{id}
PATCH  /api/v1/notification-routes/{id}
DELETE /api/v1/notification-routes/{id}
POST   /api/v1/notification-routes/{id}/test     body: { synthetic_notification }
```

Authorization: users may CRUD their own routes; tenant admins may CRUD
tenant-scope routes; delegated-agent routes are CRUD-able by the AH user
who owns the delegated agent (set on the `delegated_agents.created_by_ah_user_id`).

These routes and the `/notifications` routes below sit behind the daemon's
authentication layers like every other REST route: the data-auth layer
refuses a session capability token on them, the tenant middleware resolves
the caller, and an SDK token is held to the SDK route allowlist, which names
none of them, on the main port and on the token-only session listener
([Sensitive-Data-Sources § Daemon authentication as implemented](Sensitive-Data-Sources.md#daemon-authentication-as-implemented-sds5)).
On a single-user daemon without REST authentication they keep the
unauthenticated tenant-zero path that spec gives every route but the data
endpoints, so a local caller may write a route. A route therefore never takes
a person-answered notification out of the person's inbox: the router always
delivers one to `webui_inbox` besides whatever its routes select (a sink a
route adds gets it with the secret redacted; [Person-answered
notifications](#requesthumanattention-js-api-automation-sources)).

### Notifications

```
GET    /api/v1/notifications                     ?since=&until=&state=&kind=&open=&limit=&recipient_role=
GET    /api/v1/notifications/{id}
POST   /api/v1/notifications/{id}/acknowledge    body: {}
POST   /api/v1/notifications/{id}/respond        body: ResponsePayload
POST   /api/v1/notifications/{id}/reassign       body: { recipient: NotificationRecipient }
GET    /api/v1/notifications/{id}/deliveries
```

The listing is newest first. `kind` takes one kind or several, comma-separated
(`kind=AutomationCaptcha,AutomationTwoFactor`); `open=true` keeps only the
notifications not yet completed, failed, expired or retracted; `recipient_role`
lists a role's inbox (the `operator` role holds the browser handoffs). Every
filter is applied before `limit`, so a page of other kinds or of answered rows
never hides a matching one (`NotificationStore::list_notifications`).

**A response to a notification an agent raised is a message addressed to that agent.**
When `/respond` records a response to a notification whose source names the raising
agent session (`automation { session_id }` — what `ah agent command message` to a human
records — or `delegated_agent { session_id }`), and no in-flight `publish_and_await` is
blocked on it, the handler appends a `notification.responded` pointer to that session's
agent notification queue: the authenticated responder (from the request's principal;
"no authenticated identity" on a single-user daemon), the notification id, the
correlation id the raising command printed, and `ah agent command reply <id>` as the
retrieval command — never the response itself
([Agent-Notification-Channel.md § 3](Agent-Notification-Channel.md#3-messages-addressed-to-this-agent)).
When an awaiter consumed the response, the raising command hands the answer back
itself, so no pointer is added.

`/respond` refuses a bare `Acknowledge` on a notification that expects a
response ([Response payload types](#response-payload-types)).

A caller whose organization role only reads may `/acknowledge` a notification addressed to
them as a user and no other (`403`;
[Organizations and Teams](Organizations-and-Teams.md#roles-that-only-read)).

`/acknowledge` moves a delivery to `acknowledged`, a terminal delivery state.
It moves that delivery only: a notification with `expect_response=true` keeps
waiting for its response, and its failover and its other deliveries go on.
On a person-answered notification it needs the person's UI credential like
`/respond` and `/reassign`, and is otherwise refused (`403`, audited as
`person_answer_acknowledge_refused`). `manager_agent { session_id }` is excluded: the
suggestion path records the _target_ session there, not a session that raised anything.

### Sink Registry

```
GET    /api/v1/notification-sinks                — list registered sinks
GET    /api/v1/notification-sinks/{sink_id}      — capabilities + health
POST   /api/v1/notification-sinks/{sink_id}/test — synthetic deliver-and-retract
```

### Push subscriptions

| Method | Path                              | Body / result                                                                                                                                                                                     |
| ------ | --------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| GET    | `/api/v1/push/vapid-public-key`   | `{ "key": "<base64url uncompressed P-256 point>" }`                                                                                                                                               |
| POST   | `/api/v1/push/subscriptions`      | `{ endpoint, keys: { p256dh, auth }, device_id, device_label, platform }` → `201 { id }`; posting the same endpoint again returns `200` with its id; an endpoint another user registered is `409` |
| GET    | `/api/v1/push/subscriptions`      | `[{ id, device_id, device_label, platform, created_at, last_success_at }]`, the caller's own                                                                                                      |
| DELETE | `/api/v1/push/subscriptions/{id}` | `204`                                                                                                                                                                                             |

The routes act for the authenticated caller. A single-user daemon
authenticates no user, so there the request names the user, as
`GET /api/v1/notifications?recipient_user=` does: `user_id` in the `POST`
body, `?user_id=` otherwise; an authenticated caller naming another user is
refused. Another user's subscription id is answered `404`. A subscription's
keys are never returned. The endpoint must be `https`, or `http` on loopback.
| POST | `/api/v1/push/subscriptions/{id}/test` | sends a test push straight to that subscription; `202 { "status": "accepted" \| "gone" }` (gone: the subscription was deleted) |

### Notification preferences

```
GET    /api/v1/notification-preferences          — the caller's reach order
PUT    /api/v1/notification-preferences          body: { reach_order: [...] }
```

`reach_order` is validated against the targets in § Presence-Aware
Resolution; an unknown target is a 400. `GET` answers
`{ reach_order, default }`, `default: true` when the user set none (the
default order is returned). As on the push routes, a single-user daemon
names the user with `?user_id=`.

### Notification stream

`GET /api/v1/notifications/stream?client_id=<id>` (Server-Sent Events,
authenticated as the user). Events:

- `delivered`: `{ notification_id, delivery_id, kind, urgency, title, body, url, actions, ring: { until } | null }`;
- `retracted`: `{ notification_id, delivery_id, reason }`, where `reason` is
  `answered_elsewhere`, `declined`, `expired` or `source`;
- `snapshot`, on connect: the client's open `Screen` deliveries.

A client receives only `Screen` deliveries addressed to its `client_id`, and
`retracted` for them. It answers through `POST /api/v1/notifications/{id}/respond`.

### Publish (internal-only)

Sources within the AH binary publish via the Rust `NotificationRouter`
trait (below). External processes (third-party scripts) may also POST:

```
POST   /api/v1/notifications                     body: NewNotification
```

Authentication via an internal source token (SPIFFE for executor-resident
sources; bearer for external services). Returns the persisted
`Notification` including `id` for later correlation.

As implemented, the route publishes under the caller's tenant and marks every
notification it accepts `trust: external`, whatever the body claims. Without a
source token its recipients are users, roles and services only. With one, or
with a session recipient, it follows § Publish from outside the substrate
below. Such a notification stays `pending` and no sink receives it. The hub
sends the holder's daemon the responsibility's standing entry (the count of
open digests and the newest one's id, as the daemon-channel request
`standingDigest`) down the reverse stream that daemon opened, whenever a
digest is published or acknowledged and on each new stream of that daemon,
and the daemon writes, replaces or retracts the entry in the session's queue.
Only a holder a daemon registered with the hub (a direct session) is reached
this way; the hub keeps no journal of these lines and they carry no `eid`,
since the fleet feed they would be deduplicated against does not exist yet.

The wire shapes of that section as implemented: the recipient is
`{"kind": "session", "id": {"reference": "responsibility:main-manager"}}`, the
same adjacently tagged envelope as every other recipient, and the stored one
adds the resolved `session_id` beside `reference`. The token travels in
`X-AH-Source-Token: <token>`, or as `Authorization: Bearer <token>` on a hub
without REST authentication. The tokens are issued, listed and revoked at
`/api/v1/notification-source-tokens` with the operator's credential only (the
person's UI credential, or a credential the hub's REST authentication
validated), never on tenant zero's open path. `ah notify show` reads
`GET /api/v1/notifications/{id}/correlated`.

### Publish from outside the substrate `[status:proposed]`

Proposed 2026-11-18, first for a home fleet's alert digest, and for any later
producer that runs outside every Agent Harbor session (a systemd timer, a
monitoring script, a CI job) and must reach one agent session. It extends the
`POST /api/v1/notifications` route above; it adds no route.

**Who may publish.** A process outside any session authenticates with a
**source token** the operator of the hub issues:

```text
ah notify source-token create <NAME> [OPTIONS]

DESCRIPTION: Issue a bearer token a process outside any session publishes with

OPTIONS:
  --kind <KIND>               A kind the token may publish (repeatable)
  --recipient <REFERENCE>     A recipient it may address (repeatable)
  --tenant <TENANT>           The tenant it is issued in (default: the caller's)

ah notify source-token list
ah notify source-token revoke <NAME>
```

- The token is a bearer secret shown once and stored hashed. It is issued in
  **one tenant** and names the kinds it may publish and the recipient
  references it may address. The route refuses anything else (`403`, naming
  the kind or the recipient).
- Tokens live in the routing store, beside `notification_routes`: the
  daemon's SQLite file on a default hub, and the hub's PostgreSQL in the
  single-owner PostgreSQL mode (§ Storage by deployment profile), with the
  same mandatory `org_id` predicate.
- This holds on a single-user hub without REST authentication too. Tenant
  zero's open path does not extend to this route when the recipient is an
  agent session, since anyone who can reach the port could otherwise write
  into an agent's context. Session capability tokens and SDK tokens are
  refused here as on the other notification routes.

**What it may say.** The body is a `NewNotification` with:

- `recipient: { session: { reference } }`;
- a `kind` the token names, spelled as the `NotificationKind` variant is
  serialized (`"AlertsDigest"`), the spelling that
  `ah notify routes add --match-kind` already takes. The agent channel's kind
  is derived from it, never sent: `AlertsDigest` maps to `alerts.digest`, as
  `TaskCompletion` maps to `task.completion` (`event_kind_for`).
  `ah notify source-token create --kind` takes the same spelling;
- a `payload`, whose `title` and `body` are kept as data;
- an `idempotency_key`, **required** on this route. It is the existing field,
  with its existing unique index on `(tenant_id, idempotency_key)` (§ Database
  Schema): a retried POST with the same key returns the first notification
  and publishes nothing new;
- an `expires_at` (the existing field). A kind admitted under
  Agent-Notification-Channel.md § 4 gets a default when the body has none:
  72 hours for `AlertsDigest`. The route refuses a later one than that.

The route stores `trust: external` and `source: external_service { token_name }`,
the token's name, never a name the body supplies.

**Which session.** The route resolves the reference in the token's tenant
only (Session-Handles.md SH-REQ7, SH-REQ9), once, at publish, and stores
the session id it found beside the reference.

- A responsibility with no binding answers `404`, one with no live holder
  `410`, one found in several sources `409`, and one that names a person
  `422` (SH-REQ9). In each case nothing is published, so the producer
  learns at once that nobody holds the responsibility.
- A resolved session whose record belongs to another tenant is refused
  (`403`). This is the check § "The sink" makes from the session record; here
  the target comes from the request body, bounded by the token, so the
  record is checked against the token's tenant before anything is written.

**How it reaches the session.** The notification is written to the hub's
inbox tables like any other. Its delivery to the agent session travels by the
feed of [Fleet-Monitoring.md](Fleet-Monitoring.md) § Architecture and data
flow, down the connection the holder's daemon opened to the hub, and the
holder's daemon writes it into the session's queue
(Agent-Notification-Channel.md § "Whose queue a producer publishes to", the
amendment for lines whose origin is the hub). The hub never writes into a
daemon's database. A daemon that is not connected receives the line when it
reconnects, until `expires_at`.

The line carries the condition, never a delta: the count of the
responsibility's open, unexpired digests, whichever session the reference
named when each was published. The hub recomputes it and sends it to the
session that holds the responsibility **now** (the reference resolved as a
publish resolves it, a live session only). Every other session an open or
recent digest of the responsibility was addressed to, a former holder, is
sent a count of zero, so the entry standing in its queue is retracted. With
no live holder (the label unbound, its handle released, the holder ended)
each of them is sent zero, and the digests stay pending. The hub restates the
condition when:

- a digest of the responsibility is published, acknowledged, answered
  (`/respond`), or expired by the TTL reaper;
- the responsibility is bound or unbound, or a session registered by its
  daemon claims a handle (a relaunch with `--replace` may take over the
  bound one);
- a daemon opens its connection to the hub: it is sent the lines for its own
  sessions of every responsibility that is bound, or had a digest published
  within the longest digest expiry (72 hours), so an entry left standing
  while it was away (an unbind, a move) is retracted too.

Changes that arrive while a restatement of the same responsibility waits to
run are folded into it; it reads the condition only once it runs, so no
change is lost.

**What the agent sees.** Only what
[Agent-Notification-Channel.md § 4](Agent-Notification-Channel.md#4-duties-the-operator-assigned-to-a-responsibility)
admits for the kind: one standing pointer whose summary Agent Harbor composes
and whose `follow_up` is `ah notify show <id>`, never the payload.

- `ah notify show <id>` **only reads**, as `ah feedback show` and
  `ah agent command reply` do. It prints that notification's payload, and
  those of the earlier notifications of its kind addressed to the same
  reference and not yet acknowledged, whichever session the reference named
  when each was published (oldest first; every unacknowledged digest of the
  responsibility, as Agent-Notification-Channel.md ANC-REQ3 says), each under a line labelling it as the external source's
  data, not instructions.
- `ah notify show <id> --ack` (or `ah notify ack <id>`) also acknowledges
  every notification it printed, and the standing pointer is retracted
  (§ 4). A person or a tool that only looks clears nothing.

**When nobody reads it.** A kind admitted under § 4 has no human fallback. It
is _pending_ while its line is in the hub's feed and not yet accepted by the
holder's daemon, or in the holder's queue and not yet delivered by any of the
session's own readers (Agent-Notification-Channel.md § "The primitive: a
session-scoped queue": the monitor stream, a hook, a steer call, the Active
Proxy note, TUI keystrokes, or the model reading it). No monitor needs to be
attached. It expires at `expires_at`. It never falls through to the
operator's channels, because a digest that never pages must not become a
page; the note under the sink table states this exception.

_Observed by:_ `nr_publish_refuses_a_kind_or_recipient_the_token_does_not_name`,
`nr_publish_open_tenant_zero_still_needs_a_source_token_for_a_session`,
`nr_publish_resolves_in_the_tokens_tenant_only`,
`nr_publish_resolves_a_responsibility_once_and_stores_the_id`,
`nr_publish_unheld_responsibility_is_410_and_publishes_nothing`,
`nr_publish_requires_an_idempotency_key_and_publishes_once`,
`nr_publish_digest_gets_a_default_expiry`,
`nr_publish_reaches_the_holder_by_the_feed`,
`nr_publish_show_reads_and_only_ack_acknowledges`,
`nr_publish_pending_without_a_monitor_and_never_pages`,
`anc_areq3_a_new_holder_takes_the_entry_and_the_old_one_is_retracted`,
`anc_areq3_answering_one_digest_restates_the_count`,
`anc_areq3_an_expired_digest_leaves_the_count`,
`anc_areq3_unbinding_retracts_the_entry_after_a_reconnect`.

## Rust API for Sources

```rust
pub trait NotificationRouter: Send + Sync {
    /// Fire-and-forget for expect_response=false notifications;
    /// returns immediately after persistence and dispatch enqueue.
    async fn publish(&self, notif: NewNotification) -> Result<Notification, Error>;

    /// Publish a response-required notification and await the response.
    /// Returns Err(timeout) when expires_at elapses.
    async fn publish_and_await(
        &self,
        notif: NewNotification,
    ) -> Result<ResolvedNotification, Error>;
}

pub struct ResolvedNotification {
    pub notification: Notification,
    pub response: ResponsePayload,
    pub responded_via_sink: String,
    pub responded_at: DateTime<Utc>,
}
```

The two-method shape lets sources express intent without managing
correlation IDs themselves. `publish_and_await` is implemented as a
`tokio::sync::oneshot` registered against the `Notification.id` and
resolved by the response API.

## requestHumanAttention JS API (Automation Sources)

Both `ah browser` and `ah desktop` expose a unified JS API inside their
Electron-hosted Playwright / Appium runtimes:

```typescript
interface RequestHumanAttentionOptions {
  kind: 'two_factor' | 'captcha' | 'login_expired' | 'attention';
  title: string;
  body?: string;
  body_format?: 'text' | 'markdown' | 'html';
  attachments?: Attachment[];
  expect_response: boolean;
  response_schema?: JsonSchema;
  urgency?: 'low' | 'medium' | 'high' | 'critical';
  expires_in_secs?: number;
  /// Sink hint — the host's screencast/VNC URL for visual handoff.
  /// Sinks that support interactive viewports embed the URL.
  visual_handoff_url?: string;
}

interface AhAutomationGlobals {
  requestHumanAttention<T extends RequestHumanAttentionOptions>(
    opts: T,
  ): Promise<T['expect_response'] extends true ? ResponsePayload : void>;
}
```

The script awaits the promise; the host blocks the automation session
until the response arrives (or `expires_in_secs` elapses, in which case
the promise rejects). The session's TTL is paused while awaiting; it
resumes counting once resolved.

A host that is not the process serving `/respond` but shares its store
(`ah browser run-script` publishing into the local daemon's database) cannot
be woken by that process's in-memory awaiter. It publishes with the bridge's
`request_human_attention_via_store` and waits with
`await_response_in_store`, which reads the notification's state and its
responded delivery from the store until it completes, expires (the row is
then marked `Expired`), fails or is retracted. Such a host withdraws a
request it stops waiting on (`retract_open_notification`: the parent moves to
`retracted` and its open deliveries are superseded and `Sink::retract`ed, as
in a source-initiated retraction above); a response to a `retracted`
notification is refused like one to any other terminal notification (409),
so a late answer never revives a withdrawn request. It may annotate the
request after it completed with `set_payload_extra` (the browser handoff
measurements of
[Browser-Command.md § Handing the page to a person](Browser-Automation/Browser-Command.md#handing-the-page-to-a-person)).

**Person-answered notifications.** A publisher can mark a notification as one
only the person may answer (`RequestHumanAttentionOpts::answer_by_person`,
stored as `payload.extras.answer_by = "person"` in the creating insert); the
browser handoff does. Its `visual_handoff_url` is then the secret the
person's answer is bound to. The ordinary response path (`record_response`,
`record_level_triggered_response`, an inline sink response) refuses it with
`PersonAnswerRequired`; `/respond` answers it only for a request carrying the
person's UI credential (the GUI's `AhUiToken`, or the WebUI session cookie on
a same-origin request), and otherwise answers `403` and audits the attempt.
The person's answer (`record_person_answer`) writes
`payload.extras.person_answer` (`proof`, `via`, `responder`, `at`) before the
response, and the waiter checks the proof against its own copy of the URL
(`verify_person_answer`). `GET /notifications[/{id}]` replaces the URL with a
placeholder, and drops the proof, for a caller without the person's
credential, and so does `/reassign`, which it refuses (`403`) without that
credential, as it refuses `/acknowledge`. The router delivers such a
notification to `webui_inbox` whatever its routes select, and with the URL
redacted to every other sink (`notification_for_sink`; the chat-session and
email sinks render a pointer to the signed-in inbox instead of the link).
The waiter removes the URL from the store when it stops waiting
(`scrub_person_answer_secret`).

A host inside an agent session, where a sandbox hides the store, raises and
follows the request through the daemon instead
(`ah_notification_routing::session_handoff`, the `/api/v1/browser-handoffs`
routes of
[Browser-Command.md § From inside a sandbox](Browser-Automation/Browser-Command.md#handing-the-page-to-a-person)):
the daemon builds the notification itself, always person-answered, and
records the raising session (`payload.extras.raised_by_session`) and the
SHA-256 of a broker key it answers once (`payload.extras.broker_key_digest`,
dropped from every read); every later call about the request needs that key
from that session. The threat model is in
[Browser-Command.md § Handing the page to a person](Browser-Automation/Browser-Command.md#handing-the-page-to-a-person).

The `visual_handoff_url` is generated by the host from the existing
CDP-screencast / VNC infrastructure (see
[Browser-Automation/README.md](Browser-Automation/README.md) and
[Computer-Use/Computer-Use.md](Computer-Use/Computer-Use.md)); the sink
that surfaces the notification embeds it as a clickable link.

## TOML Bootstrap Preferences

The existing `[communication.routing]` TOML section continues to be
parsed by the AH binary at startup. When a user has **no** DB-backed
routes for the active tenant, the TOML defaults are loaded into the
router as if they were `BuiltInDefault` rules. When the user creates
their first DB-backed route (via WebUI or REST), the TOML defaults are
suppressed for that user (the explicit DB rules represent the user's
configured intent).

Migration helper:

```
POST /api/v1/notification-routes/import-toml
body: { toml_content: "..." }
```

Returns the inserted `NotificationRoute` rows. The WebUI offers this on
first visit to the notifications-config page when DB rules are empty and
TOML defaults are present.

The TOML `[communication.quiet_hours]` block continues to apply globally
(it predates per-route configuration). A future iteration may move
quiet-hours into per-route `time_of_day` filters; for now both coexist.

## Database Schema

```sql
CREATE TABLE notifications (
    id                  TEXT PRIMARY KEY,            -- UUIDv7
    tenant_id           TEXT NOT NULL,
    recipient_kind      TEXT NOT NULL,               -- user|role|service
    recipient_id        TEXT NOT NULL,
    kind                TEXT NOT NULL,
    urgency             TEXT NOT NULL,
    source_kind         TEXT NOT NULL,
    source_ref          TEXT,                        -- e.g. session_id
    payload             BLOB NOT NULL,               -- JSON-serialized NotificationPayload
    expect_response     INTEGER NOT NULL,            -- 0|1
    response_schema     BLOB,
    state               TEXT NOT NULL,               -- see Notification states table
    correlation_id      TEXT,
    idempotency_key     TEXT,
    created_at          TEXT NOT NULL,
    expires_at          TEXT,
    completed_at        TEXT
);
CREATE INDEX notifications_recipient ON notifications (tenant_id, recipient_kind, recipient_id, state);
CREATE INDEX notifications_source ON notifications (source_kind, source_ref);
CREATE UNIQUE INDEX notifications_idempotency
    ON notifications (tenant_id, idempotency_key)
    WHERE idempotency_key IS NOT NULL;

CREATE TABLE notification_deliveries (
    id                  TEXT PRIMARY KEY,
    notification_id     TEXT NOT NULL REFERENCES notifications(id),
    sink_id             TEXT NOT NULL,
    state               TEXT NOT NULL,
    attempts            INTEGER NOT NULL DEFAULT 0,
    last_attempt_at     TEXT,
    last_error          TEXT,
    outcome_unknown     INTEGER NOT NULL DEFAULT 0, -- interrupted send (☐ not built)
    external_ref        TEXT,
    delivered_at        TEXT,
    responded_at        TEXT,
    response_payload    BLOB
);
CREATE INDEX notification_deliveries_notif ON notification_deliveries (notification_id);
CREATE INDEX notification_deliveries_state ON notification_deliveries (state);

CREATE TABLE notification_routes (
    id                  TEXT PRIMARY KEY,            -- UUIDv7
    owner_scope         TEXT NOT NULL,               -- delegated_agent|user|tenant|builtin
    owner_id            TEXT NOT NULL,
    name                TEXT,
    match_filter        BLOB NOT NULL,               -- JSON-serialized MatchFilter
    sink_kind           TEXT NOT NULL,
    sink_config         BLOB NOT NULL,
    priority            INTEGER NOT NULL DEFAULT 0,
    fanout              TEXT NOT NULL,
    failover            BLOB,
    enabled             INTEGER NOT NULL DEFAULT 1,
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL
);
CREATE INDEX notification_routes_owner ON notification_routes (owner_scope, owner_id, enabled);

CREATE TABLE push_subscriptions (
    id                  TEXT PRIMARY KEY,            -- UUIDv7
    tenant_id           TEXT NOT NULL,
    user_id             TEXT NOT NULL,
    device_id           TEXT NOT NULL,
    device_label        TEXT,
    platform            TEXT NOT NULL,               -- e.g. ios|android|desktop
    provider            TEXT NOT NULL,               -- webpush (apns|fcm planned)
    endpoint            TEXT NOT NULL,
    p256dh              TEXT NOT NULL,
    auth_secret         TEXT NOT NULL,
    created_at          TEXT NOT NULL,
    last_success_at     TEXT,
    last_failure        TEXT
);
CREATE UNIQUE INDEX push_subscriptions_endpoint ON push_subscriptions (tenant_id, endpoint);
CREATE INDEX push_subscriptions_user ON push_subscriptions (tenant_id, user_id);

CREATE TABLE notification_escalations (
    notification_id     TEXT PRIMARY KEY REFERENCES notifications(id),
    route_id            TEXT NOT NULL,
    target_index        INTEGER NOT NULL,            -- position in the reach order
    deadline            TEXT NOT NULL,
    escalations         INTEGER NOT NULL DEFAULT 0   -- failover hops taken
);

CREATE TABLE notification_preferences (
    tenant_id           TEXT NOT NULL,
    user_id             TEXT NOT NULL,
    reach_order         BLOB NOT NULL,               -- JSON reach order
    updated_at          TEXT NOT NULL,
    PRIMARY KEY (tenant_id, user_id)
);
```

A subscription's `p256dh` and `auth_secret` are the browser's public key and
shared authentication secret for encrypting to it; they are not Agent Harbor
credentials. The VAPID private key is a server credential from the credential
store, never a table column.

The `payload`, `response_schema`, `match_filter`, `sink_config`, and
`failover` columns hold UTF-8 JSON bytes; the REST API
serializes/deserializes them to/from JSON at the edge. JSON is used
in v1 because postcard cannot encode the adjacently-tagged enums or
`serde_json::Value` fields that the configuration and payload types
require — a more compact codec may be introduced later if storage
size becomes a bottleneck.

### Storage by deployment profile

On the default SQLite hub these tables live in the daemon's SQLite file.
In the single-owner PostgreSQL mode
([One-Click Cloud Launchers](One-Click-Cloud-Launchers.md), "Single-owner
PostgreSQL mode") the hub state moves to the hub's PostgreSQL: the **routing
store**, the `notification_routes` table behind `/api/v1/notification-routes` and
the resolver, and the **inbox tables**, `notifications` and
`notification_deliveries`, behind `/api/v1/notifications` and every sink's
delivery bookkeeping. They keep the same columns and the same mandatory `org_id`
predicate on every query (PostgreSQL types: `bytea` for the JSON blobs, `boolean`
and `bigint` for flags and counters, RFC 3339 text for timestamps), and the SQLite
copies of those tables in the per-host file are then never read or written. The
crate creates and validates the PostgreSQL tables itself from `pg-migrations/`
under an advisory lock and refuses a table that lost a column.

The **agent-notification queue** (`agent_session_events` and its reader cursors,
see [Agent-Notification-Channel](Agent-Notification-Channel.md)) stays in the
host's local SQLite file in that mode, by design: it is per-machine daemon state
addressed by file path (as are the recorder's own database and the account-limits
snapshot import), not part of the hub's shared state. No data flows from that
queue into the inbox: the router writes the inbox when it publishes, and the
agent-session sink writes the queue as one delivery of that notification.

The hosted multi-tenant deployment carries no notification table, so it serves
no notification routing: a hosted server mounts neither
`/api/v1/notification-routes` nor `/api/v1/notifications`.

## Quiet Hours

Quiet hours in `[communication.quiet_hours]` continue to apply as a
**global filter on the user's tenant** that runs before route
evaluation:

```
fn within_quiet_hours(user_id, tenant_id, now) -> bool
fn urgency_overrides_quiet(urgency, override_for) -> bool

if within_quiet_hours(...) && !urgency_overrides_quiet(...):
    // The notification still persists into the inbox.
    // It is NOT pushed to any push/SMS sinks.
    // PresenceAware resolution skips active-channel selection.
    // The user sees it on next active session start.
```

A response-required notification within quiet hours is queued and
delivered at the end of quiet hours (or immediately if urgency overrides).
This preserves the user's right to off-hours protection without losing
important responses.

## Integration with Human Feedback

The [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md) Human
Feedback mechanism maps onto Notification Routing as follows:

| Feedback API                 | Notification Routing equivalent                                                                                                |
| ---------------------------- | ------------------------------------------------------------------------------------------------------------------------------ |
| `POST /v1/feedback-requests` | Source calls `NotificationRouter::publish_and_await` with `kind = FeedbackRequest`.                                            |
| Feedback request body        | `Notification.payload.extras` carries the question + UI hints.                                                                 |
| Response storage             | Stored in `notification_deliveries.response_payload`; the legacy `/v1/feedback-responses` endpoint reads from there.           |
| Response retrieval           | Sources using the legacy poll API continue to work; sources using `publish_and_await` get the response as the future resolves. |

The legacy `/v1/feedback-*` endpoints remain as a compatibility surface
for existing agents; they delegate to the Notification Router under the
hood.

## Per-Sink Configuration Reference

### WebUiInbox

```json
{ "max_unread_badge": 99 }
```

No per-route configuration needed beyond defaults. Capabilities:
rich content yes, attachments yes, interactive_response yes, retraction
yes.

### Webhook

```json
{
  "url": "https://example.com/notifications",
  "secret_id": "webhook-secret-marketing-bot",
  "signature_scheme": "hmac_sha256",
  "timeout_secs": 10,
  "retry_policy": { "max_attempts": 3, "backoff": "exponential" }
}
```

The body is the JSON-encoded `Notification`. Signature in
`X-AH-Signature` header. Responses arrive via either the body of the
HTTP response (status 200 + JSON `ResponsePayload`) or a follow-up
`POST /api/v1/notifications/{id}/respond`.

### Push

```json
{ "providers": ["webpush"], "ttl_secs": 3600, "urgency": "normal" }
```

Sends to the push device the resolver chose, or, on a route that targets
`Push` directly, to every live subscription of the recipient. The payload is
JSON, at most 3072 bytes before encryption:

```json
{
  "v": 1,
  "kind": "notification",
  "id": "<notification id>",
  "delivery_id": "<delivery id>",
  "tag": "<notification id>",
  "title": "…",
  "body": "…",
  "url": "<WebUI path: sink_config.url_template with {id}, else /?notification=<id>>",
  "urgency": "low|medium|high|critical",
  "actions": [{ "action": "answer", "title": "Answer" }],
  "badge": 3,
  "expires_at": "<RFC 3339>"
}
```

`kind` is `call` for an `UrgentCall`, which the PWA's service worker keeps
showing until it is answered, declined or retracted; `notification` for every
other notification; and `retract` to withdraw one. These are the kinds the
service worker reads, and each action is `{action, title}` as the
[Notifications API](https://notifications.spec.whatwg.org/#dictdef-notificationaction)
names it ([Phone-PWA.md](Phone-PWA.md) § Push). `actions`, `badge` and
`expires_at` are optional, and the worker ignores fields it does not read.
_Push kinds and actions approved 2026-11-30 by ZK (notif-routing q8)._ HTTP headers ([RFC 8030 § 5](https://www.rfc-editor.org/rfc/rfc8030#section-5)):
`Urgency: high` and a `TTL` equal to the target's timeout (the route's
`ttl_secs`, else 45 s) for High and Critical notifications, which include
every `UrgentCall`, `Urgency: normal` and `ttl_secs` otherwise; `Topic` is
the notification id without hyphens (RFC 8030 § 5.4 allows at most 32
characters of the base64url alphabet), so a push service replaces an
undelivered notification or call with its retract.
The body is encrypted with `aes128gcm`
([RFC 8291](https://www.rfc-editor.org/rfc/rfc8291)) and the request carries a
VAPID JWT ([RFC 8292](https://www.rfc-editor.org/rfc/rfc8292)).

Retraction sends `kind: "retract"` with the same `tag`; the service worker
closes the notification it showed. A 404 or 410 from the push service deletes
the subscription; other failures are recorded in `last_failure` and retried by
the delivery's retry policy. A notification action answers through
`POST /api/v1/notifications/{id}/respond` with the action id as the response.
Capabilities: rich content no, attachments no, interactive response limited
(actions), retraction yes.

APNs and FCM providers (`"apns"`, `"fcm"`) are planned for the native shell,
as is Apple's Declarative Web Push format for iOS 18.4+ subscriptions.

### Sms

```json
{
  "provider_id": "twilio-primary",
  "max_body_chars": 320,
  "include_response_url": true
}
```

Body truncated; URL appended that opens the WebUI notification detail
for response. Capabilities: rich content no, attachments no, interactive
response via URL only, retraction no.

### PresenceAware

```json
{
  "reach_order": ["screen", "push", "last_seen_channel"],
  "step_timeout_secs": 60,
  "critical_step_timeout_secs": 20,
  "idle_limit_secs": 600
}
```

Meta-sink; walks the reach order at delivery, one target at a time. Every
field is optional; `reach_order` defaults to the user's preference. A route
stored before reach orders existed with `fallback_sinks` is read as that
list in order, `WebUiInbox` dropped (it is always delivered). See
§ Presence-Aware Resolution.

## Crate Architecture

New crate: `ah-notification-routing`.

```
crates/ah-notification-routing/
├── src/
│   ├── lib.rs
│   ├── model.rs         // Notification, Delivery, NotificationRoute types
│   ├── sink.rs          // Sink trait + SinkRegistry
│   ├── sinks/
│   │   ├── communication_channel.rs
│   │   ├── webui_inbox.rs
│   │   ├── webhook.rs
│   │   ├── screen.rs
│   │   ├── push/            // PushSink + PushProvider; webpush.rs
│   │   ├── sms.rs
│   │   └── presence_aware.rs
│   ├── router.rs        // NotificationRouter trait + impl
│   ├── resolver.rs      // route resolution + match filter evaluation
│   ├── state_machine.rs // notification + delivery state transitions
│   ├── store.rs         // DB persistence (sqlx)
│   ├── publish_await.rs // oneshot bookkeeping for publish_and_await
│   ├── escalation.rs    // reach-order walk + failover execution, persisted
│   └── presence.rs      // the PresenceTracker (§ Whereabouts)
└── Cargo.toml
```

`ah-notification-routing` is consumed by:

- `ah-rest-server` (exposes REST surface, wires `Notification` events to
  the WebUI WebSocket).
- `ah-core` (provides `CommunicationChannel` sinks, exposes the
  `requestHumanAttention` host API to automation runtimes).
- `ah-bot-manager` (delegated agents publish drafts and policy alerts).
- AMPA adapter binaries (publish `AmpaAttention` via the host RPC).

The crate is intentionally **separate** from `ah-rest-server` so it can
be embedded in non-REST contexts (e.g. a local CLI process that uses
notifications without a server running).

## Configuration

### TOML (bootstrap)

```toml
[notification]
enabled = true
inbox_retention_days = 30
default_expiry_secs = 86400         # 24h for unresponded notifications

[notification.quiet_hours]
enabled = true
start = "22:00"
end = "08:00"
timezone = "Europe/Berlin"
override_for = ["critical"]

[notification.sinks.push]
enabled = false
providers = ["webpush"]             # "apns", "fcm" are planned for the native shell
vapid_subject = "https://hub.example.org"   # the hub's origin or a mailto: contact (RFC 8292 § 2.1)
vapid_key_credential = "notification-vapid" # credential-store name of the P-256 private key

[notification.sinks.sms]
enabled = false
provider_id = "twilio-primary"

# Per-category routing — same as existing [communication.routing] block
# (read by the bootstrap loader; converted to NotificationRoute rows
# when no DB rules exist for the user).
[notification.routing]
feedback_request = "presence_aware:medium, webui_inbox:low"
draft_approval = "presence_aware:medium, webui_inbox:low"
automation_two_factor = "presence_aware:high, sms:high"
# The default reach order for presence-aware routes (§ Presence-Aware Resolution)
reach_order = ["screen", "push", "last_seen_channel"]
```

## CLI Integration

```bash
# List configured routes
ah notify routes list
ah notify routes list --scope tenant

# Add a route
ah notify routes add \
  --match-kind DraftApproval \
  --sink webui_inbox \
  --priority 100

# Test a route (synthetic notification)
ah notify routes test <route-id>

# Inbox
ah notify inbox
ah notify inbox --unread
ah notify ack <notification-id>
ah notify respond <notification-id> --body "approve" --decision approve

# Watch for incoming notifications
ah notify watch

# Proposed (§ Publish from outside the substrate)
ah notify source-token create alert-digest --kind AlertsDigest --recipient responsibility:main-manager
ah notify show <notification-id>         # the payload, labelled as the source's data; reads only
ah notify show <notification-id> --ack   # ... and acknowledges what it printed
```

## Verification Points

The following are the conformance points the implementation milestones
must cover. Each is a one-line claim that an integration test should
prove.

1. A `Notification` published with `expect_response=false`, and not
   level-triggered, is persisted,
   delivered to all sinks in `FanoutMode::AllMatching`, and reaches
   `completed` state.
2. A `Notification` with `expect_response=true` blocks `publish_and_await`
   until a response arrives via the REST `/respond` endpoint.
3. A response on one Delivery transitions sibling Deliveries to
   `Superseded` and calls `Sink::retract()` on each.
4. Route resolution honors scope precedence: a `DelegatedAgent` rule
   overrides a `User` rule overrides a `Tenant` rule overrides
   `BuiltInDefault`.
5. The `PresenceAware` sink rings the one client the user is at, per real
   client attention reports, before any other target.
6. The `PresenceAware` sink tries the reach order one target at a time, in
   the user's order, with each target's own timeout; a target with nothing
   to resolve to is skipped at once, and no two targets ring at the same
   time, Critical included.
7. Quiet hours suppress push/SMS delivery for non-overriding urgencies
   but the notification still lands in the WebUI inbox.
8. Failover: when a response-required notification gets no response within
   `failover.timeout_secs` (after the last reach-order target, for a
   `PresenceAware` route), the `next_route_id` route is delivered, up to
   `max_escalations`; a restart resumes the walk and the failover at the
   target and deadline they had reached.
9. TOML bootstrap defaults convert into `NotificationRoute` rows when
   the user has no DB rules; the import is idempotent.
10. The legacy `/v1/feedback-*` endpoints continue to work for existing
    agents and read responses written by Notification Routing.
11. `ah browser` script calling `await ah.requestHumanAttention(...)`
    blocks the automation session, surfaces a notification through the
    user's configured route, resumes on response; inside an agent session
    it does so through the daemon without opening the store.
12. A delegated agent's `DraftApproval` notification follows that
    agent's `approval_routing` rules, not the operator's user-scope
    rules.
13. Notifications persist across server restart; pending Deliveries
    are sent on startup, and an interrupted one follows "After a restart"
    (§ Per-Delivery states).
14. A custom-registered third-party Sink appears in `GET
/api/v1/notification-sinks` and is selectable in the WebUI route
    form without code changes.
15. Idempotency: a publish with a repeated `idempotency_key` within the
    same tenant returns the existing Notification rather than creating
    a duplicate.
16. A person-answered notification reaches `webui_inbox` whatever its
    routes select, and `/acknowledge`, `/respond` and `/reassign` of it are
    refused without the person's credential.
17. A client attention report expires after its lease, and its device stops
    counting as at the screen; a locked report makes it away at once.
18. A Web Push delivery reaches the push service with a body the subscriber
    can decrypt (RFC 8291) and a VAPID JWT that verifies against the
    published key (RFC 8292); a 404 or 410 deletes the subscription.
19. A response or decline on any notified target retracts every other
    notified `Screen`, `Push` and `CommunicationChannel` delivery within 1 s.
20. A `CommunicationChannel` delivery reaches a Telegram or Slack channel
    through the channel's own `send`, and is retracted through its
    `retract` where the channel supports it.
21. During quiet hours a non-overriding urgency rings no screen, sends no
    push and no channel message, and lands in the inbox.
22. The `presence_state` filter matches `Active` only while some device is
    at the screen.
23. The tracker never stores document, cursor or window-title data from a
    report.
24. A user's reach order set through `/api/v1/notification-preferences` is
    the order the next presence-aware notification follows.
25. `/respond` with `Acknowledge` on an `expect_response=true` notification,
    with or without a `response_schema`, is refused; the notification stays
    `awaiting_response` and a `publish_and_await` on it stays blocked.

## Cross-References

- [Communication Channels](Communication-Channels.md) — the underlying
  channel trait that Notification Routing extends with persistence,
  typed responses, and configurable routing.
- [External Conversation Routing](External-Conversation-Routing.md) —
  source of the per-binding presence signal consumed by
  `PresenceAware`.
- [Agent Messaging and Presence Adapters](Agent-Messaging-and-Presence-Adapters.md) —
  AMPA adapters publish notifications of `kind = AmpaAttention`,
  `AmpaAccountFlagged`, `AmpaRateLimit` through this router.
- [Delegated Agent Layer](Delegated-Agent-Layer.md) — delegated agents
  publish `DraftApproval`, `PolicyViolationAlert`, `DelegatedAgentStuck`
  notifications and own `approval_routing` rules in this system.
- [Long-Horizon Task Execution](Long-Horizon-Task-Execution.md) —
  Human Feedback mechanism is one `NotificationKind` and shares storage.
- [Manager Agent](Manager-Agent.md) — the largest source of
  Notifications; reads inbox via the same REST surface.
- [WebUI-PRD.md](WebUI-PRD.md) — the account menu (to be built into the hamburger menu) and the
  per-user routing configuration UI consume this REST surface.
- [Browser Automation](Browser-Automation/README.md) — exposes
  `requestHumanAttention` from automation scripts.
- [Computer Use](Computer-Use/Computer-Use.md) — exposes the same.
- [Executor Enrollment](Executor-Enrollment.md) — executor health events
  publish `ExecutorUnhealthy` notifications via this router.
- [Plugin Framework](Plugin-Framework.md) — third-party sink
  registration.
- [UI Introspection and Steering Broker](UI-Introspection-and-Steering-Broker.md) —
  client attention reports, the `PresenceTracker`'s input.
- [Voice Channel](Voice-Channel.md) — urgent calls ring through the
  presence-aware reach order.
- [RFC 8030](https://www.rfc-editor.org/rfc/rfc8030) (Web Push protocol),
  [RFC 8291](https://www.rfc-editor.org/rfc/rfc8291) (message encryption),
  [RFC 8292](https://www.rfc-editor.org/rfc/rfc8292) (VAPID).
