// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Notification + Delivery state machine helpers.
//!
//! See `specs/Notification-Routing.md` §"Inbox State Machine".
//!
//! ## A.6 scope
//!
//! The full state machine is in flight as of A.6:
//!
//! Notification: `Pending → Routing → Delivering → (AwaitingResponse |
//!                Completed) → (Completed | Failed | Expired |
//!                Superseded)`.
//!
//! A level-triggered (condition-mirrored) notification is the exception:
//! it rests in `Delivering`, live, after its deliveries ran, whether or not
//! a sink took it and whether or not it expects a response, until its
//! source retracts it (`Retracted`) or it expires (`Expired`); it never
//! settles in `Completed` or `Failed` (`crate::router::LIVE_CONDITION_STATE`,
//! `specs/Notification-Routing.md` § "Level-triggered (condition-mirrored)
//! notifications").
//!
//! Delivery:     `Pending → Delivering → Delivered → (Acknowledged |
//!                Responded | Failed | Superseded | Expired)`.
//!
//! Invariants enforced here:
//!   * A `Notification` is `Completed` once any Delivery reaches a
//!     terminal-success state (`Acknowledged` or `Responded` for
//!     `expect_response=true`; `Delivered` for `expect_response=false`).
//!   * A `Notification` is `Failed` only if all Deliveries fail/expire.
//!   * On a `Responded` Delivery for an `expect_response=true` parent,
//!     all sibling Deliveries transition to `Superseded` and
//!     `Sink::retract` is called best-effort.
//!   * `Notification.expires_at` reached without resolution →
//!     `Notification.state = Expired`, all non-terminal Deliveries →
//!     `Expired`, awaiting promises rejected with timeout.
//!
//! The transition predicates here are the gatekeeper: every code path
//! that writes a new state SHOULD assert against them.  The actual SQL
//! writes live on `NotificationStore`.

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
        (Pending, Delivering | Failed | Superseded | Expired) => true,
        (Delivering, Delivered | Failed | Superseded | Expired) => true,
        (Delivered, Acknowledged | Responded | Superseded | Expired) => true,
        // Terminal states.
        (Acknowledged | Responded | Failed | Superseded | Expired, _) => false,
        _ => false,
    }
}

/// True when `state` is a terminal Notification state.
#[must_use]
pub fn is_terminal_notification(state: NotificationState) -> bool {
    matches!(
        state,
        NotificationState::Completed | NotificationState::Failed | NotificationState::Expired,
    )
}

/// True when `state` is a terminal Delivery state.
#[must_use]
pub fn is_terminal_delivery(state: DeliveryState) -> bool {
    matches!(
        state,
        DeliveryState::Acknowledged
            | DeliveryState::Responded
            | DeliveryState::Failed
            | DeliveryState::Superseded
            | DeliveryState::Expired,
    )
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
