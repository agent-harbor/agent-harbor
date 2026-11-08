// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The viewer's half of "the daemon is the single writer" for the agent
//! notification channel (`specs/Agent-Notification-Channel.md` § "The daemon is
//! the single writer").
//!
//! The forwarder lives in `ah-server` so the other processes that write the
//! channel (the LLM API proxy) share it; this module keeps the path `ah-cli`
//! callers and tests use. The daemon's half is `crate::daemon::queue_writer`.

pub use ah_server::queue_forwarder::{DaemonQueueForwarder, QUEUE_WRITE_DEADLINE};

#[cfg(test)]
mod tests {
    /// The viewer gives the daemon exactly the time the launch gives its own
    /// database waits, so a write the daemon is stuck on is reported inside the
    /// launch's bound.
    #[test]
    fn the_forwarding_deadline_is_the_launch_bound() {
        assert_eq!(
            super::QUEUE_WRITE_DEADLINE,
            crate::run_sessions::LAUNCH_DATABASE_LOCK_WAIT
        );
    }
}
