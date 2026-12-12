// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The [`AgentSessionDispatch`] trait — the abstraction boundary between
//! the [`AgentSessionSink`](crate::sinks::agent_session::AgentSessionSink)
//! and whatever machinery knows **which agent session a notification
//! belongs to, and whether a monitor is currently draining its queue**.
//!
//! ## Why a trait
//!
//! Exactly the reason [`ChatSessionDispatch`] is one: the sink needs two
//! lookups the notification subsystem has no business owning —
//!
//!   * "which agent session belongs to this recipient?", and
//!   * "is a monitor attached to it right now?"
//!
//! — and they have different owners.  The first is
//! [`AgentSessionRecords`](crate::agent_session_records::AgentSessionRecords),
//! which M2 ships: the session record answers which session an id names and
//! which organization owns it.  The second is the session bootstrap that
//! starts one monitor per session and advertises it in the agent's
//! environment (`specs/Agent-Notification-Channel.md` § Lifecycle), which has
//! not landed.  Keeping the boundary a trait means M1 shipped the sink and its
//! admission policy with a test double, and the milestone that can report
//! presence composes the two without touching the sink.
//!
//! ## Why the target is never read from the notification
//!
//! [`AgentSessionDispatch::attached_monitor`] takes the *authenticated*
//! `org_id` and the recipient id, and the implementation is required to
//! resolve the session from the session record.  A notification that could
//! name its own destination session would be a cross-tenant delivery
//! primitive — the same defect this campaign found in nine chat-install
//! endpoints, where the target organization was read from the request
//! instead of the authenticated context.
//!
//! [`ChatSessionDispatch`]: crate::sinks::chat_session_dispatch::ChatSessionDispatch

use crate::agent_event::{EventId, NewEvent};
use crate::agent_event_queue::{AgentEventQueue, QueueError};
use crate::sinks::chat_session_dispatch::DispatchError;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// A live agent session with a monitor draining its queue.
///
/// Returned by [`AgentSessionDispatch::attached_monitor`]; `None` from that
/// call means "no monitor attached", which the sink reports as
/// [`SinkError::Unavailable`](crate::sink::SinkError::Unavailable) so the
/// router falls through to the operator's usual channels.  An unattended
/// session degrades to human sinks rather than dropping events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachedMonitor {
    /// The agent-harbor session id whose queue the monitor drains.
    pub session_id: String,
    /// Tenant the session belongs to, taken from the session record.  The
    /// sink compares it against the notification's `org_id` and refuses a
    /// mismatch, so a buggy resolver cannot cross tenants silently.
    pub org_id: String,
}

/// The dispatch surface [`AgentSessionSink`] consults.
///
/// [`AgentSessionSink`]: crate::sinks::agent_session::AgentSessionSink
#[async_trait]
pub trait AgentSessionDispatch: Send + Sync {
    /// Resolve the agent session for `(org_id, recipient_id)` when a
    /// monitor is attached to it.
    ///
    /// `Ok(None)` means no monitor is attached — not an error.  A session
    /// whose monitor died is a normal state: the sink becomes unavailable,
    /// the router fails over, and a replacement monitor may attach later
    /// with `--since`.
    async fn attached_monitor(
        &self,
        org_id: &str,
        recipient_id: &str,
    ) -> Result<Option<AttachedMonitor>, DispatchError>;

    /// Append `event` to the monitored session's queue, returning the id
    /// the queue assigned so the sink can address it for retraction.
    async fn publish_event(
        &self,
        monitor: &AttachedMonitor,
        event: NewEvent,
    ) -> Result<EventId, DispatchError>;

    /// Mark a previously published event retracted.
    async fn retract_event(
        &self,
        monitor: &AttachedMonitor,
        id: EventId,
    ) -> Result<(), DispatchError>;

    /// Quick health probe used by the sink's `is_available()`.
    async fn is_available(&self) -> bool {
        true
    }
}

