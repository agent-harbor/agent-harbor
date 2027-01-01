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
pub mod agent_event_pointer;
pub mod agent_event_queue;
pub mod agent_injection;
pub mod agent_session_anti_halting;
pub mod agent_session_channel;
pub mod agent_session_completion;
pub mod agent_session_duties;
pub mod agent_session_handover;
pub mod agent_session_inbound;
pub mod agent_session_operator_tool;
pub mod agent_session_overload_resume;
pub mod agent_session_presence;
pub mod agent_session_producers;
pub mod agent_session_records;
pub mod agent_session_safety_prompt;
pub mod agent_session_workflow;
pub mod attention_handlers;
pub mod builtin;
pub mod drain_endpoint;
pub mod escalation;
pub mod fan_out_parent;
pub mod handlers;
pub mod model;
pub mod person_answer;
pub(crate) mod postgres_inbox;
pub mod postgres_routes;
pub mod preference_handlers;
pub mod presence;
pub mod publish_await;
pub mod push_handlers;
pub mod queue_forward;
pub mod queue_signal;
pub mod reach;
pub mod reaper;
pub mod request_attention;
pub mod resolver;
pub mod router;
pub mod screen_handlers;
pub mod session_handoff;
pub mod session_reader;
pub mod sink;
pub mod sinks;
pub mod source_publish;
pub mod state_machine;
pub mod store;

