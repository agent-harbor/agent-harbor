// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Notification Routing subsystem for Agent Harbor.
//!
//! Through Milestone A.7 of `Notification-Routing.milestones.org`:
//! the data model, sqlx-backed persistence, REST CRUD for routes,
//! `Sink` trait + registry, all five built-in sinks (WebUI inbox,
//! chat-session, email, webhook, SMS), the full resolver + fanout
//! selection, the response state machine (`/respond`, `/reassign`,
//! `publish_and_await` via tokio oneshot), per-route `sink_config`
//! plumbing through `Sink::deliver`, and the TTL reaper that expires
//! `expires_at`-bound notifications.
//!
//! A.7 completes the built-in sink set:
//!   * `WebhookSink` POSTs the JSON-encoded Notification with an
//!     `X-AH-Signature: <hex hmac_sha256>` header, retries 5xx /
//!     timeouts per the per-route retry policy, and surfaces a
//!     synchronous `ResponsePayload` in the response body through
//!     `DeliveryReceipt::inline_response` so `publish_and_await`
//!     resolves without an out-of-band `/respond`.
//!   * `SmsSink` delivers via a pluggable `SmsProvider`; the
//!     reference `TwilioProvider` talks to Twilio's REST API.  Tests
//!     use `TestSmsProvider` to avoid hitting real carriers.
//!
//! See [`Notification-Routing.md`] for the architecture overview.
//!
//! [`Notification-Routing.md`]: https://github.com/agent-harbor/agent-harbor/blob/main/specs/Notification-Routing.md

pub mod agent_admission;
pub mod agent_event;
pub mod agent_event_queue;
pub mod agent_session_producers;
pub mod agent_session_records;
pub mod builtin;
pub mod fan_out_parent;
pub mod handlers;
pub mod model;
pub mod publish_await;
pub mod reaper;
pub mod request_attention;
pub mod resolver;
pub mod router;
pub mod sink;
pub mod sinks;
pub mod state_machine;
pub mod store;

pub use agent_admission::{AdmissionAllowlist, AdmissionClass, AdmissionError};
pub use agent_event::{
    EventId, EventKind, EventKindError, EventSeverity, NO_EVENT_SEEN, NewEvent, NotificationEvent,
};
pub use agent_event_queue::{AgentEventQueue, Drained, QueueError, RETRACTION_SOURCE, Retraction};
pub use agent_session_producers::{
    AgentSessionProgress, ArtifactName, ArtifactNameError, ConfirmationClaim, ConfirmationRefusal,
    ConfirmationWorkspace, ConfirmedArtifact, DEFAULT_SLOW_THRESHOLD, FinishedRun, ISSUE_CONFIRMED,
    ISSUES_DIR, MILESTONES_DIR, ReportedOutcome, ResolvedSlowThreshold, RunStep, RunTally,
    SESSION_FINISHED, SESSION_SLOW, SLOW_THRESHOLD_ENV, SLOW_THRESHOLD_KEY,
    SLOW_THRESHOLD_PER_COMMAND_KEY, SlowThresholdInputs, TerminalOutcome, ThresholdError,
    ThresholdSource, VerifiedConfirmation, VerifiedWithdrawal, WithdrawalRefusal, WorkerVerdict,
    artifact_path, confirmation_follow_up, confirmation_summary, executive_summary_of,
    finished_summary, human_duration, issue_confirmed_event, issue_confirmed_kind,
    one_bounded_line, register_issue_confirmed_producer, register_m3_producers, report_command,
    resolve_slow_threshold, session_finished_kind, session_slow_kind, slow_summary,
    spawn_announcement, verify_confirmation, verify_withdrawal,
};
pub use agent_session_records::{
    AgentSessionRecords, ResolvedAgentSession, STATUS_FINISHED, STATUS_RECLAIMED, SessionLifecycle,
    SessionRecordError, SqliteAgentSessionRecords, lifecycle_of_status,
};
pub use builtin::{BUILTIN_OWNER_ID, BUILTIN_TENANT_ID, builtin_routes};
pub use fan_out_parent::{
    Child, ChildReaping, ChildRelease, ChildSessionStatus, ChildState, FanOutParent,
};
pub use handlers::{
    CallingUser, NotificationApiState, NotificationRoutesState, TenantId, notifications_router,
    router as routes_router, validate_response_payload,
};
pub use model::{
    Attachment, AttachmentSource, ContentFormat, Delivery, DeliveryId, DeliveryReceipt,
    DeliveryState, DraftDecision, FailoverChain, FanoutMode, MatchFilter, NewNotification,
    NewNotificationRoute, Notification, NotificationId, NotificationKind, NotificationKindMatcher,
    NotificationPayload, NotificationRecipient, NotificationRoute, NotificationRoutePatch,
    NotificationSource, NotificationState, OwnerId, OwnerScope, PresenceStateMatcher,
    RecipientMatcher, ResponsePayload, RouteId, SinkCapabilities, SinkKind, SourcePatternMatcher,
    TimeWindow, Trust, Urgency,
};
pub use publish_await::{AwaitCancellation, AwaitOutcome, PendingAwaitRegistry};
pub use reaper::{DEFAULT_REAPER_INTERVAL, TtlReaper};
pub use request_attention::{
    AmpaAttentionOpts, AmpaRateLimitOpts, AttentionKind, DesktopAttentionOpts,
    DesktopHandoffUrlResolver, RequestHumanAttentionOpts, SessionTtlGuard, ampa_publish_rate_limit,
    ampa_request_human_attention, build_ampa_new_notification, build_ampa_rate_limit_notification,
    build_new_notification, desktop_request_human_attention, request_human_attention,
};
pub use resolver::{ResolverError, RouteResolver, match_filter};
pub use router::{
    BasicNotificationRouter, DEFAULT_AWAIT_TIMEOUT, LevelTriggeredOutcome, NotificationRouter,
    ResolvedNotification, RouterError, publish_with, record_level_triggered_response,
    record_response, retract_siblings,
};
pub use sink::{Sink, SinkError, SinkRegistry};
pub use sinks::{
    AGENT_SESSION_SINK_ID, ActiveSession, AgentSessionDispatch, AgentSessionSink, AttachedMonitor,
    CHAT_SESSION_SINK_ID, ChatSessionDispatch, ChatSessionSink, DispatchError, EMAIL_SINK_ID,
    EmailDispatchError, EmailSendDispatch, EmailSendReceipt, EmailSink, InjectedMessage,
    MessageRef, OutboundEmailMessage, ProductionAgentSessionDispatch,
    ProductionChatSessionDispatch, ProductionEmailDispatch, SIGNATURE_HEADER, SMS_SINK_ID,
    SmsProvider, SmsProviderError, SmsReceipt, SmsSink, TestAgentSessionDispatch,
    TestChatSessionDispatch, TestEmailDispatch, TestSmsProvider, TwilioProvider, WEBHOOK_SINK_ID,
    WEBUI_INBOX_SINK_ID, WebUiInboxSink, WebhookBackoff, WebhookRetryPolicy, WebhookSink,
    WebhookSinkConfig, compose_sms_body, compute_signature, event_kind_for,
};
pub use state_machine::{
    delivery_transition_allowed, is_terminal_delivery, is_terminal_notification,
    notification_transition_allowed,
};
pub use store::{
    DEFAULT_LIST_LIMIT, ListNotificationsFilters, ListRoutesFilter, MIGRATION_0002_SQL,
    NotificationStore, StoreError,
};
