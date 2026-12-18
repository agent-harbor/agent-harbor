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
//! - **A resync is resumable, backs off, and runs alone** (#674). Its pages
//!   are kept as each one is read ([`ResyncProgress`]): a resync dropped by
//!   an outage (a slow server failing the pool's health probe, a connection
//!   cut under a page) resumes at the page it stopped at, then reopens the
//!   feed from the resync's own cursor, so the server replays what changed
//!   while the pages were read. A failed attempt is retried after a jittered
//!   exponential backoff ([`LifecycleSyncConfig::resync_backoff`]), not on
//!   the next reconnect, and so is a resync the server asks for again right
//!   after one finished (its epoch changed or the resync outlasted its
//!   replay window). A daemon reads one session list at a time, however many
//!   of its servers ask for one, and gives up a page that takes longer than
//!   [`LifecycleSyncConfig::list_page_timeout`], so one stuck server cannot
//!   hold up the others. Without these, every daemon
//!   re-listed a slow server from page 1 each time its probe failed, which
//!   kept that server too busy to answer the probes.
//!
//! A server leaving the catalog drops its sessions from the index. Every
//! background task holds the pool weakly, so the sync never keeps the pool
//! (or its connections) alive.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use ah_rest_api_contract::{
    FilterQuery, SESSION_LIFECYCLE_CAUGHT_UP_SSE_EVENT, SESSION_LIFECYCLE_EVENTS_PATH,
    SESSION_LIFECYCLE_RESYNC_SSE_EVENT, SESSION_LIFECYCLE_SSE_EVENT, SessionLifecycleCaughtUp,
    SessionLifecycleCursor, SessionLifecycleEvent, SessionLifecycleResync, SessionListResponse,
};
use ah_rest_client::event_stream::SseItem;
use ah_rest_client::{RestClient, RestClientError};
use futures_util::StreamExt;
use tokio::sync::Semaphore;
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use crate::open_streams::{OpenStreams, UpstreamStreamKind};
use crate::server_pool::{
    BackoffPolicy, Jitter, PoolEvent, ServerConnectionPool, WeakServerConnectionPool,
    describe_error,
};
use crate::session_index::{RemoteSessionEntry, RemoteSessionIndex};

/// How the sync follows each server.
#[derive(Debug, Clone)]
pub struct LifecycleSyncConfig {
    /// The lifecycle feed's path.
    pub feed_path: String,
    /// Sessions per page when a resync lists a server's sessions.
    pub list_page_size: u32,
    /// The bound on one page of a resync. A page that misses it fails the
    /// attempt, which resumes there after the backoff, and lets another
    /// server's resync run meanwhile. Each consecutive miss of the same page
    /// doubles the bound, up to eight times, so a page a server is merely
    /// slow to answer is still read.
    pub list_page_timeout: Duration,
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
    /// The wait before retrying a resync that failed or was dropped, or
    /// before a resync the server asks for again right after one finished.
    /// It grows with each attempt that read no page and with each such
    /// repeat, and falls back to its initial delay after an attempt that
    /// read a page; the feed delivering a change or catching up resets it.
    pub resync_backoff: BackoffPolicy,
}

