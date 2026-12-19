// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An operator's tool appends a pointer to a session's channel without a turn
//! (`specs/Agent-Notification-Channel.md` ANC-AREQ8).
//!
//! A trusted tool the operator runs outside any session (the fleet's question
//! tool) tells a session something by appending one event to its queue,
//! through `POST /api/v1/sessions/{id}/notifications` (`ah session notify`).
//! It never goes through the prompt route's delivery inbox, so it never forks
//! the session, snapshots its workspace or waits on its delivery lock.
//!
//! This module holds what the route checks and appends, so the REST handler
//! stays a thin adapter:
//!
//! - **The kinds are admitted by name** ([`register_operator_tool_producers`]):
//!   `fleet_ask.answered`, `fleet_ask.commented` and `fleet_ask.triage`, in
//!   class 3. Any other valid kind is [`OperatorToolRefusal::NotAdmitted`].
//! - **The caller's words, labelled.** The summary and `follow_up` are one
//!   bounded line each ([`one_bounded_line`]); the event is `trust: external`
//!   with `source: operator_tool:<source>`.
//! - **A pointer, not content.** The payload is checked for size and handed
//!   back, never stored: the queue's table keeps its columns.
//! - **A retry is answered.** The idempotency key becomes the correlation id
//!   `notify:<key>`; a live event under it is returned as a replay and nothing
//!   is appended ([`publish_operator_tool_notification`]).

use crate::agent_admission::{AdmissionAllowlist, AdmissionClass};
use crate::agent_event::{EventKind, EventSeverity, NewEvent, NotificationEvent};
use crate::agent_event_queue::{AgentEventQueue, QueueError};
use crate::agent_session_producers::one_bounded_line;
use crate::model::Trust;

/// `fleet_ask.answered`: the operator answered a question the session asked.
pub const FLEET_ASK_ANSWERED: &str = "fleet_ask.answered";
/// `fleet_ask.commented`: the operator commented on the session's question
/// without answering it.
pub const FLEET_ASK_COMMENTED: &str = "fleet_ask.commented";
/// `fleet_ask.triage`: a manager's triage notice about the session's question.
pub const FLEET_ASK_TRIAGE: &str = "fleet_ask.triage";

/// The kinds an operator's tool may append (ANC-AREQ8), all class 3.
pub const OPERATOR_TOOL_KINDS: [&str; 3] =
    [FLEET_ASK_ANSWERED, FLEET_ASK_COMMENTED, FLEET_ASK_TRIAGE];

/// The `source` prefix of every event this route appends.
pub const OPERATOR_TOOL_SOURCE: &str = "operator_tool";

/// The longest summary or `follow_up`, in characters.
pub const OPERATOR_TOOL_LINE_MAX_CHARS: usize = 500;
/// The longest payload, in bytes of its compact JSON.
pub const OPERATOR_TOOL_PAYLOAD_MAX_BYTES: usize = 4096;
/// The longest `source` name, in characters.
pub const OPERATOR_TOOL_SOURCE_MAX_CHARS: usize = 64;
/// The longest idempotency key, in characters.
pub const OPERATOR_TOOL_IDEMPOTENCY_KEY_MAX_CHARS: usize = 200;

/// Register exactly the operator-tool kinds, in class 3.
pub fn register_operator_tool_producers(allowlist: &mut AdmissionAllowlist) {
    for kind in OPERATOR_TOOL_KINDS {
        allowlist.register(
            EventKind::new(kind).expect("the operator-tool kinds are valid event kinds"),
            AdmissionClass::MessagesAddressedToThisAgent,
        );
    }
}

/// A queue over `pool` that admits exactly the operator-tool kinds.
#[must_use]
pub fn operator_tool_queue(pool: sqlx::SqlitePool) -> AgentEventQueue {
    let mut allowlist = AdmissionAllowlist::new();
    register_operator_tool_producers(&mut allowlist);
    AgentEventQueue::new(pool, allowlist)
}

/// A notification as the operator's tool sent it, before any check.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OperatorToolNotification {
    pub kind: String,
    pub summary: String,
    pub follow_up: Option<String>,
    pub payload: Option<serde_json::Value>,
    pub source: Option<String>,
    pub idempotency_key: Option<String>,
}

/// Why a notification was refused before anything was appended.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum OperatorToolRefusal {
    /// A malformed field: answered 400.
    #[error("{0}")]
    Invalid(String),
    /// A valid kind this route does not admit: answered 422 `not_admitted`.
    #[error(
        "notification kind `{0}` is not admitted on this route: an operator's tool may append \
         only fleet_ask.answered, fleet_ask.commented or fleet_ask.triage \
         (specs/Agent-Notification-Channel.md ANC-AREQ8)"
    )]
    NotAdmitted(String),
}

