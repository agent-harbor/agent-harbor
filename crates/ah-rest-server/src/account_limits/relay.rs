// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The device daemon's **read-through relay** to the hub
//! (`specs/Account-Limits-Dashboard.md` § "Pull: every display surface from
//! the hub", "The daemon's relay", and § "Real-time updates"; milestone AL40).
//!
//! While its user configuration names a `sync-server`, the device daemon
//! answers `GET /api/v1/account-limits`, `/{account_id}`,
//! `/{account_id}/history` and `/events` through an
//! [`ah_account_limits_hub::HubViewReader`], so its REST consumers, the WebUI
//! and the Electron app read the hub's fleet view with no client change, and
//! the device's own store when the hub cannot be read (marked
//! `local_fallback`). Its rules, each kept by construction here:
//!
//! * **Its own credential.** The reader's transport carries the credential
//!   the daemon resolved for the catalog entry ([`HubRelaySetup`]'s
//!   resolver, built by `ah-cli`). The caller's GUI token, cookie or key
//!   authenticates it to the daemon only: no request the relay makes is
//!   built from the caller's headers.
//! * **Only the configured hub.** The resolver names the hub; nothing in the
//!   caller's request can (the routes' typed query structs have no target
//!   field, and an unknown parameter such as `?hub=` or `?url=` is dropped
//!   by their decoding).
//! * **Typed values.** The route's query is validated by its typed extractor
//!   and re-encoded; the hub's answer is decoded into the contract types and
//!   re-encoded, never passed through, and refused above 8 MiB.
//! * **One upstream stream** per distinct query, however many local
//!   subscribers share it ([`HubRelay::subscribe`]); it closes with its last
//!   subscriber. Each subscriber gets the daemon's own refresh and sync
//!   events merged in by the route.
//! * **One snapshot read** for subscribers that arrive together (RA-M3 of
//!   `milestones/2026-11-25-Single-Instance-Work.milestones.org`): a new
//!   subscriber's first snapshot is a hub list read, and fifty wrappers
//!   relaunched at once would make fifty of them. Subscribers of one query
//!   share one read in flight, and a subscriber arriving within
//!   [`SNAPSHOT_REUSE`] of a read, with no frame broadcast since it began,
//!   is given that read's snapshot ([`SharedStream::snapshot`]).
//!
//! The local copy ([`DaemonLocalCopy`]) is the daemon's own store: this
//! device's rows merged with the rows the AL16 pull brought, rendered by the
//! same code as the daemon's local routes, and this device's rows only when
//! the reader asks for `own_device`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use ah_account_limits_hub::{
    CopyScope, HubResolver, HubViewReader, LocalCopy, LocalError, ReadMode, ReaderClock,
    StreamFrame,
};
use ah_rest_api_contract::{
    AccountLimitHistory, AccountLimitHistoryQuery, AccountLimits, AccountLimitsList,
    AccountLimitsQuery,
};
use async_trait::async_trait;
use futures::StreamExt as _;
use futures::stream::BoxStream;
use tokio::sync::broadcast;

use crate::account_limits::manual::ManualRefresh;
use crate::account_limits::sync::SyncStatusHandle;
use crate::error::ServerError;
use crate::handlers::account_limits::{LocalReadSources, local_account, local_history, local_list};
use crate::state::AppState;

/// How many frames a slow subscriber of a shared stream may fall behind
/// before it is sent a fresh snapshot instead.
const FAN_OUT_CAPACITY: usize = 256;

/// The most distinct upstream streams a relay keeps open at once. Each
/// distinct query (its filters and order) is one connection to the hub, and
/// the queries come from the daemon's callers: a subscriber with a new query
/// beyond this is refused `429` rather than opening yet another connection.
/// The WebUI, the Electron app and the CLI each use one or two.
pub(crate) const MAX_SHARED_STREAMS: usize = 32;

/// How long a shared stream's snapshot read is given to the subscribers
/// that arrive after it, while no frame has been broadcast since the read
/// began ([`SharedStream::snapshot`]). Short: a snapshot is the subscriber's
/// whole picture, and the hub's view moves on its own clock (an account's
/// window resets) without a frame; a few seconds cover a relaunch burst.
pub(crate) const SNAPSHOT_REUSE: std::time::Duration = std::time::Duration::from_secs(5);

/// What the daemon runtime gives the REST server to relay its reads
/// (`ServerConfig::account_limits_hub`). The relay itself is built on first
/// use, over the server's own database.
#[derive(Clone)]
pub struct HubRelaySetup {
    resolver: HubResolver,
    clock: ReaderClock,
    built: Arc<OnceLock<Arc<HubRelay>>>,
}

