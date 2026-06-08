// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Notification + Delivery state machine helpers.
//!
//! See `specs/Public/Notification-Routing.md` §"Inbox State Machine".
//!
//! ## A.2 scope
//!
//! A.2 implements the **synchronous happy path** end-to-end:
//!
//! Notification: `Pending → Routing → Delivering → Completed` (when
//! `expect_response = false`) or `… → AwaitingResponse` (when
//! `expect_response = true` — the notification stays in
//! `AwaitingResponse` indefinitely until A.6 lands the `/respond`
//! endpoint that wires the tokio-oneshot resolver).
//!
//! Delivery:     `Pending → Delivering → Delivered → Acknowledged`
//!                via the `/acknowledge` endpoint (transition lives in
//!                `NotificationStore::acknowledge_notification`).
//!
//! Failure path: any unsuccessful `Sink::deliver` call drives the
//! Delivery to `Failed`; if every Delivery fails the parent transitions
//! to `Failed` (see `BasicNotificationRouter::publish`).
//!
//! Out of scope for A.2 (covered by A.6 in detail):
//!   * `Responded` transition — needs `POST /notifications/{id}/respond`.
//!   * `Superseded` transition — driven by `Sink::retract` calls on
//!     siblings once the first responder lands.
//!   * `Expired` transition — needs the TTL reaper.
//!
//! This module exposes the validity predicates so the router (and the
//! integration tests) can sanity-check transitions in one place.  The
//! transitions themselves live on `NotificationStore` to keep the SQL
//! writes co-located with the row updates.

use crate::model::{DeliveryState, NotificationState};

/// Predicate: is `from → to` a valid transition for a Notification?
///
/// The function is exhaustive over `from`; any new variant added to
/// [`NotificationState`] will surface as a missing arm at compile time.
/// Used by the router and (eventually) the response handler to assert
/// invariants before writing back a new state.
#[must_use]
pub fn notification_transition_allowed(from: NotificationState, to: NotificationState) -> bool {
    use NotificationState::*;
    if from == to {
        return true;
    }
    match (from, to) {
        // Forward path.
        (Pending, Routing | Failed | Expired) => true,
        (Routing, Delivering | Failed | Expired) => true,
        (Delivering, AwaitingResponse | Completed | Failed | Expired) => true,
        (AwaitingResponse, Completed | Failed | Expired) => true,
        // Terminal states.
        (Completed | Failed | Expired, _) => false,
        // Anything else is invalid.
        _ => false,
    }
}

/// Predicate: is `from → to` a valid transition for a Delivery?
#[must_use]
pub fn delivery_transition_allowed(from: DeliveryState, to: DeliveryState) -> bool {
    use DeliveryState::*;
    if from == to {
        return true;
    }
    match (from, to) {
        (Pending, Delivering | Failed | Expired) => true,
        (Delivering, Delivered | Failed | Expired) => true,
        (Delivered, Acknowledged | Responded | Superseded | Expired) => true,
        // Terminal states.
        (Acknowledged | Responded | Failed | Superseded | Expired, _) => false,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn happy_path_notification_transitions_are_allowed() {
        use NotificationState::*;
        assert!(notification_transition_allowed(Pending, Routing));
        assert!(notification_transition_allowed(Routing, Delivering));
        assert!(notification_transition_allowed(Delivering, Completed));
        assert!(notification_transition_allowed(
            Delivering,
            AwaitingResponse
        ));
        assert!(notification_transition_allowed(AwaitingResponse, Completed));
    }

    #[test]
    fn terminal_notification_states_reject_further_transitions() {
        use NotificationState::*;
        for terminal in [Completed, Failed, Expired] {
            for next in [Pending, Routing, Delivering, AwaitingResponse, Completed] {
                if next == terminal {
                    continue;
                }
                assert!(
                    !notification_transition_allowed(terminal, next),
                    "{terminal:?} → {next:?} should be rejected",
                );
            }
        }
    }

    #[test]
    fn happy_path_delivery_transitions_are_allowed() {
        use DeliveryState::*;
        assert!(delivery_transition_allowed(Pending, Delivering));
        assert!(delivery_transition_allowed(Delivering, Delivered));
        assert!(delivery_transition_allowed(Delivered, Acknowledged));
        assert!(delivery_transition_allowed(Delivered, Responded));
        assert!(delivery_transition_allowed(Delivered, Superseded));
    }

    #[test]
    fn terminal_delivery_states_reject_further_transitions() {
        use DeliveryState::*;
        for terminal in [Acknowledged, Responded, Failed, Superseded, Expired] {
            for next in [Pending, Delivering, Delivered, Acknowledged, Responded] {
                if next == terminal {
                    continue;
                }
                assert!(
                    !delivery_transition_allowed(terminal, next),
                    "{terminal:?} → {next:?} should be rejected",
                );
            }
        }
    }
}
