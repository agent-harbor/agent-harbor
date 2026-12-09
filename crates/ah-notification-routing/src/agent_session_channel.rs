// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Whether a session has an **active notification channel**
//! (`specs/Agent-Notification-Channel.md` ANC-AREQ7): the one question every
//! caller that routes a message to a session asks before it chooses the
//! channel over typing the message at the agent's prompt boundary.
//!
//! ## What counts
//!
//! A session's own `ah agent notifications` (`ah agent monitor`) attached: a
//! presence heartbeat younger than its TTL
//! ([`crate::agent_session_presence`]). Only a channel that can **start a
//! turn by itself** counts. The monitor's stream does: an idle Claude Code
//! starts a turn when its `Monitor` tool reports a line. The launch tiers
//! ANC-AREQ7 also names (a verified `native-hook`, `proxy-inject`) deliver
//! only at the agent's next tool call or request, so a message to an idle
//! agent would wait for a turn something else starts. The approved amendment
//! gives those tiers a typed backstop (TUI injection types an event no
//! delivering reader passed when the agent reaches its prompt); until that
//! backstop exists they are not counted, and their messages are typed by the
//! fallback. `inject-next-turn` and `inject-mid-turn` are TUI injection,
//! which types into the terminal like the fallback itself.

use chrono::{DateTime, Utc};

use crate::agent_event_queue::QueueError;
use crate::agent_session_presence::MonitorPresence;

/// The readers that write a session's events **into its agent**, whose
/// positions say whether an event reached it: the session's own monitor
/// (by the row that outlives it), the hook, the Active Proxy note and TUI
/// injection.
pub const AGENT_DELIVERING_READERS: [&str; 4] = [
    ah_domain_types::notification_readers::MONITOR_DELIVERED_READER,
    ah_domain_types::notification_readers::HOOK_READER,
    ah_domain_types::notification_readers::PROXY_INJECT_READER,
    ah_domain_types::notification_readers::TUI_INJECT_READER,
];

/// Whether `session_id` in `org_id` has an active notification channel at
/// `now`, in the queue database behind `pool` (either backend: the daemon's
/// file, or a PostgreSQL hub's database). See the module docs for what counts.
///
/// # Errors
///
/// [`QueueError`] when the database cannot be read. A caller routing a
/// message treats that as "no channel": the fallback still delivers.
pub async fn session_has_active_channel(
    pool: impl Into<crate::queue_pool::QueuePool>,
    org_id: &str,
    session_id: &str,
    now: DateTime<Utc>,
) -> Result<bool, QueueError> {
    MonitorPresence::new(pool).attached(org_id, session_id, now).await
}

impl crate::agent_session_producers::AgentSessionProgress {
    /// [`session_has_active_channel`] in this publisher's database — the one
    /// the recipient's monitor records its presence in.
    ///
    /// # Errors
    ///
    /// As [`session_has_active_channel`].
    pub async fn session_has_active_channel(
        &self,
        org_id: &str,
        session_id: &str,
        now: DateTime<Utc>,
    ) -> Result<bool, QueueError> {
        session_has_active_channel(self.queue().pool().clone(), org_id, session_id, now).await
    }
}