impl std::fmt::Debug for HubRelaySetup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HubRelaySetup")
            .field("built", &self.built.get().is_some())
            .finish_non_exhaustive()
    }
}

impl HubRelaySetup {
    /// A relay of the hub `resolver` names (re-read on every request), on
    /// `clock` (the sync worker's).
    pub fn new(resolver: HubResolver, clock: ReaderClock) -> Self {
        Self {
            resolver,
            clock,
            built: Arc::new(OnceLock::new()),
        }
    }

    /// The relay of the server `state`.
    pub(crate) fn relay(&self, state: &AppState) -> Arc<HubRelay> {
        self.relay_over(|| {
            DaemonLocalCopy::new(
                Arc::clone(&state.db),
                state.config.credential_registry.clone(),
                state.config.account_limits_device_id.clone(),
                state.config.account_limits_manual_refresh.clone(),
                state.config.account_limits_sync.clone(),
            )
        })
    }

    /// The relay, built over `local()` by whoever asks first: a request of the
    /// REST server or [`Self::wake_source`], which share the one relay (and so
    /// its one upstream stream per query).
    fn relay_over(&self, local: impl FnOnce() -> DaemonLocalCopy) -> Arc<HubRelay> {
        self.built
            .get_or_init(|| {
                Arc::new(HubRelay {
                    reader: HubViewReader::new(
                        Arc::clone(&self.resolver),
                        Arc::new(local()),
                        Arc::clone(&self.clock),
                    ),
                    streams: Mutex::new(HashMap::new()),
                })
            })
            .clone()
    }

    /// The sync worker's wake source: the relay's own shared stream of the
    /// unfiltered query, joined like any other subscriber, so the daemon holds
    /// ONE connection to the hub for the worker, the WebUI and the CLI alike
    /// (a reader with another query opens its own, as before). The relay is
    /// built over `local` if no request has built it yet.
    ///
    /// A `window_updated` frame becomes a `Changed` wake, a hub view `Live`
    /// (the first one, and again after an outage), anything else `Lost`
    /// ([`super::sync::HubWakeItem`]). The task ends when the worker's handle
    /// is dropped.
    pub fn wake_source(&self, local: DaemonLocalCopy) -> super::sync::HubWake {
        let relay = self.relay_over(|| local);
        let (sender, receiver) = tokio::sync::mpsc::channel(WAKE_QUEUE);
        tokio::spawn(wake_bridge(relay, sender));
        super::sync::HubWake::new(Box::pin(tokio_stream::wrappers::ReceiverStream::new(
            receiver,
        )))
    }
}

/// How many wake items may wait for the worker: a burst of events is one pull
/// anyway, and a full queue drops the wake that would add nothing.
const WAKE_QUEUE: usize = 16;

/// How long the bridge waits before it joins the relay again after it failed
/// or its stream closed.
const WAKE_REJOIN: std::time::Duration = std::time::Duration::from_secs(5);

/// What a frame of the relay's stream tells the sync worker, if anything.
pub(crate) fn wake_item(frame: &StreamFrame) -> Option<super::sync::HubWakeItem> {
    use super::sync::HubWakeItem;
    match frame {
        StreamFrame::WindowUpdated(_) => Some(HubWakeItem::Changed),
        StreamFrame::View(view) => Some(if view.is_hub() {
            HubWakeItem::Live
        } else {
            HubWakeItem::Lost
        }),
        StreamFrame::Snapshot(snapshot) => Some(if snapshot.view().is_hub() {
            HubWakeItem::Live
        } else {
            HubWakeItem::Lost
        }),
        _ => None,
    }
}

