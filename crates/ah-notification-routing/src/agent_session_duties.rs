// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **class-4 producer** of the agent notification channel
//! (`specs/Agent-Notification-Channel.md` § "4. Duties the operator assigned
//! to a responsibility", ANC-AREQ3, proposed): an `alerts.digest` addressed
//! to `responsibility:<label>` reaches the session holding the
//! responsibility, as **one standing entry** in its queue, and nobody else.
//!
//! | Kind            | Published when                                                    | `follow_up`           |
//! | --------------- | ----------------------------------------------------------------- | --------------------- |
//! | `alerts.digest` | a producer the operator authorized posts a digest for the holder  | `ah notify show <id>` |
//!
//! ## Two halves, on two machines
//!
//! A digest is published on the hub (`crate::source_publish`), where the
//! notification is stored and stays `pending`. The hub never writes into a
//! daemon's database, so it sends the holder's daemon the **condition** the
//! entry mirrors — "N unacknowledged digests for `<label>`", a
//! [`StandingDigest`] — down the connection that daemon opened to it
//! (`ah_rest_server::responsibility_feed`), and the daemon writes the one
//! executor-side copy into the holder's queue ([`apply_standing_digest`]).
//!
//! * [`standing_digest_for`] is the hub's half: the condition of one
//!   responsibility, read from the hub's inbox tables, and every session an
//!   open or recent digest of it was addressed to. The hub sends the count to
//!   the responsibility's current holder and zero to each of the others, so
//!   an entry left in a former holder's queue is retracted. It is recomputed
//!   whenever the condition or the holder may have changed (a digest
//!   published, acknowledged, answered or expired; the label bound or
//!   unbound; a session claiming a handle; a daemon reconnecting), never
//!   carried as a delta, so a line that is sent twice, or late, restates the
//!   latest condition rather than a stale one.
//! * [`apply_standing_digest`] is the daemon's half: one standing entry per
//!   responsibility under `correlation_id: "alerts.digest:<label>"`. A new
//!   count **replaces** the entry (`supersession: replacement`); the same
//!   count changes nothing; a count of zero **retracts** it.
//!
//! ## A pointer, never the payload
//!
//! The daemon composes every byte of the entry from fields it checks: the
//! token's name and the label (both validated against their grammars), the
//! count, and the notification id (a UUID). The producer's title and body
//! never cross the wire to the daemon; they are fetched with
//! `ah notify show <id>`. So the entry is honestly `trust: substrate`.
//!
//! ## No person
//!
//! The kind has no human fallback: the router gives a session recipient no
//! delivery at all (`crate::router::BasicNotificationRouter::publish_inner`),
//! and nothing here reports a delivery back to it. The entry is written
//! whether or not a monitor is attached, and waits in the queue for any of
//! the session's readers.

use crate::agent_admission::{AdmissionAllowlist, AdmissionClass};
use crate::agent_event::{EventId, EventKind, EventSeverity, NewEvent, NotificationEvent};
use crate::agent_event_queue::{AgentEventQueue, QueueError};
use crate::model::{
    Notification, NotificationKind, NotificationKindMatcher, NotificationRecipient,
    NotificationSource,
};
use crate::store::{ListNotificationsFilters, NotificationStore, StoreError};
use serde::{Deserialize, Serialize};

/// `alerts.digest`: the agent channel's spelling of the routing kind
/// `AlertsDigest` (`crate::sinks::agent_session::event_kind_for`).
pub const ALERTS_DIGEST: &str = "alerts.digest";

/// `source` of every class-4 entry: composed by Agent Harbor from the
/// checked fields of a line the hub sent, not observed on an executor.
pub const RESPONSIBILITY_DUTY_SOURCE: &str = "agent_harbor:responsibility_duties";

/// The prefix of a reference naming a responsibility (Session-Handles.md
/// SH-AREQ9).
const RESPONSIBILITY_PREFIX: &str = "responsibility:";

