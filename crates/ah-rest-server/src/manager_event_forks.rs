// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! How long the Manager's sessions live (`specs/Manager-Agent.md`
//! FM-AREQ25, FM-AREQ27, § Event forks and their lifetime;
//! `specs/Configuration.md` → `[manager]` Section).
//!
//! These are the settings [`crate::manager_session::SessionSpawnManagerLlm`]
//! runs by: how long an event fork may go on taking events
//! (`manager.event-forking-ttl`), how large its context may grow
//! (`manager.max-tokens-in-fork`), what an event does when the live event
//! fork is busy (`manager.busy-fork-policy`), and how long a conversation's
//! session stays in its live back-and-forth (`conversation-stickiness-secs`).
//! The defaults reproduce the design of 2026-11-13 exactly: one fresh fork
//! per event, and a conversation sticky for 30 minutes.

use std::fmt;
use std::str::FromStr;
use std::time::Duration;

/// What an event does when it arrives while the live event fork is busy
/// with another (`manager.busy-fork-policy`). Both are built so an A/B
/// comparison can choose the default (operator, 2026-11-19).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BusyForkPolicy {
    /// The event gets a fresh fork, which becomes the live event fork, so no
    /// event waits behind another (the default until the comparison decides).
    #[default]
    NewFork,
    /// The event waits for the live fork and is delivered to it after the
    /// fork's current event.
    Queue,
}

impl BusyForkPolicy {
    /// The value as the configuration spells it.
    pub fn name(self) -> &'static str {
        match self {
            Self::NewFork => "new-fork",
            Self::Queue => "queue",
        }
    }
}

impl fmt::Display for BusyForkPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for BusyForkPolicy {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim() {
            "new-fork" => Ok(Self::NewFork),
            "queue" => Ok(Self::Queue),
            other => Err(format!(
                "{other:?} is not a busy-fork policy: expected \"new-fork\" or \"queue\""
            )),
        }
    }
}

/// The default `manager.max-tokens-in-fork` (operator, 2026-11-19).
pub const DEFAULT_MAX_TOKENS_IN_FORK: u64 = 60_000;

/// The default `conversation-stickiness-secs`.
pub const DEFAULT_CONVERSATION_STICKINESS: Duration = Duration::from_secs(30 * 60);

/// The lifetime settings of the Manager's sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EventForkSettings {
    /// `manager.event-forking-ttl`: how long an event fork may take further
    /// events, counted from its creation. Zero gives every event a fresh
    /// fork, which ends with it.
    pub ttl: Duration,
    /// `manager.max-tokens-in-fork`: a fork whose context has reached this
    /// size takes no further event.
    pub max_tokens_in_fork: u64,
    /// `manager.busy-fork-policy`.
    pub busy_fork_policy: BusyForkPolicy,
    /// `conversation-stickiness-secs`: how long after its last turn a
    /// conversation's session still takes the conversation's next message.
    /// Independent of the three above (FM-AREQ27).
    pub conversation_stickiness: Duration,
}

impl Default for EventForkSettings {
    fn default() -> Self {
        Self {
            ttl: Duration::ZERO,
            max_tokens_in_fork: DEFAULT_MAX_TOKENS_IN_FORK,
            busy_fork_policy: BusyForkPolicy::default(),
            conversation_stickiness: DEFAULT_CONVERSATION_STICKINESS,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_are_one_fresh_fork_per_event() {
        let settings = EventForkSettings::default();
        assert_eq!(settings.ttl, Duration::ZERO);
        assert_eq!(settings.max_tokens_in_fork, 60_000);
        assert_eq!(settings.busy_fork_policy, BusyForkPolicy::NewFork);
        assert_eq!(settings.conversation_stickiness, Duration::from_secs(1_800));
    }

    #[test]
    fn a_busy_fork_policy_is_new_fork_or_queue() {
        assert_eq!("new-fork".parse(), Ok(BusyForkPolicy::NewFork));
        assert_eq!(" queue ".parse(), Ok(BusyForkPolicy::Queue));
        let refused = "wait".parse::<BusyForkPolicy>().unwrap_err();
        assert!(refused.contains("\"wait\""), "{refused}");
        for policy in [BusyForkPolicy::NewFork, BusyForkPolicy::Queue] {
            assert_eq!(policy.name().parse(), Ok(policy));
        }
    }
}
