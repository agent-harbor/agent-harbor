// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where `GET /api/v1/fleet/balance` and the fleet event stream read the
//! balance snapshot from (`specs/Fleet-Balance/Balance-Model.md`, Interfaces).
//!
//! **Skeleton, status proposed.** The balance model itself (FBAL-M1/M2) does
//! not exist yet. This seam lets the endpoints be mounted and consumed now,
//! by the tray popup and the WebUI, against a daemon that serves scripted
//! snapshots: a test (or, later, the balance aggregator) holds the
//! [`FleetBalancePublisher`] and publishes whole snapshots; the handlers hold
//! a [`FleetBalanceSource`] through [`AppState::fleet_balance`].
//!
//! It is a [`tokio::sync::watch`] channel because the endpoints need exactly
//! its semantics: the latest value for a `GET`, and a wake-up per change for
//! a stream, with a slow reader seeing the newest snapshot rather than a
//! backlog of stale ones. Like [`AppState::tray_metrics`], the source is an
//! `Option` in the state: `None` means no balance computation is configured
//! on this server, and both endpoints answer `501`.
//!
//! [`AppState::fleet_balance`]: crate::state::AppState::fleet_balance
//! [`AppState::tray_metrics`]: crate::state::AppState::tray_metrics

use std::sync::Arc;

use ah_rest_api_contract::fleet_balance::FleetBalanceSnapshot;
use tokio::sync::watch;

/// The latest snapshot, `None` until the first is published.
pub type LatestSnapshot = Option<Arc<FleetBalanceSnapshot>>;

/// The writing end: whoever computes (or scripts) the balance.
#[derive(Debug)]
pub struct FleetBalancePublisher {
    sender: watch::Sender<LatestSnapshot>,
}

/// The reading end the handlers hold. Cheap to clone.
#[derive(Debug, Clone)]
pub struct FleetBalanceSource {
    receiver: watch::Receiver<LatestSnapshot>,
}

/// A connected publisher and source with no snapshot yet.
pub fn fleet_balance_channel() -> (FleetBalancePublisher, FleetBalanceSource) {
    let (sender, receiver) = watch::channel(None);
    (
        FleetBalancePublisher { sender },
        FleetBalanceSource { receiver },
    )
}

impl FleetBalancePublisher {
    /// Makes `snapshot` the current one and wakes every open stream.
    ///
    /// `send_replace` rather than `send`, which refuses to store a value
    /// while no receiver is subscribed: the current snapshot must be there
    /// for the next `GET` whether or not anyone is reading now.
    pub fn publish(&self, snapshot: FleetBalanceSnapshot) {
        self.sender.send_replace(Some(Arc::new(snapshot)));
    }
}

impl FleetBalanceSource {
    /// The current snapshot, if one has been published.
    pub fn current(&self) -> LatestSnapshot {
        self.receiver.borrow().clone()
    }

    /// A fresh receiver for one stream subscriber. Its first read yields the
    /// current value (see `tokio_stream::wrappers::WatchStream::new`).
    pub fn subscribe(&self) -> watch::Receiver<LatestSnapshot> {
        self.receiver.clone()
    }
}
