// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Multi-bot supervisor (M3 of the Telegram-Chat initiative).
//!
//! Promotes the M2 single-bot dispatcher to a `HashMap<channel_id, AbortHandle>`
//! backed manager that spawns one per-bot worker per `status = 'active'`
//! row in the `channels` table.  Reacts to insert / delete / status-flip
//! events from a [`ChannelChangeNotifier`] (typically [`LocalBroadcast`]
//! in single-process deployments, [`PostgresListen`] in multi-process),
//! with a [`BackstopPoller`] picking up anything dropped by either path.
//!
//! The supervisor itself is transport-agnostic: actual per-bot worker
//! construction lives outside this crate, behind the [`BotWorkerFactory`]
//! trait.  This keeps the supervisor in `ah-bot-manager` (where the
//! channel store and notifier types live) and the dispatcher-specific
//! wiring in `ah-rest-server`.

use async_trait::async_trait;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::sync::mpsc;
use tokio::task::{AbortHandle, JoinHandle};

use crate::notifier::{ChannelChangeEvent, ChannelChangeNotifier, LocalBroadcast};
use crate::store::{ChannelStore, SupervisorChannelRow};
use crate::telegram_api::Update;

// ---------------------------------------------------------------------------
// WebhookInboxRegistry — M4
// ---------------------------------------------------------------------------

/// Registry of per-worker [`tokio::sync::mpsc::Sender<Update>`]s the M4
/// webhook handler uses to deliver inbound Telegram updates to the
/// running worker for a given channel id.
///
/// The supervisor's per-bot worker is responsible for inserting its
/// inbox sender when it spawns and removing it on exit; the webhook
/// handler looks the entry up by `channel_id` (which it resolved from
/// the URL path's `webhook_secret`) and pushes the parsed [`Update`].
///
/// Both `long_poll` and `webhook` workers should register their senders
/// — that way a transport flip from `long_poll` to `webhook` (which
/// does NOT respawn the worker; see [`crate::store::ChannelUpdate`])
/// finds the inbox already wired up.
#[derive(Debug, Clone, Default)]
pub struct WebhookInboxRegistry {
    inner: Arc<Mutex<HashMap<String, mpsc::Sender<Update>>>>,
}

impl WebhookInboxRegistry {
    /// Construct an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert or replace the inbox sender for `channel_id`.
    pub async fn register(&self, channel_id: &str, tx: mpsc::Sender<Update>) {
        let mut guard = self.inner.lock().await;
        guard.insert(channel_id.to_string(), tx);
    }

    /// Remove the inbox sender for `channel_id`.  No-op when absent.
    pub async fn unregister(&self, channel_id: &str) {
        let mut guard = self.inner.lock().await;
        guard.remove(channel_id);
    }

    /// Send one [`Update`] to the inbox for `channel_id`.  Returns
    /// `Err(())` when the inbox is missing or the receiver has been
    /// dropped (worker exited).  The webhook handler treats both cases
    /// as "drop the update" — Telegram will retry.
    pub async fn deliver(&self, channel_id: &str, update: Update) -> Result<(), ()> {
        let tx = {
            let guard = self.inner.lock().await;
            guard.get(channel_id).cloned()
        };
        match tx {
            Some(tx) => tx.send(update).await.map_err(|_| ()),
            None => Err(()),
        }
    }

    /// Snapshot of every channel id currently registered.  Used by
    /// tests and the observability surface.
    pub async fn channel_ids(&self) -> Vec<String> {
        let guard = self.inner.lock().await;
        let mut ids: Vec<String> = guard.keys().cloned().collect();
        ids.sort();
        ids
    }
}

/// Default reconciliation interval for [`BackstopPoller`].
pub const DEFAULT_BACKSTOP_INTERVAL: Duration = Duration::from_secs(30);

/// Spawns the per-bot worker for a single supervisor row.
///
/// Implementations live outside `ah-bot-manager` so the supervisor stays
/// transport-agnostic — `ah-rest-server` provides the production factory
/// (TelegramChannel + ChannelInboundDispatcher); tests provide a stub
/// that records spawn calls.
///
/// `spawn` must return the worker's [`tokio::task::JoinHandle`]; the
/// supervisor extracts the [`AbortHandle`] internally so it can drop the
/// worker on delete / status-flip without juggling join futures.
#[async_trait]
pub trait BotWorkerFactory: Send + Sync {
    /// Spawn a worker for one channels row.  The worker must run until
    /// cancelled via its abort handle.
    async fn spawn(&self, row: SupervisorChannelRow) -> JoinHandle<()>;
}