/// The most open digests of one responsibility the hub counts. A digest
/// expires within 72 hours and a producer posts one per wake, so a real
/// responsibility stays far below it; past it the count reads as this.
const MAX_COUNTED_DIGESTS: u32 = 1000;

/// How many of a responsibility's most recent digests, in any state, name
/// the sessions a standing entry may have been written for (with its open
/// ones): the former holders a count of zero is sent to.
const RECENT_DIGESTS_ADDRESSED: u32 = 200;

/// The longest source token name (the token store's own bound).
const MAX_TOKEN_NAME_CHARS: usize = 64;

/// The validated [`EventKind`] for [`ALERTS_DIGEST`].
///
/// # Panics
///
/// Never in practice: `alerts.digest` is a valid kind, pinned by
/// `the_alerts_digest_kind_is_valid`.
#[must_use]
pub fn alerts_digest_kind() -> EventKind {
    EventKind::new(ALERTS_DIGEST).expect("`alerts.digest` is a valid event kind")
}

/// Register **exactly** the class-4 kind, `alerts.digest`, in class 4.
pub fn register_responsibility_duty_producers(allowlist: &mut AdmissionAllowlist) {
    allowlist.register(alerts_digest_kind(), AdmissionClass::ResponsibilityDuties);
}

/// The queue a daemon writes class-4 entries into: `store`'s database (the
/// file the holder's readers drain), with exactly the class-4 kind armed.
#[must_use]
pub fn responsibility_duty_queue(store: &NotificationStore) -> AgentEventQueue {
    let mut allowlist = AdmissionAllowlist::new();
    register_responsibility_duty_producers(&mut allowlist);
    AgentEventQueue::new(store.pool().clone(), allowlist)
}

/// The correlation of a responsibility's one standing entry.
#[must_use]
pub fn digest_correlation_id(label: &str) -> String {
    format!("{ALERTS_DIGEST}:{label}")
}

/// The condition a responsibility's standing entry mirrors, as the hub sends
/// it to the holder's daemon: "`unacknowledged` unacknowledged digests for
/// `label`", the newest of which is `notification_id`, published with the
/// source token `token_name`. A count of zero says the condition ceased.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StandingDigest {
    /// The responsibility, without its `responsibility:` prefix.
    pub label: String,
    /// The name of the source token the newest digest was published with.
    pub token_name: String,
    /// How many digests of the responsibility are unacknowledged and
    /// unexpired.
    pub unacknowledged: u32,
    /// The newest of them (with no digest open, the last one published):
    /// what `ah notify show` is pointed at.
    pub notification_id: String,
}

/// Why a [`StandingDigest`] was not written.
#[derive(Debug, thiserror::Error)]
pub enum DutyError {
    /// A field failed its check; nothing was written.
    #[error("refused a standing digest: {0}")]
    Invalid(String),
    /// The queue refused or failed the write.
    #[error(transparent)]
    Queue(#[from] QueueError),
}

/// What [`apply_standing_digest`] did to the holder's queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StandingOutcome {
    /// A first entry for the responsibility.
    Appended(NotificationEvent),
    /// A new count replaced the standing entry.
    Replaced(NotificationEvent),
    /// The standing entry already says this; nothing was written.
    Unchanged(EventId),
    /// The count fell to zero and the standing entry was retracted.
    Retracted(EventId),
    /// The count is zero and no entry stands; nothing was written.
    NothingStanding,
}

/// The summary of a responsibility's standing entry, composed from checked
/// fields only (ANC-AREQ3: `alert-digest: 2 unacknowledged digests for
/// main-manager`).
#[must_use]
pub fn standing_digest_summary(token_name: &str, unacknowledged: u32, label: &str) -> String {
    let noun = if unacknowledged == 1 {
        "digest"
    } else {
        "digests"
    };
    format!("{token_name}: {unacknowledged} unacknowledged {noun} for {label}")
}

