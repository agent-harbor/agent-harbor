// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Notification Routing subsystem for Agent Harbor.
//!
//! Through Milestone A.2 of `Notification-Routing.milestones.org`:
//! the data model, sqlx-backed persistence for `notification_routes`,
//! `notifications`, and `notification_deliveries`, the migration that
//! creates the three tables, the CRUD REST handlers behind
//! `/api/v1/notification-routes`, the [`Sink`] trait + [`SinkRegistry`],
//! the [`WebUiInboxSink`] implementation, the
//! [`BasicNotificationRouter`] (default-to-WebUiInbox path), and the
//! publish / list / acknowledge REST handlers behind
//! `/api/v1/notifications`.
//!
//! Out of scope (later milestones):
//!   * Full DelegatedAgent → User → Tenant → BuiltInDefault route
//!     evaluation engine (A.3).
//!   * Chat-session sink (A.4).
//!   * Email sink (A.5).
//!   * Response state machine + retraction + `publish_and_await` (A.6).
//!   * Webhook + SMS sinks (A.7).
//!
//! See [`Notification-Routing.md`] for the architecture overview.
//!
//! [`Notification-Routing.md`]: https://github.com/agent-harbor/agent-harbor/blob/main/specs/Public/Notification-Routing.md

pub mod handlers;
pub mod model;
pub mod router;
pub mod sink;
pub mod sinks;
pub mod state_machine;
pub mod store;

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
pub use router::{
    BasicNotificationRouter, NotificationRouter, ResolvedNotification, RouterError, publish_with,
};
pub use sink::{Sink, SinkError, SinkRegistry};
pub use sinks::{WEBUI_INBOX_SINK_ID, WebUiInboxSink};
pub use store::{
    DEFAULT_LIST_LIMIT, ListNotificationsFilters, ListRoutesFilter, NotificationStore, StoreError,
};
