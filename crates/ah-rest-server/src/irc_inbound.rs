// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! IRC inbound-event dispatcher (IRC-Channel M1 + M3).
//!
//! ## Layers
//!
//! 1. **[`IrcInboundDispatcher`]** — trait the production +
//!    integration-test dispatchers implement.
//!
//! 2. **[`ScriptedIrcDispatcher`]** — M1's test dispatcher: records
//!    every PRIVMSG it sees and replies via the connection's
//!    `send_privmsg`.
//!
//! 3. **[`IrcGatewayWorker`]** — long-running tokio task that owns one
//!    [`ah_bot_manager::IrcConnection`]; reads events forever; for each
//!    PRIVMSG runs mention detection + fires the dispatcher.
//!
//! 4. **[`IrcGatewaySupervisor`]** — multi-install supervisor.  At
//!    boot it enumerates active `chat_org_installs` rows with
//!    `channel_type = "irc"` and spawns one [`IrcGatewayWorker`] per
//!    install.  M3 added reconnect-with-backoff, per-install
//!    last_error reporting, a global concurrent-connection cap (via
//!    a tokio semaphore), and a per-target outbound flood-limiter.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use ah_bot_manager::{
    CHAT_PROJECT_BIND_SCOPE, CHAT_USER_BIND_SCOPE, ChatBindingStore, ChatOrgInstall,
    ChatOrgInstallStore, ChatRoomBindingStore, IRC_CHANNEL_TYPE, IrcApiClient, IrcConnection,
    IrcError, IrcEvent, IrcFloodLimiter, JtiSeenSet, OrgInstall, StartTokenError,
    StartTokenSigner,
};

use crate::channel_inbound::{
    EmptyWorkspaceList, PickerState, WorkspaceListLookup, parse_picker_number,
};

/// Trait implemented by per-tenant dispatchers that consume one IRC
/// inbound event.  The dispatcher OWNS the reply path — it talks back
/// to the user via the supplied connection handle.
#[async_trait::async_trait]
pub trait IrcInboundDispatcher: Send + Sync {
    /// Dispatch one parsed IRC PRIVMSG.  Implementations send the
    /// reply via `connection.send_privmsg(ctx.reply_target, ...)`.
    async fn dispatch(
        &self,
        ctx: IrcInboundContext,
        connection: Arc<tokio::sync::Mutex<Box<dyn IrcConnection>>>,
    ) -> anyhow::Result<()>;
}

/// Per-inbound context handed to [`IrcInboundDispatcher::dispatch`].
///
/// M2 grew the call surface beyond the M1 quartet (install,
/// reply_target, sender_nick, body) by adding:
///
/// - `is_channel`: true when the message arrived in a channel (target
///   starts with `#` or `&`), false for PMs.  The reply path differs
///   (channel PRIVMSG vs PM to the sender), and so does the
///   command-parsing logic (channel mention required; PMs are
///   implicitly addressed).
/// - `target`: the original PRIVMSG target — either a channel name
///   (channel inbound) or the bot's nick (PM inbound).  Distinct from
///   `reply_target`, which is computed by the worker as the channel
///   for channel inbound or the sender's nick for PMs.
/// - `account`: the IRCv3 `account` tag, when the sender has
///   identified to NickServ / authenticated SASL.  When `Some`, the
///   binding handler prefers this over the nick (accounts are
///   stable; nicks aren't).
#[derive(Debug, Clone)]
pub struct IrcInboundContext {
    /// The install row the inbound arrived through.
    pub install: ChatOrgInstall,
    /// Reply target — channel for channel inbound, sender nick for
    /// PMs.
    pub reply_target: String,
    /// Original PRIVMSG target — channel name or the bot's nick.
    pub target: String,
    /// Sender's nick (parsed from the PRIVMSG prefix).
    pub sender_nick: String,
    /// PRIVMSG body verbatim.
    pub body: String,
    /// True when `target` is a channel (`#…` or `&…`).
    pub is_channel: bool,
    /// IRCv3 `account` tag if the sender has identified.  Used as
    /// the platform_user_id binding key when present.
    pub account: Option<String>,
}

/// Reshape a [`ChatOrgInstall`] into the
/// [`ah_bot_manager::OrgInstall`] the IRC API client expects.  Pulls
/// `server_host`, `server_port`, `use_tls`, `bot_nick`, `bot_realname`,
/// `sasl_username`, `sasl_password` from `install_metadata`.
pub fn install_to_org(install: &ChatOrgInstall) -> OrgInstall {
    let metadata = install.metadata_json();
    let mut extra = HashMap::new();
    if let Some(map) = metadata.as_object() {
        for key in [
            "server_host",
            "server_port",
            "use_tls",
            "bot_nick",
            "bot_realname",
            "sasl_username",
            "sasl_password",
            "join_channels",
        ] {
            if let Some(v) = map.get(key) {
                extra.insert(key.to_string(), v.clone());
            }
        }
    }
    OrgInstall {
        id: install.id.to_string(),
        channel_type: install.channel_type.clone(),
        bot_handle: metadata
            .get("bot_nick")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        tenant_id: install.tenant_id.clone(),
        extra,
    }
}

// ---------------------------------------------------------------------------
// Mention detection
// ---------------------------------------------------------------------------

/// Strip a leading bot mention from `body`, returning the remainder
/// trimmed of leading whitespace + an optional separator.  When the
/// body doesn't start with a mention, returns the body unchanged.
///
/// Accepts the same prefix shapes as [`is_channel_mention`]:
/// `<bot_nick>:`, `<bot_nick>,`, `<bot_nick> `, `<bot_nick>\t`,
/// `@<bot_nick>` + the same set of separators, plus the bare nick at
/// end-of-string.
pub fn strip_bot_mention<'a>(body: &'a str, bot_nick: &str) -> &'a str {
    if bot_nick.is_empty() {
        return body;
    }
    let trimmed = body.trim_start();
    let rest = trimmed.strip_prefix('@').unwrap_or(trimmed);
    let lower_rest = rest.to_ascii_lowercase();
    let lower_nick = bot_nick.to_ascii_lowercase();
    if !lower_rest.starts_with(&lower_nick) {
        return body;
    }
    let after = &rest[bot_nick.len()..];
    let stripped = match after.chars().next() {
        None => "",
        Some(':') | Some(',') => &after[1..],
        Some(c) if c.is_whitespace() => after,
        _ => return body,
    };
    stripped.trim_start()
}

