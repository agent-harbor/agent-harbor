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
use ah_bot_manager::adapters::matrix::{parse_sync_response, MATRIX_CHANNEL_TYPE};
use ah_bot_manager::{ChatOrgInstall, ChatOrgInstallStore, MatrixApiClient, MatrixError};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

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

    let bot_handle = metadata
        .get("bot_mxid")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    ah_bot_manager::OrgInstall {
        id: install.id.to_string(),
        channel_type: install.channel_type.clone(),
        bot_handle,
        tenant_id: install.tenant_id.clone(),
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
        self.seen
            .lock()
            .expect("scripted matrix dispatcher seen lock")
            .clone()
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

/// Initial backoff between sync reconnect attempts.
const MATRIX_INITIAL_BACKOFF: Duration = Duration::from_millis(500);

/// Cap on the exponential reconnect backoff.
const MATRIX_MAX_BACKOFF: Duration = Duration::from_secs(30);

/// One spawned per-install Matrix sync worker handle.  Drop the
/// supervisor to abort every worker.
pub struct MatrixSyncWorkerHandle {
    /// `chat_org_installs.id` of the install this worker drives.
    pub install_id: i64,
    /// Cancellation token; signal it to stop the worker.
    pub cancel: tokio_util::sync::CancellationToken,
    /// Join handle for the spawned task.
    pub handle: tokio::task::JoinHandle<()>,
}

/// Multi-install Matrix sync supervisor.  M1 ships SINGLE install
/// support (per the spec); M3 generalizes to a supervisor over a fleet
/// of homeservers.  The same shape (`workers: HashMap<id, handle>`) is
/// kept so M3 only has to drop the single-install assumption.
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
        Arc::new(Self {
            workers: tokio::sync::Mutex::new(HashMap::new()),
            resolver,
            dispatcher,
            install_store,
            sync_timeout_ms,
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
        let handle = tokio::spawn(async move {
            run_sync_worker(
                install,
                resolver,
                dispatcher,
                install_store,
                sync_timeout_ms,
                cancel_clone,
            )
            .await;
        });
        guard.insert(
            install_id,
            MatrixSyncWorkerHandle {
                install_id,
                cancel,
                handle,
            },
        );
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
///   1. Long-poll `/sync` (with the persisted since-token; `None` on
///      first iteration when no token has been persisted).
///   2. Iterate `rooms.invite.*` and auto-join each.
///   3. Iterate `rooms.join.<room>.timeline.events[]`; for each
///      `m.room.message` event whose addressing fires the mention
///      detector (or the room is a 1:1 / private chat — always
///      addressed), dispatch via the configured
///      [`MatrixInboundDispatcher`].
///   4. Persist `next_batch` into `install_metadata.matrix_since_token`.
///   5. On transport error, exponential backoff reconnect.
async fn run_sync_worker(
    install: ChatOrgInstall,
    resolver: Arc<dyn MatrixApiClientResolver>,
    dispatcher: Arc<dyn MatrixInboundDispatcher>,
    install_store: Arc<ChatOrgInstallStore>,
    sync_timeout_ms: u32,
    cancel: tokio_util::sync::CancellationToken,
) {
    let client = resolver.resolve(&install);
    let mut install = install;
    let mut backoff = MATRIX_INITIAL_BACKOFF;

    // Restart-recovery: read the persisted since-token.
    let mut since: Option<String> = read_since_token(&install);

    loop {
        if cancel.is_cancelled() {
            break;
        }

        let org = install_to_org(&install);
        let sync = tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            r = client.sync(&org, since.as_deref(), sync_timeout_ms) => r,
        };

        match sync {
            Ok(resp) => {
                backoff = MATRIX_INITIAL_BACKOFF;
                let (events, invites) = parse_sync_response(&resp);

                // 1. Auto-join any pending invitations.
                for inv in invites {
                    if let Err(e) =
                        client.join_room(&org, &inv.room_id).await
                    {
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
                let bot_mxid = install
                    .metadata_json()
                    .get("bot_mxid")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                for ev in events {
                    // Self-echo guard: ignore messages the bot itself
                    // sent (the /sync response carries the bot's own
                    // messages too).
                    if !bot_mxid.is_empty() && ev.sender == bot_mxid {
                        continue;
                    }
                    let mention = detect_mention(&ev, &bot_mxid);
                    if mention.is_none() {
                        // Not addressed to the bot — skip.  M1
                        // attention model: FullReadActOnMention.
                        continue;
                    }
                    if let Err(e) = dispatcher
                        .dispatch(install.clone(), ev, client.clone())
                        .await
                    {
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
                    if let Err(e) = persist_since_token(
                        &install_store,
                        &mut install,
                        &resp.next_batch,
                    )
                    .await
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
                tracing::warn!(
                    install_id = install.id,
                    error = %err,
                    "matrix sync: /sync failed; backing off"
                );
                if matches!(err, MatrixError::Invalid(_)) {
                    // Configuration error (missing access_token or
                    // base URL) — don't busy-loop.  Stop the worker.
                    tracing::error!(
                        install_id = install.id,
                        "matrix sync: invalid install config; stopping worker"
                    );
                    break;
                }
                if sleep_with_cancel(backoff, &cancel).await {
                    break;
                }
                backoff = (backoff * 2).min(MATRIX_MAX_BACKOFF);
            }
        }
    }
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
async fn sleep_with_cancel(
    dur: Duration,
    cancel: &tokio_util::sync::CancellationToken,
) -> bool {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => true,
        _ = tokio::time::sleep(dur) => false,
    }
}