/// Background reconciliation pass for the supervisor.
///
/// Every `interval` ticks, [`BackstopPoller`] compares the current
/// `status = 'active'` set in the DB against the supervisor's known
/// running set and emits synthetic [`ChannelChangeEvent::Inserted`] /
/// [`ChannelChangeEvent::Deleted`] events to fill any gap.
///
/// This catches anything the notifier transport missed — e.g. a Postgres
/// NOTIFY that was dropped while the listener was reconnecting, or an
/// in-process `tokio::sync::broadcast` overflow that lost an event for a
/// lagging subscriber.
pub struct BackstopPoller {
    store: Arc<dyn ChannelStore>,
    notifier: Arc<dyn ChannelChangeNotifier>,
    known: Arc<Mutex<HashSet<String>>>,
    interval: Duration,
}

impl BackstopPoller {
    /// Construct a backstop pass over `store`, publishing reconciliation
    /// events on `notifier`.  Initial `known` set is taken from
    /// `initial_known` (typically the supervisor's startup snapshot).
    pub fn new(
        store: Arc<dyn ChannelStore>,
        notifier: Arc<dyn ChannelChangeNotifier>,
        initial_known: HashSet<String>,
    ) -> Self {
        Self {
            store,
            notifier,
            known: Arc::new(Mutex::new(initial_known)),
            interval: DEFAULT_BACKSTOP_INTERVAL,
        }
    }

    /// Override the reconciliation interval.  Tests use sub-second
    /// values; production uses the default 30 seconds.
    pub fn with_interval(mut self, interval: Duration) -> Self {
        self.interval = interval;
        self
    }

    /// Spawn the reconciliation loop.  Returns the join handle so the
    /// caller can abort the poller during shutdown.
    pub fn spawn(self) -> JoinHandle<()> {
        let store = self.store;
        let notifier = self.notifier;
        let known = self.known;
        let interval = self.interval;
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(interval);
            // Drop the immediate first tick — the supervisor's startup
            // path has already produced an initial pass.
            ticker.tick().await;
            loop {
                ticker.tick().await;
                if let Err(err) = Self::tick(store.as_ref(), notifier.as_ref(), &known).await {
                    tracing::warn!(error = %err, "BackstopPoller tick failed");
                }
            }
        })
    }

    /// One reconciliation pass.  Exposed for tests so they can drive the
    /// poller deterministically rather than waiting for the ticker.
    pub async fn tick(
        store: &dyn ChannelStore,
        notifier: &dyn ChannelChangeNotifier,
        known: &Mutex<HashSet<String>>,
    ) -> Result<(), crate::error::BotManagerError> {
        let rows = store.list_for_supervisor().await.map_err(|e| {
            crate::error::BotManagerError::other(format!(
                "BackstopPoller: list_for_supervisor: {e}"
            ))
        })?;
        let mut current: HashSet<String> = HashSet::with_capacity(rows.len());
        let mut row_by_id: HashMap<String, SupervisorChannelRow> =
            HashMap::with_capacity(rows.len());
        for row in rows {
            current.insert(row.id.clone());
            row_by_id.insert(row.id.clone(), row);
        }

        let mut guard = known.lock().await;
        // Inserted: in DB but not in known.
        for id in current.difference(&*guard) {
            let row = match row_by_id.get(id) {
                Some(r) => r.clone(),
                None => continue,
            };
            let _ = notifier
                .publish(ChannelChangeEvent::Inserted {
                    channel_id: row.id.clone(),
                    org_id: row.org_id.clone(),
                })
                .await;
        }
        // Deleted: in known but not in DB.
        for id in guard.difference(&current) {
            let _ = notifier
                .publish(ChannelChangeEvent::Deleted {
                    channel_id: id.clone(),
                    org_id: String::new(),
                })
                .await;
        }
        *guard = current;
        Ok(())
    }
}

/// Multi-bot supervisor.  Owns the per-channel `AbortHandle` map, the
/// notifier subscription, and the backstop poller.
#[derive(Clone)]
pub struct BotSupervisor {
    inner: Arc<SupervisorInner>,
}

