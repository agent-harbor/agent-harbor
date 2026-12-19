// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The typed event that travels on the **agent notification channel**
//! (`specs/Agent-Notification-Channel.md`).
//!
//! An event is what a reader of the per-session queue
//! ([`AgentEventQueue`](crate::agent_event_queue::AgentEventQueue))
//! observes.  It is deliberately *not* a [`Notification`]:
//!
//!   * a [`Notification`] is the router's inbox record — a UUID-keyed row
//!     with a response state machine, deliveries and escalation;
//!   * a [`NotificationEvent`] is one line an agent reads, keyed by a
//!     **monotonic per-session id** so a reader that restarts can resume
//!     from a known point (`ah agent notifications --since`, M2) instead of
//!     guessing.
//!
//! The field list is the spec's § "Event shape" verbatim (`id`, `ts`,
//! `kind`, `severity`, `source`, `summary`, `follow_up`, `trust`) plus the
//! four fields the queue's own semantics need: `correlation_id` (the
//! coalescing key, reusing the router's existing level-triggered field
//! rather than introducing a second mechanism), `retracted` (so a
//! level-triggered condition that resolved does not stay actionable),
//! `supersedes` (the superseded event's id, because § "The sink" says a
//! retraction is itself an event carrying it — and so is a replacement) and
//! `supersession` (which of the two it is, because they mean opposite things
//! to a reader that acted on the superseded event).
//!
//! [`Notification`]: crate::model::Notification

use crate::model::Trust;
pub use ah_domain_types::notification_notice::SupersessionKind;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// Monotonic per-session event id.  Starts at 1; `0` is the sentinel a
/// reader passes to [`AgentEventQueue::read_from`] to mean "everything
/// from the beginning", so no event is ever assigned id 0.
///
/// [`AgentEventQueue::read_from`]: crate::agent_event_queue::AgentEventQueue::read_from
pub type EventId = u64;

/// The id a reader that has seen nothing passes to
/// [`AgentEventQueue::read_from`].
///
/// [`AgentEventQueue::read_from`]: crate::agent_event_queue::AgentEventQueue::read_from
pub const NO_EVENT_SEEN: EventId = 0;

/// The kind discriminator of an event, e.g. `session.finished`.
///
/// ## Why a validated string rather than an enum
///
/// The router's [`NotificationKind`](crate::model::NotificationKind) is a
/// closed wire-contract enum ("new variants are breaking changes").  The
/// channel's kind space is a *different* space: the spec names its kinds
/// as dotted strings (`session.finished`, `session.slow`,
/// `workflow.milestone_landed`), and the admission allowlist is keyed by
/// them.  Keeping them as a validated newtype lets a producer register a
/// kind without widening the router's enum, while the allowlist's
/// default-deny posture means an unregistered string can never be
/// delivered.
///
/// ## Why validated
///
/// The channel's reader contract (M2) is one JSON object per line, so a
/// kind carrying a newline, a control character or whitespace would be a
/// framing hazard in a field that is *not* free text.  Validation is
/// therefore part of the type rather than a downstream concern.  (The
/// `summary` field *is* free text and is protected by JSON escaping
/// instead.)
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct EventKind(String);

/// Why an [`EventKind`] string was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EventKindError {
    /// The string was empty.
    #[error("event kind must not be empty")]
    Empty,
    /// The string carried a character outside `[a-z0-9_.]`.
    #[error(
        "event kind {kind:?} contains {character:?}; only lowercase ASCII letters, digits, `_` and `.` are allowed"
    )]
    IllegalCharacter { kind: String, character: char },
    /// A leading, trailing or doubled `.`.
    #[error("event kind {0:?} has an empty dotted segment")]
    EmptySegment(String),
}

