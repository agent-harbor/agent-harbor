// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Adaptive event streaming (Federated-Remote-Daemon M2,
//! `specs/Remote-Mode.md` §3.2 "Granular Telemetry Elevation" and
//! "Automatic Downgrade").
//!
//! By default the daemon follows a remote session only through the coarse
//! lifecycle feed ([`crate::lifecycle_sync`]). When a local surface asks for
//! a remote session's events ([`AdaptiveStreamManager::subscribe`], behind
//! the control socket's `SubscribeSessionEvents`), the session is
//! **elevated**: the daemon opens the session's fine-grained streams on its
//! server — the session event stream (`GET /api/v1/sessions/{id}/events`)
//! and the PTY stream (`GET /api/v1/sessions/{id}/pty`) — through the pool's
//! client, so with HTTP/2 they are two more streams on the server's one
//! connection. Every local subscriber of the session shares them: frames are
//! fanned out, and a subscriber that joins late first receives the frames
//! already streamed (bounded by [`AdaptiveStreamConfig::backlog_frames`]).
//!
//! **Downgrade.** Each subscription holds a lease. Dropping it — the
//! subscriber unsubscribed, its control connection closed, its task was
//! cancelled or panicked — counts it down; at zero the elevation's task is
//! aborted, which drops both response bodies and so resets both HTTP/2
//! streams at once. Leases are counted down in `Drop`, so no exit path of a
//! subscriber can leave a stream elevated.
//!
//! **Start.** A new elevation's event stream starts after the session's
//! latest event (`GET …/events/head`), not at its first: subscribers render
//! the live session (a view renders the PTY stream), and a long session's
//! history is millions of events. A server without that route streams from
//! the first event, as before.
//!
//! **Resilience.** When a server drops, an elevation waits for the pool to
//! bring it back and reopens its streams, resuming the event stream from its
//! cursor (the id of the last event delivered, as the server wrote it); subscribers
//! see `interrupted` and then `connected { resumed: true }`. The PTY stream
//! has no resume position: after a reconnect it starts again with the
//! server's PTY backlog, which `resumed` tells a terminal to redraw from.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use ah_rest_client::event_stream::{EventStream, SseEvent, SseItem};
use ah_rest_client::{RestClient, RestClientError};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::task::JoinHandle;
use tracing::{debug, info};

use crate::open_streams::UpstreamStreamKind;
use crate::server_pool::{PoolEvent, WeakServerConnectionPool, describe_error};
use crate::session_index::RemoteSessionIndex;

/// How elevations stream.
#[derive(Debug, Clone)]
pub struct AdaptiveStreamConfig {
    /// The session event stream's path; `{id}` is the session id.
    pub events_path: String,
    /// The PTY stream's path; `{id}` is the session id.
    pub pty_path: String,
    /// Frames buffered per subscriber before it lags.
    pub channel_capacity: usize,
    /// Frames kept for a subscriber that joins an elevation late.
    pub backlog_frames: usize,
    /// The wait before reopening streams that failed while the server stayed
    /// online.
    pub retry_delay: Duration,
    /// Streams that deliver nothing (servers send keep-alives every 15 s) for
    /// this long are reopened.
    pub idle_timeout: Duration,
}

impl Default for AdaptiveStreamConfig {
    fn default() -> Self {
        Self {
            events_path: "/api/v1/sessions/{id}/events".to_string(),
            pty_path: "/api/v1/sessions/{id}/pty".to_string(),
            channel_capacity: 1024,
            backlog_frames: 4096,
            retry_delay: Duration::from_secs(1),
            idle_timeout: Duration::from_secs(45),
        }
    }
}

/// Which upstream stream a frame came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElevatedStreamKind {
    /// The session event stream (`session`, `cache_warmth`, ... frames).
    Events,
    /// The PTY stream.
    Pty,
}

