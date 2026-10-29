// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Matrix inbound-event dispatcher + `/sync` long-poll worker.
//!
//! Matrix is the **tenth** `ConversationalChannel` adapter (M1 of the
//! Matrix-Channel initiative).  Unlike webhook-driven networks (Slack,
//! Discord, Zulip, ...) Matrix delivers room events via long-poll on
//! `/sync` — the supervisor owns one persistent worker per install,
//! mirroring IRC's `IrcGatewaySupervisor` shape.
//!
//! M1 ships:
//! - The [`MatrixInboundDispatcher`] trait + [`ScriptedMatrixDispatcher`]
//!   for tests.
//! - The [`MatrixApiClientResolver`] trait + [`SingleMatrixClientResolver`]
//!   for production (single shared client) + per-row tests.
//! - The [`MatrixSyncWorker`] long-running task that:
//!   1. Reads the persisted since-token from
//!      `install_metadata.matrix_since_token` (restart-recovery).
//!   2. Long-polls `/sync` with the since-token.
//!   3. Auto-joins any pending room invitations.
//!   4. Dispatches every `m.room.message` event whose body mentions
//!      the bot.
//!   5. Persists the new since-token back to `install_metadata`.
//! - The [`MatrixSyncSupervisor`] that spawns one worker per active
//!   Matrix install.

use ah_bot_manager::adapters::matrix::events::ParsedMatrixEvent;
use ah_bot_manager::adapters::matrix::mentions::detect_mention;
use ah_bot_manager::adapters::matrix::{MATRIX_CHANNEL_TYPE, parse_sync_response};
use ah_bot_manager::{
    CHAT_PROJECT_BIND_SCOPE, ChatBindingStore, ChatOrgInstall, ChatOrgInstallStore,
    ChatRoomBindingStore, JtiSeenSet, MatrixApiClient, MatrixError, StartTokenError,
    StartTokenSigner,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use crate::channel_inbound::{
    CHAT_USER_BIND_SCOPE, EmptyWorkspaceList, PickerState, WorkspaceListLookup,
};
use crate::irc_inbound::PickerStateExt;

// ---------------------------------------------------------------------------
// Dispatcher trait
// ---------------------------------------------------------------------------

/// Trait implemented by the per-tenant dispatcher that consumes a
/// parsed Matrix event.  M1's scope is the smoke round-trip; M2 wires
/// the production-shaped dispatcher (binding lookup + classifier).
#[async_trait::async_trait]
pub trait MatrixInboundDispatcher: Send + Sync {
    /// Dispatch one parsed Matrix event for the named install.
    /// `client` is the per-install API client (production: a shared
    /// `RealMatrixApiClient`; tests: a per-row client pointed at the
    /// dendrite fixture).
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ParsedMatrixEvent,
        client: Arc<dyn MatrixApiClient>,
    ) -> anyhow::Result<()>;
}

/// Per-row Matrix API client resolver.  Tests use this to point each
/// `chat_org_installs` row at a dedicated test client.  Production
/// returns a shared [`ah_bot_manager::RealMatrixApiClient`].
pub trait MatrixApiClientResolver: Send + Sync {
    /// Resolve the API client for `install`.
    fn resolve(&self, install: &ChatOrgInstall) -> Arc<dyn MatrixApiClient>;
}

/// Default per-row resolver that returns a single shared client for
/// every install.
pub struct SingleMatrixClientResolver {
    /// The single API client every install resolves to.
    pub client: Arc<dyn MatrixApiClient>,
}

impl MatrixApiClientResolver for SingleMatrixClientResolver {
    fn resolve(&self, _install: &ChatOrgInstall) -> Arc<dyn MatrixApiClient> {
        self.client.clone()
    }
}

/// Re-shape a [`ChatOrgInstall`] into the [`ah_bot_manager::OrgInstall`]
/// the Matrix API client contract takes.  Carries the per-install
/// `platform_base_url`, `access_token`, `bot_mxid`, and `device_id`
/// into the `extra` map.
///
/// Token handling: M1 stores the access token as plaintext UTF-8 bytes
/// in `access_token_enc` (the test pre-loads it that way).  M2 wires
/// the per-tenant DEK and decrypts before construction.
pub fn install_to_org(install: &ChatOrgInstall) -> ah_bot_manager::OrgInstall {
    let mut extra = HashMap::new();

    // Per-install base URL is REQUIRED for Matrix — each tenant's
    // homeserver carries its own URL.
    if let Some(base_url) = install.platform_base_url.as_deref() {
        if !base_url.is_empty() {
            extra.insert(
                "platform_base_url".to_string(),
                serde_json::Value::String(base_url.to_string()),
            );
        }
    }

    let access_token = String::from_utf8(install.access_token_enc.clone())
        .unwrap_or_else(|_| "encrypted".to_string());
    extra.insert(
        "access_token".to_string(),
        serde_json::Value::String(access_token),
    );

    let metadata = install.metadata_json();
    if let Some(mxid) = metadata.get("bot_mxid").and_then(|v| v.as_str()) {
        extra.insert(
            "bot_mxid".to_string(),
            serde_json::Value::String(mxid.to_string()),
        );
    }
    if let Some(device_id) = metadata.get("device_id").and_then(|v| v.as_str()) {
        extra.insert(
            "device_id".to_string(),
            serde_json::Value::String(device_id.to_string()),
        );
    }

    let bot_handle = metadata.get("bot_mxid").and_then(|v| v.as_str()).unwrap_or("").to_string();

    ah_bot_manager::OrgInstall {
        id: install.id.to_string(),
        channel_type: install.channel_type.clone(),
        bot_handle,
        org_id: install.org_id.clone(),
        extra,
    }
}

// ---------------------------------------------------------------------------
// ScriptedMatrixDispatcher
// ---------------------------------------------------------------------------

/// Test scripted dispatcher: records every event it sees and emits a
/// canned reply via [`MatrixApiClient::send_message`] in the same room.
///
/// Used by `matrix_m1_dendrite_inbound_to_outbound` to validate the
/// sync → dispatch → API-client round-trip.
pub struct ScriptedMatrixDispatcher {
    /// Captured inbound events in arrival order.
    seen: std::sync::Mutex<Vec<(ChatOrgInstall, ParsedMatrixEvent)>>,
    /// Reply body to send for every event.
    reply_body: String,
}

impl ScriptedMatrixDispatcher {
    /// Build a scripted dispatcher that replies with `reply_body` for
    /// every inbound event.
    pub fn new(reply_body: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            seen: std::sync::Mutex::new(Vec::new()),
            reply_body: reply_body.into(),
        })
    }

    /// Snapshot of events recorded so far.
    pub fn seen(&self) -> Vec<(ChatOrgInstall, ParsedMatrixEvent)> {
        self.seen.lock().expect("scripted matrix dispatcher seen lock").clone()
    }
}