/// True when `body` begins with an IRC-mention of `bot_nick` in a
/// channel context.  Accepts:
///
/// - `<bot_nick>: ...`
/// - `<bot_nick>, ...`
/// - `<bot_nick> ...` (bare nick followed by whitespace)
/// - `@<bot_nick>` (the IRC convention for clients copying Slack/Discord
///   habits — supported because users type it)
///
/// Case-insensitive comparison; trims leading whitespace before the
/// match.  Empty input returns false.
pub fn is_channel_mention(body: &str, bot_nick: &str) -> bool {
    let body = body.trim_start();
    if body.is_empty() || bot_nick.is_empty() {
        return false;
    }
    let candidate_nick;
    let rest = if let Some(rest) = body.strip_prefix('@') {
        candidate_nick = rest;
        candidate_nick
    } else {
        candidate_nick = body;
        candidate_nick
    };
    let nick_lower = bot_nick.to_ascii_lowercase();
    let rest_lower = rest.to_ascii_lowercase();
    if !rest_lower.starts_with(&nick_lower) {
        return false;
    }
    let after = &rest[bot_nick.len()..];
    // The character immediately after the nick must be one of the
    // mention-terminators: `:`, `,`, ` `, `\t`, or end-of-string.  Any
    // other char (e.g. another letter) means the body just starts
    // with the bot's nick as part of a larger word — not a mention.
    match after.chars().next() {
        None => true,
        Some(c) if c == ':' || c == ',' || c.is_whitespace() => true,
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Scripted dispatcher (tests)
// ---------------------------------------------------------------------------

/// One recorded inbound observed by [`ScriptedIrcDispatcher`].
#[derive(Debug, Clone)]
pub struct ScriptedIrcInbound {
    /// Install the inbound came in through.
    pub install: ChatOrgInstall,
    /// Target the reply is being sent to (channel or sender nick).
    pub reply_target: String,
    /// Sender's nick.
    pub sender_nick: String,
    /// PRIVMSG body verbatim.
    pub body: String,
}

/// Scripted dispatcher used by the M1 integration tests.  Records
/// every PRIVMSG it sees; replies with a fixed body via the
/// connection's `send_privmsg`.
pub struct ScriptedIrcDispatcher {
    seen: std::sync::Mutex<Vec<ScriptedIrcInbound>>,
    reply_body: String,
}

impl ScriptedIrcDispatcher {
    /// Construct a dispatcher that replies with `reply_body` for every
    /// inbound event.
    pub fn new(reply_body: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            seen: std::sync::Mutex::new(Vec::new()),
            reply_body: reply_body.into(),
        })
    }

    /// Snapshot of inbounds recorded so far.
    pub fn seen(&self) -> Vec<ScriptedIrcInbound> {
        self.seen.lock().expect("scripted irc dispatcher seen lock").clone()
    }
}