/// What a subscriber of an elevated session receives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ElevatedFrame {
    /// The upstream streams are open. `resumed`: after a reconnect (the
    /// event stream continues from its cursor; the PTY stream restarts with
    /// its backlog). `pty`: whether the server streams the session's PTY.
    Connected { resumed: bool, pty: bool },
    /// One Server-Sent Event of an upstream stream, as the server sent it.
    Event {
        stream: ElevatedStreamKind,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        event: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        data: String,
    },
    /// The upstream streams dropped; the daemon reconnects.
    Interrupted { error: String },
    /// No more frames will come: the session's streams ended (it is over),
    /// or the server does not know it.
    Ended {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
}

impl ElevatedFrame {
    fn from_sse(stream: ElevatedStreamKind, event: SseEvent) -> Self {
        Self::Event {
            stream,
            event: event.event,
            id: event.id,
            data: event.data,
        }
    }
}

/// Why a session cannot be elevated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ElevationError {
    /// No connected server lists the session.
    UnknownSession(String),
    /// The pool is gone (the daemon is shutting down).
    PoolGone,
}

impl std::fmt::Display for ElevationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownSession(id) => {
                write!(f, "no connected server lists session {id}")
            }
            Self::PoolGone => f.write_str("the upstream connection pool is shut down"),
        }
    }
}

impl std::error::Error for ElevationError {}

/// One elevated session, as [`AdaptiveStreamManager::elevations`] reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElevationStatus {
    pub server: String,
    pub session_id: String,
    pub subscribers: usize,
}

/// The elevation manager. Cheap to clone; clones share it.
#[derive(Clone)]
pub struct AdaptiveStreamManager {
    inner: Arc<ManagerInner>,
}

type ElevationKey = (String, String);

struct ManagerInner {
    pool: WeakServerConnectionPool,
    index: RemoteSessionIndex,
    config: AdaptiveStreamConfig,
    elevations: Mutex<HashMap<ElevationKey, Elevation>>,
    next_id: AtomicU64,
}

struct Elevation {
    /// Distinguishes this elevation from a later one of the same session, so
    /// a stale lease cannot count the new one down.
    id: u64,
    subscribers: usize,
    fanout: Arc<Fanout>,
    task: JoinHandle<()>,
}

impl Drop for ManagerInner {
    fn drop(&mut self) {
        for (_, elevation) in self.elevations.get_mut().unwrap_or_else(|p| p.into_inner()).drain() {
            elevation.task.abort();
        }
    }
}

/// The frames of one elevation: the live channel and the backlog a late
/// subscriber starts from, updated together so a subscriber sees each frame
/// exactly once.
struct Fanout {
    state: Mutex<VecDeque<ElevatedFrame>>,
    sender: broadcast::Sender<ElevatedFrame>,
    backlog_frames: usize,
}

impl Fanout {
    fn publish(&self, frame: ElevatedFrame) {
        let mut backlog = self.state.lock().unwrap_or_else(|p| p.into_inner());
        backlog.push_back(frame.clone());
        while backlog.len() > self.backlog_frames {
            backlog.pop_front();
        }
        let _ = self.sender.send(frame);
    }

    fn join(&self) -> (VecDeque<ElevatedFrame>, broadcast::Receiver<ElevatedFrame>) {
        let backlog = self.state.lock().unwrap_or_else(|p| p.into_inner());
        (backlog.clone(), self.sender.subscribe())
    }
}

/// A local subscriber's share of an elevated session. Dropping it
/// unsubscribes.
pub struct ElevatedSubscription {
    server: String,
    session_id: String,
    backlog: VecDeque<ElevatedFrame>,
    frames: broadcast::Receiver<ElevatedFrame>,
    _lease: Lease,
}

impl std::fmt::Debug for ElevatedSubscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ElevatedSubscription")
            .field("server", &self.server)
            .field("session_id", &self.session_id)
            .finish_non_exhaustive()
    }
}