/// Production dispatch: appends to a real [`AgentEventQueue`].
///
/// **Honesty note, M1 — still accurate after M2.** [`Self::attached_monitor`]
/// always returns `Ok(None)`, so a route pointing at
/// [`SinkKind::AgentSession`](crate::model::SinkKind::AgentSession) reports
/// `Unavailable` for every delivery and the router falls through to the human
/// sinks — the correct failing-closed behaviour for a channel whose spec says
/// an agent whose delivery tier is unknown falls back to human sinks.
///
/// M2 split the two facts this answer needs apart, and shipped one of them:
///
///   * **which session, in which organization** — now answered by
///     [`AgentSessionRecords`](crate::agent_session_records::AgentSessionRecords),
///     which resolves a session id *within the authenticated organization* and
///     reports the `org_id` of the session record rather than the requested
///     one.  `ah agent notifications` reads its queue through it, and its cross-tenant
///     refusal is pinned at two layers.
///   * **whether a monitor is draining that queue** — still unanswered.  Only
///     the session bootstrap that starts one monitor per session can report
///     presence (`specs/Agent-Notification-Channel.md` § Lifecycle), and M2
///     ships no source for it.  Resolving a session is *not* evidence that
///     anything is reading it, so this dispatch does not consult the resolver:
///     answering `Some` on resolution alone would claim an attached monitor
///     that may not exist and suppress the failover to the operator's channels.
///
/// The publish path is *not* stubbed: once an [`AttachedMonitor`] reaches this
/// dispatch, events land in the persisted queue.  That keeps the untested
/// surface to exactly the presence source, rather than to the presence source
/// plus a write path nobody has run.
pub struct ProductionAgentSessionDispatch {
    queue: AgentEventQueue,
}

impl ProductionAgentSessionDispatch {
    /// Build a dispatch over `queue`.
    pub fn new(queue: AgentEventQueue) -> Self {
        Self { queue }
    }

    /// The queue this dispatch appends to.
    pub fn queue(&self) -> &AgentEventQueue {
        &self.queue
    }
}

/// Map a [`QueueError`] onto the dispatch error the sink understands.
///
/// An admission refusal is `Rejected`: the channel is default-deny and a
/// kind that is not registered will never become registered by retrying.
/// An unknown event id and a claim on the queue's reserved retraction source
/// are `Rejected` for the same reason, and everything else is `Internal`.
fn map_queue_error(error: QueueError) -> DispatchError {
    match error {
        QueueError::Admission(inner) => DispatchError::Rejected(inner.to_string()),
        QueueError::UnknownEvent { .. } | QueueError::ReservedSource => {
            DispatchError::Rejected(error.to_string())
        }
        other => DispatchError::Internal(other.to_string()),
    }
}

#[async_trait]
impl AgentSessionDispatch for ProductionAgentSessionDispatch {
    async fn attached_monitor(
        &self,
        _org_id: &str,
        _recipient_id: &str,
    ) -> Result<Option<AttachedMonitor>, DispatchError> {
        // See the type-level honesty note.
        Ok(None)
    }

    async fn publish_event(
        &self,
        monitor: &AttachedMonitor,
        event: NewEvent,
    ) -> Result<EventId, DispatchError> {
        self.queue
            .append(&monitor.org_id, &monitor.session_id, event)
            .await
            .map(|stored| stored.id)
            .map_err(map_queue_error)
    }

    async fn retract_event(
        &self,
        monitor: &AttachedMonitor,
        id: EventId,
    ) -> Result<(), DispatchError> {
        self.queue
            .retract(&monitor.org_id, &monitor.session_id, id)
            .await
            .map(|_| ())
            .map_err(map_queue_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_admission::AdmissionAllowlist;
    use crate::agent_event_queue::AgentEventQueue;

    fn dispatch() -> ProductionAgentSessionDispatch {
        // A pool that is never connected to is enough: the assertion below is
        // that `attached_monitor` answers without consulting storage at all.
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_lazy("sqlite::memory:")
            .expect("lazy in-memory pool");
        ProductionAgentSessionDispatch::new(AgentEventQueue::new(pool, AdmissionAllowlist::new()))
    }

    /// M1 fails closed: no resolver exists yet, so no notification is ever
    /// dispatched to an agent session and the router falls through to the
    /// human sinks.
    ///
    /// This is the floor M2 must not drop below. When M2 wires a real
    /// resolver it has to resolve the session **within the authenticated
    /// organization** and report the session record's own `org_id`; a
    /// resolver that echoed the requested organization back would make the
    /// sink's tenancy check vacuous, which is why the queue keys its rows by
    /// `(org_id, session_id, id)` rather than trusting that check alone.
    #[tokio::test]
    async fn m1_attaches_no_monitor_so_nothing_is_dispatched_to_an_agent() {
        let dispatch = dispatch();
        for (org_id, recipient_id) in [
            ("org-1", "agent-1"),
            ("org-2", "agent-1"),
            ("org-1", "ses_01JD8Z"),
        ] {
            assert_eq!(
                dispatch.attached_monitor(org_id, recipient_id).await.expect("resolve"),
                None,
                "M1 must resolve no monitor for ({org_id}, {recipient_id}): a session id \
                 must never be addressable until the resolver that scopes it to its own \
                 organization exists",
            );
        }
    }
}
