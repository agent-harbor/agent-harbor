// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Presence tracker: simulates user switching between communication channels.

use std::sync::{Arc, Mutex};

/// Tracks which communication channel the user is currently active on.
#[derive(Debug, Clone)]
pub struct PresenceTracker {
    active_channel: Arc<Mutex<String>>,
}

impl PresenceTracker {
    /// Create a new tracker with the given initial active channel.
    pub fn new(initial_channel: &str) -> Self {
        Self {
            active_channel: Arc::new(Mutex::new(initial_channel.to_string())),
        }
    }

    /// Switch the user's active channel.
    pub fn switch_to(&self, channel: &str) {
        *self.active_channel.lock().unwrap() = channel.to_string();
        tracing::info!(channel = channel, "User switched active channel");
    }

    /// Get the current active channel.
    pub fn active_channel(&self) -> String {
        self.active_channel.lock().unwrap().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_presence_tracker_switch() {
        let tracker = PresenceTracker::new("slack");
        assert_eq!(tracker.active_channel(), "slack");

        tracker.switch_to("telegram");
        assert_eq!(tracker.active_channel(), "telegram");

        tracker.switch_to("email");
        assert_eq!(tracker.active_channel(), "email");
    }

    #[test]
    fn test_presence_tracker_clone_shares_state() {
        let tracker = PresenceTracker::new("slack");
        let clone = tracker.clone();

        tracker.switch_to("telegram");
        assert_eq!(clone.active_channel(), "telegram");
    }
}