#[async_trait::async_trait]
impl MatrixInboundDispatcher for ScriptedMatrixDispatcher {
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ParsedMatrixEvent,
        client: Arc<dyn MatrixApiClient>,
    ) -> anyhow::Result<()> {
        let org = install_to_org(&install);
        // Record the inbound BEFORE replying so the test sees it even
        // if the outbound send fails.
        self.seen
            .lock()
            .expect("scripted matrix dispatcher seen lock")
            .push((install.clone(), event.clone()));

        client
            .send_message(&org, &event.room_id, &self.reply_body, None)
            .await
            .map_err(|e| anyhow::anyhow!("send_message: {e}"))?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// MatrixSyncWorker + Supervisor
// ---------------------------------------------------------------------------

/// `install_metadata` field name where the since-token is persisted.
pub const MATRIX_SINCE_TOKEN_FIELD: &str = "matrix_since_token";

/// Default per-call `/sync` long-poll timeout (Matrix server caps at
/// ~30s; the bot uses a shorter timeout so test shutdown is quick).
pub const DEFAULT_MATRIX_SYNC_TIMEOUT_MS: u32 = 5_000;

/// M3 — initial backoff between sync reconnect attempts (1s).  The
/// exponential schedule is `1s, 2s, 4s, 8s, 16s, 32s, 64s, 128s, 256s,
/// 300s, 300s, ...` capped at [`MATRIX_MAX_BACKOFF`].
const MATRIX_INITIAL_BACKOFF: Duration = Duration::from_secs(1);

/// M3 — cap on the exponential reconnect backoff (5 minutes).  Matches
/// the IRC supervisor's cap so the cross-network parity is consistent.
const MATRIX_MAX_BACKOFF: Duration = Duration::from_secs(300);

/// M3 — 3 consecutive sync failures mark the install "degraded".
const MATRIX_DEGRADED_FAILURE_THRESHOLD: u32 = 3;

/// M3 — 30 consecutive sync failures mark the install "unreachable".
const MATRIX_UNREACHABLE_FAILURE_THRESHOLD: u32 = 30;

/// M3 — `install_metadata.last_error` value written after 3 consecutive
/// /sync failures.  Matches the IRC supervisor's wording so operators
/// reading per-install dashboards see a uniform vocabulary across
/// networks.
pub const MATRIX_DEGRADED_LAST_ERROR: &str = "matrix degraded";

/// M3 — `install_metadata.last_error` value written after 30 consecutive
/// /sync failures.
pub const MATRIX_UNREACHABLE_LAST_ERROR: &str = "matrix unreachable";

/// M3 — default concurrent /sync long-poll cap across all workers.
/// Each active install consumes one permit while inside the per-call
/// /sync long-poll; releasing it on disconnect lets other installs
/// proceed.  Configurable via
/// [`crate::config::ServerConfig::matrix_max_concurrent_syncs`].
pub const DEFAULT_MATRIX_MAX_CONCURRENT_SYNCS: usize = 50;

/// `install_metadata.mode` value that selects the appservice transport.
/// When absent or `"client"`, the worker drives a /sync long-poll as
/// usual.  When `"appservice"`, the worker does NOT /sync — the
/// supervisor's dedicated transactions endpoint receives events from
/// the homeserver as the appservice user.  See [`MATRIX_APPSERVICE_MODE`].
pub const MATRIX_MODE_FIELD: &str = "mode";

/// `install_metadata.mode == "appservice"` selects the appservice
/// transport path.
pub const MATRIX_APPSERVICE_MODE: &str = "appservice";

/// `install_metadata.mode == "client"` (default) selects the long-poll
/// /sync path.
pub const MATRIX_CLIENT_MODE: &str = "client";

/// `install_metadata` field holding the appservice access token (the
/// per-tenant secret the homeserver sends with each appservice
/// transaction).  Distinct from `access_token_enc` so client-mode and
/// appservice-mode installs can coexist on the same row in the future.
pub const MATRIX_APPSERVICE_TOKEN_FIELD: &str = "appservice_token";

/// `install_metadata` field holding the appservice namespace user
/// prefix (e.g. `@_ah_` for matching `@_ah_alice:matrix.org`).
pub const MATRIX_APPSERVICE_NAMESPACE_FIELD: &str = "namespace_user_prefix";

/// One spawned per-install Matrix sync worker handle.  Drop the
/// supervisor to abort every worker.
pub struct MatrixSyncWorkerHandle {
    /// `chat_org_installs.id` of the install this worker drives.
    pub install_id: i64,
    /// Cancellation token; signal it to stop the worker.
    pub cancel: tokio_util::sync::CancellationToken,
    /// Join handle for the spawned task.
    pub handle: tokio::task::JoinHandle<()>,
    /// M3 — total number of consecutive /sync failures since the last
    /// successful long-poll.  Atomically updated by the worker loop;
    /// tests poll it to assert backoff progress without round-tripping
    /// through the install store.
    pub consecutive_failures: Arc<AtomicU32>,
}

/// Multi-install Matrix sync supervisor.  M3 generalizes M1's
/// single-install scaffolding into a fleet supervisor:
///
/// - [`Self::start_all`] enumerates every active Matrix install at
///   boot and spawns one [`run_sync_worker`] per row.
/// - Each worker runs its own exponential-backoff reconnect loop with
///   3 → degraded / 30 → unreachable thresholds writing
///   `install_metadata.last_error`.
/// - A global semaphore caps concurrent /sync long-polls (default
///   [`DEFAULT_MATRIX_MAX_CONCURRENT_SYNCS`]); appservice-mode workers
///   skip the long-poll entirely and therefore don't consume permits.
pub struct MatrixSyncSupervisor {
    /// One worker per install_id.
    workers: tokio::sync::Mutex<HashMap<i64, MatrixSyncWorkerHandle>>,
    /// Resolver used to pick the API client per install.
    resolver: Arc<dyn MatrixApiClientResolver>,
    /// Dispatcher shared across all workers.
    dispatcher: Arc<dyn MatrixInboundDispatcher>,
    /// Installs store used to persist the since-token in
    /// `install_metadata.matrix_since_token`.
    install_store: Arc<ChatOrgInstallStore>,
    /// Per-call /sync long-poll timeout in ms.
    sync_timeout_ms: u32,
    /// M3 — concurrent /sync cap.  Each long-poll attempt acquires a
    /// permit while in flight; releasing it on disconnect lets a
    /// different install's worker grab the slot.
    semaphore: Arc<tokio::sync::Semaphore>,
}

impl MatrixSyncSupervisor {
    /// Construct a supervisor.  The caller spawns workers via
    /// [`Self::start_all`] (or [`Self::spawn_for_install`] for a single
    /// install).
    pub fn new(
        resolver: Arc<dyn MatrixApiClientResolver>,
        dispatcher: Arc<dyn MatrixInboundDispatcher>,
        install_store: Arc<ChatOrgInstallStore>,
    ) -> Arc<Self> {
        Self::with_timeout(
            resolver,
            dispatcher,
            install_store,
            DEFAULT_MATRIX_SYNC_TIMEOUT_MS,
        )
    }

    /// Construct a supervisor with a custom per-call /sync timeout.
    pub fn with_timeout(
        resolver: Arc<dyn MatrixApiClientResolver>,
        dispatcher: Arc<dyn MatrixInboundDispatcher>,
        install_store: Arc<ChatOrgInstallStore>,
        sync_timeout_ms: u32,
    ) -> Arc<Self> {
        Self::with_caps(
            resolver,
            dispatcher,
            install_store,
            sync_timeout_ms,
            DEFAULT_MATRIX_MAX_CONCURRENT_SYNCS,
        )
    }

    /// M3 — construct a supervisor with explicit per-call /sync timeout
    /// AND concurrent-sync cap.  `max_concurrent_syncs.max(1)` permits
    /// are issued via a shared semaphore each worker acquires for the
    /// duration of one /sync long-poll.
    pub fn with_caps(
        resolver: Arc<dyn MatrixApiClientResolver>,
        dispatcher: Arc<dyn MatrixInboundDispatcher>,
        install_store: Arc<ChatOrgInstallStore>,
        sync_timeout_ms: u32,
        max_concurrent_syncs: usize,
    ) -> Arc<Self> {
        let max = max_concurrent_syncs.max(1);
        Arc::new(Self {
            workers: tokio::sync::Mutex::new(HashMap::new()),
            resolver,
            dispatcher,
            install_store,
            sync_timeout_ms,
            semaphore: Arc::new(tokio::sync::Semaphore::new(max)),
        })
    }

    /// Spawn workers for every active Matrix install.
    pub async fn start_all(self: &Arc<Self>) -> anyhow::Result<()> {
        let installs = self
            .install_store
            .list_active_by_channel_type(MATRIX_CHANNEL_TYPE)
            .await
            .map_err(|e| anyhow::anyhow!("list matrix installs: {e}"))?;
        for install in installs {
            self.spawn_for_install(install).await;
        }
        Ok(())
    }

    /// Spawn one worker for a specific install.  Idempotent: a
    /// pre-existing worker for the same install id is left in place.
    /// The spawned task is one of two shapes:
    ///
    /// - `install_metadata.mode == "appservice"` → the worker is a
    ///   noop placeholder that waits on `cancel` only; events are
    ///   delivered out-of-band via the appservice transactions
    ///   endpoint registered on the REST router.  M3 ships this
    ///   scaffolding; M4 will fold the transactions endpoint into the
    ///   per-worker dispatch loop.
    /// - Otherwise (default `"client"` mode) → the worker runs the
    ///   full M1+M3 /sync long-poll loop with reconnect, backoff,
    ///   semaphore-gated long-polls, and persisted since-token
    ///   recovery.
    pub async fn spawn_for_install(self: &Arc<Self>, install: ChatOrgInstall) {
        let mut guard = self.workers.lock().await;
        if guard.contains_key(&install.id) {
            return;
        }
        let cancel = tokio_util::sync::CancellationToken::new();
        let cancel_clone = cancel.clone();
        let install_id = install.id;
        let resolver = self.resolver.clone();
        let dispatcher = self.dispatcher.clone();
        let install_store = self.install_store.clone();
        let sync_timeout_ms = self.sync_timeout_ms;
        let semaphore = self.semaphore.clone();
        let consecutive_failures = Arc::new(AtomicU32::new(0));
        let counter = consecutive_failures.clone();
        let mode = install_mode(&install);
        let handle = if mode == MATRIX_APPSERVICE_MODE {
            // Appservice mode: the worker doesn't /sync.  It parks on
            // the cancel token; events arrive via the appservice
            // transactions endpoint (see `appservice_transaction`).
            tokio::spawn(async move {
                cancel_clone.cancelled().await;
            })
        } else {
            tokio::spawn(async move {
                run_sync_worker(
                    install,
                    resolver,
                    dispatcher,
                    install_store,
                    sync_timeout_ms,
                    semaphore,
                    counter,
                    cancel_clone,
                )
                .await;
            })
        };
        guard.insert(
            install_id,
            MatrixSyncWorkerHandle {
                install_id,
                cancel,
                handle,
                consecutive_failures,
            },
        );
    }

    /// M3 — snapshot of one worker's `consecutive_failures` counter.
    /// Tests poll this to assert backoff progress without round-trip
    /// through the install store.  Returns `None` for unknown
    /// install_ids (including appservice-mode workers which never
    /// increment the counter).
    pub async fn consecutive_failures(&self, install_id: i64) -> Option<u32> {
        let guard = self.workers.lock().await;
        guard.get(&install_id).map(|w| w.consecutive_failures.load(Ordering::Relaxed))
    }

    /// Stop a single install's worker (used by the revoke handler and
    /// by tests that simulate a restart).
    pub async fn stop_install(&self, install_id: i64) {
        let mut guard = self.workers.lock().await;
        if let Some(worker) = guard.remove(&install_id) {
            worker.cancel.cancel();
            let _ = tokio::time::timeout(Duration::from_secs(2), worker.handle).await;
        }
    }

    /// Number of running workers.
    pub async fn worker_count(&self) -> usize {
        self.workers.lock().await.len()
    }

    /// Shut down every worker (best-effort).  Returns once all signal
    /// futures complete or the 5s deadline elapses.
    pub async fn shutdown(&self) {
        let mut guard = self.workers.lock().await;
        let workers: Vec<MatrixSyncWorkerHandle> = guard.drain().map(|(_, w)| w).collect();
        drop(guard);
        for w in &workers {
            w.cancel.cancel();
        }
        let _ = tokio::time::timeout(Duration::from_secs(5), async move {
            for w in workers {
                let _ = w.handle.await;
            }
        })
        .await;
    }
}

/// Per-install `/sync` long-poll worker.
///
/// Lifecycle per iteration:
///   1. Acquire a permit on the supervisor's concurrent-/sync
///      semaphore.  Released before the backoff sleep so other workers
///      can proceed during the wait.
///   2. Long-poll `/sync` (with the persisted since-token; `None` on
///      first iteration when no token has been persisted).
///   3. Iterate `rooms.invite.*` and auto-join each.
///   4. Iterate `rooms.join.<room>.timeline.events[]`; for each
///      `m.room.message` event whose addressing fires the mention
///      detector (or the room is a 1:1 / private chat — always
///      addressed), dispatch via the configured
///      [`MatrixInboundDispatcher`].
///   5. Persist `next_batch` into `install_metadata.matrix_since_token`.
///   6. On transport error, exponential backoff reconnect with
///      ±jitter; after 3 consecutive failures write `last_error =
///      "matrix degraded"`; after 30, `"matrix unreachable"`.  A
///      successful /sync resets the failure counter and clears
///      `last_error`.
#[allow(clippy::too_many_arguments)]
async fn run_sync_worker(
    install: ChatOrgInstall,
    resolver: Arc<dyn MatrixApiClientResolver>,
    dispatcher: Arc<dyn MatrixInboundDispatcher>,
    install_store: Arc<ChatOrgInstallStore>,
    sync_timeout_ms: u32,
    semaphore: Arc<tokio::sync::Semaphore>,
    consecutive_failures: Arc<AtomicU32>,
    cancel: tokio_util::sync::CancellationToken,
) {
    let client = resolver.resolve(&install);
    let mut install = install;
    let mut backoff = MATRIX_INITIAL_BACKOFF;

    // Restart-recovery: read the persisted since-token.
    let mut since: Option<String> = read_since_token(&install);

    // M2: cache per-room is_dm derived from the FIRST sync that
    // contains the room's summary.  Incremental /sync responses omit
    // the summary when the membership hasn't changed, so we hold onto
    // the most recent observation.  Rooms are evicted on leave.
    let mut dm_cache: HashMap<String, bool> = HashMap::new();

    // M3 — re-read the install row at the top of every iteration so
    // a config rotation (operator updated `bot_mxid` / `device_id` /
    // appservice fields via the WebUI) lands without a worker restart.
    // The DB read is cheap relative to the long-poll itself.
    loop {
        if cancel.is_cancelled() {
            break;
        }

        // M3 — re-read the install row so operator-driven config
        // updates land without a worker restart.  Best-effort: a
        // transient DB error falls back to the cached copy.
        //
        // Endpoint-change detection: if the row's
        // `platform_base_url` or `access_token_enc` has changed since
        // the last iteration, the in-memory since-token from the
        // PRIOR homeserver is stale (since-tokens are per-server) —
        // discard it so the worker re-runs an initial /sync against
        // the new homeserver.  This is what makes the reconnect path
        // work after an operator rewrites the install's endpoint.
        match install_store.get_by_id(install.id).await {
            Ok(Some(row)) => {
                if row.revoked_at.is_some() {
                    tracing::info!(
                        install_id = install.id,
                        "matrix sync: install revoked; exiting worker"
                    );
                    break;
                }
                let endpoint_changed = row.platform_base_url != install.platform_base_url
                    || row.access_token_enc != install.access_token_enc;
                install = row;
                if endpoint_changed {
                    tracing::info!(
                        install_id = install.id,
                        "matrix sync: endpoint changed; discarding since-token and metadata-token"
                    );
                    // The persisted since-token belongs to the OLD
                    // homeserver and is meaningless against the new
                    // one; discard both the in-memory copy AND the
                    // persisted copy so the next /sync starts fresh.
                    since = None;
                    if let Err(e) = clear_since_token(&install_store, &mut install).await {
                        tracing::debug!(
                            install_id = install.id,
                            error = %e,
                            "matrix sync: clearing persisted since-token failed"
                        );
                    }
                } else {
                    since = read_since_token(&install).or(since);
                }
            }
            Ok(None) => {
                tracing::info!(
                    install_id = install.id,
                    "matrix sync: install row gone; exiting worker"
                );
                break;
            }
            Err(err) => {
                tracing::debug!(
                    install_id = install.id,
                    error = %err,
                    "matrix sync: install re-read failed; using cached copy"
                );
            }
        }

        // M3 — acquire a permit on the concurrent-/sync semaphore.
        // Held for the duration of one /sync long-poll; releasing it
        // on completion (success OR error) lets other workers proceed
        // during the backoff sleep.
        let permit = tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            p = semaphore.clone().acquire_owned() => match p {
                Ok(p) => p,
                Err(_) => break,
            }
        };

        let org = install_to_org(&install);
        let sync = tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            r = client.sync(&org, since.as_deref(), sync_timeout_ms) => r,
        };
        drop(permit);

        match sync {
            Ok(resp) => {
                // M3 — successful /sync resets the failure counter +
                // clears `install_metadata.last_error` so the
                // supervisor's degraded/unreachable thresholds only
                // fire on EXTENDED outages.  We ALSO refresh the
                // in-memory `install.install_metadata` mirror after
                // the clear so the upcoming `persist_since_token`
                // doesn't write back a stale snapshot that restores
                // the cleared error.
                let prev = consecutive_failures.swap(0, Ordering::Relaxed);
                if prev > 0 {
                    if let Err(e) = install_store.update_last_error(install.id, None).await {
                        tracing::debug!(
                            install_id = install.id,
                            error = %e,
                            "matrix sync: clear last_error failed"
                        );
                    } else {
                        let mut metadata = install.metadata_json();
                        if let serde_json::Value::Object(ref mut map) = metadata {
                            map.remove("last_error");
                        }
                        install.install_metadata = Some(metadata.to_string());
                    }
                }
                backoff = MATRIX_INITIAL_BACKOFF;
                let bot_mxid = install
                    .metadata_json()
                    .get("bot_mxid")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();

                // M2: refresh the per-room DM cache from any room
                // summary present in this batch.  Matrix only re-sends
                // the summary when the membership changes — so we keep
                // the prior observation when it's absent.
                if let Some(join) = resp.rooms.get("join").and_then(|v| v.as_object()) {
                    for (rid, room) in join {
                        if let Some(is_dm) = dm_observed(room, &bot_mxid) {
                            dm_cache.insert(rid.clone(), is_dm);
                        }
                    }
                }
                // Evict rooms the bot has left.
                if let Some(leave) = resp.rooms.get("leave").and_then(|v| v.as_object()) {
                    for rid in leave.keys() {
                        dm_cache.remove(rid);
                    }
                }
                let (events, invites) = parse_sync_response(&resp);

                // 1. Auto-join any pending invitations.
                for inv in invites {
                    if let Err(e) = client.join_room(&org, &inv.room_id).await {
                        tracing::warn!(
                            install_id = install.id,
                            room_id = %inv.room_id,
                            error = %e,
                            "matrix sync: auto-join failed"
                        );
                    } else {
                        tracing::info!(
                            install_id = install.id,
                            room_id = %inv.room_id,
                            inviter = %inv.inviter,
                            "matrix sync: auto-joined invited room"
                        );
                    }
                }

                // 2. Dispatch mention-bearing messages.
                for mut ev in events {
                    // Self-echo guard: ignore messages the bot itself
                    // sent (the /sync response carries the bot's own
                    // messages too).
                    if !bot_mxid.is_empty() && ev.sender == bot_mxid {
                        continue;
                    }
                    // M2: overlay the cached per-room is_dm so events
                    // arriving in incremental batches (where the
                    // summary is absent) still classify correctly.
                    if let Some(cached) = dm_cache.get(&ev.room_id).copied() {
                        ev.is_dm = cached;
                    }
                    // M2: DM rooms (joined_member_count <= 2) are
                    // implicitly addressed; we always dispatch their
                    // events so the production dispatcher can handle
                    // `/bind <token>` flows.  Multi-user rooms require
                    // a mention (M1 behaviour preserved).
                    let mention = detect_mention(&ev, &bot_mxid);
                    if !ev.is_dm && mention.is_none() {
                        continue;
                    }
                    if let Err(e) = dispatcher.dispatch(install.clone(), ev, client.clone()).await {
                        tracing::warn!(
                            install_id = install.id,
                            error = %e,
                            "matrix sync: dispatcher returned error"
                        );
                    }
                }

                // 3. Persist the new since-token.
                if !resp.next_batch.is_empty() {
                    since = Some(resp.next_batch.clone());
                    if let Err(e) =
                        persist_since_token(&install_store, &mut install, &resp.next_batch).await
                    {
                        tracing::debug!(
                            install_id = install.id,
                            error = %e,
                            "matrix sync: persist since-token failed"
                        );
                    }
                }
            }
            Err(err) => {
                // M3 — increment the per-worker consecutive-failures
                // counter + write `install_metadata.last_error` at the
                // degraded (>=3) and unreachable (>=30) thresholds.
                let n = consecutive_failures.fetch_add(1, Ordering::Relaxed) + 1;
                tracing::warn!(
                    install_id = install.id,
                    error = %err,
                    consecutive_failures = n,
                    "matrix sync: /sync failed; backing off"
                );
                let status = if n >= MATRIX_UNREACHABLE_FAILURE_THRESHOLD {
                    Some(MATRIX_UNREACHABLE_LAST_ERROR)
                } else if n >= MATRIX_DEGRADED_FAILURE_THRESHOLD {
                    Some(MATRIX_DEGRADED_LAST_ERROR)
                } else {
                    None
                };
                if let Some(s) = status {
                    if let Err(e) =
                        install_store.update_last_error(install.id, Some(s.to_string())).await
                    {
                        tracing::debug!(
                            install_id = install.id,
                            error = %e,
                            "matrix sync: set last_error failed"
                        );
                    }
                }
                if matches!(err, MatrixError::Invalid(_)) {
                    // Configuration error (missing access_token or
                    // base URL) — don't busy-loop.  Stop the worker.
                    tracing::error!(
                        install_id = install.id,
                        "matrix sync: invalid install config; stopping worker"
                    );
                    break;
                }
                // M3 — exponential backoff 1s → 5min, with ±30s jitter.
                let wait = backoff + jitter(backoff);
                if sleep_with_cancel(wait, &cancel).await {
                    break;
                }
                backoff = (backoff * 2).min(MATRIX_MAX_BACKOFF);
            }
        }
    }
}