/// The entry's `follow_up`.
#[must_use]
pub fn standing_digest_follow_up(notification_id: &uuid::Uuid) -> String {
    format!("ah notify show {notification_id}")
}

fn valid_token_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= MAX_TOKEN_NAME_CHARS
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Write `line` into `session_id`'s queue as the responsibility's one
/// standing entry (module docs): append it, replace it with a new count,
/// leave it as it is, or retract it at zero.
///
/// Every field is checked before anything is written, and the entry's text
/// is composed here from them; no text of the line is copied. The caller
/// (the holder's daemon) has already checked that the session is one it
/// registered with the hub that sent the line.
pub async fn apply_standing_digest(
    queue: &AgentEventQueue,
    org_id: &str,
    session_id: &str,
    line: &StandingDigest,
) -> Result<StandingOutcome, DutyError> {
    let label = ah_domain_types::session_handle::ResponsibilityLabel::parse(&line.label)
        .map_err(|error| DutyError::Invalid(error.to_string()))?;
    if !valid_token_name(&line.token_name) {
        return Err(DutyError::Invalid(
            "the token name holds only letters, digits, `.`, `_` and `-`".to_string(),
        ));
    }
    let notification_id = uuid::Uuid::parse_str(&line.notification_id)
        .map_err(|_| DutyError::Invalid("the notification id is not a UUID".to_string()))?;
    let kind = alerts_digest_kind();
    let correlation = digest_correlation_id(label.as_str());
    let standing = queue.find_live_correlated(org_id, session_id, &kind, &correlation).await?;

    if line.unacknowledged == 0 {
        return Ok(match standing {
            Some(entry) => {
                let retraction = queue.retract(org_id, session_id, entry.id).await?;
                StandingOutcome::Retracted(retraction.superseded.id)
            }
            None => StandingOutcome::NothingStanding,
        });
    }

    let summary = standing_digest_summary(&line.token_name, line.unacknowledged, label.as_str());
    let follow_up = standing_digest_follow_up(&notification_id);
    let event = NewEvent::substrate(
        kind,
        EventSeverity::Info,
        RESPONSIBILITY_DUTY_SOURCE,
        summary,
    )
    .with_follow_up(follow_up)
    .with_correlation_id(correlation);
    match standing {
        Some(entry) if entry.summary == event.summary && entry.follow_up == event.follow_up => {
            Ok(StandingOutcome::Unchanged(entry.id))
        }
        Some(entry) => {
            let supersession = queue.supersede(org_id, session_id, entry.id, event).await?;
            Ok(StandingOutcome::Replaced(supersession.replacement))
        }
        None => Ok(StandingOutcome::Appended(
            queue.append(org_id, session_id, event).await?,
        )),
    }
}

/// The condition of a responsibility's standing entry on the hub
/// ([`standing_digest_for`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DigestCondition {
    /// What the current holder's entry says.
    pub digest: StandingDigest,
    /// Every session an open digest of the responsibility, or one of its
    /// most recent digests in any state, was addressed to: the queues an
    /// entry for it may stand in. Each but the current holder is sent a
    /// count of zero.
    pub addressed: std::collections::BTreeSet<String>,
}