struct SupervisorInner {
    store: Arc<dyn ChannelStore>,
    /// Kept on the inner so the notifier handle outlives the supervisor's
    /// subscriber loop.  Not directly consulted by `handle_event` — events
    /// arrive via the subscriber's `mpsc::Receiver` — but the supervisor
    /// must hold the notifier alive so future subscribers (e.g. the
    /// backstop poller) can keep publishing through the same channel.
    _notifier: Arc<dyn ChannelChangeNotifier>,
    factory: Arc<dyn BotWorkerFactory>,
    running: Mutex<HashMap<String, AbortHandle>>,
}

/// Handle returned by [`BotSupervisor::start`].  Holding it keeps the
/// supervisor's subscriber and backstop tasks alive.  Dropping it (or
/// calling [`Self::shutdown`]) aborts every per-bot worker plus the
/// supervisor's own background tasks.
pub struct BotSupervisorHandle {
    supervisor: BotSupervisor,
    subscriber_handle: JoinHandle<()>,
    backstop_handle: JoinHandle<()>,
}

impl BotSupervisorHandle {
    /// Snapshot of every channel id that currently has a running worker.
    pub async fn running_bot_ids(&self) -> Vec<String> {
        self.supervisor.running_bot_ids().await
    }

    /// Borrow the supervisor for direct invocation (e.g. test-driven
    /// reconciliation, manual abort).
    pub fn supervisor(&self) -> &BotSupervisor {
        &self.supervisor
    }

    /// Abort every per-bot worker and stop the supervisor background tasks.
    pub async fn shutdown(self) {
        self.subscriber_handle.abort();
        self.backstop_handle.abort();
        self.supervisor.abort_all().await;
    }
}

/// Dropping the handle stops the supervisor, as its documentation promises:
/// its subscriber and backstop tasks, and every per-bot worker. Without it a
/// server whose serving future ended (a restart, a test that drops its
/// server) left its workers polling their networks, answering messages a
/// successor server was meant to take over.
impl Drop for BotSupervisorHandle {
    fn drop(&mut self) {
        self.subscriber_handle.abort();
        self.backstop_handle.abort();
        // The subscriber is aborted, so nothing else takes the lock for
        // long; if it is held right now, finish the abort on the runtime.
        match self.supervisor.inner.running.try_lock() {
            Ok(mut guard) => {
                for (_, handle) in guard.drain() {
                    handle.abort();
                }
            }
            Err(_) => {
                if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                    let supervisor = self.supervisor.clone();
                    runtime.spawn(async move { supervisor.abort_all().await });
                }
            }
        }
    }
}

impl BotSupervisor {
    /// Start the supervisor.
    ///
    /// 1. Reads the current set of `status = 'active'` rows from `store`
    ///    and spawns one worker per row via `factory`.
    /// 2. Subscribes to `notifier` and reacts to insert / delete /
    ///    status-flip events.
    /// 3. Spawns a [`BackstopPoller`] every `backstop_interval`.
    ///
    /// The returned [`BotSupervisorHandle`] keeps the supervisor's
    /// background tasks alive.  Dropping it aborts every worker.
    pub async fn start(
        store: Arc<dyn ChannelStore>,
        notifier: Arc<dyn ChannelChangeNotifier>,
        factory: Arc<dyn BotWorkerFactory>,
        backstop_interval: Duration,
    ) -> Result<BotSupervisorHandle, crate::error::BotManagerError> {
        let supervisor = Self {
            inner: Arc::new(SupervisorInner {
                store: store.clone(),
                _notifier: notifier.clone(),
                factory: factory.clone(),
                running: Mutex::new(HashMap::new()),
            }),
        };

        // Subscribe BEFORE the initial scan so any event published while
        // we are still spawning workers is captured in the queue.
        let mut events = notifier.subscribe();

        // Initial scan.
        let initial_rows = store.list_for_supervisor().await.map_err(|e| {
            crate::error::BotManagerError::other(format!("BotSupervisor: list_for_supervisor: {e}"))
        })?;
        let mut initial_known: HashSet<String> = HashSet::with_capacity(initial_rows.len());
        for row in initial_rows {
            initial_known.insert(row.id.clone());
            supervisor.ensure_running(row).await;
        }

        // Subscriber loop.
        let inner_for_sub = supervisor.inner.clone();
        let subscriber_handle = tokio::spawn(async move {
            while let Some(event) = events.recv().await {
                Self::handle_event(inner_for_sub.as_ref(), event).await;
            }
        });

        // Backstop poller.
        let backstop =
            BackstopPoller::new(store, notifier, initial_known).with_interval(backstop_interval);
        let backstop_handle = backstop.spawn();

        Ok(BotSupervisorHandle {
            supervisor,
            subscriber_handle,
            backstop_handle,
        })
    }