/// A notification that passed every check: the event to append, and the
/// payload to hand back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedOperatorToolNotification {
    pub event: NewEvent,
    pub payload: Option<serde_json::Value>,
}

/// Check `request` and compose the event it appends.
///
/// # Errors
///
/// [`OperatorToolRefusal`], naming the field.
pub fn check_operator_tool_notification(
    request: OperatorToolNotification,
) -> Result<CheckedOperatorToolNotification, OperatorToolRefusal> {
    let kind = EventKind::new(request.kind.trim())
        .map_err(|error| OperatorToolRefusal::Invalid(format!("kind: {error}")))?;
    if !OPERATOR_TOOL_KINDS.contains(&kind.as_str()) {
        return Err(OperatorToolRefusal::NotAdmitted(kind.as_str().to_string()));
    }
    let summary = one_bounded_line(&request.summary, OPERATOR_TOOL_LINE_MAX_CHARS);
    if summary.is_empty() {
        return Err(OperatorToolRefusal::Invalid(
            "summary must not be empty".to_string(),
        ));
    }
    let follow_up = request
        .follow_up
        .as_deref()
        .map(|follow_up| one_bounded_line(follow_up, OPERATOR_TOOL_LINE_MAX_CHARS))
        .filter(|follow_up| !follow_up.is_empty());
    let source = match request.source.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => OPERATOR_TOOL_SOURCE.to_string(),
        Some(name) => {
            if name.chars().count() > OPERATOR_TOOL_SOURCE_MAX_CHARS
                || !name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            {
                return Err(OperatorToolRefusal::Invalid(format!(
                    "source must be at most {OPERATOR_TOOL_SOURCE_MAX_CHARS} characters from \
                     [A-Za-z0-9._-]: {name:?}"
                )));
            }
            format!("{OPERATOR_TOOL_SOURCE}:{name}")
        }
    };
    let correlation_id = match request.idempotency_key.as_deref() {
        None => None,
        Some(key) => {
            if key.trim().is_empty()
                || key.chars().count() > OPERATOR_TOOL_IDEMPOTENCY_KEY_MAX_CHARS
                || key.chars().any(char::is_control)
            {
                return Err(OperatorToolRefusal::Invalid(format!(
                    "idempotency_key must be 1 to {OPERATOR_TOOL_IDEMPOTENCY_KEY_MAX_CHARS} \
                     characters with no control character"
                )));
            }
            Some(format!("notify:{key}"))
        }
    };
    if let Some(payload) = &request.payload {
        let size = serde_json::to_vec(payload).map(|bytes| bytes.len()).unwrap_or(usize::MAX);
        if size > OPERATOR_TOOL_PAYLOAD_MAX_BYTES {
            return Err(OperatorToolRefusal::Invalid(format!(
                "payload is {size} bytes; at most {OPERATOR_TOOL_PAYLOAD_MAX_BYTES} are accepted"
            )));
        }
    }
    Ok(CheckedOperatorToolNotification {
        event: NewEvent {
            kind,
            severity: EventSeverity::Info,
            source,
            summary,
            follow_up,
            trust: Trust::External,
            correlation_id,
        },
        payload: request.payload,
    })
}

/// What [`publish_operator_tool_notification`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedOperatorToolNotification {
    /// The event the queue holds.
    pub event: NotificationEvent,
    /// `true` when a live event under the same idempotency key was already
    /// there and nothing was appended.
    pub replayed: bool,
}