/// Join the relay's unfiltered stream and pass the worker what it says, until
/// the worker is gone. A change of liveness is sent once, not per frame.
async fn wake_bridge(
    relay: Arc<HubRelay>,
    sender: tokio::sync::mpsc::Sender<super::sync::HubWakeItem>,
) {
    use super::sync::HubWakeItem;
    let query = AccountLimitsQuery::default();
    loop {
        if sender.is_closed() {
            return;
        }
        let joined = relay.subscribe(&query).await;
        let Ok((shared, mut frames, snapshot)) = joined else {
            // No hub configured, or too many streams: look again later.
            tokio::time::sleep(WAKE_REJOIN).await;
            continue;
        };
        let mut live = false;
        let first = if snapshot.view().is_hub() {
            HubWakeItem::Live
        } else {
            HubWakeItem::Lost
        };
        if first == HubWakeItem::Live {
            live = true;
            if sender.send(HubWakeItem::Live).await.is_err() {
                return;
            }
        }
        loop {
            let item = match frames.recv().await {
                Ok(frame) => wake_item(&frame),
                // A lagging bridge missed frames: one pull covers them.
                Err(broadcast::error::RecvError::Lagged(_)) => Some(HubWakeItem::Changed),
                Err(broadcast::error::RecvError::Closed) => break,
            };
            let Some(item) = item else { continue };
            match item {
                HubWakeItem::Live if live => continue,
                HubWakeItem::Lost if !live => continue,
                HubWakeItem::Live => live = true,
                HubWakeItem::Lost => live = false,
                HubWakeItem::Changed => {}
            }
            // A full queue holds wakes that already say "pull"; a closed one
            // is the worker gone.
            match sender.try_send(item) {
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => return,
                Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                    if item != HubWakeItem::Changed && sender.send(item).await.is_err() {
                        return;
                    }
                }
                Ok(()) => {}
            }
        }
        drop(shared);
        if live && sender.send(HubWakeItem::Lost).await.is_err() {
            return;
        }
        tokio::time::sleep(WAKE_REJOIN).await;
    }
}

/// One upstream stream and its subscribers.
pub(crate) struct SharedStream {
    frames: broadcast::Sender<StreamFrame>,
    task: tokio::task::JoinHandle<()>,
    /// How many frames the upstream task has broadcast: a snapshot read
    /// that began at another count may predate a frame a new subscriber,
    /// subscribed after that frame, never receives.
    broadcast: Arc<std::sync::atomic::AtomicU64>,
    /// The last snapshot read, held across the read so concurrent new
    /// subscribers wait for it rather than read again.
    snapshot: tokio::sync::Mutex<Option<KeptSnapshot>>,
}

/// A snapshot read and what it is current for.
struct KeptSnapshot {
    /// When the read began.
    began: tokio::time::Instant,
    /// [`SharedStream::broadcast`] when the read began.
    frames_before: u64,
    snapshot: ah_account_limits_hub::Viewed<AccountLimitsList>,
}

impl SharedStream {
    /// The snapshot for a subscriber already subscribed to this stream's
    /// frames: the last read's while it is current, else a new read by
    /// `read`, shared with the subscribers waiting on it.
    ///
    /// Current means begun under [`SNAPSHOT_REUSE`] ago with no frame
    /// broadcast since it began. Then the subscriber misses nothing: every
    /// change after the read began is a frame broadcast after it subscribed.
    /// A read that fails is not kept; the next subscriber reads again.
    async fn snapshot<F, Fut>(
        &self,
        read: F,
    ) -> Result<ah_account_limits_hub::Viewed<AccountLimitsList>, ServerError>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<
                Output = Result<ah_account_limits_hub::Viewed<AccountLimitsList>, ServerError>,
            >,
    {
        use std::sync::atomic::Ordering;
        let mut kept = self.snapshot.lock().await;
        let frames_now = self.broadcast.load(Ordering::Acquire);
        if let Some(kept) = kept.as_ref() {
            if kept.frames_before == frames_now && kept.began.elapsed() < SNAPSHOT_REUSE {
                return Ok(kept.snapshot.clone());
            }
        }
        let began = tokio::time::Instant::now();
        let snapshot = read().await?;
        *kept = Some(KeptSnapshot {
            began,
            frames_before: frames_now,
            snapshot: snapshot.clone(),
        });
        Ok(snapshot)
    }
}

impl Drop for SharedStream {
    fn drop(&mut self) {
        // The last subscriber is gone: close the upstream subscription.
        self.task.abort();
    }
}

/// The daemon's relay (module docs).
pub(crate) struct HubRelay {
    reader: HubViewReader,
    /// The shared upstream streams by their encoded query; a stream lives
    /// while a subscriber holds it.
    streams: Mutex<HashMap<String, Weak<SharedStream>>>,
}

impl HubRelay {
    /// The reader.
    pub(crate) fn reader(&self) -> &HubViewReader {
        &self.reader
    }