    /// Snapshot of every channel id that currently has a running worker.
    /// Used by the observability surface and verification tests.
    pub async fn running_bot_ids(&self) -> Vec<String> {
        let guard = self.inner.running.lock().await;
        let mut ids: Vec<String> = guard.keys().cloned().collect();
        ids.sort();
        ids
    }

    /// Test seam: process one [`ChannelChangeEvent`] synchronously and
    /// wait for the reconciliation to settle.
    pub async fn process_event(&self, event: ChannelChangeEvent) {
        Self::handle_event(self.inner.as_ref(), event).await;
    }

    /// Abort every running worker and clear the map.  Idempotent.
    pub async fn abort_all(&self) {
        let mut guard = self.inner.running.lock().await;
        for (_, handle) in guard.drain() {
            handle.abort();
        }
    }

    /// Idempotently spawn a worker for `row` if none is running.  No-op
    /// when `row.status` is not `active` or a handle already exists.
    async fn ensure_running(&self, row: SupervisorChannelRow) {
        Self::ensure_running_inner(self.inner.as_ref(), row).await
    }

    async fn ensure_running_inner(inner: &SupervisorInner, row: SupervisorChannelRow) {
        if row.status != "active" {
            return;
        }
        {
            let guard = inner.running.lock().await;
            if guard.contains_key(&row.id) {
                return;
            }
        }
        let join = inner.factory.spawn(row.clone()).await;
        let abort = join.abort_handle();
        // Drop the join handle — we only retain the abort handle.  This
        // detaches the task; the worker's lifetime is bound by the abort
        // call.
        std::mem::drop(join);
        let mut guard = inner.running.lock().await;
        // Re-check under the lock to avoid a double-spawn race when two
        // notifier events for the same id arrive concurrently.
        if guard.contains_key(&row.id) {
            abort.abort();
            return;
        }
        guard.insert(row.id.clone(), abort);
    }

    async fn abort_one(inner: &SupervisorInner, channel_id: &str) {
        let mut guard = inner.running.lock().await;
        if let Some(handle) = guard.remove(channel_id) {
            handle.abort();
        }
    }

    async fn handle_event(inner: &SupervisorInner, event: ChannelChangeEvent) {
        match event {
            ChannelChangeEvent::Inserted { channel_id, .. } => {
                if let Some(row) = Self::load_active_row(inner, &channel_id).await {
                    Self::ensure_running_inner(inner, row).await;
                }
            }
            ChannelChangeEvent::Deleted { channel_id, .. } => {
                Self::abort_one(inner, &channel_id).await;
            }
            ChannelChangeEvent::StatusChanged {
                channel_id,
                new_status,
            } => match new_status.as_str() {
                "active" => {
                    if let Some(row) = Self::load_active_row(inner, &channel_id).await {
                        Self::ensure_running_inner(inner, row).await;
                    }
                }
                _ => {
                    Self::abort_one(inner, &channel_id).await;
                }
            },
        }
    }

    async fn load_active_row(
        inner: &SupervisorInner,
        channel_id: &str,
    ) -> Option<SupervisorChannelRow> {
        match inner.store.list_for_supervisor().await {
            Ok(rows) => rows.into_iter().find(|r| r.id == channel_id),
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    channel_id = %channel_id,
                    "BotSupervisor: list_for_supervisor failed during reconciliation"
                );
                None
            }
        }
    }
}

