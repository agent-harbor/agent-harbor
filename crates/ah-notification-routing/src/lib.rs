// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Notification Routing subsystem for Agent Harbor.
//!
//! Through Milestone A.5 of `Notification-Routing.milestones.org`:
//! the data model, sqlx-backed persistence for `notification_routes`,
//! `notifications`, and `notification_deliveries`, the migration that
//! creates the three tables, the CRUD REST handlers behind
//! `/api/v1/notification-routes`, the [`Sink`] trait + [`SinkRegistry`],
//! the [`WebUiInboxSink`] implementation, the
//! [`BasicNotificationRouter`] backed by the full
//! DelegatedAgent → User → Tenant → BuiltInDefault [`RouteResolver`], the
//! shipped [`builtin::builtin_routes`] defaults, the
//! publish / list / acknowledge REST handlers behind
//! `/api/v1/notifications`, the [`ChatSessionSink`] (A.4) backed by
//! the pluggable [`ChatSessionDispatch`] trait, and the [`EmailSink`]
//! (A.5) backed by the pluggable [`EmailSendDispatch`] trait.
//!
//! Out of scope (later milestones):
//!   * Response state machine + retraction + `publish_and_await` (A.6).
//!   * Webhook + SMS sinks (A.7).
//!
//! See [`Notification-Routing.md`] for the architecture overview.
//!
//! [`Notification-Routing.md`]: https://github.com/agent-harbor/agent-harbor/blob/main/specs/Public/Notification-Routing.md

pub mod builtin;
pub mod handlers;
pub mod model;
pub mod resolver;
pub mod router;
pub mod sink;
pub mod sinks;
pub mod state_machine;
pub mod store;

pub use builtin::{BUILTIN_OWNER_ID, BUILTIN_TENANT_ID, builtin_routes};
pub use handlers::{
    CallingUser, NotificationApiState, NotificationRoutesState, TenantId, notifications_router,
    router as routes_router,
};
pub use model::{
    Attachment, AttachmentSource, ContentFormat, Delivery, DeliveryId, DeliveryReceipt,
    DeliveryState, DraftDecision, FailoverChain, FanoutMode, MatchFilter, NewNotification,
    NewNotificationRoute, Notification, NotificationId, NotificationKind, NotificationKindMatcher,
    NotificationPayload, NotificationRecipient, NotificationRoute, NotificationRoutePatch,
    NotificationSource, NotificationState, OwnerId, OwnerScope, PresenceStateMatcher,
    RecipientMatcher, ResponsePayload, RouteId, SinkCapabilities, SinkKind, SourcePatternMatcher,
    TimeWindow, Urgency,
};
pub use resolver::{ResolverError, RouteResolver, match_filter};
pub use router::{
    BasicNotificationRouter, NotificationRouter, ResolvedNotification, RouterError, publish_with,
};
pub use sink::{Sink, SinkError, SinkRegistry};
pub use sinks::{
    ActiveSession, CHAT_SESSION_SINK_ID, ChatSessionDispatch, ChatSessionSink, DispatchError,
    EMAIL_SINK_ID, EmailDispatchError, EmailSendDispatch, EmailSendReceipt, EmailSink,
    InjectedMessage, MessageRef, OutboundEmailMessage, ProductionChatSessionDispatch,
    ProductionEmailDispatch, TestChatSessionDispatch, TestEmailDispatch, WEBUI_INBOX_SINK_ID,
    WebUiInboxSink,
};
pub use store::{
    DEFAULT_LIST_LIMIT, ListNotificationsFilters, ListRoutesFilter, NotificationStore, StoreError,
};