impl Default for LifecycleSyncConfig {
    fn default() -> Self {
        Self {
            feed_path: SESSION_LIFECYCLE_EVENTS_PATH.to_string(),
            list_page_size: 200,
            list_page_timeout: Duration::from_secs(60),
            idle_timeout: Duration::from_secs(45),
            retry_delay: Duration::from_secs(2),
            unsupported_refresh: Duration::from_secs(60),
            origin_lookups: 8,
            origin_lookup_timeout: Duration::from_secs(5),
            resync_backoff: BackoffPolicy {
                initial: Duration::from_secs(5),
                max: Duration::from_secs(5 * 60),
                jitter: 0.5,
            },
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
    /// Held while a resync reads a session list: one at a time per daemon.
    resync_gate: Arc<Semaphore>,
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
                resync_gate: Arc::new(Semaphore::new(1)),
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
            self.resync_gate.clone(),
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
    gate: Arc<Semaphore>,
) {
    let Some(mut presence) = pool.upgrade().map(|pool| pool.subscribe()) else {
        return;
    };
    // The cursor of the last change applied: kept across reconnects, which
    // is what makes them diff recoveries.
    let mut cursor: Option<String> = None;
    // A resync that has not finished, kept across reconnects like the
    // cursor: it is finished before the feed is reopened.
    let mut pending: Option<ResyncProgress> = None;
    let mut retry = ResyncRetry::new(&server, config.resync_backoff.clone());
    // Whether the next attempt at `pending` has waited out its backoff; a
    // wait for the server to come back online does not wait it again.
    let mut backed_off = false;
    loop {
        if pending.is_some() && !backed_off {
            retry.wait(&server).await;
            backed_off = true;
        }
        // Re-subscribe before looking at the client, so an online transition
        // between the two is not missed (and stale ones are not replayed).
        presence = presence.resubscribe();
        let Some(client) = pool.upgrade().and_then(|pool| pool.client(&server)) else {
            if !wait_online(&mut presence, &server).await {
                return;
            }
            continue;
        };
        if let Some(progress) = pending.as_mut() {
            backed_off = false;
            let from = progress.pages_read;
            if let Err(error) = resync(&client, &server, &index, &config, &gate, progress).await {
                retry.failed(progress.pages_read > from);
                index.update_sync(&server, |status| status.last_error = Some(error));
                continue;
            }
            retry.finished();
            match pending.take().and_then(|finished| finished.cursor) {
                // The feed resumes where the resync started, replaying what
                // changed while its pages were read.
                Some(start) => {
                    cursor = Some(start.clone());
                    index.update_sync(&server, |status| status.cursor = Some(start));
                }
                // A server without the feed, which has nothing to settle
                // on: its next resync is a refresh away.
                None => {
                    retry.settled();
                    tokio::time::sleep(config.unsupported_refresh).await;
                }
            }
        }
        let open_streams = pool.upgrade().map(|pool| pool.open_streams());
        match follow_feed(
            &client,
            open_streams.as_ref(),
            &server,
            &index,
            &config,
            &gate,
            &mut cursor,
            &mut retry,
            &mut pending,
        )
        .await
        {
            FeedEnd::Unsupported => {
                index.update_sync(&server, |status| status.feed_unsupported = true);
                pending = Some(ResyncProgress::new(None));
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

/// Open the feed from `cursor` and apply it until it ends. A resync the feed
/// asks for that fails is left in `pending`, to be resumed before the feed
/// is reopened.
#[allow(clippy::too_many_arguments)]
async fn follow_feed(
    client: &RestClient,
    open_streams: Option<&OpenStreams>,
    server: &str,
    index: &RemoteSessionIndex,
    config: &LifecycleSyncConfig,
    gate: &Semaphore,
    cursor: &mut Option<String>,
    retry: &mut ResyncRetry,
    pending: &mut Option<ResyncProgress>,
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
    // Counted on the server's connection while the feed is followed.
    let _open = open_streams.map(|streams| streams.open(server, UpstreamStreamKind::LifecycleFeed));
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
                        retry.settled();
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
                let mut progress = ResyncProgress::new(Some(frame.cursor.clone()));
                // A resync that must wait (a repeat, or another server's
                // resync is reading) waits with the feed closed rather than
                // open and unread, which would only make the server drop
                // changes and ask for yet another resync.
                let wait = if retry.asked() {
                    Some("the server asks for a resync again right after one")
                } else if gate.available_permits() == 0 {
                    Some("another server's resync is reading its session list")
                } else {
                    None
                };
                if let Some(reason) = wait {
                    *pending = Some(progress);
                    return FeedEnd::Ended(format!("resync deferred: {reason}"));
                }
                if let Err(error) = resync(client, server, index, config, gate, &mut progress).await
                {
                    retry.failed(progress.pages_read > 0);
                    *pending = Some(progress);
                    return FeedEnd::Ended(error);
                }
                retry.finished();
                replaying = false;
                *cursor = Some(frame.cursor.clone());
                index.update_sync(server, |status| status.cursor = Some(frame.cursor));
            }
            Some(SESSION_LIFECYCLE_CAUGHT_UP_SSE_EVENT) => {
                if let Ok(frame) = serde_json::from_str::<SessionLifecycleCaughtUp>(&item.data) {
                    retry.settled();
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

/// A resync in progress: the pages of the session list read so far. Kept
/// across the feed's reconnects, so a dropped resync resumes at the page it
/// stopped at instead of listing the server again from page 1 (#674).
///
/// The list is newest first and paged by offset, so it shifts while a
/// resync waits. Sessions created meanwhile push older ones onto later
/// pages, where they are read again and kept once. Sessions deleted from
/// pages already read pull later ones onto those pages, where they would be
/// missed, so each page starts inside the one before (see [`read_pages`]).
/// Whatever changed meanwhile, the feed replays from [`Self::cursor`] once
/// the resync finishes.
struct ResyncProgress {
    /// Where the feed was when it asked for this resync (its `resync`
    /// frame's cursor), and where it resumes once the list is read; `None`
    /// for a server without the feed.
    cursor: Option<String>,
    /// How many sessions from the top of the list have been read.
    read_to: u32,
    /// Whether the server pages only by page number, without `offset` (one
    /// from before #675).
    by_page: bool,
    /// The sessions read so far, in list order.
    entries: Vec<RemoteSessionEntry>,
    /// Each read session's position in `entries`.
    positions: HashMap<String, usize>,
    /// The pages read, counting those read again: whether an attempt read
    /// any is what its backoff depends on.
    pages_read: u64,
    /// How many attempts in a row the page being read timed out.
    page_timeouts: u32,
}

impl ResyncProgress {
    fn new(cursor: Option<String>) -> Self {
        Self {
            cursor,
            read_to: 0,
            by_page: false,
            entries: Vec::new(),
            positions: HashMap::new(),
            pages_read: 0,
            page_timeouts: 0,
        }
    }

    /// Forget the pages read, to read the list again from page 1.
    fn restart(&mut self) {
        self.read_to = 0;
        self.entries.clear();
        self.positions.clear();
    }

    /// Whether `session_id` is among the sessions read.
    fn has_read(&self, session_id: &str) -> bool {
        self.positions.contains_key(session_id)
    }

    /// Keep one page's sessions; a session read before is replaced by its
    /// newer copy.
    fn absorb(&mut self, server: &str, response: &SessionListResponse) {
        for session in &response.items {
            let entry = RemoteSessionEntry::from_session(server, session);
            match self.positions.get(&entry.session_id) {
                Some(&position) => self.entries[position] = entry,
                None => {
                    self.positions.insert(entry.session_id.clone(), self.entries.len());
                    self.entries.push(entry);
                }
            }
        }
    }
}

/// The backoff between one server's resync attempts.
struct ResyncRetry {
    policy: BackoffPolicy,
    /// The failed attempts and repeated resyncs since the feed last
    /// delivered a change or caught up, counted as [`Self::failed`] and
    /// [`Self::asked`] describe.
    failures: u32,
    /// When the last resync finished, until the feed delivers a change or
    /// catches up after it.
    unsettled_since: Option<tokio::time::Instant>,
    jitter: Jitter,
}

impl ResyncRetry {
    fn new(server: &str, policy: BackoffPolicy) -> Self {
        Self {
            policy,
            failures: 0,
            unsettled_since: None,
            jitter: Jitter::seeded(server, 0),
        }
    }

    /// Wait before the next attempt: not at all before the first one.
    async fn wait(&mut self, server: &str) {
        if self.failures == 0 {
            return;
        }
        let delay = self.policy.delay(self.failures, self.jitter.next_unit());
        debug!(server = %server, failures = self.failures, delay_ms = delay.as_millis() as u64, "waiting before resuming the resync");
        tokio::time::sleep(delay).await;
    }

    /// An attempt failed. One that read a page waits only the initial delay
    /// again, so a server answering slowly still sees the resync finish; one
    /// that read nothing waits twice as long as the last.
    fn failed(&mut self, progressed: bool) {
        self.failures = if progressed {
            1
        } else {
            self.failures.saturating_add(1)
        };
    }

    /// A resync finished. The backoff stays until the feed shows it took.
    fn finished(&mut self) {
        self.unsettled_since = Some(tokio::time::Instant::now());
    }

    /// The feed delivered a change or caught up: the last resync took.
    fn settled(&mut self) {
        self.failures = 0;
        self.unsettled_since = None;
    }

    /// The feed asks for a resync: whether it must wait first. One asked for
    /// before the last resync settled (within the backoff's cap of it) is a
    /// repeat, and counts as a failure.
    fn asked(&mut self) -> bool {
        if let Some(since) = self.unsettled_since.take() {
            if since.elapsed() < self.policy.max {
                self.failures = self.failures.saturating_add(1);
            } else {
                self.failures = 0;
            }
        }
        self.failures > 0
    }
}

/// Read `progress`'s remaining pages through `list`, keeping each in
/// `progress` as it arrives. A failed page is left to read next time.
///
/// Sessions are deleted while the pages are read, and those after them move
/// up the list, onto pages already read, where they would be missed (#675).
/// So each page starts one session before the end of the pages read (an
/// `offset`) and is taken only when it starts with a session already read:
/// then every session above it was read too, or changed or was created
/// after the resync started, which the feed replays. When it starts with
/// one not read, sessions moved up past it: the page is put aside (its
/// sessions may lie below some that were skipped, so they cannot vouch for
/// a later page) and the next one starts a page further up the list, until
/// one starts with a session read.
///
/// A server from before `offset` answers by page number, without the
/// overlap. Its resync is checked only when it resumes: it reads its last
/// page again, and starts over when that page no longer starts with a
/// session read.
async fn read_pages<F, Fut>(
    server: &str,
    progress: &mut ResyncProgress,
    per_page: u32,
    mut list: F,
) -> Result<(), String>
where
    F: FnMut(FilterQuery) -> Fut,
    Fut: Future<Output = Result<SessionListResponse, String>>,
{
    /// A bound on the pages one attempt reads, against a server whose
    /// `nextPage` never ends or a list that never stops moving.
    const MAX_PAGES: u32 = 10_000;
    // A page of one would only ever read the session it overlaps.
    let per_page = per_page.max(2);
    let mut resumed = progress.read_to > 0;
    for _ in 0..MAX_PAGES {
        let resuming = std::mem::take(&mut resumed);
        let (page, offset) = if !progress.by_page {
            (
                progress.read_to / per_page + 1,
                Some(progress.read_to.saturating_sub(1)),
            )
        } else if resuming {
            ((progress.read_to - 1) / per_page + 1, None)
        } else {
            (progress.read_to / per_page + 1, None)
        };
        let filters = FilterQuery {
            page: Some(page),
            per_page: Some(per_page),
            offset,
            ..FilterQuery::default()
        };
        let response = list(filters).await?;
        progress.pages_read += 1;
        progress.page_timeouts = 0;
        let start = match response.offset {
            Some(start) => start,
            None => {
                progress.by_page = true;
                (page - 1) * per_page
            }
        };
        let overlaps = start > 0 && start < progress.read_to;
        if overlaps && !response.items.first().is_some_and(|session| progress.has_read(&session.id))
        {
            if progress.by_page {
                info!(server = %server, page, "the session list moved past the pages read; restarting the resync");
                progress.restart();
            } else {
                info!(server = %server, offset = start, "sessions were deleted from the pages read; reading further up the list");
                progress.read_to = (start + 1).saturating_sub(per_page);
            }
            continue;
        }
        progress.absorb(server, &response);
        progress.read_to = start + response.items.len() as u32;
        if response.next_page.is_none() || response.items.is_empty() {
            return Ok(());
        }
    }
    Err(format!(
        "the session list was not read in {MAX_PAGES} pages"
    ))
}

/// Read the rest of `server`'s session list into `progress` and, once the
/// last page is read, rebuild `server`'s part of the index from it. A
/// failure leaves the pages read so far in `progress`. Holds `gate` while it
/// reads, so a daemon reads one session list at a time.
async fn resync(
    client: &RestClient,
    server: &str,
    index: &RemoteSessionIndex,
    config: &LifecycleSyncConfig,
    gate: &Semaphore,
    progress: &mut ResyncProgress,
) -> Result<(), String> {
    let _reading = gate.acquire().await.map_err(|_| "the lifecycle sync stopped".to_string())?;
    if progress.read_to > 0 {
        info!(
            server = %server,
            read = progress.read_to,
            sessions = progress.entries.len(),
            "resuming the session-list resync where it stopped"
        );
    }
    let timeout = config.list_page_timeout * (1 << progress.page_timeouts.min(3));
    let timed_out = AtomicBool::new(false);
    let read = read_pages(server, progress, config.list_page_size, |filters| {
        let timed_out = &timed_out;
        async move {
            match tokio::time::timeout(timeout, client.list_sessions(Some(&filters))).await {
                Ok(listed) => listed.map_err(|error| {
                    format!("listing sessions failed: {}", describe_error(&error))
                }),
                Err(_) => {
                    timed_out.store(true, Ordering::Relaxed);
                    Err(format!(
                        "listing sessions timed out after {} ms",
                        timeout.as_millis()
                    ))
                }
            }
        }
    })
    .await;
    if timed_out.load(Ordering::Relaxed) {
        progress.page_timeouts = progress.page_timeouts.saturating_add(1);
    }
    read?;
    let mut entries = std::mem::take(&mut progress.entries);
    progress.positions.clear();
    fill_executors(client, server, index, config, &mut entries).await;
    let sessions = entries.len();
    index.replace_server(server, entries);
    index.update_sync(server, |status| status.full_resyncs += 1);
    info!(server = %server, sessions, "session index resynced from the session list");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How long `retry` waits before the next attempt, on the test clock.
    async fn waits(retry: &mut ResyncRetry) -> Duration {
        let started = tokio::time::Instant::now();
        retry.wait("hub").await;
        started.elapsed()
    }

    /// Resync attempts that keep failing wait longer each time, within the
    /// policy's jitter bounds, on the test clock; one that read a page waits
    /// the initial delay again, and the feed settling resets the backoff.
    #[tokio::test(start_paused = true)]
    async fn repeated_resync_failures_back_off() {
        let policy = BackoffPolicy {
            initial: Duration::from_secs(2),
            max: Duration::from_secs(60),
            jitter: 0.5,
        };
        let mut retry = ResyncRetry::new("hub", policy.clone());
        assert!(!retry.asked(), "a first resync does not wait");
        assert_eq!(
            waits(&mut retry).await,
            Duration::ZERO,
            "a first attempt does not wait"
        );

        let mut delays = Vec::new();
        for attempt in 1..=6u32 {
            retry.failed(false);
            let delay = waits(&mut retry).await;
            let (low, high) = policy.bounds(attempt);
            assert!(
                low <= delay && delay <= high,
                "failure {attempt} waited {delay:?}, outside {low:?}..={high:?}"
            );
            delays.push(delay);
        }
        // Un-jittered 2, 4, 8, 16, 32 and 60 s: even with ±50 % jitter, every
        // wait from the third on is longer than the first can be.
        assert!(
            delays[2..].iter().all(|delay| *delay > policy.bounds(1).1),
            "{delays:?}"
        );
        assert!(
            delays[5] >= Duration::from_secs(30),
            "near the cap: {delays:?}"
        );

        retry.failed(true);
        let after_progress = waits(&mut retry).await;
        let (low, high) = policy.bounds(1);
        assert!(
            low <= after_progress && after_progress <= high,
            "an attempt that read a page waits the initial delay: {after_progress:?}"
        );

        retry.settled();
        assert_eq!(
            waits(&mut retry).await,
            Duration::ZERO,
            "a settled feed resets the backoff"
        );
    }

    /// A resync the server asks for again before the last one settled waits,
    /// longer each time; one asked for long after, or after the feed
    /// settled, does not.
    #[tokio::test(start_paused = true)]
    async fn a_resync_asked_for_again_at_once_backs_off() {
        let policy = BackoffPolicy {
            initial: Duration::from_secs(2),
            max: Duration::from_secs(60),
            jitter: 0.5,
        };
        let mut retry = ResyncRetry::new("hub", policy.clone());
        assert!(!retry.asked());
        for repeat in 1..=4u32 {
            retry.finished();
            assert!(retry.asked(), "repeat {repeat} waits");
            let delay = waits(&mut retry).await;
            let (low, high) = policy.bounds(repeat);
            assert!(
                low <= delay && delay <= high,
                "repeat {repeat} waited {delay:?}"
            );
        }

        retry.finished();
        retry.settled();
        assert!(
            !retry.asked(),
            "a resync after the feed settled does not wait"
        );

        retry.finished();
        tokio::time::sleep(policy.max).await;
        assert!(!retry.asked(), "nor does one long after the last");
    }
}
