// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Allowed-transition table for [`SessionState`].
//!
//! See the Phase F spec §"Session lifetime data model".  The states
//! form a small DAG:
//!
//! ```text
//!  Provisioning -> Active
//!  Provisioning -> Failed
//!  Active       -> Awaiting(*)
//!  Active       -> Expired
//!  Active       -> Terminated
//!  Awaiting(*)  -> Active
//!  Awaiting(*)  -> Expired
//!  Awaiting(*)  -> Terminated
//! ```
//!
//! Once a state is terminal (`Expired`, `Terminated`, `Failed`), no
//! further transitions are allowed.

use crate::error::SessionError;
use ah_domain_types::delegated_agent::SessionState;

/// Helper that classifies transitions without mutating anything.
pub struct SessionStateMachine;

impl SessionStateMachine {
    /// Return `Ok(())` if the transition is allowed; otherwise
    /// [`SessionError::InvalidStateTransition`].
    pub fn check_transition(from: &SessionState, to: &SessionState) -> Result<(), SessionError> {
        if Self::is_allowed(from, to) {
            Ok(())
        } else {
            Err(SessionError::InvalidStateTransition {
                from: from.clone(),
                to: to.clone(),
            })
        }
    }

    /// Pure predicate; useful for tests and dispatchers that want to
    /// branch on the outcome.
    pub fn is_allowed(from: &SessionState, to: &SessionState) -> bool {
        use SessionState as S;
        match (from, to) {
            // Provisioning fans out.
            (S::Provisioning, S::Active) => true,
            (S::Provisioning, S::Failed) => true,

            // Active fans out.
            (S::Active, S::Awaiting(_)) => true,
            (S::Active, S::Expired) => true,
            (S::Active, S::Terminated) => true,

            // Awaiting can resume or terminate.  Note: Awaiting ->
            // Awaiting(other_reason) is NOT allowed; callers must
            // resume to Active first if they want to enter a
            // different reason.  This keeps the state graph small
            // and avoids ambiguity.
            (S::Awaiting(_), S::Active) => true,
            (S::Awaiting(_), S::Expired) => true,
            (S::Awaiting(_), S::Terminated) => true,

            // Terminal states are absorbing.
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::delegated_agent::{AwaitingReason, SessionState as S};

    fn draft_approval() -> AwaitingReason {
        AwaitingReason::DraftApproval {
            notification_id: "n-1".into(),
        }
    }

    fn human_attention() -> AwaitingReason {
        AwaitingReason::HumanAttention {
            notification_id: "n-2".into(),
        }
    }

    #[test]
    fn session_state_machine_allowed_transitions() {
        // Provisioning -> Active / Failed
        assert!(SessionStateMachine::is_allowed(
            &S::Provisioning,
            &S::Active
        ));
        assert!(SessionStateMachine::is_allowed(
            &S::Provisioning,
            &S::Failed
        ));

        // Active -> Awaiting(*) / Expired / Terminated
        assert!(SessionStateMachine::is_allowed(
            &S::Active,
            &S::Awaiting(draft_approval())
        ));
        assert!(SessionStateMachine::is_allowed(
            &S::Active,
            &S::Awaiting(human_attention())
        ));
        assert!(SessionStateMachine::is_allowed(
            &S::Active,
            &S::Awaiting(AwaitingReason::AmpaInFlight)
        ));
        assert!(SessionStateMachine::is_allowed(&S::Active, &S::Expired));
        assert!(SessionStateMachine::is_allowed(&S::Active, &S::Terminated));

        // Awaiting(*) -> Active / Expired / Terminated
        for reason in [
            draft_approval(),
            human_attention(),
            AwaitingReason::AmpaInFlight,
        ] {
            assert!(SessionStateMachine::is_allowed(
                &S::Awaiting(reason.clone()),
                &S::Active
            ));
            assert!(SessionStateMachine::is_allowed(
                &S::Awaiting(reason.clone()),
                &S::Expired
            ));
            assert!(SessionStateMachine::is_allowed(
                &S::Awaiting(reason),
                &S::Terminated
            ));
        }
    }

    #[test]
    fn session_state_machine_rejects_invalid_transitions() {
        // Cannot leave terminal states.
        for terminal in [S::Expired, S::Terminated, S::Failed] {
            for target in [
                S::Provisioning,
                S::Active,
                S::Awaiting(draft_approval()),
                S::Expired,
                S::Terminated,
                S::Failed,
            ] {
                assert!(
                    !SessionStateMachine::is_allowed(&terminal, &target),
                    "terminal {terminal:?} should not transition to {target:?}",
                );
            }
        }

        // Provisioning cannot jump straight to Awaiting / Expired /
        // Terminated.
        assert!(!SessionStateMachine::is_allowed(
            &S::Provisioning,
            &S::Awaiting(draft_approval())
        ));
        assert!(!SessionStateMachine::is_allowed(
            &S::Provisioning,
            &S::Expired
        ));
        assert!(!SessionStateMachine::is_allowed(
            &S::Provisioning,
            &S::Terminated
        ));

        // Active cannot go back to Provisioning.
        assert!(!SessionStateMachine::is_allowed(
            &S::Active,
            &S::Provisioning
        ));

        // Active cannot fail (errors during normal operation use
        // Terminated with TerminationReason::Failed).
        assert!(!SessionStateMachine::is_allowed(&S::Active, &S::Failed));

        // Awaiting -> Awaiting(other) is rejected (must resume first).
        assert!(!SessionStateMachine::is_allowed(
            &S::Awaiting(draft_approval()),
            &S::Awaiting(human_attention())
        ));

        // Awaiting cannot fail directly.
        assert!(!SessionStateMachine::is_allowed(
            &S::Awaiting(draft_approval()),
            &S::Failed
        ));

        // Awaiting cannot go back to Provisioning.
        assert!(!SessionStateMachine::is_allowed(
            &S::Awaiting(AwaitingReason::AmpaInFlight),
            &S::Provisioning
        ));
    }

    #[test]
    fn check_transition_returns_invalid_for_rejected() {
        let err = SessionStateMachine::check_transition(&S::Expired, &S::Active).unwrap_err();
        match err {
            SessionError::InvalidStateTransition { from, to } => {
                assert_eq!(from, S::Expired);
                assert_eq!(to, S::Active);
            }
            other => panic!("expected InvalidStateTransition, got {other:?}"),
        }
    }
}