/// M3 — random jitter ±min(backoff, 30s) applied on top of the
/// configured backoff.  Centralized so the IRC supervisor's helper and
/// this one stay in sync.  When the backoff itself is small (initial
/// 1s), jitter scales with it to avoid hammering the homeserver in a
/// thundering-herd pattern across multiple workers.
fn jitter(backoff: Duration) -> Duration {
    use std::time::{SystemTime, UNIX_EPOCH};
    let max = backoff.as_millis().min(30_000) as u64;
    if max == 0 {
        return Duration::from_millis(0);
    }
    let raw = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    let signed_delta = (raw % (2 * max + 1)) as i64 - max as i64;
    if signed_delta < 0 {
        Duration::from_millis(0)
    } else {
        Duration::from_millis(signed_delta as u64)
    }
}

/// Read `install_metadata.mode` defaulting to [`MATRIX_CLIENT_MODE`].
fn install_mode(install: &ChatOrgInstall) -> String {
    install
        .metadata_json()
        .get(MATRIX_MODE_FIELD)
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| MATRIX_CLIENT_MODE.to_string())
}

/// M2: probe `room_obj` for a DM-indicating signal.
///
/// Four signals (in priority order):
///
/// 1. `summary.m.joined_member_count <= 2` (canonical; sent on join
///    + on membership changes).
/// 2. `summary.m.heroes.len() <= 1` (fallback when joined_member_count
///    isn't populated by the server).
/// 3. The state block carries joined member state; count it directly.
/// 4. The timeline carries an `m.room.member` join event for a non-bot
///    user — switches the cached is_dm to `false`. This catches the
///    case where the bot joins a room first (sees 2 members in the
///    summary), and a third user joins later (their membership event
///    arrives in the timeline of an incremental sync that lacks the
///    summary). A join event for the bot itself is not enough evidence
///    to demote a two-member DM.
///
/// Returns `Some(true|false)` when any signal fires, else `None` so
/// the caller falls back to the prior cached observation.
fn dm_observed(room_obj: &serde_json::Value, bot_mxid: &str) -> Option<bool> {
    if let Some(n) = room_obj
        .get("summary")
        .and_then(|s| s.get("m.joined_member_count"))
        .and_then(|v| v.as_u64())
    {
        return Some(n <= 2);
    }
    if let Some(heroes) = room_obj
        .get("summary")
        .and_then(|s| s.get("m.heroes"))
        .and_then(|v| v.as_array())
    {
        return Some(heroes.len() <= 1);
    }

    if let Some(events) = room_obj.pointer("/state/events").and_then(|v| v.as_array()) {
        let mut joined = 0u32;
        let mut saw_member_event = false;
        for ev in events {
            if ev.get("type").and_then(|v| v.as_str()) != Some("m.room.member") {
                continue;
            }
            saw_member_event = true;
            let mem = ev
                .get("content")
                .and_then(|c| c.get("membership"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if mem == "join" {
                joined += 1;
            }
        }
        if saw_member_event {
            return Some(joined <= 2);
        }
    }

    if let Some(events) = room_obj.pointer("/timeline/events").and_then(|v| v.as_array()) {
        for ev in events {
            let ty = ev.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if ty != "m.room.member" {
                continue;
            }
            let mem = ev
                .get("content")
                .and_then(|c| c.get("membership"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if mem != "join" {
                continue;
            }
            let state_key = ev.get("state_key").and_then(|v| v.as_str()).unwrap_or("");
            if !bot_mxid.is_empty() && state_key == bot_mxid {
                continue;
            }
            return Some(false);
        }
    }
    None
}

fn read_since_token(install: &ChatOrgInstall) -> Option<String> {
    let metadata = install.metadata_json();
    metadata
        .get(MATRIX_SINCE_TOKEN_FIELD)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(String::from)
}

/// Persist the since-token into `install_metadata` so a restart can
/// resume the long-poll.  Performs a read-modify-write on the JSON
/// object so other metadata keys (`bot_mxid`, `device_id`, ...)
/// survive untouched.
/// M3 — remove the persisted since-token from `install_metadata`.
/// Used by the worker's endpoint-change detection path: the
/// previously-persisted since-token belongs to the OLD homeserver and
/// would 400 against the new one, so we drop it before the next /sync.
async fn clear_since_token(
    store: &ChatOrgInstallStore,
    install: &mut ChatOrgInstall,
) -> Result<(), String> {
    let mut metadata = install.metadata_json();
    if let serde_json::Value::Object(ref mut map) = metadata {
        map.remove(MATRIX_SINCE_TOKEN_FIELD);
    }
    store
        .update_install_metadata(install.id, &metadata)
        .await
        .map_err(|e| e.to_string())?;
    install.install_metadata = Some(metadata.to_string());
    Ok(())
}

async fn persist_since_token(
    store: &ChatOrgInstallStore,
    install: &mut ChatOrgInstall,
    since_token: &str,
) -> Result<(), String> {
    let mut metadata = install.metadata_json();
    if !metadata.is_object() {
        metadata = serde_json::json!({});
    }
    if let serde_json::Value::Object(map) = &mut metadata {
        map.insert(
            MATRIX_SINCE_TOKEN_FIELD.to_string(),
            serde_json::Value::String(since_token.to_string()),
        );
    }
    store
        .update_install_metadata(install.id, &metadata)
        .await
        .map_err(|e| e.to_string())?;
    install.install_metadata = Some(metadata.to_string());
    Ok(())
}

/// Sleep `dur` honoring the cancel token.  Returns `true` when the
/// worker should exit because cancel fired.
async fn sleep_with_cancel(dur: Duration, cancel: &tokio_util::sync::CancellationToken) -> bool {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => true,
        _ = tokio::time::sleep(dur) => false,
    }
}

// ---------------------------------------------------------------------------
// Production dispatcher (M2)
// ---------------------------------------------------------------------------

/// Hint reply DM'd to an unbound Matrix user who DMs the bot without
/// first running `/bind <token>`.
pub const MATRIX_BIND_HINT: &str = "This Matrix account is not yet bound to an AH user. Mint a `/bind` token in the AH WebUI (Settings -> Chat networks -> Matrix) and reply: /bind <token>";

/// Confirmation text DM'd back after a successful `/bind`.
pub const MATRIX_BIND_SUCCESS_PREFIX: &str = "Bound. (Your binding key is";

/// Reply text posted in-room after a successful Flow-A `/connect`.
pub const MATRIX_CONNECT_SUCCESS_PREFIX: &str = "Room bound to workspace";

/// Picker-state channel-type label used to namespace Matrix's bare
/// `/connect` Flow B pickers within the shared [`PickerState`].
pub const MATRIX_PICKER_LABEL: &str = "matrix-picker";

/// Production [`MatrixInboundDispatcher`] (M2): implements the `/bind`
/// (DM), `/connect <token>` (Flow A, multi-user room), and bare
/// `/connect` picker (Flow B, multi-user room → DM picker → DM
/// `/connect <N>`) flows.
///
/// The dispatcher delegates ordinary inbound (bound sender + mention,
/// or DM-and-bound) to `inner` so the agent-handler invocation path
/// can be swapped per-deployment.
pub struct ProductionMatrixDispatcher {
    chat_bindings: Arc<ChatBindingStore>,
    chat_room_bindings: Arc<ChatRoomBindingStore>,
    start_token_signer: Arc<StartTokenSigner>,
    start_token_seen: Arc<dyn JtiSeenSet>,
    workspace_list: Option<Arc<dyn WorkspaceListLookup>>,
    picker_state: PickerState,
    inner: Arc<dyn MatrixInboundDispatcher>,
}

impl ProductionMatrixDispatcher {
    /// Construct a production dispatcher.  `inner` runs the
    /// bound-sender path (typically a scripted handler in tests; a
    /// real agent dispatcher in production).
    pub fn new(
        chat_bindings: Arc<ChatBindingStore>,
        chat_room_bindings: Arc<ChatRoomBindingStore>,
        start_token_signer: Arc<StartTokenSigner>,
        start_token_seen: Arc<dyn JtiSeenSet>,
        picker_state: PickerState,
        inner: Arc<dyn MatrixInboundDispatcher>,
    ) -> Self {
        Self {
            chat_bindings,
            chat_room_bindings,
            start_token_signer,
            start_token_seen,
            workspace_list: None,
            picker_state,
            inner,
        }
    }

    /// Install a [`WorkspaceListLookup`] consulted on the bare
    /// `/connect` (Flow B) path.  `None` falls back to
    /// [`EmptyWorkspaceList`] which renders a polite "no workspaces"
    /// DM.
    pub fn with_workspace_list(mut self, list: Arc<dyn WorkspaceListLookup>) -> Self {
        self.workspace_list = Some(list);
        self
    }

    /// Wrap the constructed dispatcher in an Arc for installation into
    /// `AppState::matrix_dispatcher`.
    pub fn into_arc(self) -> Arc<Self> {
        Arc::new(self)
    }

    /// Strip a leading bot mxid from the body so the command parsers
    /// see a clean prefix.  Tolerates `<mxid>: foo`, `<mxid>, foo`,
    /// and `<mxid> foo`.  When the body doesn't start with the
    /// mention, returns the body trimmed of leading whitespace.
    fn strip_bot_mention<'a>(body: &'a str, bot_mxid: &str) -> &'a str {
        if bot_mxid.is_empty() {
            return body.trim_start();
        }
        let trimmed = body.trim_start();
        let Some(rest) = trimmed.strip_prefix(bot_mxid) else {
            return trimmed;
        };
        let stripped = match rest.chars().next() {
            None => "",
            Some(':') | Some(',') => &rest[1..],
            Some(c) if c.is_whitespace() => rest,
            _ => return trimmed,
        };
        stripped.trim_start()
    }

    /// Try to parse `/bind <token>` from the body.  Tolerates leading
    /// whitespace.
    fn parse_bind_command(text: &str) -> Option<&str> {
        let trimmed = text.trim();
        let rest = trimmed.strip_prefix("/bind")?;
        let after = rest.strip_prefix(|c: char| c.is_whitespace())?;
        let token = after.trim();
        if token.is_empty() { None } else { Some(token) }
    }

    /// Try to parse `/connect <token>` (or bare `/connect`) from a body
    /// that has ALREADY had the bot mention stripped.  Returns:
    /// - `Some(token)` when a non-empty token follows
    /// - `Some("")` when the command is bare (`/connect` with no arg)
    /// - `None` when the body is not a `/connect` command at all
    fn parse_connect_command(text: &str) -> Option<String> {
        let trimmed = text.trim();
        let rest = trimmed.strip_prefix("/connect")?;
        match rest.chars().next() {
            None => Some(String::new()),
            Some(c) if c.is_whitespace() => Some(rest.trim().to_string()),
            _ => None,
        }
    }

    /// Parse `/connect <N>` from a DM body — returns the picker number
    /// on match.  Used by the Flow B follow-up path.
    fn parse_dm_pick_number(text: &str) -> Option<usize> {
        let trimmed = text.trim();
        let rest = trimmed.strip_prefix("/connect")?;
        let after = rest.strip_prefix(|c: char| c.is_whitespace())?;
        after.trim().parse().ok()
    }

    async fn send_message(
        client: &Arc<dyn MatrixApiClient>,
        install: &ChatOrgInstall,
        room_id: &str,
        body: &str,
    ) -> anyhow::Result<()> {
        let org = install_to_org(install);
        client
            .send_message(&org, room_id, body, None)
            .await
            .map_err(|e| anyhow::anyhow!("send_message: {e}"))?;
        Ok(())
    }

    /// Find (or create) a DM room with `user_mxid`.  We always create
    /// a fresh DM via `/createRoom` — Matrix lets each user-pair have
    /// multiple rooms and the production dispatcher relies on the
    /// invitation being explicit so the user opts in.
    async fn open_dm_room(
        _client: &Arc<dyn MatrixApiClient>,
        install: &ChatOrgInstall,
        user_mxid: &str,
    ) -> anyhow::Result<String> {
        // The Matrix Client-Server API exposes `/createRoom` with a
        // `is_direct=true` + `invite=[user]` to provision a DM room.
        // Our `MatrixApiClient` trait doesn't carry a generic
        // `createRoom` yet, so we use the lower-level surface via the
        // direct HTTP call below.  Use `join_room` to enter the room
        // afterwards — no-op for the creator.
        let org = install_to_org(install);
        let base_url = org
            .extra
            .get("platform_base_url")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("install missing platform_base_url"))?
            .trim_end_matches('/')
            .to_string();
        let token = org
            .extra
            .get("access_token")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("install missing access_token"))?
            .to_string();
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| anyhow::anyhow!("build http client: {e}"))?;
        let body = serde_json::json!({
            "preset": "trusted_private_chat",
            "is_direct": true,
            "invite": [user_mxid],
        });
        let resp = http
            .post(format!("{base_url}/_matrix/client/v3/createRoom"))
            .bearer_auth(&token)
            .json(&body)
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("createRoom request: {e}"))?;
        let status = resp.status();
        let value: serde_json::Value =
            resp.json().await.map_err(|e| anyhow::anyhow!("createRoom json: {e}"))?;
        if !status.is_success() {
            return Err(anyhow::anyhow!("createRoom failed ({status}): {value}"));
        }
        let room_id = value
            .get("room_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("createRoom missing room_id: {value}"))?
            .to_string();
        Ok(room_id)
    }

    async fn handle_user_bind(
        &self,
        install: ChatOrgInstall,
        event: ParsedMatrixEvent,
        client: Arc<dyn MatrixApiClient>,
        token: &str,
    ) -> anyhow::Result<()> {
        match self.start_token_signer.consume(
            token,
            CHAT_USER_BIND_SCOPE,
            self.start_token_seen.as_ref(),
        ) {
            Ok(claims) => {
                // The full mxid IS the platform_user_id.  This is what
                // makes cross-homeserver users first-class: alice on
                // matrix.org and alice on other.example.com are
                // different keys (`@alice:matrix.org` vs.
                // `@alice:other.example.com`).
                let key = event.sender.clone();
                self.chat_bindings
                    .upsert(
                        MATRIX_CHANNEL_TYPE,
                        &key,
                        &event.sender,
                        &claims.org_id,
                        &claims.ah_user_id,
                    )
                    .await
                    .map_err(|e| anyhow::anyhow!("chat_bindings.upsert: {e}"))?;
                let msg = format!("{MATRIX_BIND_SUCCESS_PREFIX} `{key}`.)");
                Self::send_message(&client, &install, &event.room_id, &msg).await?;
                Ok(())
            }
            Err(StartTokenError::Replayed) => {
                tracing::warn!(
                    install_id = install.id,
                    sender = %event.sender,
                    "matrix_inbound: /bind token replayed — dropping silently"
                );
                Ok(())
            }
            Err(err) => {
                tracing::warn!(
                    install_id = install.id,
                    sender = %event.sender,
                    error = %err,
                    "matrix_inbound: /bind token invalid"
                );
                Self::send_message(
                    &client,
                    &install,
                    &event.room_id,
                    "Your bind token was invalid or expired. Mint a fresh token in the AH WebUI.",
                )
                .await?;
                Ok(())
            }
        }
    }

    async fn handle_room_connect_token(
        &self,
        install: ChatOrgInstall,
        event: ParsedMatrixEvent,
        client: Arc<dyn MatrixApiClient>,
        token: &str,
    ) -> anyhow::Result<()> {
        let claims = match self.start_token_signer.consume(
            token,
            CHAT_PROJECT_BIND_SCOPE,
            self.start_token_seen.as_ref(),
        ) {
            Ok(c) => c,
            Err(StartTokenError::Replayed) => {
                Self::send_message(
                    &client,
                    &install,
                    &event.room_id,
                    "This /connect token has already been used. Mint a fresh one in the AH WebUI.",
                )
                .await?;
                return Ok(());
            }
            Err(err) => {
                tracing::warn!(
                    install_id = install.id,
                    error = %err,
                    "matrix_inbound: /connect token invalid"
                );
                Self::send_message(
                    &client,
                    &install,
                    &event.room_id,
                    "This /connect token is invalid or expired. Mint a fresh one in the AH WebUI.",
                )
                .await?;
                return Ok(());
            }
        };
        let Some(workspace_id) = claims.workspace_id.clone() else {
            tracing::warn!(
                install_id = install.id,
                "matrix_inbound: /connect token missing workspace_id claim"
            );
            return Ok(());
        };

        // The room_id IS the platform_chat_id; no composition required
        // (Matrix room ids are globally unique across the federation).
        self.chat_room_bindings
            .upsert(
                MATRIX_CHANNEL_TYPE,
                &event.room_id,
                &claims.org_id,
                &workspace_id,
                &claims.ah_user_id,
            )
            .await
            .map_err(|e| anyhow::anyhow!("chat_room_bindings.upsert: {e}"))?;

        let reply = format!("{MATRIX_CONNECT_SUCCESS_PREFIX} `{workspace_id}`.");
        Self::send_message(&client, &install, &event.room_id, &reply).await?;
        Ok(())
    }

    async fn handle_bare_connect(
        &self,
        install: ChatOrgInstall,
        event: ParsedMatrixEvent,
        client: Arc<dyn MatrixApiClient>,
    ) -> anyhow::Result<()> {
        let key = event.sender.clone();
        let binding = self
            .chat_bindings
            .get_active(MATRIX_CHANNEL_TYPE, &key)
            .await
            .map_err(|e| anyhow::anyhow!("chat_bindings.get_active: {e}"))?
            .filter(|b| b.is_active());
        let Some(binding) = binding else {
            // Unbound user — drop silently in-room (sender allowlist).
            tracing::info!(
                install_id = install.id,
                sender = %event.sender,
                "matrix_inbound: bare /connect from unbound sender; dropping"
            );
            return Ok(());
        };

        let lookup: Arc<dyn WorkspaceListLookup> = self
            .workspace_list
            .clone()
            .unwrap_or_else(|| Arc::new(EmptyWorkspaceList) as Arc<dyn WorkspaceListLookup>);
        let choices = lookup
            .list_workspaces(&binding.ah_user_id, MATRIX_CHANNEL_TYPE, &key)
            .await
            .map_err(|e| anyhow::anyhow!("workspace_list.list_workspaces: {e}"))?;

        // Open (or reuse) a DM room with the requesting user.  We open
        // a fresh DM each call — Matrix lets each user-DM pair have
        // multiple rooms, and the test doesn't depend on reuse.
        let dm_room_id = Self::open_dm_room(&client, &install, &event.sender).await?;

        if choices.is_empty() {
            Self::send_message(
                &client,
                &install,
                &dm_room_id,
                "No workspaces available to bind this room to. Ask a workspace admin to mint a project-bind token in the AH WebUI.",
            )
            .await?;
            return Ok(());
        }

        // Stash the picker keyed by (label, room_id, mxid).  The
        // platform_chat_id we record IS the room the user invoked the
        // bare /connect in — when the user follows up with `/connect
        // <N>` in the DM we recover it.
        self.picker_state.insert(
            MATRIX_PICKER_LABEL,
            &event.room_id,
            &key,
            &binding.ah_user_id,
            &binding.org_id,
            choices.clone(),
        );

        let mut text = String::from("Pick a workspace to bind this room to:\n");
        for (i, ch) in choices.iter().enumerate() {
            text.push_str(&format!("{}. {}\n", i + 1, ch.display_name));
        }
        text.push_str("DM me back with: /connect <N>");
        Self::send_message(&client, &install, &dm_room_id, &text).await?;
        Ok(())
    }

    async fn handle_dm_pick(
        &self,
        install: ChatOrgInstall,
        event: ParsedMatrixEvent,
        client: Arc<dyn MatrixApiClient>,
        n: usize,
    ) -> anyhow::Result<()> {
        let key = event.sender.clone();
        let Some(consumed) = self.picker_state.consume_for_user(MATRIX_PICKER_LABEL, &key, n)
        else {
            Self::send_message(
                &client,
                &install,
                &event.room_id,
                "No pending workspace picker for you, or the number is out of range. Open a picker first: in your room, say `<bot> /connect`.",
            )
            .await?;
            return Ok(());
        };

        let platform_chat_id = consumed.room_key.clone();
        self.chat_room_bindings
            .upsert(
                MATRIX_CHANNEL_TYPE,
                &platform_chat_id,
                &consumed.pick.org_id,
                &consumed.pick.choice.workspace_id,
                &consumed.pick.ah_user_id,
            )
            .await
            .map_err(|e| anyhow::anyhow!("chat_room_bindings.upsert: {e}"))?;

        let reply = format!(
            "{MATRIX_CONNECT_SUCCESS_PREFIX} `{}`.",
            consumed.pick.choice.workspace_id
        );
        Self::send_message(&client, &install, &event.room_id, &reply).await?;
        Ok(())
    }
}

