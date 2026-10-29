// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's upstream broker (Federated-Remote-Daemon M1 and M2): the
//! connection pool together with what rides it — the coarse lifecycle sync
//! that keeps the index of remote sessions, and the on-demand elevated
//! streams of individual sessions. The control socket serves all three from
//! one [`UpstreamBroker`]; M3's session routing resolves remote sessions
//! through [`UpstreamBroker::index`] and proxies over
//! [`UpstreamBroker::pool`].

use serde::{Deserialize, Serialize};

use crate::adaptive_stream::{AdaptiveStreamConfig, AdaptiveStreamManager, ElevationStatus};
use crate::lifecycle_sync::{LifecycleSync, LifecycleSyncConfig};
use crate::server_pool::ServerConnectionPool;
use crate::session_index::{RemoteSessionEntry, RemoteSessionIndex, ServerSyncStatus};

/// The daemon's index of remote sessions as the control socket's
/// `GetRemoteSessions` reports it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RemoteSessionsSnapshot {
    pub sessions: Vec<RemoteSessionEntry>,
    /// How each server's sessions are kept current.
    pub servers: Vec<ServerSyncStatus>,
    /// The sessions elevated for local subscribers right now.
    pub elevations: Vec<ElevationStatus>,
}

/// The pool, the lifecycle sync and the elevation manager. Cheap to clone;
/// clones share everything.
#[derive(Clone)]
pub struct UpstreamBroker {
    pool: ServerConnectionPool,
    sync: LifecycleSync,
    streams: AdaptiveStreamManager,
}

impl UpstreamBroker {
    /// Start the lifecycle sync over `pool`, with the default settings. Must
    /// be called within a Tokio runtime.
    pub fn start(pool: ServerConnectionPool) -> Self {
        Self::with_config(
            pool,
            LifecycleSyncConfig::default(),
            AdaptiveStreamConfig::default(),
        )
    }

    /// [`Self::start`] with explicit settings.
    pub fn with_config(
        pool: ServerConnectionPool,
        sync: LifecycleSyncConfig,
        streams: AdaptiveStreamConfig,
    ) -> Self {
        let index = RemoteSessionIndex::new();
        let sync = LifecycleSync::start(&pool, index.clone(), sync);
        let streams = AdaptiveStreamManager::new(pool.downgrade(), index, streams);
        Self {
            pool,
            sync,
            streams,
        }
    }

    pub fn pool(&self) -> &ServerConnectionPool {
        &self.pool
    }

    pub fn index(&self) -> &RemoteSessionIndex {
        self.sync.index()
    }

    pub fn streams(&self) -> &AdaptiveStreamManager {
        &self.streams
    }

    /// The index, its servers' sync state and the current elevations.
    pub fn snapshot(&self) -> RemoteSessionsSnapshot {
        RemoteSessionsSnapshot {
            sessions: self.index().sessions(),
            servers: self.index().sync_status(),
            elevations: self.streams.elevations(),
        }
    }

    /// Stop the elevated streams and the lifecycle sync. The pool itself is
    /// shut down by its owner ([`ServerConnectionPool::shutdown`]).
    pub fn shutdown(&self) {
        self.streams.shutdown();
        self.sync.shutdown();
    }
}