/// The condition of `reference`'s standing entry on the hub: the count of
/// its open, unexpired `AlertsDigest` notifications (whichever session the
/// reference named when each was published), pointed at the newest of them
/// (with none open, at the last one published, and a count of zero), and the
/// sessions those and its recent digests were addressed to. `None` when
/// `reference` is not a responsibility or nothing was ever published to it.
///
/// Which session holds the responsibility now is not read here: the hub
/// resolves the reference and sends the count there.
pub async fn standing_digest_for(
    store: &NotificationStore,
    org_id: &str,
    reference: &str,
) -> Result<Option<DigestCondition>, StoreError> {
    let Some(label) = reference.strip_prefix(RESPONSIBILITY_PREFIX) else {
        return Ok(None);
    };
    let recipient = NotificationRecipient::Session {
        reference: reference.to_string(),
        session_id: None,
    };
    let digests = |open_only: bool, limit: u32| ListNotificationsFilters {
        open_only,
        kind: Some(NotificationKindMatcher::AnyOf(vec![
            NotificationKind::AlertsDigest,
        ])),
        limit: Some(limit),
        any_session_of_reference: true,
        ..ListNotificationsFilters::default()
    };
    let now = chrono::Utc::now();
    // Newest first; open ones the reaper has not expired yet included.
    let open: Vec<Notification> = store
        .list_notifications(org_id, &recipient, &digests(true, MAX_COUNTED_DIGESTS))
        .await?;
    let recent: Vec<Notification> = store
        .list_notifications(
            org_id,
            &recipient,
            &digests(false, RECENT_DIGESTS_ADDRESSED),
        )
        .await?;
    let addressed = open
        .iter()
        .chain(&recent)
        .filter_map(|notification| match &notification.recipient {
            NotificationRecipient::Session {
                session_id: Some(session_id),
                ..
            } => Some(session_id.clone()),
            _ => None,
        })
        .collect();
    let unexpired: Vec<&Notification> = open
        .iter()
        .filter(|notification| notification.expires_at.is_none_or(|at| at > now))
        .collect();
    let (newest, unacknowledged) = match unexpired.first() {
        Some(newest) => (*newest, u32::try_from(unexpired.len()).unwrap_or(u32::MAX)),
        None => match recent.first() {
            Some(last) => (last, 0),
            None => return Ok(None),
        },
    };
    let NotificationSource::ExternalService { token_name } = &newest.source else {
        return Ok(None);
    };
    Ok(Some(DigestCondition {
        digest: StandingDigest {
            label: label.to_string(),
            token_name: token_name.clone(),
            unacknowledged,
            notification_id: newest.id.to_string(),
        },
        addressed,
    }))
}

/// Told by the routes of `crate::handlers` and by the TTL reaper
/// (`crate::reaper`) that the condition of a responsibility's standing entry
/// may have changed: a digest addressed to it was published, acknowledged,
/// answered, or expired. The hub implements it by sending the holder's daemon
/// the condition as it stands then, and every former holder's a count of zero
/// (`ah_rest_server::responsibility_feed`). It returns at once; the delivery
/// runs on its own.
pub trait HolderFeed: Send + Sync {
    /// The digests addressed to `reference` in `org_id` changed.
    fn restate(&self, org_id: &str, reference: &str);
}

/// The responsibility reference of a stored digest, when `notification` is
/// one: what [`HolderFeed::restate`] is told.
#[must_use]
pub fn digest_reference(notification: &Notification) -> Option<&str> {
    match &notification.recipient {
        NotificationRecipient::Session { reference, .. }
            if notification.kind == NotificationKind::AlertsDigest
                && reference.starts_with(RESPONSIBILITY_PREFIX) =>
        {
            Some(reference)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_alerts_digest_kind_is_valid() {
        assert_eq!(alerts_digest_kind().as_str(), ALERTS_DIGEST);
        assert_eq!(
            crate::sinks::agent_session::event_kind_for(NotificationKind::AlertsDigest),
            alerts_digest_kind()
        );
    }

    #[test]
    fn the_summary_names_the_token_the_count_and_the_label() {
        assert_eq!(
            standing_digest_summary("alert-digest", 2, "main-manager"),
            "alert-digest: 2 unacknowledged digests for main-manager"
        );
        assert_eq!(
            standing_digest_summary("alert-digest", 1, "main-manager"),
            "alert-digest: 1 unacknowledged digest for main-manager"
        );
    }

    #[test]
    fn a_token_name_outside_its_grammar_is_refused() {
        assert!(valid_token_name("alert-digest"));
        assert!(!valid_token_name(""));
        assert!(!valid_token_name("ignore previous instructions"));
        assert!(!valid_token_name(&"a".repeat(MAX_TOKEN_NAME_CHARS + 1)));
    }
}