    /// Join (or open) the upstream stream of `query`: the shared stream to
    /// hold for as long as the subscriber reads, its frames from now on, and
    /// a snapshot to send first (with its view; during an outage the local
    /// copy's, at once).
    pub(crate) async fn subscribe(
        &self,
        query: &AccountLimitsQuery,
    ) -> Result<
        (
            Arc<SharedStream>,
            broadcast::Receiver<StreamFrame>,
            ah_account_limits_hub::Viewed<AccountLimitsList>,
        ),
        ServerError,
    > {
        let query = AccountLimitsQuery {
            changed_since: None,
            ..query.clone()
        };
        HubViewReader::check_events_query(&query).map_err(read_error)?;
        let key = serde_json::to_string(&query).unwrap_or_default();
        let shared = {
            let mut streams = self.streams.lock().unwrap_or_else(|poison| poison.into_inner());
            streams.retain(|_, stream| stream.strong_count() > 0);
            match streams.get(&key).and_then(Weak::upgrade) {
                Some(shared) => shared,
                None if streams.len() >= MAX_SHARED_STREAMS => {
                    return Err(ServerError::TooManyRequests(
                        "too many distinct account limits streams are open".to_string(),
                    ));
                }
                None => {
                    let (frames, _) = broadcast::channel(FAN_OUT_CAPACITY);
                    let sender = frames.clone();
                    let broadcast = Arc::new(std::sync::atomic::AtomicU64::new(0));
                    let counted = Arc::clone(&broadcast);
                    let mut upstream = self.reader.events(query.clone(), ReadMode::Hub);
                    let task = tokio::spawn(async move {
                        while let Some(frame) = upstream.next().await {
                            // Counted before it is sent: a kept snapshot is
                            // stale from the moment a subscriber could miss
                            // the frame (SharedStream::snapshot).
                            counted.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                            // No subscriber between two frames is no error:
                            // the stream closes with the last one.
                            let _ = sender.send(frame);
                        }
                    });
                    let shared = Arc::new(SharedStream {
                        frames,
                        task,
                        broadcast,
                        snapshot: tokio::sync::Mutex::new(None),
                    });
                    streams.insert(key, Arc::downgrade(&shared));
                    shared
                }
            }
        };
        // Subscribed before the snapshot is read, so nothing between the two
        // is lost (a frame repeated after it is harmless).
        let frames = shared.frames.subscribe();
        let snapshot = shared
            .snapshot(|| async {
                self.reader.list(&query, ReadMode::Hub).await.map_err(read_error)
            })
            .await?;
        Ok((shared, frames, snapshot))
    }
}

/// What one subscriber of a shared stream has been told of the view
/// (spec § "Real-time updates": a `view` event whenever the view changes,
/// followed by a `snapshot`). The shared upstream sends `view` when *its*
/// view changes, but a subscriber's first snapshot comes from a list read,
/// which can differ from the upstream's (the hub fails between the two), so
/// each subscriber's sequence is kept here: a snapshot whose view differs
/// from the last one this subscriber was told is preceded by a `view`, and a
/// `view` it already holds is not repeated.
#[derive(Default)]
pub(crate) struct SubscriberViews {
    last: Option<ah_rest_api_contract::AccountLimitsView>,
}

impl SubscriberViews {
    /// The frames to send this subscriber for `frame`, in order.
    pub(crate) fn frames(&mut self, frame: StreamFrame) -> Vec<StreamFrame> {
        match frame {
            StreamFrame::View(view) => {
                if self.last.as_ref().is_some_and(|last| same_view(last, &view)) {
                    return Vec::new();
                }
                self.last = Some(view.clone());
                vec![StreamFrame::View(view)]
            }
            StreamFrame::Snapshot(snapshot) => {
                let view = snapshot.view().clone();
                let mut frames = Vec::with_capacity(2);
                if self.last.as_ref().is_some_and(|last| !same_view(last, &view)) {
                    frames.push(StreamFrame::View(view.clone()));
                }
                self.last = Some(view);
                frames.push(StreamFrame::Snapshot(snapshot));
                frames
            }
            frame => vec![frame],
        }
    }
}

/// Whether two views are the same for a subscriber: the origin, the reason,
/// the scope and the hub (a newer `as_of_ms` is not a change).
fn same_view(
    a: &ah_rest_api_contract::AccountLimitsView,
    b: &ah_rest_api_contract::AccountLimitsView,
) -> bool {
    a.origin == b.origin && a.reason == b.reason && a.scope == b.scope && a.hub == b.hub
}