/// Convenience constructor that pairs the supervisor with a
/// [`LocalBroadcast`] notifier and the default backstop interval.  Used
/// by the M3 single-process server wiring.
pub async fn start_with_local_broadcast(
    store: Arc<dyn ChannelStore>,
    factory: Arc<dyn BotWorkerFactory>,
) -> Result<(BotSupervisorHandle, Arc<LocalBroadcast>), crate::error::BotManagerError> {
    let notifier = Arc::new(LocalBroadcast::new());
    let handle = BotSupervisor::start(
        store,
        notifier.clone() as Arc<dyn ChannelChangeNotifier>,
        factory,
        DEFAULT_BACKSTOP_INTERVAL,
    )
    .await?;
    Ok((handle, notifier))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TokenCipher;
    use crate::data_keys::TenantDataKeyManager;
    use crate::store::{ChannelUpdate, CreateChannelParams, DbChannelStore};
    use ah_local_db::{Database, TenantContext, TenantId};
    use std::sync::Arc as StdArc;
    use std::sync::Mutex as StdMutex;

    /// Test factory: records every spawn invocation and runs a worker
    /// task that blocks forever (until aborted).
    #[derive(Default)]
    struct RecordingFactory {
        spawned: StdArc<StdMutex<Vec<String>>>,
    }

    impl RecordingFactory {
        fn new() -> Self {
            Self::default()
        }

        fn spawned(&self) -> Vec<String> {
            self.spawned.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl BotWorkerFactory for RecordingFactory {
        async fn spawn(&self, row: SupervisorChannelRow) -> JoinHandle<()> {
            self.spawned.lock().unwrap().push(row.id.clone());
            tokio::spawn(async move {
                // Run until aborted.
                let _ = tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
            })
        }
    }

    async fn fresh_store() -> (Arc<dyn ChannelStore>, Arc<Database>) {
        let db = Arc::new(Database::open_in_memory().await.unwrap());
        let cipher = Arc::new(TokenCipher::generate());
        let dek = Arc::new(TenantDataKeyManager::new(db.clone(), cipher));
        let store: Arc<dyn ChannelStore> = Arc::new(DbChannelStore::new(db.clone(), dek));
        (store, db)
    }

    fn tenant(uuid: &str) -> TenantContext {
        TenantContext::new(TenantId::new(uuid).expect("valid uuid"))
    }

    fn telegram_params() -> CreateChannelParams {
        CreateChannelParams {
            channel_type: "telegram".to_string(),
            chat_id: Some("42".to_string()),
            token: Some("abcdef1234567890".to_string()),
            ..Default::default()
        }
    }

    /// `supervisor_spawns_worker_on_insert` — inserting a row publishes
    /// `Inserted`; the supervisor reacts within one tick.
    #[tokio::test(flavor = "multi_thread")]
    async fn supervisor_spawns_worker_on_insert() {
        let (store, _db) = fresh_store().await;
        let factory = Arc::new(RecordingFactory::new());
        let factory_inspect = factory.clone();
        let factory_trait: Arc<dyn BotWorkerFactory> = factory;

        let notifier = Arc::new(LocalBroadcast::new());
        let handle = BotSupervisor::start(
            store.clone(),
            notifier.clone() as Arc<dyn ChannelChangeNotifier>,
            factory_trait,
            Duration::from_secs(60),
        )
        .await
        .expect("start");

        // No bots yet.
        assert!(handle.running_bot_ids().await.is_empty());

        // Insert via store + publish Inserted event.
        let tenant_a = tenant("11111111-1111-1111-1111-111111111111");
        let created = store.create(&tenant_a, &telegram_params()).await.expect("create");
        notifier
            .publish(ChannelChangeEvent::Inserted {
                channel_id: created.record.id.clone(),
                org_id: tenant_a.org_id().as_str().to_string(),
            })
            .await
            .expect("publish");

        // Within one notifier tick, the supervisor must have spawned the worker.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let running = handle.running_bot_ids().await;
            if running.contains(&created.record.id) {
                break;
            }
            if std::time::Instant::now() >= deadline {
                panic!(
                    "supervisor never spawned worker for {} (spawned={:?}, running={:?})",
                    created.record.id,
                    factory_inspect.spawned(),
                    running
                );
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(factory_inspect.spawned().iter().any(|id| id == &created.record.id));

        handle.shutdown().await;
    }

    /// `supervisor_aborts_worker_on_delete` — deleting a row publishes
    /// `Deleted`; the supervisor drops the abort handle.
    #[tokio::test(flavor = "multi_thread")]
    async fn supervisor_aborts_worker_on_delete() {
        let (store, _db) = fresh_store().await;
        let factory: Arc<dyn BotWorkerFactory> = Arc::new(RecordingFactory::new());
        let notifier = Arc::new(LocalBroadcast::new());

        let tenant_a = tenant("11111111-1111-1111-1111-111111111111");
        let created = store.create(&tenant_a, &telegram_params()).await.expect("create");

        let handle = BotSupervisor::start(
            store.clone(),
            notifier.clone() as Arc<dyn ChannelChangeNotifier>,
            factory,
            Duration::from_secs(60),
        )
        .await
        .expect("start");

        // Initial scan picked it up.
        assert_eq!(
            handle.running_bot_ids().await,
            vec![created.record.id.clone()]
        );

        // Delete.
        store.delete(&tenant_a, &created.record.id).await.expect("delete");
        notifier
            .publish(ChannelChangeEvent::Deleted {
                channel_id: created.record.id.clone(),
                org_id: tenant_a.org_id().as_str().to_string(),
            })
            .await
            .expect("publish");

        // Worker must be dropped.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let running = handle.running_bot_ids().await;
            if running.is_empty() {
                break;
            }
            if std::time::Instant::now() >= deadline {
                panic!("supervisor did not drop worker after delete: {running:?}");
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        handle.shutdown().await;
    }

    /// `supervisor_restarts_worker_on_status_flip` — toggling status
    /// `errored → active` respawns the worker.
    #[tokio::test(flavor = "multi_thread")]
    async fn supervisor_restarts_worker_on_status_flip() {
        let (store, _db) = fresh_store().await;
        let factory = Arc::new(RecordingFactory::new());
        let factory_inspect = factory.clone();
        let factory_trait: Arc<dyn BotWorkerFactory> = factory;
        let notifier = Arc::new(LocalBroadcast::new());

        let tenant_a = tenant("11111111-1111-1111-1111-111111111111");
        let created = store.create(&tenant_a, &telegram_params()).await.expect("create");

        // Start with the row already errored so the initial scan finds nothing.
        store
            .update(
                &tenant_a,
                &created.record.id,
                &ChannelUpdate {
                    status: Some("errored".to_string()),
                    ..Default::default()
                },
            )
            .await
            .expect("update errored");

        let handle = BotSupervisor::start(
            store.clone(),
            notifier.clone() as Arc<dyn ChannelChangeNotifier>,
            factory_trait,
            Duration::from_secs(60),
        )
        .await
        .expect("start");
        assert!(handle.running_bot_ids().await.is_empty());

        // Flip to active.
        store
            .update(
                &tenant_a,
                &created.record.id,
                &ChannelUpdate {
                    status: Some("active".to_string()),
                    ..Default::default()
                },
            )
            .await
            .expect("update active");
        notifier
            .publish(ChannelChangeEvent::StatusChanged {
                channel_id: created.record.id.clone(),
                new_status: "active".to_string(),
            })
            .await
            .expect("publish");

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let running = handle.running_bot_ids().await;
            if running.contains(&created.record.id) {
                break;
            }
            if std::time::Instant::now() >= deadline {
                panic!(
                    "status flip did not trigger respawn (spawned={:?}, running={:?})",
                    factory_inspect.spawned(),
                    running
                );
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        handle.shutdown().await;
    }

    /// Backstop poller catches a missed insert when no notifier event
    /// was published.
    #[tokio::test(flavor = "multi_thread")]
    async fn backstop_poller_catches_missed_insert() {
        let (store, _db) = fresh_store().await;
        let factory: Arc<dyn BotWorkerFactory> = Arc::new(RecordingFactory::new());
        let notifier = Arc::new(LocalBroadcast::new());

        let handle = BotSupervisor::start(
            store.clone(),
            notifier.clone() as Arc<dyn ChannelChangeNotifier>,
            factory,
            Duration::from_millis(50), // very short for the test
        )
        .await
        .expect("start");

        let tenant_a = tenant("11111111-1111-1111-1111-111111111111");
        // Insert WITHOUT publishing.  The backstop poller must catch it.
        let created = store.create(&tenant_a, &telegram_params()).await.expect("create");

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let running = handle.running_bot_ids().await;
            if running.contains(&created.record.id) {
                break;
            }
            if std::time::Instant::now() >= deadline {
                panic!("backstop poller did not catch missed insert: {running:?}");
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        handle.shutdown().await;
    }
}
