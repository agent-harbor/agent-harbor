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

/// Whether [`crate::store::NotificationStore::update_delivery_state`] moves a
/// delivery that is in `from` to `to`: the compare half of that
/// compare-and-set, which both inbox backends apply in the `UPDATE` itself.
///
/// A terminal delivery state is final: whoever records it first wins, and a
/// later writer that read the delivery before it was recorded cannot move it
/// on. That is what keeps an acknowledgement the recipient made while a sink
/// was still delivering the notification: the router's `delivered` (or
/// `failed`) after the sink answers is refused rather than overwriting it, and
/// so are the reaper's `expired` and a retraction's `superseded` that read the
/// delivery as open (`specs/Public/Notification-Routing.md` § "Inbox State
/// Machine": "`/acknowledge` moves a delivery to `acknowledged`, a terminal
/// delivery state").
///
/// Two moves from a terminal state are still made:
///
///   * `acknowledged` → `responded`, the one move out of a terminal state:
///     `/acknowledge` leaves a notification that expects a response waiting
///     for it, and the response may be recorded on the delivery that was
///     acknowledged (§ "Notifications").
///   * recording again the state a delivery is already in, which moves it
///     nowhere: it is applied and keeps the later values (for `responded`, the
///     later response). The inbox chooses a delivery that is already terminal
///     only through a sink hint that names it
///     (`crate::store::NotificationStore::move_picked_delivery`); a
///     level-triggered notification stays open after a response (§
///     "Level-triggered (condition-mirrored) notifications"), and which
///     delivery a second response to one is recorded on is not decided here.
///
/// A delivery that is not yet terminal (`pending`, `delivering`, `delivered`)
/// takes any state, as it always has: the guard is about what a terminal
/// state must never lose, not a second copy of the forward-only machine of
/// [`delivery_transition_allowed`]. That predicate refuses an acknowledgement
/// of a delivery still in `delivering`, which is exactly the acknowledgement
/// this one keeps.
#[must_use]
pub(crate) fn delivery_state_may_change(from: DeliveryState, to: DeliveryState) -> bool {
    use DeliveryState::*;
    // Exhaustive over `from`: a state added to the enum needs a decision here,
    // and a place in `DELIVERY_STATES`.
    match from {
        Pending | Delivering | Delivered => true,
        Acknowledged => matches!(to, Acknowledged | Responded),
        Responded | Failed | Superseded | Expired => from == to,
    }
}

/// Every delivery state, in the order of the per-delivery state machine.
const DELIVERY_STATES: [DeliveryState; 8] = [
    DeliveryState::Pending,
    DeliveryState::Delivering,
    DeliveryState::Delivered,
    DeliveryState::Acknowledged,
    DeliveryState::Responded,
    DeliveryState::Failed,
    DeliveryState::Superseded,
    DeliveryState::Expired,
];

/// The states a delivery may be in for a move to `to` to apply (those `from`
/// with [`delivery_state_may_change`]), in the order of the state machine.
/// Never empty: a delivery that is not yet terminal takes any state.
pub(crate) fn delivery_states_that_may_change_to(to: DeliveryState) -> Vec<DeliveryState> {
    DELIVERY_STATES
        .into_iter()
        .filter(|from| delivery_state_may_change(*from, to))
        .collect()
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

    /// The compare-and-set's SQL lists come from `DELIVERY_STATES`: a state
    /// missing from it could never be moved out of.
    #[test]
    fn the_delivery_state_list_names_every_state_once() {
        let listed: std::collections::HashSet<&str> =
            DELIVERY_STATES.iter().map(DeliveryState::as_str).collect();
        assert_eq!(
            listed.len(),
            DELIVERY_STATES.len(),
            "a state is listed twice"
        );
        for name in [
            "pending",
            "delivering",
            "delivered",
            "acknowledged",
            "responded",
            "failed",
            "superseded",
            "expired",
        ] {
            assert!(listed.contains(name), "{name} is not listed");
        }
    }

    #[test]
    fn a_terminal_delivery_state_is_kept_against_every_other_move() {
        use DeliveryState::*;
        for from in [Acknowledged, Responded, Failed, Superseded, Expired] {
            for to in DELIVERY_STATES {
                let allowed = from == to || (from, to) == (Acknowledged, Responded);
                assert_eq!(
                    delivery_state_may_change(from, to),
                    allowed,
                    "{from:?} → {to:?}"
                );
            }
        }
    }

    #[test]
    fn a_delivery_not_yet_terminal_takes_any_state() {
        use DeliveryState::*;
        for from in [Pending, Delivering, Delivered] {
            for to in DELIVERY_STATES {
                assert!(delivery_state_may_change(from, to), "{from:?} → {to:?}");
            }
        }
    }

    #[test]
    fn the_states_a_move_is_allowed_from() {
        use DeliveryState::*;
        assert_eq!(
            delivery_states_that_may_change_to(Delivered),
            vec![Pending, Delivering, Delivered],
            "the router's delivered applies only to a delivery still in flight"
        );
        assert_eq!(
            delivery_states_that_may_change_to(Acknowledged),
            vec![Pending, Delivering, Delivered, Acknowledged]
        );
        assert_eq!(
            delivery_states_that_may_change_to(Responded),
            vec![Pending, Delivering, Delivered, Acknowledged, Responded],
            "a response follows an acknowledgement, or is recorded again over a response"
        );
        for to in DELIVERY_STATES {
            assert!(
                !delivery_states_that_may_change_to(to).is_empty(),
                "the SQL list of {to:?} would be empty"
            );
        }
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