/// A reader error as the route answers it.
pub(crate) fn read_error(error: ah_account_limits_hub::ReadError) -> ServerError {
    match error {
        ah_account_limits_hub::ReadError::NotFound => {
            ServerError::NotFound(ah_rest_api_contract::ACCOUNT_LIMITS_NO_SUCH_ACCOUNT.to_string())
        }
        ah_account_limits_hub::ReadError::BadRequest(message) => ServerError::BadRequest(message),
        ah_account_limits_hub::ReadError::Unavailable => ServerError::ServiceUnavailable(
            "neither the hub nor the local copy can be read".to_string(),
        ),
    }
}

/// The device daemon's local copy: its own store, rendered as its local
/// routes render it (module docs).
pub struct DaemonLocalCopy {
    db: Arc<ah_local_db::Database>,
    registry: Option<ah_credentials::CredentialsConfig>,
    device_id: Option<String>,
    manual: ManualRefresh,
    sync: SyncStatusHandle,
}

impl DaemonLocalCopy {
    /// The local copy of the daemon database `db`, listing `registry`'s
    /// accounts (every account with rows without one), its own rows those of
    /// `device_id`, its in-flight refreshes `manual`'s, and its last merge
    /// with the hub `sync`'s last exchange.
    pub fn new(
        db: Arc<ah_local_db::Database>,
        registry: Option<ah_credentials::CredentialsConfig>,
        device_id: Option<String>,
        manual: ManualRefresh,
        sync: SyncStatusHandle,
    ) -> Self {
        Self {
            db,
            registry,
            device_id,
            manual,
            sync,
        }
    }

    fn sources(&self) -> LocalReadSources<'_> {
        LocalReadSources {
            pool: self.db.pool(),
            registry: self.registry.as_ref(),
            device_id: self.device_id.as_deref(),
            manual: &self.manual,
        }
    }
}

/// A local read's error in the reader's vocabulary.
fn local_error(error: ServerError) -> LocalError {
    match error {
        ServerError::NotFound(_) => LocalError::NotFound,
        ServerError::BadRequest(message) => LocalError::BadRequest(message),
        _ => LocalError::Unavailable,
    }
}

#[async_trait]
impl LocalCopy for DaemonLocalCopy {
    async fn list(
        &self,
        query: &AccountLimitsQuery,
        scope: CopyScope,
    ) -> Result<AccountLimitsList, LocalError> {
        local_list(&self.sources(), query, scope).await.map_err(local_error)
    }

    async fn account(
        &self,
        account_id: &str,
        scope: CopyScope,
    ) -> Result<AccountLimits, LocalError> {
        local_account(&self.sources(), account_id, scope).await.map_err(local_error)
    }

    async fn history(
        &self,
        account_id: &str,
        query: &AccountLimitHistoryQuery,
        scope: CopyScope,
    ) -> Result<AccountLimitHistory, LocalError> {
        local_history(&self.sources(), account_id, query, scope)
            .await
            .map_err(local_error)
    }

    /// The sync worker's last successful exchange with the hub; after a
    /// restart, before its first one, the sync cursor's last contact.
    async fn last_merged_at_ms(&self) -> Option<i64> {
        let status = self.sync.status()?;
        if let Some(last) = status.last_sync_at_ms {
            return Some(last);
        }
        let server = status.server?;
        ah_local_db::AccountLimitStore::for_database(&self.db)
            .sync_cursor(ah_local_db::DEFAULT_TENANT_ID, &server)
            .await
            .ok()
            .flatten()
            .and_then(|cursor| cursor.last_contact_at_ms)
    }

    fn changes(&self) -> Option<BoxStream<'static, ()>> {
        let receiver = self.db.watch_account_limit_changes();
        Some(Box::pin(
            tokio_stream::wrappers::BroadcastStream::new(receiver).filter_map(
                |change| async move {
                    match change {
                        Ok(change)
                            if change
                                .org_id
                                .as_deref()
                                .is_some_and(|org| org != ah_local_db::DEFAULT_TENANT_ID) =>
                        {
                            None
                        }
                        // A lagged notification asks for the same re-read.
                        _ => Some(()),
                    }
                },
            ),
        ))
    }
}

/// The local copy read from a daemon database opened **read-only**, without
/// the daemon (milestone AL42; spec § "The local fallback copy" and
/// "Failure modes", "The daemon is not running (CLI, TUI)"): the same
/// readers as [`DaemonLocalCopy`], with no in-flight refresh (no daemon runs
/// one) and no write notifications. `ah account-limits` and
/// `ah credentials status` read it when the hub cannot be read and no daemon
/// answers. It never writes, and the caller opens the database read-only.
pub struct StoreLocalCopy {
    pool: ah_local_db::AnyPool,
    registry: Option<ah_credentials::CredentialsConfig>,
    device_id: Option<String>,
    /// The hub's catalog name, whose sync cursor says when the copy last
    /// merged the hub's rows.
    server: Option<String>,
    /// No daemon runs here, so no refresh is in flight: an empty handle.
    manual: ManualRefresh,
}

