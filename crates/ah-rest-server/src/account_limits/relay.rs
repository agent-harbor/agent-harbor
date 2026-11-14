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
        self.built
            .get_or_init(|| {
                let local = DaemonLocalCopy::new(
                    Arc::clone(&state.db),
                    state.config.credential_registry.clone(),
                    state.config.account_limits_device_id.clone(),
                    state.config.account_limits_manual_refresh.clone(),
                    state.config.account_limits_sync.clone(),
                );
                Arc::new(HubRelay {
                    reader: HubViewReader::new(
                        Arc::clone(&self.resolver),
                        Arc::new(local),
                        Arc::clone(&self.clock),
                    ),
                    streams: Mutex::new(HashMap::new()),
                })
            })
            .clone()
    }
}

/// One upstream stream and its subscribers.
pub(crate) struct SharedStream {
    frames: broadcast::Sender<StreamFrame>,
    task: tokio::task::JoinHandle<()>,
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
                    let mut upstream = self.reader.events(query.clone(), ReadMode::Hub);
                    let task = tokio::spawn(async move {
                        while let Some(frame) = upstream.next().await {
                            // No subscriber between two frames is no error:
                            // the stream closes with the last one.
                            let _ = sender.send(frame);
                        }
                    });
                    let shared = Arc::new(SharedStream { frames, task });
                    streams.insert(key, Arc::downgrade(&shared));
                    shared
                }
            }
        };
        // Subscribed before the snapshot is read, so nothing between the two
        // is lost (a frame repeated after it is harmless).
        let frames = shared.frames.subscribe();
        let snapshot = self.reader.list(&query, ReadMode::Hub).await.map_err(read_error)?;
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

    struct EmptyCopy;

    #[async_trait]
    impl LocalCopy for EmptyCopy {
        async fn list(
            &self,
            _: &AccountLimitsQuery,
            _: CopyScope,
        ) -> Result<AccountLimitsList, LocalError> {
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
        HubRelay {
            reader: HubViewReader::new(
                Arc::new(|| HubResolution {
                    choice: HubChoice::NotConfigured,
                    settings: ReaderSettings::default(),
                }),
                Arc::new(EmptyCopy),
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
}