#[async_trait::async_trait]
impl MatrixInboundDispatcher for ProductionMatrixDispatcher {
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        event: ParsedMatrixEvent,
        client: Arc<dyn MatrixApiClient>,
    ) -> anyhow::Result<()> {
        let bot_mxid = install
            .metadata_json()
            .get("bot_mxid")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();

        // Self-echo guard.  The worker already filters by sender ==
        // bot_mxid, but a separate-test path could feed events through
        // the dispatcher directly — be defensive.
        if !bot_mxid.is_empty() && event.sender == bot_mxid {
            return Ok(());
        }

        if event.is_dm {
            // DM room: implicitly addressed, no mention required.
            let body_trim = event.body.trim().to_string();
            if let Some(token) = Self::parse_bind_command(&body_trim) {
                let token = token.to_string();
                return self.handle_user_bind(install, event, client, &token).await;
            }
            if let Some(n) = Self::parse_dm_pick_number(&body_trim) {
                return self.handle_dm_pick(install, event, client, n).await;
            }

            // Non-command DM.  Sender allowlist.
            let key = event.sender.clone();
            let binding = self
                .chat_bindings
                .get_active(MATRIX_CHANNEL_TYPE, &key)
                .await
                .map_err(|e| anyhow::anyhow!("chat_bindings.get_active: {e}"))?;
            let bound = binding.as_ref().map(|b| b.is_active()).unwrap_or(false);
            if !bound {
                Self::send_message(&client, &install, &event.room_id, MATRIX_BIND_HINT).await?;
                return Ok(());
            }
            return self.inner.dispatch(install, event, client).await;
        }

        // Multi-user room.  The worker already verified the body
        // mentions the bot.  Strip the mention to get the command body.
        let cmd_body = Self::strip_bot_mention(&event.body, &bot_mxid).to_string();
        if let Some(token) = Self::parse_connect_command(&cmd_body) {
            if token.is_empty() {
                return self.handle_bare_connect(install, event, client).await;
            }
            return self.handle_room_connect_token(install, event, client, &token).await;
        }

        // Any other room mention: sender allowlist.
        let key = event.sender.clone();
        let binding = self
            .chat_bindings
            .get_active(MATRIX_CHANNEL_TYPE, &key)
            .await
            .map_err(|e| anyhow::anyhow!("chat_bindings.get_active: {e}"))?;
        let bound = binding.as_ref().map(|b| b.is_active()).unwrap_or(false);
        if !bound {
            tracing::info!(
                install_id = install.id,
                sender = %event.sender,
                "matrix_inbound: room mention from unbound sender; dropping"
            );
            return Ok(());
        }
        // Bound sender — forward to inner with a body that has the
        // mention stripped, so the agent sees the clean prompt.
        let forwarded = ParsedMatrixEvent {
            body: cmd_body,
            ..event
        };
        self.inner.dispatch(install, forwarded, client).await
    }
}

