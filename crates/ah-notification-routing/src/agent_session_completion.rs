// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `completion.unmet` — the class-3 kind Agent Harbor publishes to a session's
//! own queue when the completion criteria its task's creator declared are not
//! met at a turn end or an exit (`specs/Task-Completion-Criteria.md`
//! TCC-AREQ7; `specs/Agent-Notification-Channel.md` § "3. Messages addressed
//! to this agent").
//!
//! ## Why it is admitted
//!
//! The task's creator is waiting on the work, and the agent cannot learn that
//! its result fails the creator's check any other way: the check runs outside
//! its sandbox, after its turn. Without the event the agent stops, believing
//! it is done, and the session waits for someone to read the validator's
//! report and relay it.
//!
//! ## Why it quotes the validator, and is marked untrusted
//!
//! Unlike the other class-3 kinds it carries content rather than a pointer:
//! the operator's design asks for the validator's message to reach the agent,
//! and the report is exactly what the agent must act on. The producer
//! composes the line (a prefix Agent Harbor states, then the report bounded to
//! one line); the event is [`crate::Trust::External`] because a validator
//! commonly quotes the workspace, which the agent and whatever it read wrote.

use crate::agent_admission::{AdmissionAllowlist, AdmissionClass};
use crate::agent_event::{EventKind, EventSeverity, NewEvent};

/// `completion.unmet` — the session's completion criteria were evaluated and
/// found not met.
pub const COMPLETION_UNMET: &str = "completion.unmet";

/// The `source` of every `completion.unmet` event.
pub const COMPLETION_CRITERIA_SOURCE: &str = "agent_harbor:completion_criteria";

/// The validated [`EventKind`] for [`COMPLETION_UNMET`].
///
/// # Panics
///
/// Never in practice: checked by `the_completion_kind_is_a_valid_event_kind`.
#[must_use]
pub fn completion_unmet_kind() -> EventKind {
    EventKind::new(COMPLETION_UNMET).expect("`completion.unmet` is a valid event kind")
}

/// Register **exactly** `completion.unmet`, in class 3.
///
/// Its own registrar because its detector is the completion-criteria
/// evaluation, which only the process that settles the session's turns and
/// exits (the REST server's executor) runs.
pub fn register_completion_unmet_producer(allowlist: &mut AdmissionAllowlist) {
    allowlist.register(
        completion_unmet_kind(),
        AdmissionClass::MessagesAddressedToThisAgent,
    );
}

/// The `completion.unmet` event for an already composed, bounded one-line
/// `summary`. It carries no correlation id, so a second failure is a new line
/// that reaches a reader that already read the first, and it is marked
/// untrusted (module docs).
#[must_use]
pub fn completion_unmet_event(summary: impl Into<String>) -> NewEvent {
    NewEvent::substrate(
        completion_unmet_kind(),
        EventSeverity::Warning,
        COMPLETION_CRITERIA_SOURCE,
        summary,
    )
    .external()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Trust;

    #[test]
    fn the_completion_kind_is_a_valid_event_kind() {
        assert_eq!(completion_unmet_kind().as_str(), COMPLETION_UNMET);
    }

    /// The event is admitted in class 3 only once registered, and it is
    /// always marked untrusted.
    #[test]
    fn the_completion_event_is_class_three_and_untrusted() {
        let mut allowlist = AdmissionAllowlist::new();
        assert!(allowlist.admit(&completion_unmet_kind()).is_err());
        register_completion_unmet_producer(&mut allowlist);
        assert!(allowlist.admit(&completion_unmet_kind()).is_ok());
        let event = completion_unmet_event("completion criteria not met (attempt 1 of 3): x");
        assert_eq!(event.trust, Trust::External);
        assert_eq!(event.correlation_id, None);
        assert_eq!(event.source, COMPLETION_CRITERIA_SOURCE);
    }
}