pub use agent_admission::{AdmissionAllowlist, AdmissionClass, AdmissionError};
pub use agent_event::{
    EventId, EventKind, EventKindError, EventSeverity, NO_EVENT_SEEN, NewEvent, NotificationEvent,
    SupersessionKind,
};
pub use agent_event_pointer::{
    MAX_POINTER_ID_CHARS, PointerId, PointerIdError, Responder, shell_quoted_path,
};
pub use agent_event_queue::{
    AgentEventQueue, BatchClaim, ClaimOutcome, Drained, QueueError, RETRACTED_REPLACED,
    RETRACTION_SOURCE, ReaderPeek, Retraction, SESSION_DELETION_SOURCE, Supersession,
};
pub use agent_injection::{
    InjectionClaim, InjectionClaimer, InjectionReader, InjectionRoute, PeekFailure, PeekedBatch,
    SessionQueueError, SessionQueueLookup, open_session_queue, resolve_session_queue_in,
};
pub use agent_session_anti_halting::{
    AntiHaltingChannel, BehaviourOutcome, EVIDENCE_SHOW_COMMAND, InvestigationVerdict,
    LOOP_DETECTED, LadderOutcome, PROCESS_TIMEOUT, PROXY_SILENCE, ProductionProxySilenceNotifier,
    ProxySilence, ProxySilenceNotifier, ReminderPublished, STALL_CONCLUDED, SilencePublished,
    THINKING_STALL, behaviour_correlation_id, behaviour_event, behaviour_summary,
    evidence_follow_up, investigation_verdict_event, investigation_verdict_summary,
    loop_detected_kind, process_timeout_event, process_timeout_kind, process_timeout_summary,
    proxy_silence_correlation_id, proxy_silence_event, proxy_silence_kind, proxy_silence_summary,
    register_anti_halting_producer, register_proxy_silence_producer, stall_concluded_event,
    stall_concluded_kind, stall_concluded_summary, stall_correlation_id, thinking_stall_kind,
};
pub use agent_session_channel::{AGENT_DELIVERING_READERS, session_has_active_channel};
pub use agent_session_completion::{
    COMPLETION_CRITERIA_SOURCE, COMPLETION_UNMET, completion_unmet_event, completion_unmet_kind,
    register_completion_unmet_producer,
};
pub use agent_session_duties::{
    ALERTS_DIGEST, DigestCondition, DutyError, HolderFeed, RESPONSIBILITY_DUTY_SOURCE,
    StandingDigest, StandingOutcome, alerts_digest_kind, apply_standing_digest,
    digest_correlation_id, digest_reference, register_responsibility_duty_producers,
    responsibility_duty_queue, standing_digest_follow_up, standing_digest_for,
    standing_digest_summary,
};
pub use agent_session_handover::{
    COMMAND_RETURNED, CommandReturn, ReturnedHow, command_returned_correlation_id,
    command_returned_event, command_returned_kind, command_returned_summary,
    register_command_returned_producer,
};
pub use agent_session_inbound::{
    AnsweredFeedback, AnsweredNotification, FEEDBACK_RESPONDED, INBOUND_MESSAGE_SOURCE,
    InboundPublishError, MANAGER_CORRECTED, ManagerCorrection, MessageSender,
    NOTIFICATION_RESPONDED, SESSION_MESSAGED, SessionMessage, feedback_responded_event,
    feedback_responded_kind, feedback_show_command, inbound_message_publisher,
    manager_corrected_event, manager_corrected_kind, notification_reply_command,
    notification_responded_event, notification_responded_kind, publish_response_to_raising_session,
    raising_session, register_inbound_message_producers, session_delivery_command,
    session_messaged_event, session_messaged_kind,
};
pub use agent_session_operator_tool::{
    CheckedOperatorToolNotification, FLEET_ASK_ANSWERED, FLEET_ASK_COMMENTED, FLEET_ASK_TRIAGE,
    OPERATOR_TOOL_KINDS, OPERATOR_TOOL_SOURCE, OperatorToolNotification, OperatorToolRefusal,
    PublishedOperatorToolNotification, check_operator_tool_notification, operator_tool_queue,
    publish_operator_tool_notification, register_operator_tool_producers,
};
pub use agent_session_overload_resume::{
    OVERLOAD_RESUME_EXHAUSTED, OverloadResumeExhausted, overload_resume_exhausted_correlation_id,
    overload_resume_exhausted_event, overload_resume_exhausted_kind,
    overload_resume_exhausted_summary, register_overload_resume_producer,
};
pub use agent_session_presence::{
    MONITOR_DELIVERED_READER, MONITOR_PRESENCE_HEARTBEAT, MONITOR_PRESENCE_TTL, MONITOR_READER,
    MonitorObservation, MonitorPresence, PresenceRecord, open_read_only_pool,
};
pub use agent_session_producers::{
    AgentSessionProgress, ArtifactName, ArtifactNameError, ConfirmationClaim, ConfirmationRefusal,
    ConfirmationWorkspace, ConfirmedArtifact, DEFAULT_SLOW_THRESHOLD, FinishedRun, ISSUE_CONFIRMED,
    ISSUES_DIR, MILESTONES_DIR, OPERATOR_DELETION_SOURCE, OperatorDeletion, RateLimitWaitGate,
    ReportedOutcome, ResolvedSlowThreshold, RunStep, RunTally, SESSION_FINISHED, SESSION_SLOW,
    SLOW_THRESHOLD_ENV, SLOW_THRESHOLD_KEY, SLOW_THRESHOLD_PER_COMMAND_KEY, SlowThresholdInputs,
    TerminalOutcome, ThresholdError, ThresholdSource, VerifiedConfirmation, VerifiedWithdrawal,
    WithdrawalRefusal, WorkerVerdict, artifact_path, confirmation_follow_up, confirmation_summary,
    executive_summary_of, finished_summary, human_duration, issue_confirmed_event,
    issue_confirmed_kind, one_bounded_line, operator_deletion_publisher,
    register_issue_confirmed_producer, register_m3_producers, report_command,
    resolve_slow_threshold, session_finished_kind, session_slow_kind, slow_summary,
    spawn_announcement, verify_confirmation, verify_withdrawal,
};
pub use agent_session_records::{
    AgentSessionRecords, ResolvedAgentSession, STATUS_FINISHED, STATUS_RECLAIMED, SessionLifecycle,
    SessionRecordError, SqliteAgentSessionRecords, lifecycle_of_status,
};
pub use agent_session_safety_prompt::{
    GateRefusal, ParkedSafetyPrompt, ProductionSafetyPromptNotifier, RecordingSafetyPromptNotifier,
    SAFETY_PROMPT_PARKED, SafetyPromptNotifier, register_safety_prompt_producer,
    safety_prompt_correlation_id, safety_prompt_parked_event, safety_prompt_parked_follow_up,
    safety_prompt_parked_kind, safety_prompt_parked_summary,
};
pub use agent_session_workflow::{
    LandedMilestone, WORKFLOW_MILESTONE_LANDED, milestone_landed_event, milestone_status_command,
    register_workflow_milestone_producer, workflow_milestone_landed_kind,
};
pub use attention_handlers::{
    ATTENTION_LEASE_SECS, ATTENTION_REPORT_EVERY_SECS, AttentionApiState, attention_router,
};
pub use builtin::{BUILTIN_OWNER_ID, BUILTIN_TENANT_ID, builtin_routes};
pub use escalation::{DEFAULT_ESCALATION_INTERVAL, Escalator};
pub use fan_out_parent::{
    Child, ChildReaping, ChildRelease, ChildSessionStatus, ChildState, FanOutParent,
};
pub use handlers::{
    CallingUser, NotificationApiState, NotificationRoutesState, OwnNotificationsOnly, TenantId,
    notifications_router, router as routes_router, validate_response_payload,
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
pub use person_answer::{
    ANSWER_BY_EXTRAS_KEY, ANSWER_BY_PERSON, PERSON_ANSWER_EXTRAS_KEY, PersonAnswerError,
    PersonAnswerVia, PersonCredential, VISUAL_HANDOFF_URL_EXTRAS_KEY, notification_for_sink,
    person_answer_proof, record_person_answer, redact_person_only_extras, requires_person_answer,
    scrub_person_answer_secret, verify_person_answer,
};
pub use preference_handlers::{PreferenceApiState, preferences_router};
pub use presence::{
    ChannelPresence, ClientAttention, HubPresenceTracker, InMemoryScreens, PresenceTracker,
    ScreenTarget,
};
pub use publish_await::{AwaitCancellation, AwaitOutcome, PendingAwaitRegistry};
pub use push_handlers::{PushApiState, push_router};
pub use queue_forward::{
    DAEMON_WRITE_BUDGET, ForwardUnavailable, QUEUE_WRITE_PROTOCOL_VERSION, QueueWrite,
    QueueWriteForwarder, QueueWriteReply, QueueWriteRequest, RefusalKind, execute_queue_write,
};
pub use reach::{
    CHANNEL_SINK_PREFIX, ReachEntry, ReachOrderError, ReachTarget, SCREEN_SINK_ID,
    parse_reach_order,
};
pub use reaper::{DEFAULT_REAPER_INTERVAL, TtlReaper};
pub use request_attention::{
    AmpaAttentionOpts, AmpaRateLimitOpts, AttentionKind, DesktopAttentionOpts,
    DesktopHandoffUrlResolver, RequestHumanAttentionOpts, SessionTtlGuard, ampa_publish_rate_limit,
    ampa_request_human_attention, build_ampa_new_notification, build_ampa_rate_limit_notification,
    build_new_notification, desktop_request_human_attention, request_human_attention,
    request_human_attention_via_store, request_human_attention_via_store_with_extras,
};
pub use resolver::{ResolverError, RouteResolver, match_filter};
pub use router::{
    BasicNotificationRouter, DEFAULT_AWAIT_TIMEOUT, DEFAULT_STORE_POLL_INTERVAL,
    LevelTriggeredOutcome, NotificationRouter, ResolvedNotification, RouterError,
    await_response_in_store, publish_with, record_level_triggered_response, record_response,
    retract_open_notification, retract_siblings,
};
pub use screen_handlers::{ScreenApiState, screen_router};
pub use sink::{Sink, SinkError, SinkRegistry};
pub use sinks::push::{
    PUSH_SINK_ID, PushError, PushMessage, PushProvider, PushSendOutcome, PushSink, WebPushProvider,
    webpush_crypto,
};
pub use sinks::screen::{DEFAULT_RING_SECS, Ring, ScreenEvent, ScreenHub, ScreenSink};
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
pub use source_publish::{
    OperatorCredential, SOURCE_TOKEN_HEADER, SessionRecipientResolver, SessionRefusal,
};
pub use state_machine::{
    delivery_transition_allowed, is_terminal_delivery, is_terminal_notification,
    notification_transition_allowed,
};
pub use store::{
    DEFAULT_LIST_LIMIT, EscalationRow, ListNotificationsFilters, ListRoutesFilter,
    MIGRATION_0002_SQL, NewPushSubscription, NotificationStore, PushRegistration, PushSubscription,
    StoreError,
};
pub use store::{NewSourceToken, SourceToken, SourceTokenCreation};
