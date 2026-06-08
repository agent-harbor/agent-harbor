// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Notification Routing subsystem for Agent Harbor.
//!
//! Implements Milestone A.1 of `Notification-Routing.milestones.org`:
//! the data model, sqlx-backed persistence for `notification_routes`,
//! the migration that creates the three tables (`notifications`,
//! `notification_deliveries`, `notification_routes`), and the CRUD
//! REST handlers behind `/api/v1/notification-routes`.
//!
//! Out of scope for A.1 (lands in later milestones):
//!   * `Sink` trait + sink implementations (A.2+).
//!   * Notification publish + inbox listing + acknowledgement (A.2).
//!   * Route resolution engine (A.3).
//!   * Response state machine + retraction (A.6).
//!
//! See [`Notification-Routing.md`] for the architecture overview.
//!
//! [`Notification-Routing.md`]: https://github.com/agent-harbor/agent-harbor/blob/main/specs/Public/Notification-Routing.md

pub mod handlers;
pub mod model;
pub mod store;

pub use handlers::{CallingUser, NotificationRoutesState, TenantId, router as routes_router};
pub use model::{
    Attachment, AttachmentSource, ContentFormat, Delivery, DeliveryId, DeliveryState,
    DraftDecision, FailoverChain, FanoutMode, MatchFilter, NewNotificationRoute, Notification,
    NotificationId, NotificationKind, NotificationKindMatcher, NotificationPayload,
    NotificationRecipient, NotificationRoute, NotificationRoutePatch, NotificationSource,
    NotificationState, OwnerId, OwnerScope, PresenceStateMatcher, RecipientMatcher,
    ResponsePayload, RouteId, SinkKind, SourcePatternMatcher, TimeWindow, Urgency,
};
pub use store::{ListRoutesFilter, NotificationStore, StoreError};