impl EventKind {
    /// Validate and wrap `raw`.
    pub fn new(raw: impl Into<String>) -> Result<Self, EventKindError> {
        let raw = raw.into();
        if raw.is_empty() {
            return Err(EventKindError::Empty);
        }
        if let Some(character) = raw
            .chars()
            .find(|c| !(c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_' || *c == '.'))
        {
            return Err(EventKindError::IllegalCharacter {
                kind: raw,
                character,
            });
        }
        if raw.split('.').any(str::is_empty) {
            return Err(EventKindError::EmptySegment(raw));
        }
        Ok(Self(raw))
    }

    /// The wrapped string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for EventKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for EventKind {
    type Error = EventKindError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<EventKind> for String {
    fn from(value: EventKind) -> Self {
        value.0
    }
}

/// How loudly an event asks to be looked at.  Maps from the router's
/// [`Urgency`](crate::model::Urgency) when an event originates from a
/// notification, and is set directly by in-process producers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventSeverity {
    /// Something happened; the agent decides whether to look.
    Info,
    /// The agent should look before it continues to depend on the thing.
    Warning,
    /// The thing the agent was depending on is broken.
    Error,
}

impl EventSeverity {
    /// Stable string used in the `severity` column and on the wire.
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }

    /// Reverse of [`Self::as_str`].
    #[must_use]
    pub fn from_str_db(s: &str) -> Option<Self> {
        match s {
            "info" => Some(Self::Info),
            "warning" => Some(Self::Warning),
            "error" => Some(Self::Error),
            _ => None,
        }
    }
}

/// An event as a reader observes it.  Serializes to the spec's
/// § "Event shape" JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationEvent {
    /// Monotonic per-session id.  Strictly increasing in append order.
    pub id: EventId,
    /// When the event was appended (or last updated, for a coalesced
    /// entry — the entry mirrors the *current* condition).
    pub ts: DateTime<Utc>,
    pub kind: EventKind,
    pub severity: EventSeverity,
    /// Where the event was observed, e.g. `executor:builder-02`.  Data,
    /// never an instruction — see the spec's § Security.
    pub source: String,
    /// One-line human/agent readable statement of what happened.
    pub summary: String,
    /// The command that turns this event into detail, e.g.
    /// `ah session logs ses_01JD8Z --tail 50`.  The single most useful
    /// field: it means a reader does not have to know the observation
    /// surface.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub follow_up: Option<String>,
    /// Whether Agent Harbor generated this text or it quotes something
    /// from outside the substrate.  See [`Trust`].
    pub trust: Trust,
    /// Coalescing key.  Two appends of the same `kind` under the same
    /// `correlation_id` are one entry.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub correlation_id: Option<String>,
    /// `true` once the condition this event mirrored has resolved.  A
    /// reader that had not yet seen the entry is still shown it, marked,
    /// so it skips acting rather than discovering the condition is gone
    /// by acting on it.
    pub retracted: bool,
    /// The id, in the same queue, of the event this one supersedes — the
    /// spec's § "The sink": *"a retraction is itself an event, carrying the
    /// superseded event's id"*, and so is a replacement.
    ///
    /// `None` on every ordinary event.  `Some(k)` says event `k` no longer
    /// stands as written, and [`Self::supersession`] says why: its condition
    /// ceased to hold (a retraction — nothing left to act on), or it still
    /// holds and this event restates it with updated detail (a replacement —
    /// act on this one).  It exists because marking the original row only
    /// helps a reader that has not reached it yet; a reader that already
    /// drained `k` and advanced its cursor learns of the change from *this*
    /// row, which sits at the tail of the id sequence.
    ///
    /// There is deliberately no counterpart on [`NewEvent`]: a retraction is
    /// composed by
    /// [`AgentEventQueue::retract`](crate::agent_event_queue::AgentEventQueue::retract)
    /// from the superseded row, and a replacement names the entry it replaces
    /// through
    /// [`AgentEventQueue::supersede`](crate::agent_event_queue::AgentEventQueue::supersede),
    /// which only `Trust::Substrate` events may call — never by a field a
    /// publisher sets.  A publisher-settable field would let a
    /// `Trust::External` producer claim to supersede a substrate event, which
    /// is the authority-from-prose failure the spec's § Security rules out.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub supersedes: Option<EventId>,
    /// How this event supersedes [`Self::supersedes`]: `retraction` or
    /// `replacement`.  Set by the queue whenever `supersedes` is, and absent
    /// otherwise.
    ///
    /// Added after `supersedes`, compatibly: an event written without it but
    /// with `supersedes` predates replacements and is a retraction, which is
    /// what [`Self::superseded`] reads it as.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub supersession: Option<SupersessionKind>,
    /// On a `session.finished` only: the session's `SessionStatus` word as
    /// it ended (`completed`, `failed`, `cancelled`, `stopped` or
    /// `interrupted`). Absent on every other event and on a line whose end
    /// cannot be read (`specs/Agent-Notification-Channel.md` § Event shape;
    /// `specs/Session-Activity-States.md` § How an execution ends,
    /// decision 3).
    ///
    /// Derived from the stored row, like [`Self::supersession`], not stored:
    /// the queue's table is validated column for column by every build that
    /// opens it, so a new column would make a build one pin older refuse the
    /// store (see [`crate::agent_session_producers::session_end_of`]).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub status: Option<String>,
    /// On a `session.finished` only: whether the session can be resumed,
    /// `true` exactly for `stopped` and `interrupted`, and `false` for a
    /// deleted session's notice. Present exactly when [`Self::status`] is.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub resumable: Option<bool>,
}