impl ElevatedSubscription {
    /// The server the session lives on.
    pub fn server(&self) -> &str {
        &self.server
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// The next frame. `Err(Lagged(n))`: this subscriber fell `n` frames
    /// behind and they are lost to it; `Err(Closed)`: the elevation ended.
    pub async fn recv(&mut self) -> Result<ElevatedFrame, RecvError> {
        if let Some(frame) = self.backlog.pop_front() {
            return Ok(frame);
        }
        self.frames.recv().await
    }
}

/// Counts its subscription down when dropped.
struct Lease {
    inner: Weak<ManagerInner>,
    key: ElevationKey,
    id: u64,
}

impl Drop for Lease {
    fn drop(&mut self) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        let mut elevations = inner.elevations.lock().unwrap_or_else(|p| p.into_inner());
        let Some(elevation) = elevations.get_mut(&self.key) else {
            return;
        };
        if elevation.id != self.id {
            return;
        }
        elevation.subscribers = elevation.subscribers.saturating_sub(1);
        if elevation.subscribers == 0 {
            if let Some(elevation) = elevations.remove(&self.key) {
                elevation.task.abort();
                info!(server = %self.key.0, session = %self.key.1, "last local subscriber left; remote session downgraded to lifecycle tracking");
            }
        }
    }
}

impl AdaptiveStreamManager {
    /// A manager elevating sessions through `pool`'s clients, resolving
    /// session ids to servers through `index`.
    pub fn new(
        pool: WeakServerConnectionPool,
        index: RemoteSessionIndex,
        config: AdaptiveStreamConfig,
    ) -> Self {
        Self {
            inner: Arc::new(ManagerInner {
                pool,
                index,
                config,
                elevations: Mutex::new(HashMap::new()),
                next_id: AtomicU64::new(1),
            }),
        }
    }

    /// Subscribe to remote session `session_id` on the server the index
    /// lists it on.
    pub fn subscribe(&self, session_id: &str) -> Result<ElevatedSubscription, ElevationError> {
        let server = self
            .inner
            .index
            .server_of(session_id)
            .ok_or_else(|| ElevationError::UnknownSession(session_id.to_string()))?;
        self.subscribe_on(&server, session_id)
    }

    /// Subscribe to session `session_id` on `server`, elevating it when this
    /// is its first local subscriber. The server need not be online: the
    /// elevation opens its streams once it is. Must be called within a Tokio
    /// runtime.
    pub fn subscribe_on(
        &self,
        server: &str,
        session_id: &str,
    ) -> Result<ElevatedSubscription, ElevationError> {
        if self.inner.pool.upgrade().is_none() {
            return Err(ElevationError::PoolGone);
        }
        let key = (server.to_string(), session_id.to_string());
        let mut elevations = self.inner.elevations.lock().unwrap_or_else(|p| p.into_inner());
        // An elevation whose streams ended (the session is over) is replaced:
        // a new subscriber gets the session's history again.
        if elevations.get(&key).is_some_and(|elevation| elevation.task.is_finished()) {
            elevations.remove(&key);
        }
        let elevation = elevations.entry(key.clone()).or_insert_with(|| {
            let (sender, _) = broadcast::channel(self.inner.config.channel_capacity.max(1));
            let fanout = Arc::new(Fanout {
                state: Mutex::new(VecDeque::new()),
                sender,
                backlog_frames: self.inner.config.backlog_frames,
            });
            info!(server = %server, session = %session_id, "local subscriber appeared; elevating remote session");
            let task = tokio::spawn(run_elevation(
                self.inner.pool.clone(),
                server.to_string(),
                session_id.to_string(),
                Arc::clone(&fanout),
                self.inner.config.clone(),
            ));
            Elevation {
                id: self.inner.next_id.fetch_add(1, Ordering::Relaxed),
                subscribers: 0,
                fanout,
                task,
            }
        });
        elevation.subscribers += 1;
        let (backlog, frames) = elevation.fanout.join();
        Ok(ElevatedSubscription {
            server: server.to_string(),
            session_id: session_id.to_string(),
            backlog,
            frames,
            _lease: Lease {
                inner: Arc::downgrade(&self.inner),
                key,
                id: elevation.id,
            },
        })
    }