#[cfg(test)]
mod tests {
    use super::dm_observed;

    #[test]
    #[serial_test::parallel(env)]
    fn dm_observed_does_not_demote_on_bot_join_without_summary() {
        let room = serde_json::json!({
            "timeline": {
                "events": [{
                    "type": "m.room.member",
                    "state_key": "@ahbot:test.local",
                    "content": { "membership": "join" }
                }]
            }
        });

        assert_eq!(
            dm_observed(&room, "@ahbot:test.local"),
            None,
            "a bot's own join event alone does not prove a DM became a multi-user room"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn dm_observed_demotes_on_non_bot_join_without_summary() {
        let room = serde_json::json!({
            "timeline": {
                "events": [{
                    "type": "m.room.member",
                    "state_key": "@bob:test.local",
                    "content": { "membership": "join" }
                }]
            }
        });

        assert_eq!(dm_observed(&room, "@ahbot:test.local"), Some(false));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn dm_observed_counts_state_members_when_summary_is_absent() {
        let two_member_room = serde_json::json!({
            "state": {
                "events": [
                    {
                        "type": "m.room.member",
                        "state_key": "@alice:test.local",
                        "content": { "membership": "join" }
                    },
                    {
                        "type": "m.room.member",
                        "state_key": "@ahbot:test.local",
                        "content": { "membership": "join" }
                    }
                ]
            }
        });
        let three_member_room = serde_json::json!({
            "state": {
                "events": [
                    {
                        "type": "m.room.member",
                        "state_key": "@alice:test.local",
                        "content": { "membership": "join" }
                    },
                    {
                        "type": "m.room.member",
                        "state_key": "@bob:test.local",
                        "content": { "membership": "join" }
                    },
                    {
                        "type": "m.room.member",
                        "state_key": "@ahbot:test.local",
                        "content": { "membership": "join" }
                    }
                ]
            }
        });

        assert_eq!(
            dm_observed(&two_member_room, "@ahbot:test.local"),
            Some(true)
        );
        assert_eq!(
            dm_observed(&three_member_room, "@ahbot:test.local"),
            Some(false)
        );
    }
}
