// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Coarse lifecycle sync (Federated-Remote-Daemon M2, `specs/Remote-Mode.md`
//! §3.1 "Resilience & Reconnection" and §3.2 "Coarse Lifecycle
//! Subscription").
//!
//! For every server in the [`ServerConnectionPool`] the daemon follows the
//! server's lifecycle feed (`GET /api/v1/session-lifecycle/events`,
//! [`ah_rest_api_contract::session_lifecycle`]) and keeps the
//! [`RemoteSessionIndex`] current from it:
//!
//! - **Over the pool's connection.** The feed is opened through
//!   [`ServerConnectionPool::client`], so with HTTP/2 it is one more stream
//!   on the server's one connection, never a connection of its own. It is
//!   opened only while the pool reports the server online, and reopened when
//!   it comes back.
//! - **Diff recovery.** The sync remembers the cursor of the last change it
//!   applied, per server, across reconnects. A reconnect resumes from it: the
//!   server replays exactly the changes made while the daemon was offline,
//!   and the index converges without listing anything.
//! - **Resync only when needed.** When the server cannot replay (a first
//!   connection, a cursor older than its window, a server restart), it says
//!   `resync`; only then does the sync list the server's sessions
//!   (`GET /api/v1/sessions`, paged) and replace that server's part of the
//!   index, then continue on the same stream.
//! - **Older servers.** A server without the feed (404/405/501) is resynced
//!   from its session list while it is online, once at first and then every
//!   [`LifecycleSyncConfig::unsupported_refresh`].
//!
//! A server leaving the catalog drops its sessions from the index. Every
//! background task holds the pool weakly, so the sync never keeps the pool
//! (or its connections) alive.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use ah_rest_api_contract::{
    FilterQuery, SESSION_LIFECYCLE_CAUGHT_UP_SSE_EVENT, SESSION_LIFECYCLE_EVENTS_PATH,
    SESSION_LIFECYCLE_RESYNC_SSE_EVENT, SESSION_LIFECYCLE_SSE_EVENT, SessionLifecycleCaughtUp,
    SessionLifecycleCursor, SessionLifecycleEvent, SessionLifecycleResync,
};
use ah_rest_client::event_stream::SseItem;
use ah_rest_client::{RestClient, RestClientError};
use futures_util::StreamExt;
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use crate::server_pool::{
    PoolEvent, ServerConnectionPool, WeakServerConnectionPool, describe_error,
};
use crate::session_index::{RemoteSessionEntry, RemoteSessionIndex};

/// How the sync follows each server.
#[derive(Debug, Clone)]
pub struct LifecycleSyncConfig {
    /// The lifecycle feed's path.
    pub feed_path: String,
    /// Sessions per page when a resync lists a server's sessions.
    pub list_page_size: u32,
    /// The feed is reopened when it delivers nothing (not even a keep-alive,
    /// which servers send every 15 s) for this long.
    pub idle_timeout: Duration,
    /// The wait before reopening a feed that ended while its server stayed
    /// online.
    pub retry_delay: Duration,
    /// How often a server without the feed is resynced from its session list.
    pub unsupported_refresh: Duration,
    /// How many `GET /api/v1/sessions/{id}/info` lookups a resync runs at
    /// once to learn the executor of the sessions it lists (see [`resync`]).
    pub origin_lookups: usize,
    /// The bound on one such lookup; a lookup that misses it leaves the
    /// session's executor unknown until the feed names it.
    pub origin_lookup_timeout: Duration,
}

impl Default for LifecycleSyncConfig {
    fn default() -> Self {
        Self {
            feed_path: SESSION_LIFECYCLE_EVENTS_PATH.to_string(),
            list_page_size: 200,
            idle_timeout: Duration::from_secs(45),
            retry_delay: Duration::from_secs(2),
            unsupported_refresh: Duration::from_secs(60),
            origin_lookups: 8,
            origin_lookup_timeout: Duration::from_secs(5),
        }
    }
}

/// The running sync. Cheap to clone; dropping the last clone (or
/// [`Self::shutdown`]) stops it.
#[derive(Clone)]
pub struct LifecycleSync {
    inner: Arc<SyncInner>,
}

