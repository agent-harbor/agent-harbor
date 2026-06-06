// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! IRC inbound-event dispatcher (IRC-Channel M1).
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
//! 4. **[`IrcGatewaySupervisor`]** — M1 single-install supervisor.  At
//!    boot it enumerates active `chat_org_installs` rows with
//!    `channel_type = "irc"` and spawns one [`IrcGatewayWorker`] per
//!    install (M1 ships the single-install path; M3 generalizes the
//!    enumerate/respawn-with-backoff logic).

use std::collections::HashMap;
use std::sync::Arc;

use ah_bot_manager::{
    ChatOrgInstall, ChatOrgInstallStore, IRC_CHANNEL_TYPE, IrcApiClient, IrcConnection, IrcError,
    IrcEvent, OrgInstall,
};

/// Trait implemented by per-tenant dispatchers that consume one IRC
/// inbound event.  The dispatcher OWNS the reply path — it talks back
/// to the user via the supplied connection handle.
#[async_trait::async_trait]
pub trait IrcInboundDispatcher: Send + Sync {
    /// Dispatch one parsed IRC PRIVMSG.  `sender_is_channel_mention`
    /// is true when the message arrived in a channel and the bot's
    /// nick was matched at the start of the body; in PMs to the bot
    /// it is also true (every PM is a mention).  Implementations send
    /// the reply via `connection.send_privmsg(reply_target, ...)`.
    async fn dispatch(
        &self,
        install: ChatOrgInstall,
        reply_target: String,
        sender_nick: String,
        body: String,
        connection: Arc<tokio::sync::Mutex<Box<dyn IrcConnection>>>,
    ) -> anyhow::Result<()>;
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
        install: ChatOrgInstall,
        reply_target: String,
        sender_nick: String,
        body: String,
        connection: Arc<tokio::sync::Mutex<Box<dyn IrcConnection>>>,
    ) -> anyhow::Result<()> {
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
}

/// Multi-tenant supervisor for IRC installs.  M1 ships the single-
/// install path; M3 will extend the same surface with per-worker
/// reconnect backoff + a concurrent-connection cap.
pub struct IrcGatewaySupervisor {
    workers: tokio::sync::Mutex<HashMap<i64, IrcGatewayWorker>>,
    client: Arc<dyn IrcApiClient>,
    dispatcher: Arc<dyn IrcInboundDispatcher>,
    install_store: Arc<ChatOrgInstallStore>,
}

impl IrcGatewaySupervisor {
    /// Construct a fresh supervisor.  Workers are spawned by
    /// [`Self::start_all`] or [`Self::spawn_for_install`].
    pub fn new(
        client: Arc<dyn IrcApiClient>,
        dispatcher: Arc<dyn IrcInboundDispatcher>,
        install_store: Arc<ChatOrgInstallStore>,
    ) -> Arc<Self> {
        Arc::new(Self {
            workers: tokio::sync::Mutex::new(HashMap::new()),
            client,
            dispatcher,
            install_store,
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
        let handle = tokio::spawn(async move {
            run_install_worker(install, client, dispatcher, cancel_clone).await;
        });
        guard.insert(
            install_id,
            IrcGatewayWorker {
                install_id,
                cancel,
                handle,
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

/// Per-install worker entry point: connect, JOIN, read-loop, dispatch.
async fn run_install_worker(
    install: ChatOrgInstall,
    client: Arc<dyn IrcApiClient>,
    dispatcher: Arc<dyn IrcInboundDispatcher>,
    cancel: tokio_util::sync::CancellationToken,
) {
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

    let org = install_to_org(&install);

    // Connect.
    let conn = tokio::select! {
        biased;
        _ = cancel.cancelled() => return,
        result = client.connect(&org) => match result {
            Ok(c) => c,
            Err(err) => {
                tracing::warn!(install_id, error = %err, "irc supervisor: connect failed");
                return;
            }
        }
    };
    let connection: Arc<tokio::sync::Mutex<Box<dyn IrcConnection>>> =
        Arc::new(tokio::sync::Mutex::new(conn));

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
            break;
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
                _ = cancel.cancelled() => break,
                ev = guard.recv_event() => ev,
            }
        };
        match event {
            Ok(IrcEvent::PrivMsg {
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
                if let Err(err) = dispatcher
                    .dispatch(
                        install.clone(),
                        reply_target,
                        sender_nick,
                        body,
                        connection.clone(),
                    )
                    .await
                {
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
                break;
            }
            Err(err) => {
                tracing::warn!(install_id, error = %err, "irc supervisor: recv error");
                break;
            }
        }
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