/// Append `event` to `session_id`'s queue in `org_id`, or hand back the live
/// event its idempotency key already names.
///
/// `queue` must admit the operator-tool kinds ([`operator_tool_queue`]).
///
/// # Errors
///
/// [`QueueError`] when the queue cannot be read or written.
pub async fn publish_operator_tool_notification(
    queue: &AgentEventQueue,
    org_id: &str,
    session_id: &str,
    event: NewEvent,
) -> Result<PublishedOperatorToolNotification, QueueError> {
    if let Some(correlation_id) = event.correlation_id.as_deref() {
        if let Some(existing) = queue
            .find_live_correlated(org_id, session_id, &event.kind, correlation_id)
            .await?
        {
            return Ok(PublishedOperatorToolNotification {
                event: existing,
                replayed: true,
            });
        }
    }
    let event = queue.append(org_id, session_id, event).await?;
    Ok(PublishedOperatorToolNotification {
        event,
        replayed: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(kind: &str, summary: &str) -> OperatorToolNotification {
        OperatorToolNotification {
            kind: kind.to_string(),
            summary: summary.to_string(),
            ..OperatorToolNotification::default()
        }
    }

    #[test]
    fn operator_tool_notification_checks_compose_an_external_pointer() {
        let checked = check_operator_tool_notification(OperatorToolNotification {
            kind: FLEET_ASK_ANSWERED.to_string(),
            summary: "  The operator answered\nq-1 \u{7}now ".to_string(),
            follow_up: Some("fleet-ask show q-1".to_string()),
            payload: Some(serde_json::json!({"question": "q-1"})),
            source: Some("fleet-ask".to_string()),
            idempotency_key: Some("q-1:answer".to_string()),
        })
        .expect("admitted");
        assert_eq!(checked.event.kind.as_str(), FLEET_ASK_ANSWERED);
        assert_eq!(checked.event.summary, "The operator answered q-1 now");
        assert_eq!(
            checked.event.follow_up.as_deref(),
            Some("fleet-ask show q-1")
        );
        assert_eq!(checked.event.source, "operator_tool:fleet-ask");
        assert_eq!(checked.event.trust, Trust::External);
        assert_eq!(
            checked.event.correlation_id.as_deref(),
            Some("notify:q-1:answer")
        );
        assert_eq!(
            checked.payload,
            Some(serde_json::json!({"question": "q-1"}))
        );

        // Defaults: no source names the bare prefix; a blank follow-up is absent.
        let bare = check_operator_tool_notification(OperatorToolNotification {
            follow_up: Some("   ".to_string()),
            ..request(FLEET_ASK_TRIAGE, "triaged")
        })
        .expect("admitted");
        assert_eq!(bare.event.source, OPERATOR_TOOL_SOURCE);
        assert_eq!(bare.event.follow_up, None);
        assert_eq!(bare.event.correlation_id, None);

        // A long summary is cut to one bounded line.
        let long = check_operator_tool_notification(request(FLEET_ASK_COMMENTED, &"x".repeat(900)))
            .expect("admitted");
        assert_eq!(
            long.event.summary.chars().count(),
            OPERATOR_TOOL_LINE_MAX_CHARS
        );
        assert!(long.event.summary.ends_with('…'));
    }

    #[test]
    fn operator_tool_notification_checks_refuse_what_the_route_refuses() {
        for kind in ["", "   ", "Fleet.Ask", "fleet..ask"] {
            assert!(
                matches!(
                    check_operator_tool_notification(request(kind, "s")),
                    Err(OperatorToolRefusal::Invalid(_))
                ),
                "kind {kind:?}"
            );
        }
        // Default-deny: a valid kind that is not an operator-tool kind.
        for kind in ["session.finished", "session.messaged", "fleet_ask.other"] {
            assert_eq!(
                check_operator_tool_notification(request(kind, "s")),
                Err(OperatorToolRefusal::NotAdmitted(kind.to_string())),
            );
        }
        for summary in ["", "  \n\t "] {
            assert!(matches!(
                check_operator_tool_notification(request(FLEET_ASK_ANSWERED, summary)),
                Err(OperatorToolRefusal::Invalid(_))
            ));
        }
        let bad_source = OperatorToolNotification {
            source: Some("fleet ask]".to_string()),
            ..request(FLEET_ASK_ANSWERED, "s")
        };
        assert!(matches!(
            check_operator_tool_notification(bad_source),
            Err(OperatorToolRefusal::Invalid(_))
        ));
        let bad_key = OperatorToolNotification {
            idempotency_key: Some("a\nb".to_string()),
            ..request(FLEET_ASK_ANSWERED, "s")
        };
        assert!(matches!(
            check_operator_tool_notification(bad_key),
            Err(OperatorToolRefusal::Invalid(_))
        ));
        let big_payload = OperatorToolNotification {
            payload: Some(serde_json::json!({"blob": "y".repeat(OPERATOR_TOOL_PAYLOAD_MAX_BYTES)})),
            ..request(FLEET_ASK_ANSWERED, "s")
        };
        assert!(matches!(
            check_operator_tool_notification(big_payload),
            Err(OperatorToolRefusal::Invalid(_))
        ));
    }

    #[test]
    fn the_operator_tool_registrar_admits_exactly_its_three_kinds_in_class_three() {
        let mut allowlist = AdmissionAllowlist::new();
        register_operator_tool_producers(&mut allowlist);
        assert_eq!(allowlist.len(), 3);
        for kind in OPERATOR_TOOL_KINDS {
            assert_eq!(
                allowlist.admit(&EventKind::new(kind).expect("kind")),
                Ok(AdmissionClass::MessagesAddressedToThisAgent)
            );
        }
    }
}