impl NotificationEvent {
    /// This event with [`Self::status`] and [`Self::resumable`] read from
    /// what it says, as the queue hands every event out.
    #[must_use]
    pub fn with_session_end(mut self) -> Self {
        let end = crate::agent_session_producers::session_end_of(&self);
        self.status = end.map(|(status, _)| status.to_string());
        self.resumable = end.map(|(_, resumable)| resumable);
        self
    }

    /// The event this one supersedes, and how; `None` for an ordinary event.
    #[must_use]
    pub fn superseded(&self) -> Option<(EventId, SupersessionKind)> {
        self.supersedes.map(|id| (id, SupersessionKind::of_recorded(self.supersession)))
    }
}

/// An event about to be appended.  The queue assigns `id` and `ts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewEvent {
    pub kind: EventKind,
    pub severity: EventSeverity,
    pub source: String,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub follow_up: Option<String>,
    /// Defaults to [`Trust::External`] when absent, because an unlabelled
    /// producer is exactly the case the spec's § Security says must be
    /// treated as hostile input.
    #[serde(default)]
    pub trust: Trust,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub correlation_id: Option<String>,
}

impl NewEvent {
    /// A substrate-generated event with no follow-up and no coalescing
    /// key.  Producers add those with the builder methods below.
    pub fn substrate(
        kind: EventKind,
        severity: EventSeverity,
        source: impl Into<String>,
        summary: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            severity,
            source: source.into(),
            summary: summary.into(),
            follow_up: None,
            trust: Trust::Substrate,
            correlation_id: None,
        }
    }

    /// Attach the command a reader runs to get detail.
    #[must_use]
    pub fn with_follow_up(mut self, follow_up: impl Into<String>) -> Self {
        self.follow_up = Some(follow_up.into());
        self
    }

    /// Attach the coalescing key.
    #[must_use]
    pub fn with_correlation_id(mut self, correlation_id: impl Into<String>) -> Self {
        self.correlation_id = Some(correlation_id.into());
        self
    }

    /// Mark the event's text as quoting something from outside Agent
    /// Harbor.
    #[must_use]
    pub fn external(mut self) -> Self {
        self.trust = Trust::External;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_kind_accepts_the_spec_kinds() {
        for kind in [
            "session.finished",
            "session.slow",
            "workflow.milestone_landed",
        ] {
            assert_eq!(EventKind::new(kind).expect("valid kind").as_str(), kind);
        }
    }

    #[test]
    fn event_kind_refuses_framing_hazards() {
        // A newline in a kind would split one event across two lines of
        // the `ah agent notifications` stream (M2).
        assert!(matches!(
            EventKind::new("session.\nfinished"),
            Err(EventKindError::IllegalCharacter { .. })
        ));
        assert!(matches!(
            EventKind::new("Session.Finished"),
            Err(EventKindError::IllegalCharacter { .. })
        ));
        assert!(matches!(
            EventKind::new("session finished"),
            Err(EventKindError::IllegalCharacter { .. })
        ));
        assert_eq!(EventKind::new(""), Err(EventKindError::Empty));
        assert!(matches!(
            EventKind::new("session."),
            Err(EventKindError::EmptySegment(_))
        ));
        assert!(matches!(
            EventKind::new(".session"),
            Err(EventKindError::EmptySegment(_))
        ));
        assert!(matches!(
            EventKind::new("session..finished"),
            Err(EventKindError::EmptySegment(_))
        ));
    }

    #[test]
    fn event_kind_validation_survives_serde() {
        // The kind arrives from the wire in M2 (`--since` replay) and from
        // the DB, so the validation has to be on the deserialize path too,
        // not only in `new`.
        let ok: EventKind =
            serde_json::from_str("\"session.finished\"").expect("valid kind deserializes");
        assert_eq!(ok.as_str(), "session.finished");
        assert!(serde_json::from_str::<EventKind>("\"session finished\"").is_err());
    }

    #[test]
    fn severity_round_trips_through_the_db_string() {
        for severity in [
            EventSeverity::Info,
            EventSeverity::Warning,
            EventSeverity::Error,
        ] {
            assert_eq!(
                EventSeverity::from_str_db(severity.as_str()),
                Some(severity)
            );
        }
        assert_eq!(EventSeverity::from_str_db("critical"), None);
    }

    #[test]
    fn new_event_defaults_to_external_when_unlabelled() {
        // Fail closed: a producer that forgot to label is treated as
        // quoting hostile content, not as substrate-generated.
        let decoded: NewEvent = serde_json::from_value(serde_json::json!({
            "kind": "session.finished",
            "severity": "info",
            "source": "executor:builder-02",
            "summary": "done",
        }))
        .expect("decode");
        assert_eq!(decoded.trust, Trust::External);
        assert_eq!(
            NewEvent::substrate(
                EventKind::new("session.finished").expect("kind"),
                EventSeverity::Info,
                "executor:builder-02",
                "done",
            )
            .trust,
            Trust::Substrate
        );
    }

    #[test]
    fn event_serializes_to_the_spec_event_shape() {
        let event = NotificationEvent {
            id: 41,
            ts: chrono::DateTime::parse_from_rfc3339("2026-09-26T11:03:22Z")
                .expect("ts")
                .with_timezone(&Utc),
            kind: EventKind::new("session.failed").expect("kind"),
            severity: EventSeverity::Warning,
            source: "executor:builder-02".to_string(),
            summary: "reviewer session ses_01JD8Z exited 1 after 12s".to_string(),
            follow_up: Some("ah session logs ses_01JD8Z --tail 50".to_string()),
            trust: Trust::Substrate,
            correlation_id: None,
            retracted: false,
            supersedes: None,
            supersession: None,
            status: None,
            resumable: None,
        };
        let json = serde_json::to_value(&event).expect("serialize");
        assert_eq!(json["id"], serde_json::json!(41));
        assert_eq!(json["kind"], serde_json::json!("session.failed"));
        assert_eq!(json["severity"], serde_json::json!("warning"));
        assert_eq!(json["trust"], serde_json::json!("substrate"));
        assert_eq!(
            json["follow_up"],
            serde_json::json!("ah session logs ses_01JD8Z --tail 50")
        );
        assert_eq!(json["retracted"], serde_json::json!(false));
        for key in ["supersedes", "supersession"] {
            assert!(
                json.get(key).is_none(),
                "an ordinary event carries no `{key}` key: {json}"
            );
        }
        let back: NotificationEvent = serde_json::from_value(json).expect("round trip");
        assert_eq!(back, event);

        // A retraction event is the same shape with the superseded id
        // present, so one reader contract covers both — and says which it is.
        let retraction = NotificationEvent {
            id: 42,
            supersedes: Some(41),
            supersession: Some(SupersessionKind::Retraction),
            status: None,
            resumable: None,
            summary: "retraction: event 41 (session.failed) no longer applies".to_string(),
            ..event.clone()
        };
        let json = serde_json::to_value(&retraction).expect("serialize retraction");
        assert_eq!(json["supersedes"], serde_json::json!(41));
        assert_eq!(json["supersession"], serde_json::json!("retraction"));
        assert_eq!(
            serde_json::from_value::<NotificationEvent>(json.clone()).expect("round trip"),
            retraction
        );

        // A line written before replacements existed carries `supersedes`
        // alone, and was a retraction.
        let mut older = json;
        older.as_object_mut().expect("object").remove("supersession");
        let older: NotificationEvent = serde_json::from_value(older).expect("an older line");
        assert_eq!(older.superseded(), Some((41, SupersessionKind::Retraction)));

        let replacement = NotificationEvent {
            id: 43,
            supersedes: Some(41),
            supersession: Some(SupersessionKind::Replacement),
            status: None,
            resumable: None,
            ..event.clone()
        };
        let json = serde_json::to_value(&replacement).expect("serialize replacement");
        assert_eq!(json["supersession"], serde_json::json!("replacement"));
        assert_eq!(
            serde_json::from_value::<NotificationEvent>(json)
                .expect("round trip")
                .superseded(),
            Some((41, SupersessionKind::Replacement))
        );
    }
}