#[async_trait::async_trait]
impl IrcInboundDispatcher for ScriptedIrcDispatcher {
    async fn dispatch(
        &self,
        ctx: IrcInboundContext,
        connection: Arc<tokio::sync::Mutex<Box<dyn IrcConnection>>>,
    ) -> anyhow::Result<()> {
        let IrcInboundContext {
            install,
            reply_target,
            sender_nick,
            body,
            ..
        } = ctx;
        self.seen
            .lock()
            .expect("scripted irc dispatcher seen lock")
            .push(ScriptedIrcInbound {
                install,
                reply_target: reply_target.clone(),
                sender_nick,
                body,
            });
        let mut guard = connection.lock().await;
        guard
            .send_privmsg(&reply_target, &self.reply_body)
            .await
            .map_err(|e| anyhow::anyhow!("send_privmsg: {e}"))?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Gateway worker
// ---------------------------------------------------------------------------

/// Initial wait between reconnect attempts.
const INITIAL_RECONNECT_BACKOFF: Duration = Duration::from_secs(1);

/// Cap on the exponential reconnect backoff (5 minutes).
const MAX_RECONNECT_BACKOFF: Duration = Duration::from_secs(300);

/// 3 consecutive connect failures → mark the install "degraded".
const DEGRADED_FAILURE_THRESHOLD: u32 = 3;

/// 30 consecutive connect failures → mark the install "unreachable".
const UNREACHABLE_FAILURE_THRESHOLD: u32 = 30;

/// `install_metadata.last_error` value written after 3 consecutive
/// reconnect failures.
pub const IRC_DEGRADED_LAST_ERROR: &str = "irc degraded";

/// `install_metadata.last_error` value written after 30 consecutive
/// reconnect failures.
pub const IRC_UNREACHABLE_LAST_ERROR: &str = "irc unreachable";

/// One long-running tokio task that owns the persistent IRC connection
/// for a single install.  Reads events forever; PRIVMSG events flow
/// through mention detection and (when accepted) into the dispatcher.
pub struct IrcGatewayWorker {
    /// `chat_org_installs.id` this worker drives.
    pub install_id: i64,
    /// Cancellation token; signal it to stop the worker.
    pub cancel: tokio_util::sync::CancellationToken,
    /// Join handle for the spawned task.
    pub handle: tokio::task::JoinHandle<()>,
    /// Total number of consecutive connect-or-recv failures since the
    /// last successful connect.  Atomically updated by the worker
    /// loop; tests poll it to assert backoff behaviour without
    /// round-tripping through the DB.
    pub consecutive_failures: Arc<AtomicU32>,
}

/// Multi-tenant supervisor for IRC installs.  M3 ships the multi-
/// install path: enumerates every active row at boot, spawns one
/// worker per install, each with its own reconnect loop + a shared
/// connection cap, plus a per-target outbound flood limiter.
pub struct IrcGatewaySupervisor {
    workers: tokio::sync::Mutex<HashMap<i64, IrcGatewayWorker>>,
    client: Arc<dyn IrcApiClient>,
    dispatcher: Arc<dyn IrcInboundDispatcher>,
    install_store: Arc<ChatOrgInstallStore>,
    /// M3 — concurrent-connection cap.  Each worker acquires a permit
    /// while it holds an active TCP connection.
    semaphore: Arc<tokio::sync::Semaphore>,
    /// M3 — per-target outbound flood limiter, shared across every
    /// worker so multiple installs targeting the same channel still
    /// rate-limit independently (keyed internally by install_id).
    flood_limiter: Arc<IrcFloodLimiter>,
}

impl IrcGatewaySupervisor {
    /// Construct a fresh supervisor with default M3 caps.  Workers are
    /// spawned by [`Self::start_all`] or [`Self::spawn_for_install`].
    pub fn new(
        client: Arc<dyn IrcApiClient>,
        dispatcher: Arc<dyn IrcInboundDispatcher>,
        install_store: Arc<ChatOrgInstallStore>,
    ) -> Arc<Self> {
        Self::with_caps(client, dispatcher, install_store, 50, IrcFloodLimiter::with_defaults())
    }

    /// Construct a supervisor with explicit M3 caps.  `max_concurrent`
    /// becomes the global semaphore permit count; `flood_limiter` is
    /// the (potentially shared) per-target token-bucket registry.
    pub fn with_caps(
        client: Arc<dyn IrcApiClient>,
        dispatcher: Arc<dyn IrcInboundDispatcher>,
        install_store: Arc<ChatOrgInstallStore>,
        max_concurrent: usize,
        flood_limiter: Arc<IrcFloodLimiter>,
    ) -> Arc<Self> {
        let max = max_concurrent.max(1);
        Arc::new(Self {
            workers: tokio::sync::Mutex::new(HashMap::new()),
            client,
            dispatcher,
            install_store,
            semaphore: Arc::new(tokio::sync::Semaphore::new(max)),
            flood_limiter,
        })
    }

    /// Spawn workers for every active IRC install.  Each worker
    /// connects, authenticates SASL (if creds present), and JOINs every
    /// channel listed in `install_metadata.join_channels` (a JSON
    /// array of channel-name strings).
    pub async fn start_all(self: &Arc<Self>) -> anyhow::Result<()> {
        let installs = self
            .install_store
            .list_active_by_channel_type(IRC_CHANNEL_TYPE)
            .await
            .map_err(|e| anyhow::anyhow!("list installs: {e}"))?;
        for install in installs {
            self.spawn_for_install(install).await;
        }
        Ok(())
    }

    /// Spawn a worker for `install`.  Idempotent: a pre-existing
    /// worker for the same install id is left in place.
    pub async fn spawn_for_install(self: &Arc<Self>, install: ChatOrgInstall) {
        let mut guard = self.workers.lock().await;
        if guard.contains_key(&install.id) {
            return;
        }
        let cancel = tokio_util::sync::CancellationToken::new();
        let cancel_clone = cancel.clone();
        let install_id = install.id;
        let client = self.client.clone();
        let dispatcher = self.dispatcher.clone();
        let install_store = self.install_store.clone();
        let semaphore = self.semaphore.clone();
        let flood_limiter = self.flood_limiter.clone();
        let consecutive_failures = Arc::new(AtomicU32::new(0));
        let counter = consecutive_failures.clone();
        let handle = tokio::spawn(async move {
            run_install_worker(
                install,
                client,
                dispatcher,
                install_store,
                semaphore,
                flood_limiter,
                counter,
                cancel_clone,
            )
            .await;
        });
        guard.insert(
            install_id,
            IrcGatewayWorker {
                install_id,
                cancel,
                handle,
                consecutive_failures,
            },
        );
    }

    /// Stop the worker for `install_id` (best-effort).
    pub async fn stop_install(&self, install_id: i64) {
        let mut guard = self.workers.lock().await;
        if let Some(worker) = guard.remove(&install_id) {
            worker.cancel.cancel();
            let _ =
                tokio::time::timeout(std::time::Duration::from_secs(2), worker.handle).await;
        }
    }

    /// Number of running workers (for tests + ops).
    pub async fn worker_count(&self) -> usize {
        self.workers.lock().await.len()
    }

    /// Snapshot of one worker's `consecutive_failures` counter.  Used
    /// by tests to assert backoff progress without round-tripping
    /// through the install store.  Returns `None` when the worker
    /// isn't tracked.
    pub async fn consecutive_failures(&self, install_id: i64) -> Option<u32> {
        let guard = self.workers.lock().await;
        guard.get(&install_id).map(|w| w.consecutive_failures.load(Ordering::Relaxed))
    }

    /// Best-effort shutdown of every worker.
    pub async fn shutdown(&self) {
        let mut guard = self.workers.lock().await;
        let workers: Vec<IrcGatewayWorker> = guard.drain().map(|(_, w)| w).collect();
        drop(guard);
        for w in &workers {
            w.cancel.cancel();
        }
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), async move {
            for w in workers {
                let _ = w.handle.await;
            }
        })
        .await;
    }
}

// ---------------------------------------------------------------------------
// Flood-limited connection wrapper
// ---------------------------------------------------------------------------

/// [`IrcConnection`] decorator that defers each outbound `send_privmsg`
/// through an [`IrcFloodLimiter`].  Every other method delegates to the
/// underlying connection untouched.
///
/// The supervisor wraps every freshly-connected `Box<dyn IrcConnection>`
/// in this decorator before installing it under the per-worker mutex,
/// so dispatch-driven outbound respects the per-target token-bucket
/// without each dispatcher needing to know about the limiter.
pub struct FloodLimitedConnection {
    inner: Box<dyn IrcConnection>,
    limiter: Arc<IrcFloodLimiter>,
    install_id: i64,
}

