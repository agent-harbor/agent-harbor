// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M7: how the daemon's fleet feed behaves when upstream goes
//! away.
//!
//! The daemon subscribes to the server's `scope=fleet` stream and re-publishes
//! frames on its own local endpoint. The interesting part is not the happy
//! path — it is what happens when the upstream subscription dies, because the
//! obvious implementations are both wrong:
//!
//! - Dropping the local SSE stream propagates a server hiccup into a blank
//!   tray, which is worse than a tray showing fewer agents.
//! - Continuing to serve the last fleet frame presents stale numbers as
//!   current, which is worse still: the user cannot tell.
//!
//! What this does instead is fall back to LOCAL aggregation, mark the frames
//! `degraded`, and retry with exponential backoff.

use std::time::Duration;

use crate::tray_metrics::{TrayActivity, TrayScope};

/// The shortest wait before a first retry.
pub const INITIAL_BACKOFF: Duration = Duration::from_secs(1);

/// The ceiling. A tray reconnecting every half-minute is responsive enough,
/// and backing off further would leave a recovered fleet unreported for
/// minutes after it came back.
pub const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// Whether the daemon currently has an upstream fleet subscription.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpstreamState {
    /// Never attempted — this machine is not signed in, so there is no fleet
    /// to subscribe to. NOT a degradation: nothing is wrong.
    NotSubscribed,
    Connected,
    /// Lost, with the number of consecutive failed attempts so far.
    Lost {
        attempts: u32,
    },
}

/// The daemon's fleet-feed state machine.
#[derive(Clone, Debug)]
pub struct FleetFeed {
    state: UpstreamState,
}

impl Default for FleetFeed {
    fn default() -> Self {
        Self::new()
    }
}

impl FleetFeed {
    pub fn new() -> Self {
        Self {
            state: UpstreamState::NotSubscribed,
        }
    }

    pub fn state(&self) -> UpstreamState {
        self.state
    }

    /// The upstream subscription came up.
    pub fn connected(&mut self) {
        self.state = UpstreamState::Connected;
    }

    /// The upstream subscription failed or dropped.
    ///
    /// Returns how long to wait before retrying. The count is on the state
    /// rather than held by the caller so a reconnect that immediately fails
    /// again keeps backing off instead of restarting at one second.
    pub fn lost(&mut self) -> Duration {
        let attempts = match self.state {
            UpstreamState::Lost { attempts } => attempts.saturating_add(1),
            _ => 1,
        };
        self.state = UpstreamState::Lost { attempts };
        backoff_for(attempts)
    }

    /// This machine signed out; there is no fleet to subscribe to.
    pub fn unsubscribed(&mut self) {
        self.state = UpstreamState::NotSubscribed;
    }

    /// Label a frame for publication on the local endpoint.
    ///
    /// `upstream` is the fleet frame when one arrived. Without it the local
    /// aggregation is published instead — labelled `local`, and marked
    /// degraded only when a fleet feed was supposed to be there.
    pub fn publish(&self, upstream: Option<TrayActivity>, local: TrayActivity) -> TrayActivity {
        match (self.state, upstream) {
            (UpstreamState::Connected, Some(mut fleet)) => {
                // The one field the daemon rewrites: the target is a local
                // setting, and the server has no business dictating it.
                fleet.target_tokens_per_sec = local.target_tokens_per_sec;
                fleet.degraded = None;
                fleet
            }
            // Subscribed but nothing arrived yet, or lost: local numbers,
            // honestly labelled, and marked so the tooltip can say why.
            (UpstreamState::Connected | UpstreamState::Lost { .. }, _) => TrayActivity {
                scope: TrayScope::Local,
                degraded: Some(true),
                ..local
            },
            // Not signed in: local is simply the truth, and nothing is wrong.
            (UpstreamState::NotSubscribed, _) => TrayActivity {
                scope: TrayScope::Local,
                degraded: None,
                ..local
            },
        }
    }
}

/// Exponential backoff, capped.
///
/// Doubling from one second: 1, 2, 4, 8, 16, 30, 30, … The cap matters as much
/// as the growth — an uncapped doubling reaches hours, and a fleet that came
/// back would go unreported until the next restart.
pub fn backoff_for(attempts: u32) -> Duration {
    if attempts == 0 {
        return INITIAL_BACKOFF;
    }
    let shift = attempts.saturating_sub(1).min(16);
    let secs = INITIAL_BACKOFF.as_secs().saturating_mul(1u64 << shift);
    Duration::from_secs(secs.min(MAX_BACKOFF.as_secs()))
}