    /// The local subscribers of `session_id` on `server` (0: not elevated).
    pub fn subscriber_count(&self, server: &str, session_id: &str) -> usize {
        self.inner
            .elevations
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&(server.to_string(), session_id.to_string()))
            .map_or(0, |elevation| elevation.subscribers)
    }

    /// Every elevated session.
    pub fn elevations(&self) -> Vec<ElevationStatus> {
        let elevations = self.inner.elevations.lock().unwrap_or_else(|p| p.into_inner());
        let mut rows: Vec<ElevationStatus> = elevations
            .iter()
            .map(|((server, session_id), elevation)| ElevationStatus {
                server: server.clone(),
                session_id: session_id.clone(),
                subscribers: elevation.subscribers,
            })
            .collect();
        rows.sort_by(|a, b| (&a.server, &a.session_id).cmp(&(&b.server, &b.session_id)));
        rows
    }

    /// Close every elevated stream (daemon shutdown). Live subscriptions
    /// receive nothing more.
    pub fn shutdown(&self) {
        for (_, elevation) in
            self.inner.elevations.lock().unwrap_or_else(|p| p.into_inner()).drain()
        {
            elevation.task.abort();
        }
    }
}

/// How one connected period of an elevation ended.
enum PumpEnd {
    /// The session's streams ended: it is over.
    Finished,
    /// A stream failed or went silent: reconnect.
    Interrupted(String),
}

/// The events stream's resume position: the id of the last `session` frame
/// that carried one, kept as the server wrote it (ids are opaque: a topic
/// stream's are `seq` or `seq.sub`, and `seq.sub` is not a number), plus the
/// live (id-less) `session` frames received after it, which a legacy server
/// appends to its positional history.
#[derive(Default)]
struct EventsCursor {
    last_id: Option<String>,
    live_since: u64,
}

impl EventsCursor {
    fn observe(&mut self, event: &SseEvent) {
        if event.event.as_deref() != Some("session") {
            // `cache_warmth` and other derived frames are not history.
            return;
        }
        match event.id.as_deref().map(str::trim).filter(|id| !id.is_empty()) {
            Some(id) => {
                self.last_id = Some(id.to_string());
                self.live_since = 0;
            }
            None => self.live_since += 1,
        }
    }

    /// Start after `id` (the session's latest event when the elevation
    /// opened), as if its frame had been observed.
    fn start_after(&mut self, id: String) {
        self.last_id = Some(id);
        self.live_since = 0;
    }

    fn after(&self) -> Option<String> {
        match (self.last_id.as_deref(), self.live_since) {
            (None, 0) => None,
            (Some(last), 0) => Some(last.to_string()),
            // Id-less live frames after a positional id: count them on.
            (Some(last), live) => match last.parse::<u64>() {
                Ok(position) => Some((position + live).to_string()),
                // A topic id cannot be counted on; resume after it (the
                // server's topic stream gives every live frame an id).
                Err(_) => Some(last.to_string()),
            },
            (None, live) => Some(live.to_string()),
        }
    }
}

/// The `lastEventId` of `GET /api/v1/sessions/{id}/events/head`.
#[derive(Deserialize)]
struct EventsHead {
    #[serde(rename = "lastEventId")]
    last_event_id: Option<String>,
}

/// Where a new elevation's events stream starts: after the session's latest
/// event, from `events/head` (hub-perf, 0.6.18: an elevation opened without
/// a cursor replayed the whole history, 3-4 M events of a long direct
/// session, on every `ah session view`, while its subscribers keep only the
/// live frames and the PTY). `None` (the whole history, as before) when the
/// server has no such route, the session has no events yet, or the request
/// fails: the stream's own open then reports what is wrong.
async fn events_head(client: &RestClient, events_path: &str) -> Option<String> {
    match client.get_json::<EventsHead>(&format!("{events_path}/head")).await {
        Ok(head) => head.last_event_id.filter(|id| !id.trim().is_empty()),
        Err(error) => {
            debug!(path = events_path, error = %describe_error(&error), "no events head; the stream starts at the session's first event");
            None
        }
    }
}