impl StoreLocalCopy {
    /// The copy in the database `pool` (opened read-only), listing
    /// `registry`'s accounts, its own rows those of `device_id`, and its last
    /// merge the sync cursor of `server`.
    pub fn new(
        pool: ah_local_db::AnyPool,
        registry: Option<ah_credentials::CredentialsConfig>,
        device_id: Option<String>,
        server: Option<String>,
    ) -> Self {
        Self {
            pool,
            registry,
            device_id,
            server,
            manual: ManualRefresh::default(),
        }
    }

    fn sources(&self) -> LocalReadSources<'_> {
        LocalReadSources {
            pool: &self.pool,
            registry: self.registry.as_ref(),
            device_id: self.device_id.as_deref(),
            manual: &self.manual,
        }
    }
}

#[async_trait]
impl LocalCopy for StoreLocalCopy {
    async fn list(
        &self,
        query: &AccountLimitsQuery,
        scope: CopyScope,
    ) -> Result<AccountLimitsList, LocalError> {
        local_list(&self.sources(), query, scope).await.map_err(local_error)
    }

    async fn account(
        &self,
        account_id: &str,
        scope: CopyScope,
    ) -> Result<AccountLimits, LocalError> {
        local_account(&self.sources(), account_id, scope).await.map_err(local_error)
    }

    async fn history(
        &self,
        account_id: &str,
        query: &AccountLimitHistoryQuery,
        scope: CopyScope,
    ) -> Result<AccountLimitHistory, LocalError> {
        local_history(&self.sources(), account_id, query, scope)
            .await
            .map_err(local_error)
    }

    /// The sync cursor's last contact with the hub: with no daemon running,
    /// the last exchange its sync worker recorded.
    async fn last_merged_at_ms(&self) -> Option<i64> {
        let server = self.server.as_deref()?;
        ah_local_db::AccountLimitStore::new(&self.pool)
            .sync_cursor(ah_local_db::DEFAULT_TENANT_ID, server)
            .await
            .ok()
            .flatten()
            .and_then(|cursor| cursor.last_contact_at_ms)
    }

    fn changes(&self) -> Option<BoxStream<'static, ()>> {
        None
    }
}

#[cfg(test)]
mod tests {
    //! The relay's upstream streams are bounded by the distinct queries open.
    //!
    //! # Mocks
    //!
    //! `EmptyCopy` stands in for the daemon's store and the reader has no hub
    //! (`local_only`): the property is how many upstream streams the relay
    //! keeps for its subscribers' queries, which needs no data and no hub.
    //! The relay against a real hub is `tests/account_limits_hub_relay.rs`.

    use super::*;
    use ah_account_limits_hub::{HubChoice, HubResolution, ReaderSettings};
    use ah_rest_api_contract::AccountLimitsView;

    /// The daemon's store, empty; it counts its list reads, each taking
    /// `read_takes` (so concurrent subscribers overlap in one).
    #[derive(Default)]
    struct EmptyCopy {
        lists: std::sync::atomic::AtomicUsize,
        read_takes: std::time::Duration,
    }