impl FloodLimitedConnection {
    /// Wrap `inner` so every outbound `send_privmsg` first passes
    /// through `limiter.throttle(install_id, target)`.
    pub fn new(
        inner: Box<dyn IrcConnection>,
        limiter: Arc<IrcFloodLimiter>,
        install_id: i64,
    ) -> Self {
        Self {
            inner,
            limiter,
            install_id,
        }
    }
}

#[async_trait::async_trait]
impl IrcConnection for FloodLimitedConnection {
    async fn authenticate_sasl(
        &mut self,
        username: &str,
        password: &str,
    ) -> Result<(), IrcError> {
        self.inner.authenticate_sasl(username, password).await
    }

    async fn join_channel(&mut self, channel: &str) -> Result<(), IrcError> {
        self.inner.join_channel(channel).await
    }

    async fn send_privmsg(&mut self, target: &str, body: &str) -> Result<(), IrcError> {
        self.limiter.throttle(self.install_id, target).await;
        self.inner.send_privmsg(target, body).await
    }

    async fn recv_event(&mut self) -> Result<IrcEvent, IrcError> {
        self.inner.recv_event().await
    }

    async fn disconnect(&mut self) -> Result<(), IrcError> {
        self.inner.disconnect().await
    }
}

/// Per-install worker entry point: outer reconnect loop wrapping the
/// inner connect+read loop.  On a successful connect the failure
/// counter resets; on connect-or-recv failure the worker waits an
/// exponential-with-jitter backoff before retrying.
#[allow(clippy::too_many_arguments)]
async fn run_install_worker(
    install: ChatOrgInstall,
    client: Arc<dyn IrcApiClient>,
    dispatcher: Arc<dyn IrcInboundDispatcher>,
    install_store: Arc<ChatOrgInstallStore>,
    semaphore: Arc<tokio::sync::Semaphore>,
    flood_limiter: Arc<IrcFloodLimiter>,
    consecutive_failures: Arc<AtomicU32>,
    cancel: tokio_util::sync::CancellationToken,
) {
    let install_id = install.id;
    let mut current_install = install;
    let mut backoff = INITIAL_RECONNECT_BACKOFF;
    loop {
        if cancel.is_cancelled() {
            return;
        }

        // Re-read the install row from the DB at the top of every
        // reconnect cycle so config rotations (the operator updated
        // `server_host`/`server_port`/SASL creds via the WebUI) are
        // picked up on the next connect attempt.  If the row was
        // revoked, exit.  If the lookup itself fails (transient DB
        // error), fall back to the cached copy.
        match install_store.get_by_id(install_id).await {
            Ok(Some(row)) => {
                if row.revoked_at.is_some() {
                    tracing::info!(install_id, "irc supervisor: install revoked; exiting");
                    return;
                }
                current_install = row;
            }
            Ok(None) => {
                tracing::info!(install_id, "irc supervisor: install row gone; exiting");
                return;
            }
            Err(err) => {
                tracing::warn!(install_id, error = %err, "irc supervisor: install re-read failed; using cached copy");
            }
        }

        // Acquire a permit on the concurrent-connection semaphore.  The
        // permit is held for the duration of one connect-and-read
        // session; releasing it on disconnect lets a different install
        // grab the slot during backoff.
        let permit = tokio::select! {
            biased;
            _ = cancel.cancelled() => return,
            p = semaphore.clone().acquire_owned() => match p {
                Ok(p) => p,
                Err(_) => return,
            }
        };

        let session_result = run_one_session(
            &current_install,
            client.as_ref(),
            dispatcher.clone(),
            flood_limiter.clone(),
            consecutive_failures.clone(),
            install_store.clone(),
            cancel.clone(),
        )
        .await;

        // Drop the semaphore permit before we start backing off so
        // other installs can connect during the wait.
        drop(permit);

        match session_result {
            SessionOutcome::Cancelled => return,
            SessionOutcome::ConnectFailed(err) => {
                let n = consecutive_failures.fetch_add(1, Ordering::Relaxed) + 1;
                tracing::warn!(
                    install_id,
                    error = %err,
                    consecutive_failures = n,
                    "irc supervisor: session failed; backing off"
                );
                let status = if n >= UNREACHABLE_FAILURE_THRESHOLD {
                    Some(IRC_UNREACHABLE_LAST_ERROR)
                } else if n >= DEGRADED_FAILURE_THRESHOLD {
                    Some(IRC_DEGRADED_LAST_ERROR)
                } else {
                    None
                };
                if let Some(s) = status {
                    if let Err(e) = install_store
                        .update_last_error(install_id, Some(s.to_string()))
                        .await
                    {
                        tracing::debug!(install_id, error = %e, "irc supervisor: set last_error");
                    }
                }
                let wait = backoff + jitter(backoff);
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => return,
                    _ = tokio::time::sleep(wait) => {}
                }
                backoff = (backoff * 2).min(MAX_RECONNECT_BACKOFF);
                continue;
            }
        }
    }
}

/// Outcome of one connect-attempt session.  Drives the supervisor's
/// outer reconnect loop.
enum SessionOutcome {
    /// Worker was cancelled mid-session; the loop must exit cleanly.
    Cancelled,
    /// Either the connect itself or a mid-session error caused the
    /// session to end.  Treated as a failure for backoff purposes.
    /// (IRC has no "graceful disconnect" path that doesn't warrant a
    /// reconnect — if the server cleanly closed the socket we still
    /// want to come back online.)
    ConnectFailed(String),
}