async fn run_elevation(
    pool: WeakServerConnectionPool,
    server: String,
    session_id: String,
    fanout: Arc<Fanout>,
    config: AdaptiveStreamConfig,
) {
    let Some(mut presence) = pool.upgrade().map(|pool| pool.subscribe()) else {
        return;
    };
    let mut cursor = EventsCursor::default();
    let mut resumed = false;
    loop {
        presence = presence.resubscribe();
        let Some(client) = pool.upgrade().and_then(|pool| pool.client(&server)) else {
            if !wait_online(&mut presence, &server).await {
                return;
            }
            continue;
        };
        let base_path = config.events_path.replace("{id}", &session_id);
        if !resumed && cursor.after().is_none() {
            if let Some(head) = events_head(&client, &base_path).await {
                cursor.start_after(head);
            }
        }
        let events_path = match cursor.after() {
            Some(after) => format!("{base_path}?after={after}"),
            None => base_path,
        };
        // Each stream is counted on the server's connection while it is open,
        // and counted down with it when the elevation's task ends or is
        // aborted.
        let counted = |kind| pool.upgrade().map(|pool| pool.open_streams().open(&server, kind));
        let events = match client.open_event_stream(&events_path).await {
            Ok(stream) => stream.holding(counted(UpstreamStreamKind::ElevatedEvents)),
            Err(RestClientError::ServerError { status, .. }) if status.as_u16() == 404 => {
                fanout.publish(ElevatedFrame::Ended {
                    reason: Some("the server does not know this session".to_string()),
                });
                return;
            }
            Err(error) => {
                fanout.publish(ElevatedFrame::Interrupted {
                    error: describe_error(&error),
                });
                tokio::time::sleep(config.retry_delay).await;
                continue;
            }
        };
        let pty =
            match client.open_event_stream(&config.pty_path.replace("{id}", &session_id)).await {
                Ok(stream) => Some(stream.holding(counted(UpstreamStreamKind::ElevatedPty))),
                // A server that cannot stream this session's PTY (no executor
                // attached, an older server) still streams its events.
                Err(RestClientError::ServerError { status, .. })
                    if matches!(status.as_u16(), 404 | 405 | 501) =>
                {
                    None
                }
                Err(error) => {
                    fanout.publish(ElevatedFrame::Interrupted {
                        error: describe_error(&error),
                    });
                    tokio::time::sleep(config.retry_delay).await;
                    continue;
                }
            };
        fanout.publish(ElevatedFrame::Connected {
            resumed,
            pty: pty.is_some(),
        });
        resumed = true;
        debug!(server = %server, session = %session_id, pty = pty.is_some(), "elevated streams open");
        match pump(events, pty, &fanout, &mut cursor, config.idle_timeout).await {
            PumpEnd::Finished => {
                fanout.publish(ElevatedFrame::Ended { reason: None });
                return;
            }
            PumpEnd::Interrupted(error) => {
                fanout.publish(ElevatedFrame::Interrupted { error });
                tokio::time::sleep(config.retry_delay).await;
            }
        }
    }
}

/// Forward both streams' events until both end (the session is over) or one
/// fails.
async fn pump(
    mut events: EventStream,
    mut pty: Option<EventStream>,
    fanout: &Fanout,
    cursor: &mut EventsCursor,
    idle_timeout: Duration,
) -> PumpEnd {
    let mut events_open = true;
    let idle = tokio::time::sleep(idle_timeout);
    tokio::pin!(idle);
    loop {
        if !events_open && pty.is_none() {
            return PumpEnd::Finished;
        }
        tokio::select! {
            item = events.next(), if events_open => {
                idle.as_mut().reset(tokio::time::Instant::now() + idle_timeout);
                match item {
                    Some(Ok(SseItem::Event(event))) => {
                        cursor.observe(&event);
                        fanout.publish(ElevatedFrame::from_sse(ElevatedStreamKind::Events, event));
                    }
                    Some(Ok(SseItem::Comment(_))) => {}
                    Some(Err(error)) => return PumpEnd::Interrupted(describe_error(&error)),
                    None => events_open = false,
                }
            }
            item = next_pty(&mut pty) => {
                idle.as_mut().reset(tokio::time::Instant::now() + idle_timeout);
                match item {
                    Some(Ok(SseItem::Event(event))) => {
                        fanout.publish(ElevatedFrame::from_sse(ElevatedStreamKind::Pty, event));
                    }
                    Some(Ok(SseItem::Comment(_))) => {}
                    Some(Err(error)) => return PumpEnd::Interrupted(describe_error(&error)),
                    None => pty = None,
                }
            }
            _ = &mut idle => {
                return PumpEnd::Interrupted(format!(
                    "no stream data for {} ms",
                    idle_timeout.as_millis()
                ));
            }
        }
    }
}