struct SyncInner {
    index: RemoteSessionIndex,
    config: LifecycleSyncConfig,
    pool: WeakServerConnectionPool,
    /// One follower task per server.
    servers: Mutex<HashMap<String, JoinHandle<()>>>,
    supervisor: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for SyncInner {
    fn drop(&mut self) {
        if let Some(task) = self.supervisor.get_mut().unwrap_or_else(|p| p.into_inner()).take() {
            task.abort();
        }
        for (_, task) in self.servers.get_mut().unwrap_or_else(|p| p.into_inner()).drain() {
            task.abort();
        }
    }
}

impl LifecycleSync {
    /// Follow every server of `pool` into `index`. Must be called within a
    /// Tokio runtime.
    pub fn start(
        pool: &ServerConnectionPool,
        index: RemoteSessionIndex,
        config: LifecycleSyncConfig,
    ) -> Self {
        // Subscribe before reading the current servers, so a server that
        // joins in between is seen by one or the other.
        let events = pool.subscribe();
        let sync = Self {
            inner: Arc::new(SyncInner {
                index,
                config,
                pool: pool.downgrade(),
                servers: Mutex::new(HashMap::new()),
                supervisor: Mutex::new(None),
            }),
        };
        for status in pool.status() {
            sync.inner.ensure(&status.name);
        }
        let supervisor = tokio::spawn(supervise(Arc::downgrade(&sync.inner), events));
        *sync.inner.supervisor.lock().unwrap_or_else(|p| p.into_inner()) = Some(supervisor);
        sync
    }

    /// The index this sync keeps current.
    pub fn index(&self) -> &RemoteSessionIndex {
        &self.inner.index
    }

    /// Stop following every server. The index keeps what it has.
    pub fn shutdown(&self) {
        if let Some(task) = self.inner.supervisor.lock().unwrap_or_else(|p| p.into_inner()).take() {
            task.abort();
        }
        for (_, task) in self.inner.servers.lock().unwrap_or_else(|p| p.into_inner()).drain() {
            task.abort();
        }
    }
}

impl SyncInner {
    /// Make sure `server` has a running follower.
    fn ensure(self: &Arc<Self>, server: &str) {
        let mut servers = self.servers.lock().unwrap_or_else(|p| p.into_inner());
        if servers.get(server).is_some_and(|task| !task.is_finished()) {
            return;
        }
        let task = tokio::spawn(follow_server(
            self.pool.clone(),
            server.to_string(),
            self.index.clone(),
            self.config.clone(),
        ));
        servers.insert(server.to_string(), task);
    }