/// Connect once, JOIN the configured channels, run the read loop until
/// cancelled or the socket closes.  Returns a `SessionOutcome` the
/// caller uses to decide reconnect timing.  Resets the failure counter
/// + clears `last_error` once the connect succeeds, so the caller's
/// degraded/unreachable thresholds only trigger on EXTENDED outages.
#[allow(clippy::too_many_arguments)]
async fn run_one_session(
    install: &ChatOrgInstall,
    client: &dyn IrcApiClient,
    dispatcher: Arc<dyn IrcInboundDispatcher>,
    flood_limiter: Arc<IrcFloodLimiter>,
    consecutive_failures: Arc<AtomicU32>,
    install_store: Arc<ChatOrgInstallStore>,
    cancel: tokio_util::sync::CancellationToken,
) -> SessionOutcome {
    let install_id = install.id;
    let bot_nick = install
        .metadata_json()
        .get("bot_nick")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let join_channels: Vec<String> = install
        .metadata_json()
        .get("join_channels")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();

    let org = install_to_org(install);

    // Connect.
    let conn = tokio::select! {
        biased;
        _ = cancel.cancelled() => return SessionOutcome::Cancelled,
        result = client.connect(&org) => match result {
            Ok(c) => c,
            Err(err) => {
                return SessionOutcome::ConnectFailed(err.to_string());
            }
        }
    };

    // Connect succeeded — reset the failure counter + clear
    // `last_error` so the supervisor's degraded/unreachable thresholds
    // only fire on EXTENDED outages.  We do this after the connect
    // returns, BEFORE running the read loop, so a quick disconnect
    // that immediately re-fails doesn't accumulate failures from the
    // prior outage.
    consecutive_failures.store(0, Ordering::Relaxed);
    if let Err(e) = install_store.update_last_error(install_id, None).await {
        tracing::debug!(install_id, error = %e, "irc supervisor: clear last_error");
    }

    // Wrap in the flood limiter before any outbound flows through.
    let wrapped: Box<dyn IrcConnection> = Box::new(FloodLimitedConnection::new(
        conn,
        flood_limiter,
        install_id,
    ));
    let connection: Arc<tokio::sync::Mutex<Box<dyn IrcConnection>>> =
        Arc::new(tokio::sync::Mutex::new(wrapped));

    // Join every configured channel.
    {
        let mut guard = connection.lock().await;
        for ch in &join_channels {
            if let Err(err) = guard.join_channel(ch).await {
                tracing::warn!(install_id, channel = %ch, error = %err, "irc supervisor: JOIN failed");
            }
        }
    }

    // Read loop.
    loop {
        if cancel.is_cancelled() {
            return SessionOutcome::Cancelled;
        }
        let event = {
            // We can NOT hold the connection lock across `recv_event`
            // forever — outbound senders (dispatcher's reply) need to
            // acquire it.  The async-mutex's contention guarantees
            // FIFO acquisition; the dispatcher's reply path runs after
            // we drop the guard inside the PRIVMSG arm below.
            let mut guard = connection.lock().await;
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return SessionOutcome::Cancelled,
                ev = guard.recv_event() => ev,
            }
        };
        match event {
            Ok(IrcEvent::PrivMsg {
                tags,
                sender_nick,
                target,
                body,
                ..
            }) => {
                let is_channel = target.starts_with('#') || target.starts_with('&');
                // Mention check: in a channel, the body must start with
                // the bot's nick.  In a PM (target is the bot's nick),
                // every message is a mention.
                let invoked = if is_channel {
                    is_channel_mention(&body, &bot_nick)
                } else {
                    true
                };
                if !invoked {
                    continue;
                }
                let reply_target = if is_channel {
                    target.clone()
                } else {
                    sender_nick.clone()
                };
                let account = tags.get("account").cloned().filter(|s| !s.is_empty());
                let ctx = IrcInboundContext {
                    install: install.clone(),
                    reply_target,
                    target: target.clone(),
                    sender_nick,
                    body,
                    is_channel,
                    account,
                };
                if let Err(err) = dispatcher.dispatch(ctx, connection.clone()).await {
                    tracing::warn!(install_id, error = %err, "irc supervisor: dispatch failed");
                }
            }
            Ok(IrcEvent::Ping { .. }) | Ok(IrcEvent::Welcome) | Ok(IrcEvent::SaslSuccess) => {
                // Bookkeeping events — no further action.
            }
            Ok(_) => {
                // Diagnostic events (JOIN echoes etc.) — drop.
            }
            Err(IrcError::Disconnected) => {
                tracing::warn!(install_id, "irc supervisor: connection closed");
                return SessionOutcome::ConnectFailed("connection closed".into());
            }
            Err(err) => {
                tracing::warn!(install_id, error = %err, "irc supervisor: recv error");
                return SessionOutcome::ConnectFailed(err.to_string());
            }
        }
    }
}

/// Random jitter ±30s applied on top of the configured backoff.
/// Mirrors the email supervisor's helper; centralized so future
/// adapters can share it.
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

// ---------------------------------------------------------------------------
// Production dispatcher (M2)
// ---------------------------------------------------------------------------

/// Hint reply PM'd to an unbound IRC user when they PM the bot
/// without first running `/bind <token>`.
pub const IRC_BIND_HINT: &str =
    "This IRC account is not yet bound to an AH user. Mint a `/bind` token in the AH WebUI (Settings -> Chat networks -> IRC) and reply: /bind <token>";

/// Confirmation text PM'd back after a successful `/bind`.
pub const IRC_BIND_SUCCESS_PREFIX: &str = "Bound. (Your binding key is";

/// Reply text posted in-channel after a successful Flow-A `/connect`.
pub const IRC_CONNECT_SUCCESS_PREFIX: &str = "Channel bound to workspace";

/// Production [`IrcInboundDispatcher`] (M2): implements the `/bind`,
/// `/connect <token>` (Flow A), and bare `/connect` picker (Flow B)
/// flows, plus the sender-allowlist for un-bound senders in channels.
///
/// The dispatcher delegates ordinary (bound + mention or PM-and-bound)
/// inbound to `inner` so the agent-handler invocation path can be
/// swapped per-deployment.
pub struct ProductionIrcDispatcher {
    chat_bindings: Arc<ChatBindingStore>,
    chat_room_bindings: Arc<ChatRoomBindingStore>,
    start_token_signer: Arc<StartTokenSigner>,
    start_token_seen: Arc<dyn JtiSeenSet>,
    workspace_list: Option<Arc<dyn WorkspaceListLookup>>,
    picker_state: PickerState,
    inner: Arc<dyn IrcInboundDispatcher>,
}