async fn next_pty(
    pty: &mut Option<EventStream>,
) -> Option<ah_rest_client::RestClientResult<SseItem>> {
    match pty {
        Some(stream) => stream.next().await,
        None => std::future::pending().await,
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
            Err(RecvError::Lagged(_)) => return true,
            Err(RecvError::Closed) => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session_event(id: Option<&str>) -> SseEvent {
        SseEvent {
            event: Some("session".to_string()),
            data: "{}".to_string(),
            id: id.map(str::to_string),
        }
    }

    #[test]
    fn the_events_cursor_counts_live_frames_after_the_last_history_id() {
        let mut cursor = EventsCursor::default();
        assert_eq!(cursor.after(), None);
        cursor.observe(&session_event(Some("3")));
        assert_eq!(cursor.after().as_deref(), Some("3"));
        cursor.observe(&session_event(None));
        cursor.observe(&SseEvent {
            event: Some("cache_warmth".to_string()),
            data: "{}".to_string(),
            id: None,
        });
        cursor.observe(&session_event(None));
        assert_eq!(cursor.after().as_deref(), Some("5"));
        cursor.observe(&session_event(Some("9")));
        assert_eq!(cursor.after().as_deref(), Some("9"));
        let mut live_only = EventsCursor::default();
        live_only.observe(&session_event(None));
        assert_eq!(live_only.after().as_deref(), Some("1"));
    }

    /// hub-perf (0.6.18): a topic stream's ids are `seq` or `seq.sub`; the
    /// cursor keeps them as written. Parsed as numbers, a `seq.sub` id was
    /// lost and counted as a live frame, so a reconnect resumed at a guessed
    /// position, past the session's latest event, and the server replayed
    /// the whole history.
    #[test]
    fn the_events_cursor_keeps_a_topic_id_as_the_server_wrote_it() {
        let mut cursor = EventsCursor::default();
        cursor.observe(&session_event(Some("1200")));
        cursor.observe(&session_event(Some("1200.3")));
        assert_eq!(cursor.after().as_deref(), Some("1200.3"));
        cursor.observe(&session_event(None));
        assert_eq!(cursor.after().as_deref(), Some("1200.3"), "not counted on");
        cursor.observe(&session_event(Some("1201")));
        assert_eq!(cursor.after().as_deref(), Some("1201"));
        let mut started = EventsCursor::default();
        started.start_after("41.2".to_string());
        assert_eq!(started.after().as_deref(), Some("41.2"));
    }

    #[test]
    fn frames_serialize_with_a_kind_tag() {
        let frame = ElevatedFrame::Event {
            stream: ElevatedStreamKind::Pty,
            event: Some("pty".to_string()),
            id: None,
            data: "x".to_string(),
        };
        let json = serde_json::to_value(&frame).expect("serialize");
        assert_eq!(json["kind"], "event");
        assert_eq!(json["stream"], "pty");
        let back: ElevatedFrame = serde_json::from_value(json).expect("deserialize");
        assert_eq!(back, frame);
        assert_eq!(
            serde_json::to_value(ElevatedFrame::Ended { reason: None }).expect("serialize"),
            serde_json::json!({"kind": "ended"})
        );
    }
}
