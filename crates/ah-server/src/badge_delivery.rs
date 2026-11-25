// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where the daemon's periodic badge merge detector delivers its
//! session-less merge observations: each server that holds one of the
//! request's own sessions, and no other (`specs/Public-Telemetry-Badges.md`
//! §2 item 2, "Session-less merge observations", as amended for D6 in badge
//! milestone M6).
//!
//! The detector (`ah_rest_server::badge_periodic_merge`) cannot see how the
//! daemon streams its sessions; this module supplies the two
//! [`BadgeObservationDelivery`]s the daemon installs, each deciding whether
//! a server holds a session from the record the upload path already keeps
//! beside the session's recording:
//!
//! * [`PoolObservationDelivery`]: every `[servers.<name>]` catalog server
//!   of the daemon's connection pool (Self-Hosted-Fleet M20,
//!   [`crate::direct_upstream`]). A server holds a session when the
//!   session's outbox for it counts an acknowledged record and was not
//!   given up ([`crate::direct_upstream::servers_holding`]). Delivered over
//!   the pool's client for that server, which carries the same access the
//!   sessions are streamed with (the `ah login` session for its URL, else
//!   the catalog key, else none on an unauthenticated single-user hub).
//! * [`uploaded_sessions`]: the routing of the M10 `--remote-server`
//!   uploader's [`RestObservationDelivery`] (its upload marker,
//!   [`crate::uploader::server_holds_session`]).

use std::path::PathBuf;

use ah_rest_api_contract::telemetry_badge::BadgeObservationsRequest;
use ah_rest_server::badge_periodic_merge::{
    BadgeObservationDelivery, RequestSessions, StreamedSessions,
};
use ah_rest_server::telemetry_badges::BadgeOwner;
use async_trait::async_trait;

use crate::server_pool::{ServerConnectionPool, WeakServerConnectionPool};

/// The prefix of a catalog server's target name (`servers.hub`), so it
/// cannot be mistaken for the `--remote-server` target in logs.
const TARGET_PREFIX: &str = "servers.";

/// The installed name of [`PoolObservationDelivery`] in the detector's
/// delivery slot.
pub const POOL_DELIVERY: &str = "servers";

/// The installed name of the `--remote-server` delivery.
pub const REMOTE_SERVER_DELIVERY: &str = "remote-server";

/// The detector's delivery to the catalog servers of the daemon's
/// connection pool (module documentation).
pub struct PoolObservationDelivery {
    pool: WeakServerConnectionPool,
    recordings_dir: PathBuf,
}

impl PoolObservationDelivery {
    /// A delivery over `pool`, deciding which servers hold a session from
    /// the outboxes under `recordings_dir` (the recordings directory the
    /// daemon's [`crate::direct_upstream::DirectUpstream`] writes). Holds the
    /// pool weakly, so the delivery never keeps its connections alive.
    pub fn new(pool: &ServerConnectionPool, recordings_dir: PathBuf) -> Self {
        Self {
            pool: pool.downgrade(),
            recordings_dir,
        }
    }

    /// The catalog name of a target of this delivery.
    fn server_of(target: &str) -> Option<&str> {
        target.strip_prefix(TARGET_PREFIX)
    }

    /// Whether `name` is in the pool's catalog now (online or not).
    fn configured(&self, name: &str) -> bool {
        self.pool.upgrade().is_some_and(|pool| pool.status_of(name).is_some())
    }
}

#[async_trait]
impl BadgeObservationDelivery for PoolObservationDelivery {
    fn targets_for(&self, _owner: &BadgeOwner, sessions: &RequestSessions) -> Vec<String> {
        let mut servers: Vec<String> = sessions
            .iter()
            .flat_map(|session| {
                crate::direct_upstream::servers_holding(&self.recordings_dir, session)
            })
            .filter(|server| self.configured(server))
            .collect();
        servers.sort();
        servers.dedup();
        servers.into_iter().map(|server| format!("{TARGET_PREFIX}{server}")).collect()
    }

    fn still_configured(&self, target: &str) -> bool {
        Self::server_of(target).is_some_and(|server| self.configured(server))
    }

    async fn deliver(
        &self,
        target: &str,
        request: &BadgeObservationsRequest,
    ) -> anyhow::Result<()> {
        let server = Self::server_of(target)
            .ok_or_else(|| anyhow::anyhow!("not a catalog server target"))?;
        let client = self
            .pool
            .upgrade()
            .and_then(|pool| pool.client(server))
            // Offline (or reconnecting): retried at the detector's next pass.
            .ok_or_else(|| anyhow::anyhow!("server '{server}' is not connected"))?;
        Ok(client.post_badge_observations(request).await?)
    }
}

/// The routing of the `--remote-server` delivery: the M10 upload server
/// holds a session once it acknowledged a batch of its records
/// ([`crate::uploader::server_holds_session`] under `recordings_dir`).
pub fn uploaded_sessions(recordings_dir: PathBuf) -> std::sync::Arc<dyn StreamedSessions> {
    std::sync::Arc::new(move |session_id: &str| {
        crate::uploader::server_holds_session(&recordings_dir, session_id)
    })
}