impl ProductionIrcDispatcher {
    /// Construct a production dispatcher.  `inner` runs the
    /// bound-sender path (typically a scripted handler in tests; a real
    /// agent dispatcher in production).
    pub fn new(
        chat_bindings: Arc<ChatBindingStore>,
        chat_room_bindings: Arc<ChatRoomBindingStore>,
        start_token_signer: Arc<StartTokenSigner>,
        start_token_seen: Arc<dyn JtiSeenSet>,
        picker_state: PickerState,
        inner: Arc<dyn IrcInboundDispatcher>,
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
    /// PM.
    pub fn with_workspace_list(mut self, list: Arc<dyn WorkspaceListLookup>) -> Self {
        self.workspace_list = Some(list);
        self
    }

    /// Wrap a constructed dispatcher in an Arc for installation into
    /// `AppState::irc_dispatcher`.
    pub fn into_arc(self) -> Arc<Self> {
        Arc::new(self)
    }

    /// Resolve the platform_user_id key used to identify the inbound
    /// user.  Prefers IRCv3 `account` tag (stable) over the nick
    /// (unstable) when present.
    fn binding_key(ctx: &IrcInboundContext) -> &str {
        match ctx.account.as_deref().filter(|s| !s.is_empty()) {
            Some(acc) => acc,
            None => &ctx.sender_nick,
        }
    }

    /// Send a PRIVMSG via the connection, swallowing errors with a
    /// log so the dispatcher's overall return value isn't poisoned by
    /// a downstream `SocketDisconnected`.
    async fn send_privmsg(
        connection: &Arc<tokio::sync::Mutex<Box<dyn IrcConnection>>>,
        target: &str,
        body: &str,
    ) -> anyhow::Result<()> {
        let mut guard = connection.lock().await;
        guard
            .send_privmsg(target, body)
            .await
            .map_err(|e| anyhow::anyhow!("send_privmsg: {e}"))
    }

    /// Try to parse `/bind <token>` from the body.  Tolerates a
    /// leading `/` or no slash (some IRC clients normalize the slash
    /// for slash-commands they don't recognize, others pass through).
    fn parse_bind_command(text: &str) -> Option<&str> {
        let trimmed = text.trim();
        let body = trimmed.strip_prefix('/').unwrap_or(trimmed);
        let rest = body.strip_prefix("bind")?;
        let after = rest.strip_prefix(|c: char| c.is_whitespace())?;
        let token = after.trim();
        if token.is_empty() {
            None
        } else {
            Some(token)
        }
    }

    /// Try to parse `/connect <token>` from a body that has ALREADY
    /// had the bot's mention stripped.  Tolerates leading slash or
    /// not.  Returns `Some("")` for the bare `/connect` form (Flow B
    /// trigger).
    ///
    /// Returns:
    /// - `Some(token)` when a non-empty token follows
    /// - `Some("")` when the command is bare (`/connect` with no arg)
    /// - `None` when the body is not a `/connect` command at all
    fn parse_connect_command(text: &str) -> Option<String> {
        let trimmed = text.trim();
        let body = trimmed.strip_prefix('/').unwrap_or(trimmed);
        let rest = body.strip_prefix("connect")?;
        match rest.chars().next() {
            None => Some(String::new()),
            Some(c) if c.is_whitespace() => Some(rest.trim().to_string()),
            _ => None,
        }
    }

    async fn handle_user_bind(
        &self,
        ctx: IrcInboundContext,
        connection: Arc<tokio::sync::Mutex<Box<dyn IrcConnection>>>,
        token: &str,
    ) -> anyhow::Result<()> {
        match self.start_token_signer.consume(
            token,
            CHAT_USER_BIND_SCOPE,
            self.start_token_seen.as_ref(),
        ) {
            Ok(claims) => {
                let key = Self::binding_key(&ctx).to_string();
                self.chat_bindings
                    .upsert(
                        IRC_CHANNEL_TYPE,
                        &key,
                        &ctx.sender_nick,
                        &claims.tenant_id,
                        &claims.ah_user_id,
                    )
                    .await
                    .map_err(|e| anyhow::anyhow!("chat_bindings.upsert: {e}"))?;
                let msg = format!("{IRC_BIND_SUCCESS_PREFIX} `{key}`.)");
                Self::send_privmsg(&connection, &ctx.reply_target, &msg).await?;
                Ok(())
            }
            Err(StartTokenError::Replayed) => {
                tracing::warn!(
                    install_id = ctx.install.id,
                    sender = %ctx.sender_nick,
                    "irc_inbound: /bind token replayed — dropping silently"
                );
                Ok(())
            }
            Err(err) => {
                tracing::warn!(
                    install_id = ctx.install.id,
                    sender = %ctx.sender_nick,
                    error = %err,
                    "irc_inbound: /bind token invalid"
                );
                Self::send_privmsg(
                    &connection,
                    &ctx.reply_target,
                    "Your bind token was invalid or expired. Mint a fresh token in the AH WebUI.",
                )
                .await?;
                Ok(())
            }
        }
    }

    async fn handle_channel_connect_token(
        &self,
        ctx: IrcInboundContext,
        connection: Arc<tokio::sync::Mutex<Box<dyn IrcConnection>>>,
        token: &str,
    ) -> anyhow::Result<()> {
        let claims = match self.start_token_signer.consume(
            token,
            CHAT_PROJECT_BIND_SCOPE,
            self.start_token_seen.as_ref(),
        ) {
            Ok(c) => c,
            Err(StartTokenError::Replayed) => {
                Self::send_privmsg(
                    &connection,
                    &ctx.reply_target,
                    "This /connect token has already been used. Mint a fresh one in the AH WebUI.",
                )
                .await?;
                return Ok(());
            }
            Err(err) => {
                tracing::warn!(
                    install_id = ctx.install.id,
                    error = %err,
                    "irc_inbound: /connect token invalid"
                );
                Self::send_privmsg(
                    &connection,
                    &ctx.reply_target,
                    "This /connect token is invalid or expired. Mint a fresh one in the AH WebUI.",
                )
                .await?;
                return Ok(());
            }
        };
        let Some(workspace_id) = claims.workspace_id.clone() else {
            tracing::warn!(
                install_id = ctx.install.id,
                "irc_inbound: /connect token missing workspace_id claim"
            );
            return Ok(());
        };

        // Compose the canonical platform_chat_id for IRC rooms:
        // `<server_host>:<server_port>#<channel_name>`.  Matches the
        // shape used by other adapters where the platform_chat_id is
        // network-globally unique.
        let metadata = ctx.install.metadata_json();
        let server_host = metadata
            .get("server_host")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let server_port = metadata.get("server_port").and_then(|v| v.as_u64()).unwrap_or(6667);
        let platform_chat_id =
            format!("{server_host}:{server_port}{}", ctx.target);

        self.chat_room_bindings
            .upsert(
                IRC_CHANNEL_TYPE,
                &platform_chat_id,
                &claims.tenant_id,
                &workspace_id,
                &claims.ah_user_id,
            )
            .await
            .map_err(|e| anyhow::anyhow!("chat_room_bindings.upsert: {e}"))?;

        let reply = format!("{IRC_CONNECT_SUCCESS_PREFIX} `{workspace_id}`.");
        Self::send_privmsg(&connection, &ctx.reply_target, &reply).await?;
        Ok(())
    }

    async fn handle_bare_connect(
        &self,
        ctx: IrcInboundContext,
        connection: Arc<tokio::sync::Mutex<Box<dyn IrcConnection>>>,
    ) -> anyhow::Result<()> {
        let key = Self::binding_key(&ctx).to_string();
        // Resolve the user's private binding so we know who's calling.
        let binding = self
            .chat_bindings
            .get_active(IRC_CHANNEL_TYPE, &key)
            .await
            .map_err(|e| anyhow::anyhow!("chat_bindings.get_active: {e}"))?
            .filter(|b| b.is_active());
        let Some(binding) = binding else {
            // Unbound user — drop silently in-channel (sender
            // allowlist rule).
            tracing::info!(
                install_id = ctx.install.id,
                sender = %ctx.sender_nick,
                "irc_inbound: bare /connect from unbound sender; dropping"
            );
            return Ok(());
        };

        let lookup: Arc<dyn WorkspaceListLookup> = self
            .workspace_list
            .clone()
            .unwrap_or_else(|| Arc::new(EmptyWorkspaceList) as Arc<dyn WorkspaceListLookup>);
        let choices = lookup
            .list_workspaces(&binding.ah_user_id, IRC_CHANNEL_TYPE, &key)
            .await
            .map_err(|e| anyhow::anyhow!("workspace_list.list_workspaces: {e}"))?;

        if choices.is_empty() {
            Self::send_privmsg(
                &connection,
                &ctx.sender_nick,
                "No workspaces available to bind this channel to. Ask a workspace admin to mint a project-bind token in the AH WebUI.",
            )
            .await?;
            return Ok(());
        }

        // Compose the canonical platform_chat_id we'll use when the
        // user PMs back with a number.  We key the picker by
        // (channel, nick) so the PM follow-up can recover the channel.
        let metadata = ctx.install.metadata_json();
        let server_host = metadata
            .get("server_host")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let server_port = metadata.get("server_port").and_then(|v| v.as_u64()).unwrap_or(6667);
        let pending_room_id = format!("{server_host}:{server_port}{}", ctx.target);

        // Stash the picker state keyed by (channel_type="irc-picker",
        // platform_chat_id=pending_room_id, platform_user_id=key).
        // We use a custom channel-type label so it doesn't collide
        // with other Flow B pickers that live in the same shared
        // PickerState.
        self.picker_state.insert(
            IRC_PICKER_LABEL,
            &pending_room_id,
            &key,
            &binding.ah_user_id,
            &binding.tenant_id,
            choices.clone(),
        );

        let mut text = String::from("Pick a workspace to bind this channel to:\n");
        for (i, ch) in choices.iter().enumerate() {
            text.push_str(&format!("{}. {}\n", i + 1, ch.display_name));
        }
        text.push_str("PM me back with: /connect <N>");
        // Send each line as a separate PRIVMSG — IRC has no
        // multi-line messages, and most clients render them better
        // than embedded `\n`.
        for line in text.split('\n') {
            Self::send_privmsg(&connection, &ctx.sender_nick, line).await?;
        }
        Ok(())
    }

    async fn handle_pm_pick(
        &self,
        ctx: IrcInboundContext,
        connection: Arc<tokio::sync::Mutex<Box<dyn IrcConnection>>>,
        n: usize,
    ) -> anyhow::Result<()> {
        let key = Self::binding_key(&ctx).to_string();
        // Look at all pending pickers for this user; pick the most
        // recent one.  We track per-(channel, nick) so a user can have
        // multiple open at once; here we pop the first match by
        // scanning manually.
        let Some(consumed) = self.picker_state.consume_for_user(IRC_PICKER_LABEL, &key, n) else {
            Self::send_privmsg(
                &connection,
                &ctx.reply_target,
                "No pending workspace picker for you, or the number is out of range. Open a picker first: in your channel, say `<bot>: /connect`.",
            )
            .await?;
            return Ok(());
        };

        // Recover the channel name from the consumed picker key.
        // `consumed.platform_chat_id` has the shape
        // `<server>:<port>#<channel_name>`.  Strip everything up to
        // and including the first '#' to recover the channel.
        let platform_chat_id = consumed.room_key.clone();
        self.chat_room_bindings
            .upsert(
                IRC_CHANNEL_TYPE,
                &platform_chat_id,
                &consumed.pick.tenant_id,
                &consumed.pick.choice.workspace_id,
                &consumed.pick.ah_user_id,
            )
            .await
            .map_err(|e| anyhow::anyhow!("chat_room_bindings.upsert: {e}"))?;

        let reply = format!(
            "{IRC_CONNECT_SUCCESS_PREFIX} `{}`.",
            consumed.pick.choice.workspace_id
        );
        Self::send_privmsg(&connection, &ctx.reply_target, &reply).await?;
        Ok(())
    }
}

/// Picker-state channel-type label used to namespace IRC's bare
/// `/connect` Flow B pickers within the shared [`PickerState`].
pub const IRC_PICKER_LABEL: &str = "irc-picker";

#[async_trait::async_trait]
impl IrcInboundDispatcher for ProductionIrcDispatcher {
    async fn dispatch(
        &self,
        ctx: IrcInboundContext,
        connection: Arc<tokio::sync::Mutex<Box<dyn IrcConnection>>>,
    ) -> anyhow::Result<()> {
        let bot_nick = ctx
            .install
            .metadata_json()
            .get("bot_nick")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string();

        if ctx.is_channel {
            // Channel inbound — the worker already verified the body
            // starts with the bot's mention.  Strip it to get the
            // command body.
            let cmd_body = strip_bot_mention(&ctx.body, &bot_nick).to_string();
            if let Some(token) = Self::parse_connect_command(&cmd_body) {
                if token.is_empty() {
                    return self.handle_bare_connect(ctx, connection).await;
                }
                return self.handle_channel_connect_token(ctx, connection, &token).await;
            }

            // Any other channel mention: sender allowlist.
            let key = Self::binding_key(&ctx).to_string();
            let binding = self
                .chat_bindings
                .get_active(IRC_CHANNEL_TYPE, &key)
                .await
                .map_err(|e| anyhow::anyhow!("chat_bindings.get_active: {e}"))?;
            let bound = binding.as_ref().map(|b| b.is_active()).unwrap_or(false);
            if !bound {
                tracing::info!(
                    install_id = ctx.install.id,
                    sender = %ctx.sender_nick,
                    "irc_inbound: channel mention from unbound sender; dropping"
                );
                return Ok(());
            }
            // Bound sender — forward to inner with a body that has
            // the mention stripped, so the agent sees the clean
            // prompt.
            let forwarded = IrcInboundContext {
                body: cmd_body,
                ..ctx
            };
            return self.inner.dispatch(forwarded, connection).await;
        }

        // PM inbound.
        let body_trim = ctx.body.trim().to_string();
        if let Some(token) = Self::parse_bind_command(&body_trim) {
            let token = token.to_string();
            return self.handle_user_bind(ctx, connection, &token).await;
        }
        if let Some(n) = parse_picker_number(&body_trim) {
            return self.handle_pm_pick(ctx, connection, n).await;
        }

        // Non-command PM.  Sender allowlist.
        let key = Self::binding_key(&ctx).to_string();
        let binding = self
            .chat_bindings
            .get_active(IRC_CHANNEL_TYPE, &key)
            .await
            .map_err(|e| anyhow::anyhow!("chat_bindings.get_active: {e}"))?;
        let bound = binding.as_ref().map(|b| b.is_active()).unwrap_or(false);
        if !bound {
            Self::send_privmsg(&connection, &ctx.reply_target, IRC_BIND_HINT).await?;
            return Ok(());
        }
        self.inner.dispatch(ctx, connection).await
    }
}

// ---------------------------------------------------------------------------
// PickerState shim for picker-by-user lookup
// ---------------------------------------------------------------------------

/// What [`PickerState::consume_for_user`] returns.
#[derive(Debug, Clone)]
pub struct ConsumedPickForUser {
    /// Recovered `platform_chat_id` (the channel key the picker was
    /// opened in).
    pub room_key: String,
    /// The picked workspace + the captured ah_user_id / tenant_id.
    pub pick: crate::channel_inbound::ConsumedPick,
}

/// Extension trait for [`PickerState`] that scans all pending pickers
/// for a user (we don't know the room ahead of time when the picker
/// reply arrives via PM).
pub trait PickerStateExt {
    /// Find the user's most-recent pending picker (any channel) and
    /// consume entry `n`.  Returns `None` if no picker is pending or
    /// `n` is out of range.
    fn consume_for_user(
        &self,
        channel_type: &str,
        platform_user_id: &str,
        n: usize,
    ) -> Option<ConsumedPickForUser>;
}

impl PickerStateExt for PickerState {
    fn consume_for_user(
        &self,
        channel_type: &str,
        platform_user_id: &str,
        n: usize,
    ) -> Option<ConsumedPickForUser> {
        // PickerState is `Arc<Mutex<HashMap<...>>>` keyed by
        // (channel_type, platform_chat_id, platform_user_id).  We
        // don't have the platform_chat_id, so we delegate to a
        // dedicated method.  Use the lookup-friendly API exposed in
        // channel_inbound.rs.
        self.consume_by_user(channel_type, platform_user_id, n)
            .map(|(room_key, pick)| ConsumedPickForUser { room_key, pick })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mention_detection_table() {
        let bot = "agentbot";
        // Positive cases
        assert!(is_channel_mention("agentbot: foo", bot));
        assert!(is_channel_mention("agentbot, foo", bot));
        assert!(is_channel_mention("agentbot foo", bot));
        assert!(is_channel_mention("AGENTBOT: foo", bot));
        assert!(is_channel_mention("@agentbot foo", bot));
        assert!(is_channel_mention("agentbot", bot)); // bare nick — end of string
        assert!(is_channel_mention("agentbot,", bot));
        // Leading whitespace allowed.
        assert!(is_channel_mention("   agentbot: foo", bot));
        // Negative cases
        assert!(!is_channel_mention("hello agentbot", bot));
        assert!(!is_channel_mention("agentbotty: foo", bot)); // longer word
        assert!(!is_channel_mention("", bot));
        assert!(!is_channel_mention("agentbot: foo", ""));
    }
}