    /// `server` left the pool: stop following it and forget its sessions.
    fn forget(&self, server: &str) {
        if let Some(task) = self.servers.lock().unwrap_or_else(|p| p.into_inner()).remove(server) {
            task.abort();
        }
        self.index.drop_server(server);
    }
}

/// Track the pool's servers: start a follower for every server it mentions,
/// stop the follower of every server it removes.
async fn supervise(weak: Weak<SyncInner>, mut events: broadcast::Receiver<PoolEvent>) {
    loop {
        let event = events.recv().await;
        let Some(inner) = weak.upgrade() else { return };
        match event {
            Ok(PoolEvent::Removed { server }) => inner.forget(&server),
            Ok(
                PoolEvent::Presence { server, .. }
                | PoolEvent::Attempt { server, .. }
                | PoolEvent::RetryScheduled { server, .. },
            ) => inner.ensure(&server),
            // Missed events: reconcile with the pool's current servers.
            Err(RecvError::Lagged(_)) => {
                let Some(pool) = inner.pool.upgrade() else {
                    return;
                };
                let current: Vec<String> = pool.status().into_iter().map(|row| row.name).collect();
                let followed: Vec<String> = inner
                    .servers
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .keys()
                    .cloned()
                    .collect();
                for server in followed.iter().filter(|name| !current.contains(name)) {
                    inner.forget(server);
                }
                for server in &current {
                    inner.ensure(server);
                }
            }
            Err(RecvError::Closed) => return,
        }
    }
}

/// How one session of the feed ended.
enum FeedEnd {
    /// The server does not serve the feed.
    Unsupported,
    /// The feed failed or ended; the next attempt resumes from the cursor.
    Ended(String),
}

/// Follow `server` for as long as it is in the pool.
async fn follow_server(
    pool: WeakServerConnectionPool,
    server: String,
    index: RemoteSessionIndex,
    config: LifecycleSyncConfig,
) {
    let Some(mut presence) = pool.upgrade().map(|pool| pool.subscribe()) else {
        return;
    };
    // The cursor of the last change applied: kept across reconnects, which
    // is what makes them diff recoveries.
    let mut cursor: Option<String> = None;
    loop {
        // Re-subscribe before looking at the client, so an online transition
        // between the two is not missed (and stale ones are not replayed).
        presence = presence.resubscribe();
        let Some(client) = pool.upgrade().and_then(|pool| pool.client(&server)) else {
            if !wait_online(&mut presence, &server).await {
                return;
            }
            continue;
        };
        match follow_feed(&client, &server, &index, &config, &mut cursor).await {
            FeedEnd::Unsupported => {
                index.update_sync(&server, |status| status.feed_unsupported = true);
                if let Err(error) = resync(&client, &server, &index, &config).await {
                    index.update_sync(&server, |status| status.last_error = Some(error));
                }
                tokio::time::sleep(config.unsupported_refresh).await;
            }
            FeedEnd::Ended(error) => {
                debug!(server = %server, error = %error, "lifecycle feed ended; resuming from its cursor");
                index.update_sync(&server, |status| {
                    status.live = false;
                    status.last_error = Some(error);
                });
                tokio::time::sleep(config.retry_delay).await;
            }
        }
    }
}

/// Wait until the pool reports `server` online. `false`: the pool is gone.
async fn wait_online(presence: &mut broadcast::Receiver<PoolEvent>, server: &str) -> bool {
    loop {
        match presence.recv().await {
            Ok(PoolEvent::Presence {
                server: name,
                online: true,
            }) if name == server => return true,
            Ok(_) => {}
            // Something was missed: look at the pool again.
            Err(RecvError::Lagged(_)) => return true,
            Err(RecvError::Closed) => return false,
        }
    }
}

/// Open the feed from `cursor` and apply it until it ends.
async fn follow_feed(
    client: &RestClient,
    server: &str,
    index: &RemoteSessionIndex,
    config: &LifecycleSyncConfig,
    cursor: &mut Option<String>,
) -> FeedEnd {
    // Only a cursor this sync wrote is sent, and only in its own syntax.
    let resume = cursor
        .as_deref()
        .filter(|value| value.parse::<SessionLifecycleCursor>().is_ok());
    let path = match resume {
        Some(after) => format!("{}?after={after}", config.feed_path),
        None => config.feed_path.clone(),
    };
    let mut stream = match client.open_event_stream(&path).await {
        Ok(stream) => stream,
        Err(RestClientError::ServerError { status, .. })
            if matches!(status.as_u16(), 404 | 405 | 501) =>
        {
            return FeedEnd::Unsupported;
        }
        Err(error) => return FeedEnd::Ended(describe_error(&error)),
    };
    index.update_sync(server, |status| {
        status.live = true;
        status.stream_opens += 1;
        status.feed_unsupported = false;
        status.last_error = None;
    });
    // Changes before `caught_up` (when resuming) are the replay.
    let mut replaying = resume.is_some();
    loop {
        let item = match tokio::time::timeout(config.idle_timeout, stream.next()).await {
            Err(_) => {
                return FeedEnd::Ended(format!(
                    "no feed data for {} ms",
                    config.idle_timeout.as_millis()
                ));
            }
            Ok(None) => return FeedEnd::Ended("the server ended the feed".to_string()),
            Ok(Some(Err(error))) => return FeedEnd::Ended(describe_error(&error)),
            Ok(Some(Ok(SseItem::Comment(_)))) => continue,
            Ok(Some(Ok(SseItem::Event(event)))) => event,
        };
        match item.event.as_deref() {
            Some(SESSION_LIFECYCLE_SSE_EVENT) => {
                match serde_json::from_str::<SessionLifecycleEvent>(&item.data) {
                    Ok(change) => {
                        index.apply(server, &change);
                        index.update_sync(server, |status| {
                            status.events_applied += 1;
                            if replaying {
                                status.events_replayed += 1;
                            }
                        });
                    }
                    // A change this build cannot read (a newer server's
                    // kind) is skipped rather than retried forever.
                    Err(error) => {
                        warn!(server = %server, error = %error, "skipping an unreadable lifecycle change");
                    }
                }
                if let Some(id) = item.id {
                    *cursor = Some(id.clone());
                    index.update_sync(server, |status| status.cursor = Some(id));
                }
            }
            Some(SESSION_LIFECYCLE_RESYNC_SSE_EVENT) => {
                let Ok(frame) = serde_json::from_str::<SessionLifecycleResync>(&item.data) else {
                    return FeedEnd::Ended("unreadable resync frame".to_string());
                };
                info!(server = %server, reason = ?frame.reason, "lifecycle feed asks for a resync");
                if let Err(error) = resync(client, server, index, config).await {
                    return FeedEnd::Ended(error);
                }
                replaying = false;
                *cursor = Some(frame.cursor.clone());
                index.update_sync(server, |status| status.cursor = Some(frame.cursor));
            }
            Some(SESSION_LIFECYCLE_CAUGHT_UP_SSE_EVENT) => {
                if let Ok(frame) = serde_json::from_str::<SessionLifecycleCaughtUp>(&item.data) {
                    debug!(server = %server, replayed = frame.replayed, "lifecycle feed caught up");
                    *cursor = Some(frame.cursor.clone());
                    index.update_sync(server, |status| status.cursor = Some(frame.cursor));
                }
                replaying = false;
            }
            _ => {}
        }
    }
}

/// Learn the executor of each listed session the index does not know one for.
///
/// The session list (`GET /api/v1/sessions`) does not say where a session
/// runs; the lifecycle feed's frames do (`SessionLifecycleEvent::executor`),
/// but a resync replaces exactly the state those frames would have built.
/// So, for the sessions still in progress whose executor the index does not
/// hold yet, the sync asks `GET /api/v1/sessions/{id}/info` (its
/// `executorId`), a bounded number at a time over the pooled connection.
/// Ended sessions are not asked about: an ended session's executor is
/// history the dashboard does not need to fetch, and a fleet's ended
/// sessions far outnumber its live ones. A failed lookup only leaves the
/// executor unknown.
async fn fill_executors(
    client: &RestClient,
    server: &str,
    index: &RemoteSessionIndex,
    config: &LifecycleSyncConfig,
    entries: &mut [RemoteSessionEntry],
) {
    let wanted: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| !entry.status.is_terminal())
        .filter(|(_, entry)| {
            index
                .get_on(server, &entry.session_id)
                .and_then(|known| known.executor)
                .is_none()
        })
        .map(|(position, _)| position)
        .collect();
    if wanted.is_empty() {
        return;
    }
    let timeout = config.origin_lookup_timeout;
    let found: Vec<(usize, Option<String>)> = futures_util::stream::iter(wanted)
        .map(|position| {
            let session_id = entries[position].session_id.clone();
            async move {
                let executor = match tokio::time::timeout(
                    timeout,
                    client.get_session_info(&session_id),
                )
                .await
                {
                    Ok(Ok(info)) => info.executor_id,
                    Ok(Err(error)) => {
                        debug!(server = %server, session_id = %session_id, error = %describe_error(&error), "could not learn the session's executor");
                        None
                    }
                    Err(_) => None,
                };
                (position, executor)
            }
        })
        .buffer_unordered(config.origin_lookups.max(1))
        .collect()
        .await;
    for (position, executor) in found {
        entries[position].executor = executor;
    }
}

/// Rebuild `server`'s part of the index from its session list.
async fn resync(
    client: &RestClient,
    server: &str,
    index: &RemoteSessionIndex,
    config: &LifecycleSyncConfig,
) -> Result<(), String> {
    /// A bound on the pages one resync reads, against a server whose
    /// `nextPage` never ends.
    const MAX_PAGES: u32 = 10_000;
    let mut entries = Vec::new();
    for page in 1..=MAX_PAGES {
        let filters = FilterQuery {
            page: Some(page),
            per_page: Some(config.list_page_size.max(1)),
            ..FilterQuery::default()
        };
        let response = client
            .list_sessions(Some(&filters))
            .await
            .map_err(|error| format!("listing sessions failed: {}", describe_error(&error)))?;
        let count = response.items.len();
        entries.extend(
            response
                .items
                .iter()
                .map(|session| RemoteSessionEntry::from_session(server, session)),
        );
        if response.next_page.is_none() || count == 0 {
            break;
        }
    }
    fill_executors(client, server, index, config, &mut entries).await;
    let sessions = entries.len();
    index.replace_server(server, entries);
    index.update_sync(server, |status| status.full_resyncs += 1);
    info!(server = %server, sessions, "session index resynced from the session list");
    Ok(())
}