    #[async_trait]
    impl LocalCopy for EmptyCopy {
        async fn list(
            &self,
            _: &AccountLimitsQuery,
            _: CopyScope,
        ) -> Result<AccountLimitsList, LocalError> {
            self.lists.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            tokio::time::sleep(self.read_takes).await;
            Ok(AccountLimitsList {
                now_ms: 1,
                accounts: Vec::new(),
                sync_status: None,
                view: None,
            })
        }
        async fn account(&self, _: &str, _: CopyScope) -> Result<AccountLimits, LocalError> {
            Err(LocalError::NotFound)
        }
        async fn history(
            &self,
            _: &str,
            _: &AccountLimitHistoryQuery,
            _: CopyScope,
        ) -> Result<AccountLimitHistory, LocalError> {
            Err(LocalError::NotFound)
        }
        async fn last_merged_at_ms(&self) -> Option<i64> {
            None
        }
        fn changes(&self) -> Option<BoxStream<'static, ()>> {
            None
        }
    }

    fn relay() -> HubRelay {
        relay_over(Arc::new(EmptyCopy::default()))
    }

    fn relay_over(copy: Arc<EmptyCopy>) -> HubRelay {
        HubRelay {
            reader: HubViewReader::new(
                Arc::new(|| HubResolution {
                    choice: HubChoice::NotConfigured,
                    settings: ReaderSettings::default(),
                }),
                copy,
                Arc::new(|| 1),
            ),
            streams: Mutex::new(HashMap::new()),
        }
    }

    fn query(n: usize) -> AccountLimitsQuery {
        AccountLimitsQuery {
            agent: Some(format!("al40-agent-{n}")),
            ..AccountLimitsQuery::default()
        }
    }

    /// Milestone AL40 (review): each subscriber is told every change of the
    /// view it holds. Its first snapshot can differ from the shared
    /// upstream's (the hub failed between the list read and the upstream's
    /// own snapshot), and the upstream sends no `view` for that, so a
    /// snapshot of another view is preceded by one; a `view` the subscriber
    /// already holds is not repeated.
    #[tokio::test]
    async fn each_subscriber_is_told_every_view_change() {
        let relay = relay();
        let reader = relay.reader();
        let query = AccountLimitsQuery::default();
        let only = reader.list(&query, ReadMode::Hub).await.expect("local_only");
        let local = reader.list(&query, ReadMode::Local).await.expect("local");
        let names = |frames: Vec<StreamFrame>| -> Vec<(&'static str, String)> {
            frames
                .iter()
                .map(|frame| {
                    let origin = match frame {
                        StreamFrame::View(view) => view.origin.clone(),
                        StreamFrame::Snapshot(list) => list.view().origin.clone(),
                        _ => String::new(),
                    };
                    (frame.event_name(), origin)
                })
                .collect()
        };
        let mut views = SubscriberViews::default();
        assert_eq!(
            names(views.frames(StreamFrame::Snapshot(only.clone()))),
            [("snapshot", "local_only".to_string())],
            "the first snapshot needs no view"
        );
        assert_eq!(
            names(views.frames(StreamFrame::Snapshot(local.clone()))),
            [
                ("view", "local".to_string()),
                ("snapshot", "local".to_string())
            ],
            "a snapshot of another view is announced"
        );
        assert!(
            views.frames(StreamFrame::View(local.view().clone())).is_empty(),
            "a view the subscriber holds is not repeated"
        );
        assert_eq!(
            names(views.frames(StreamFrame::View(only.view().clone()))),
            [("view", "local_only".to_string())]
        );
        assert_eq!(
            names(views.frames(StreamFrame::Snapshot(only))),
            [("snapshot", "local_only".to_string())]
        );
    }

    /// Milestone AL40: subscribers' queries come from the daemon's callers,
    /// so the distinct upstream streams are capped (a new query beyond the
    /// cap is `429`), a query already open is shared whatever the count, and
    /// a stream whose last subscriber left frees its place.
    #[tokio::test]
    async fn distinct_upstream_streams_are_capped_and_freed() {
        let relay = relay();
        let mut held = Vec::new();
        for n in 0..MAX_SHARED_STREAMS {
            held.push(relay.subscribe(&query(n)).await.map(|(shared, ..)| shared).expect("open"));
        }
        assert!(matches!(
            relay.subscribe(&query(MAX_SHARED_STREAMS)).await.map(|_| ()),
            Err(ServerError::TooManyRequests(_))
        ));
        let shared = relay.subscribe(&query(0)).await.expect("an open query is shared");
        assert!(Arc::ptr_eq(&shared.0, &held[0]));
        drop(shared);
        held.pop();
        relay
            .subscribe(&query(MAX_SHARED_STREAMS))
            .await
            .expect("a closed stream frees its place");
    }

    /// RA-M3: fifty subscribers of one query arriving at once (a fleet's
    /// wrappers relaunched together) make one snapshot read between them,
    /// not fifty; a subscriber after [`SNAPSHOT_REUSE`] makes one more. The
    /// reader here has no hub, so its snapshot reads are the store's list
    /// reads; the upstream stream makes its own, counted apart.
    #[tokio::test(start_paused = true)]
    async fn subscribers_arriving_together_share_one_snapshot_read() {
        use std::sync::atomic::Ordering;
        let copy = Arc::new(EmptyCopy {
            read_takes: std::time::Duration::from_millis(200),
            ..EmptyCopy::default()
        });
        let relay = Arc::new(relay_over(Arc::clone(&copy)));
        let query = AccountLimitsQuery::default();
        // The upstream stream, opened and settled first, so the reads
        // counted below are the subscribers' snapshots alone.
        let first = relay.subscribe(&query).await.expect("open");
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        let settled = copy.lists.load(Ordering::SeqCst);
        tokio::time::sleep(SNAPSHOT_REUSE).await;
        assert_eq!(
            copy.lists.load(Ordering::SeqCst),
            settled,
            "the stream is quiet"
        );

        let fifty: Vec<_> = (0..50)
            .map(|_| {
                let (relay, query) = (Arc::clone(&relay), query.clone());
                tokio::spawn(async move { relay.subscribe(&query).await.map(|_| ()) })
            })
            .collect();
        for subscriber in fifty {
            subscriber.await.expect("joined").expect("subscribed");
        }
        assert_eq!(
            copy.lists.load(Ordering::SeqCst) - settled,
            1,
            "fifty subscribers arriving together, one snapshot read"
        );

        tokio::time::sleep(SNAPSHOT_REUSE).await;
        relay.subscribe(&query).await.expect("subscribed");
        assert_eq!(
            copy.lists.load(Ordering::SeqCst) - settled,
            2,
            "a subscriber after the reuse window reads again"
        );
        drop(first);
    }

    /// A kept snapshot is given only while no frame was broadcast since its
    /// read began: a subscriber that joined after a frame would otherwise
    /// hold a snapshot from before it and never receive it.
    #[tokio::test(start_paused = true)]
    async fn a_frame_since_the_read_makes_the_next_subscriber_read_again() {
        let stream = SharedStream {
            frames: broadcast::channel(4).0,
            task: tokio::spawn(async {}),
            broadcast: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            snapshot: tokio::sync::Mutex::new(None),
        };
        let reader = relay();
        let reads = std::sync::atomic::AtomicUsize::new(0);
        let read = || async {
            reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            reader
                .reader()
                .list(&AccountLimitsQuery::default(), ReadMode::Hub)
                .await
                .map_err(read_error)
        };
        stream.snapshot(read).await.expect("read");
        stream.snapshot(read).await.expect("kept");
        assert_eq!(
            reads.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "current: kept"
        );
        stream.broadcast.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        stream.snapshot(read).await.expect("read again");
        assert_eq!(
            reads.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "a frame since: read again"
        );
    }

    /// OBS-M16 (g), AD-AREQ9: the sync worker's wake bridge joins the relay's
    /// shared stream of the unfiltered query, so a reader of the same query
    /// (the WebUI's, the CLI's) and the worker are one upstream connection, not
    /// two. A reader with a filter is a second stream, as before.
    #[tokio::test]
    async fn the_sync_workers_bridge_and_a_reader_share_one_hub_stream() {
        let relay = Arc::new(relay());
        let (sender, _receiver) = tokio::sync::mpsc::channel(16);
        let bridge = tokio::spawn(wake_bridge(Arc::clone(&relay), sender));
        // The bridge has joined (its first item is the view of its snapshot:
        // this reader has no hub, so the worker is told `Lost`... which is
        // not sent as a change; wait for the stream to be registered).
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        let live_streams = |relay: &HubRelay| {
            relay
                .streams
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .values()
                .filter(|stream| stream.strong_count() > 0)
                .count()
        };
        while live_streams(&relay) == 0 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(live_streams(&relay), 1, "the bridge holds the one stream");
        let (reader, _frames, _snapshot) = relay
            .subscribe(&AccountLimitsQuery::default())
            .await
            .expect("a reader of the unfiltered query");
        assert_eq!(live_streams(&relay), 1, "the reader joins it: still one");
        let (filtered, ..) = relay.subscribe(&query(1)).await.expect("a filtered reader");
        assert_eq!(
            live_streams(&relay),
            2,
            "a filtered query is its own stream"
        );
        drop((reader, filtered));
        bridge.abort();
    }

    /// A frame of the relay's stream is a wake of the sync worker: a window
    /// event wakes a pull, a hub view means live, any other view lost; the
    /// other events say nothing the worker needs.
    #[test]
    fn frames_become_wakes_of_the_sync_worker() {
        use super::super::sync::HubWakeItem;
        let hub = AccountLimitsView::hub(5);
        let mut local = AccountLimitsView::hub(5);
        local.origin = ah_rest_api_contract::view_origin::LOCAL_FALLBACK.to_string();
        assert_eq!(wake_item(&StreamFrame::View(hub)), Some(HubWakeItem::Live));
        assert_eq!(
            wake_item(&StreamFrame::View(local)),
            Some(HubWakeItem::Lost)
        );
    }
}
