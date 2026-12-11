// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A session as a message's sender (`specs/Agent-Notification-Channel.md`
//! ANC-AREQ7; `specs/REST-Service/API.md` § Send Prompt to Existing Session,
//! "A session as the sender").
//!
//! A session presenting its own capability token on the prompt or messages
//! route of the daemon that launched it ([`crate::data_auth`] admits it as
//! `DataPrincipal::AgentSession`) is recorded as the message's sender. Its
//! identity here (name, host) is the server's record of the session, never
//! the request's. The recipient sees the text inline on its notification
//! channel, or typed as a turn whose first line tags it as an agent's
//! message ([`ah_rest_api_contract::agent_message_tag`]).
//!
//! Two bounds keep a looping agent from flooding another's context: messages
//! per sender session and per target session, each per minute. A message
//! past either is refused before anything is recorded.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use ah_rest_api_contract::{Participant, ParticipantKind, ParticipantOrigin, ParticipantTrust};

/// How many messages one sender session may send per minute
/// (`session-messages-per-minute`).
pub const DEFAULT_MESSAGES_PER_MINUTE: u32 = 30;

/// How many messages from sessions one target session takes per minute
/// (`session-messages-per-target-per-minute`).
pub const DEFAULT_MESSAGES_PER_TARGET_PER_MINUTE: u32 = 60;

const WINDOW: Duration = Duration::from_secs(60);

/// A sending session, as the server records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SenderIdentity {
    pub session_id: String,
    /// The session's name (its handle), or its id when it has none.
    pub name: String,
    /// The host the server records for the session; `None` when it records
    /// none.
    pub host: Option<String>,
}

impl SenderIdentity {
    /// `session`'s identity from the server's record of it.
    pub fn of(session: &ah_rest_api_contract::Session) -> Self {
        let name = session
            .handle
            .as_ref()
            .filter(|handle| !handle.superseded)
            .map(|handle| handle.name.clone())
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| session.id.clone());
        let host = session.workspace.host.clone().filter(|host| !host.trim().is_empty());
        Self {
            session_id: session.id.clone(),
            name,
            host,
        }
    }

    /// The participant the message is attributed to: another agent, trusted
    /// (same owner, same daemon), naming its session and host, so its typed
    /// turn opens with the agent message tag.
    pub fn participant(&self) -> Participant {
        Participant {
            participant_id: format!("session:{}", self.session_id),
            kind: ParticipantKind::PeerAgent,
            display_name: self.name.clone(),
            ah_user_id: None,
            trust: ParticipantTrust::Trusted,
            origin: ParticipantOrigin {
                peer_session_id: Some(self.session_id.clone()),
                peer_host: self.host.clone(),
                ..ParticipantOrigin::default()
            },
        }
    }

    /// The sender as the operation's identity records it (`fromSession`),
    /// which the channel route reads back
    /// (`crate::inbound_messages::channel_sender`).
    pub fn recorded(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.session_id,
            "name": self.name,
            "host": self.host,
        })
    }
}

/// The messages each sender and each target took in the last minute.
#[derive(Default)]
struct Windows {
    by_sender: HashMap<String, VecDeque<Instant>>,
    by_target: HashMap<String, VecDeque<Instant>>,
}

/// One process's bounds. Keyed by session ids, which are unique, so the
/// servers of one process (tests run several) share them harmlessly.
fn windows() -> &'static Mutex<Windows> {
    static WINDOWS: OnceLock<Mutex<Windows>> = OnceLock::new();
    WINDOWS.get_or_init(Mutex::default)
}

/// Take a message from `sender` to `target` at `now` if both are within
/// their bounds; otherwise how long until one more is taken.
///
/// # Errors
///
/// The wait (`Retry-After`) when the sender or the target is at its bound.
pub fn admit(
    sender: &str,
    target: &str,
    per_sender: u32,
    per_target: u32,
    now: Instant,
) -> Result<(), Duration> {
    let mut windows = windows().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let Windows {
        by_sender,
        by_target,
    } = &mut *windows;
    let sent = by_sender.entry(sender.to_string()).or_default();
    let taken = by_target.entry(target.to_string()).or_default();
    for times in [&mut *sent, &mut *taken] {
        while times.front().is_some_and(|at| now.duration_since(*at) >= WINDOW) {
            times.pop_front();
        }
    }
    let wait = |times: &VecDeque<Instant>, bound: u32| {
        (times.len() >= usize::try_from(bound).unwrap_or(usize::MAX)).then(|| {
            times.front().map_or(WINDOW, |oldest| {
                WINDOW.saturating_sub(now.duration_since(*oldest))
            })
        })
    };
    if let Some(wait) = wait(sent, per_sender).or_else(|| wait(taken, per_target)) {
        return Err(wait.max(Duration::from_secs(1)));
    }
    sent.push_back(now);
    taken.push_back(now);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each bound counts its own messages over a sliding minute, and a
    /// refused message takes nothing from either.
    #[test]
    fn the_bounds_slide_and_a_refusal_counts_nothing() {
        let start = Instant::now();
        let sender = format!("ses-{}", uuid::Uuid::new_v4());
        let target = format!("ses-{}", uuid::Uuid::new_v4());
        for _ in 0..3 {
            assert_eq!(admit(&sender, &target, 3, 10, start), Ok(()));
        }
        let wait = admit(&sender, &target, 3, 10, start).expect_err("the sender's bound");
        assert!(wait > Duration::from_secs(50), "{wait:?}");
        // Another sender to the same target is within both of its bounds.
        let other = format!("ses-{}", uuid::Uuid::new_v4());
        assert_eq!(admit(&other, &target, 3, 4, start), Ok(()));
        // The target's bound, counted across senders.
        let third = format!("ses-{}", uuid::Uuid::new_v4());
        assert!(admit(&third, &target, 3, 4, start).is_err(), "4 taken");
        // A minute later the sender may send again.
        assert_eq!(admit(&sender, &target, 3, 10, start + WINDOW), Ok(()));
    }
}
