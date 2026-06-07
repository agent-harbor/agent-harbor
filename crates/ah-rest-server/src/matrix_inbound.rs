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
use ah_bot_manager::{
    CHAT_PROJECT_BIND_SCOPE, ChatBindingStore, ChatOrgInstall, ChatOrgInstallStore,
    ChatRoomBindingStore, JtiSeenSet, MatrixApiClient, MatrixError, StartTokenError,
    StartTokenSigner,
};
use std::collections::HashMap;
use std::sync::Arc;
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

    // M2: cache per-room is_dm derived from the FIRST sync that
    // contains the room's summary.  Incremental /sync responses omit
    // the summary when the membership hasn't changed, so we hold onto
    // the most recent observation.  Rooms are evicted on leave.
    let mut dm_cache: HashMap<String, bool> = HashMap::new();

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
                // M2: refresh the per-room DM cache from any room
                // summary present in this batch.  Matrix only re-sends
                // the summary when the membership changes — so we keep
                // the prior observation when it's absent.
                if let Some(join) = resp.rooms.get("join").and_then(|v| v.as_object()) {
                    for (rid, room) in join {
                        if let Some(is_dm) = dm_observed(room) {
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

/// M2: probe `room_obj` for a DM-indicating signal.
///
/// Three signals (in priority order):
///
/// 1. `summary.m.joined_member_count <= 2` (canonical; sent on join
///    + on membership changes).
/// 2. `summary.m.heroes.len() <= 1` (fallback when joined_member_count
///    isn't populated by the server).
/// 3. The timeline carries an `m.room.member` event with
///    `membership = "join"` for a third user — switches the cached
///    is_dm to `false`.  This catches the case where the bot joins
///    a room first (sees 2 members in the summary), and a third user
///    joins later (their membership event arrives in the timeline of
///    an incremental sync that lacks the summary).
///
/// Returns `Some(true|false)` when any signal fires, else `None` so
/// the caller falls back to the prior cached observation.
fn dm_observed(room_obj: &serde_json::Value) -> Option<bool> {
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
    // Walk the timeline for new joins.  If we see ANY non-self join
    // event the room is gaining a member — flip is_dm to `false`
    // because the next user makes the room a multi-user one.
    for path in &["/state/events", "/timeline/events"] {
        if let Some(events) = room_obj.pointer(path).and_then(|v| v.as_array()) {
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
                if mem == "join" {
                    // A NEW join event in an incremental batch — the
                    // room is at least 2 members now.  Without the
                    // joined_member_count we can't tell 2 vs 3+, so
                    // conservatively flip to `false` (the cached
                    // is_dm=true from the first sync gets cleared).
                    return Some(false);
                }
            }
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

// ---------------------------------------------------------------------------
// Production dispatcher (M2)
// ---------------------------------------------------------------------------

/// Hint reply DM'd to an unbound Matrix user who DMs the bot without
/// first running `/bind <token>`.
pub const MATRIX_BIND_HINT: &str =
    "This Matrix account is not yet bound to an AH user. Mint a `/bind` token in the AH WebUI (Settings -> Chat networks -> Matrix) and reply: /bind <token>";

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
        if token.is_empty() {
            None
        } else {
            Some(token)
        }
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
        let value: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| anyhow::anyhow!("createRoom json: {e}"))?;
        if !status.is_success() {
            return Err(anyhow::anyhow!(
                "createRoom failed ({status}): {value}"
            ));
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
                        &claims.tenant_id,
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
                &claims.tenant_id,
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
            &binding.tenant_id,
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
                &consumed.pick.tenant_id,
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
                return self
                    .handle_user_bind(install, event, client, &token)
                    .await;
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
            return self
                .handle_room_connect_token(install, event, client, &token)
                .await;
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
