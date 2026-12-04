// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! IRC adapter for the cross-network chat matrix harness.
//!
//! Unlike the HTTP-webhook adapters (Telegram, Slack, etc.) IRC drives
//! its inbound through a persistent TCP connection the
//! `IrcGatewaySupervisor` opens to a real `ergo` subprocess.  The
//! matrix harness therefore owns:
//!
//! - An [`ErgoFixture`] (spawned in `setup_install_for_flow_b`).
//! - A long-lived "alice" raw-IRC session (spawned the first time
//!   `push_bare_connect` runs).  Subsequent helper calls reuse it.
//!
//! Both live in an [`IrcMatrixState`] held under a tokio mutex inside
//! the [`IrcMatrixAdapter`].  `mock_client` on the [`ChatMatrixContext`]
//! aliases the same shared state so per-context helpers can downcast.
//!
//! ## Helpers copied from irc_m2.rs
//!
//! `RawIrcSession`, `seed_irc_install`, `FixedWorkspaceList`, the
//! production-dispatcher wiring are copied (and renamed where useful)
//! from `crates/ah-rest-server/tests/irc_m2.rs`.  The matrix harness
//! deliberately keeps its own copy so per-network tests can evolve
//! without rippling here.

#![allow(dead_code)]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::Duration;

use ah_bot_manager::{
    CHAT_USER_BIND_SCOPE, ChannelStore, ChatOrgInstallStore, CreateChannelParams,
    CreateOrgInstallParams, IRC_CHANNEL_TYPE, JtiSeenSet,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::channel_inbound::{WorkspaceChoice, WorkspaceListLookup};
use ah_rest_server::irc_inbound::{ProductionIrcDispatcher, ScriptedIrcDispatcher};

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};
use tokio::net::TcpStream;
use tokio::sync::Mutex as TokioMutex;

use crate::chat_matrix::{ChatMatrixAdapter, ChatMatrixContext};
use crate::irc_fixtures::ErgoFixture;

const BOT_NICK: &str = "ahmatrixbot";
const BOT_PASSWORD: &str = "matrixbotpass1";

/// Distinct instance counter so multiple Flow B scenarios sharing a
/// process (the same Cargo test binary running matrix + per-adapter
/// tests in parallel) don't collide on nicknames / channel names.
static SUFFIX_SEED: AtomicU64 = AtomicU64::new(0);

/// Distinct chat-id-space-like counter for the chat ids; IRC doesn't
/// use this directly but the unique suffix flows into the channel
/// name + alice nick.
#[allow(dead_code)]
static CHAT_SEED: AtomicI64 = AtomicI64::new(1);

// ---------------------------------------------------------------------------
// RawIrcSession — copied from irc_m2.rs
// ---------------------------------------------------------------------------

pub struct RawIrcSession {
    writer: WriteHalf<TcpStream>,
    reader: BufReader<ReadHalf<TcpStream>>,
    buffered: Vec<String>,
}

impl RawIrcSession {
    async fn connect(addr: &str) -> Self {
        let stream = TcpStream::connect(addr).await.expect("connect ergo");
        let _ = stream.set_nodelay(true);
        let (r, w) = tokio::io::split(stream);
        Self {
            writer: w,
            reader: BufReader::new(r),
            buffered: Vec::new(),
        }
    }

    async fn write_line(&mut self, line: &str) {
        self.writer.write_all(line.as_bytes()).await.expect("write");
        self.writer.write_all(b"\r\n").await.expect("write crlf");
        self.writer.flush().await.expect("flush");
    }

    async fn read_line(&mut self) -> Option<String> {
        let mut buf = String::new();
        match tokio::time::timeout(Duration::from_millis(500), self.reader.read_line(&mut buf))
            .await
        {
            Ok(Ok(0)) | Ok(Err(_)) | Err(_) => None,
            Ok(Ok(_)) => Some(buf.trim_end_matches(['\r', '\n']).to_string()),
        }
    }

    async fn handshake(&mut self, nick: &str, sasl_creds: Option<(&str, &str)>) {
        self.write_line("CAP LS 302").await;
        self.write_line(&format!("NICK {nick}")).await;
        self.write_line(&format!("USER {nick} 0 * :{nick}")).await;
        if let Some((user, pass)) = sasl_creds {
            self.write_line("CAP REQ :sasl").await;
            loop {
                let Some(line) = self.read_line().await else {
                    continue;
                };
                if line.contains(" CAP ") && line.contains(" ACK ") && line.contains("sasl") {
                    break;
                }
                if line.contains(" CAP ") && line.contains(" NAK ") {
                    panic!("server NAKed SASL: {line}");
                }
                respond_ping_if_any(&line, &mut self.writer).await;
            }
            self.write_line("AUTHENTICATE PLAIN").await;
            loop {
                let Some(line) = self.read_line().await else {
                    continue;
                };
                if line.starts_with("AUTHENTICATE +") || line.contains(" AUTHENTICATE +") {
                    break;
                }
                respond_ping_if_any(&line, &mut self.writer).await;
            }
            let payload = ah_bot_manager::build_sasl_plain_payload(user, pass);
            self.write_line(&format!("AUTHENTICATE {payload}")).await;
            loop {
                let Some(line) = self.read_line().await else {
                    continue;
                };
                if line.contains(" 903 ") {
                    break;
                }
                if line.contains(" 904 ")
                    || line.contains(" 905 ")
                    || line.contains(" 906 ")
                    || line.contains(" 907 ")
                {
                    panic!("SASL failed: {line}");
                }
                respond_ping_if_any(&line, &mut self.writer).await;
            }
            self.write_line("CAP END").await;
        } else {
            self.write_line("CAP END").await;
        }
        loop {
            let Some(line) = self.read_line().await else {
                continue;
            };
            if line.contains(" 001 ") {
                break;
            }
            respond_ping_if_any(&line, &mut self.writer).await;
        }
    }

    async fn privmsg(&mut self, target: &str, body: &str) {
        self.write_line(&format!("PRIVMSG {target} :{body}")).await;
    }

    /// Drain every available line until the deadline elapses, appending
    /// to `buffered` so subsequent `read_outbound_bodies` calls observe
    /// the accumulated picker traffic.
    async fn drain_until(&mut self, deadline: std::time::Instant) {
        while std::time::Instant::now() < deadline {
            let Some(line) = self.read_line().await else {
                continue;
            };
            respond_ping_if_any(&line, &mut self.writer).await;
            self.buffered.push(line);
        }
    }
}

async fn respond_ping_if_any(line: &str, writer: &mut WriteHalf<TcpStream>) {
    if let Some(rest) = line.strip_prefix("PING ") {
        let token = rest.trim_start_matches(':');
        let _ = writer.write_all(format!("PONG :{token}\r\n").as_bytes()).await;
        let _ = writer.flush().await;
    }
}

// ---------------------------------------------------------------------------
// Fixed workspace list (Flow B)
// ---------------------------------------------------------------------------

struct FixedWorkspaceList {
    choices: Vec<WorkspaceChoice>,
}

impl WorkspaceListLookup for FixedWorkspaceList {
    fn list_workspaces<'a>(
        &'a self,
        _ah_user_id: &'a str,
        _channel_type: &'a str,
        _platform_user_id: &'a str,
    ) -> Pin<
        Box<
            dyn std::future::Future<Output = Result<Vec<WorkspaceChoice>, anyhow::Error>>
                + Send
                + 'a,
        >,
    > {
        let choices = self.choices.clone();
        Box::pin(async move { Ok(choices) })
    }
}

// ---------------------------------------------------------------------------
// Install seeding (copied from irc_m2.rs)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
async fn seed_irc_install(
    channel_store: &dyn ChannelStore,
    install_store: &ChatOrgInstallStore,
    ergo_host: &str,
    ergo_port: u16,
    bot_nick: &str,
    sasl_user: &str,
    sasl_pass: &str,
    join_channels: Vec<String>,
) {
    let tenant = TenantContext::default();
    let channel = channel_store
        .create(
            &tenant,
            &CreateChannelParams {
                channel_type: IRC_CHANNEL_TYPE.to_string(),
                chat_id: None,
                token: Some("placeholder".to_string()),
                agent: None,
                workspace_path: None,
                model: None,
                config: HashMap::new(),
                purpose: None,
                transport: None,
                production: false,
                id: None,
            },
        )
        .await
        .expect("create channels row");

    install_store
        .create(CreateOrgInstallParams {
            channel_id: channel.record.id.clone(),
            channel_type: IRC_CHANNEL_TYPE.to_string(),
            platform_org_id: format!("{ergo_host}:{ergo_port}"),
            platform_base_url: None,
            access_token_enc: b"placeholder".to_vec(),
            org_id: DEFAULT_TENANT_ID.to_string(),
            installed_by_ah_user_id: "installer".to_string(),
            install_metadata: Some(serde_json::json!({
                "server_host": ergo_host,
                "server_port": ergo_port,
                "use_tls": false,
                "bot_nick": bot_nick,
                "bot_realname": bot_nick,
                "sasl_username": sasl_user,
                "sasl_password": sasl_pass,
                "join_channels": join_channels,
            })),
            enterprise_id: None,
        })
        .await
        .expect("create chat_org_installs row");
}

// ---------------------------------------------------------------------------
// Per-adapter state
// ---------------------------------------------------------------------------

/// Shared state stashed in `ChatMatrixContext::mock_client` so helper
/// methods can downcast + reach the ergo fixture + the alice session.
pub struct IrcMatrixState {
    pub ergo: ErgoFixture,
    pub alice_nick: String,
    pub channel_name: String,
    /// Alice's IRC session.  Wrapped in a tokio mutex so multiple
    /// helper calls (push_bare_connect / push_picker_selection /
    /// read_outbound_bodies) can serialize without blocking the runtime.
    pub alice: TokioMutex<Option<RawIrcSession>>,
    /// CTRL flag — true once the bot is observed in #testroom via
    /// `353 NAMES`.  Set the first time `push_bare_connect` runs so the
    /// reply path is ready.
    pub joined: TokioMutex<bool>,
}

/// IRC matrix adapter.  Single-instance — each `setup_install_for_flow_b`
/// call brings up its own ergo subprocess under a unique nick + channel
/// suffix so multiple flows can run in the same process without
/// colliding.
pub struct IrcMatrixAdapter;

impl IrcMatrixAdapter {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait::async_trait]
impl ChatMatrixAdapter for IrcMatrixAdapter {
    fn channel_type(&self) -> &'static str {
        IRC_CHANNEL_TYPE
    }

    fn supports_flow_b(&self) -> bool {
        true
    }

    async fn setup_install_with_binding(
        &self,
        state: &mut ah_rest_server::state::AppState,
        workspace_id: &str,
    ) -> ChatMatrixContext {
        // The matrix harness's attention scenario doesn't drive IRC
        // (IRC's M3 scope is reconnect / flood-protection / supervisor;
        // the attention classifier lives at the dispatcher layer and is
        // covered by the per-network test).  Provide a minimal
        // implementation so the trait type-checks — the matrix tests
        // only exercise Flow B for IRC at M3.
        let _ = workspace_id;
        self.setup_install_for_flow_b(state, vec![]).await
    }

    async fn setup_install_for_flow_b(
        &self,
        state: &mut ah_rest_server::state::AppState,
        workspaces: Vec<(String, String)>,
    ) -> ChatMatrixContext {
        // Suffix every per-test-instance name so concurrent matrix
        // tests don't collide on ergo's account registry.
        let suffix = SUFFIX_SEED.fetch_add(1, Ordering::SeqCst);
        let bot_nick = format!("{BOT_NICK}{suffix}");
        let alice_nick = format!("ahmatrixalice{suffix}");
        let alice_pass = format!("alicepass{suffix}1");
        let channel_name = format!("#ahmatrix{suffix}");

        // Start ergo + register both accounts.
        let ergo = ErgoFixture::start().await;
        ergo.register_account(&bot_nick, BOT_PASSWORD).await.expect("register bot");
        ergo.register_account(&alice_nick, &alice_pass).await.expect("register alice");

        let host = "127.0.0.1";
        let port = ergo.tcp_port();

        seed_irc_install(
            state.channel_store.as_ref(),
            state.chat_org_installs.as_ref(),
            host,
            port,
            &bot_nick,
            &bot_nick,
            BOT_PASSWORD,
            vec![channel_name.clone()],
        )
        .await;

        // Pre-bind alice's nick to an AH user so the bare /connect
        // dispatcher recognizes her.
        let ah_user_id = format!("ah-user-matrix-irc-{suffix}");
        state
            .chat_bindings
            .upsert(
                IRC_CHANNEL_TYPE,
                &alice_nick,
                &alice_nick,
                DEFAULT_TENANT_ID,
                &ah_user_id,
            )
            .await
            .expect("pre-bind alice");

        // Wire the production IRC dispatcher with the workspace list
        // the matrix scenario supplied.
        let choices: Vec<WorkspaceChoice> = workspaces
            .into_iter()
            .map(|(workspace_id, display_name)| WorkspaceChoice {
                org_id: DEFAULT_TENANT_ID.to_string(),
                workspace_id,
                display_name,
            })
            .collect();
        let workspace_list: Arc<dyn WorkspaceListLookup> = Arc::new(FixedWorkspaceList { choices });

        let inner_scripted = ScriptedIrcDispatcher::new("inner-bound-reply");
        let dispatcher = ProductionIrcDispatcher::new(
            state.chat_bindings.clone(),
            state.chat_room_bindings.clone(),
            state.start_token_signer.clone(),
            state.start_token_seen.clone() as Arc<dyn JtiSeenSet>,
            state.chat_picker_state.clone(),
            inner_scripted,
        )
        .with_workspace_list(workspace_list);
        state.irc_dispatcher = Some(Arc::new(dispatcher));

        // Touch the user-bind scope so the import doesn't warn (the
        // matrix Flow B scenario doesn't exercise bind directly — the
        // user is pre-bound above — but the scope import documents
        // intent).
        let _ = CHAT_USER_BIND_SCOPE;

        let shared = Arc::new(IrcMatrixState {
            ergo,
            alice_nick: alice_nick.clone(),
            channel_name: channel_name.clone(),
            alice: TokioMutex::new(None),
            joined: TokioMutex::new(false),
        });

        let platform_chat_id = format!("{host}:{port}{channel_name}");

        let mut extras = HashMap::new();
        extras.insert("ah_user_id".to_string(), ah_user_id);
        extras.insert("bot_nick".to_string(), bot_nick.clone());
        extras.insert("alice_pass".to_string(), alice_pass.clone());
        extras.insert("ergo_addr".to_string(), format!("{host}:{port}"));
        extras.insert("channel_name".to_string(), channel_name.clone());

        ChatMatrixContext {
            channel_type: IRC_CHANNEL_TYPE.to_string(),
            install_id: format!("irc-matrix-{suffix}"),
            platform_chat_or_project_id: platform_chat_id,
            platform_user_id: alice_nick,
            mock_client: shared as Arc<dyn std::any::Any + Send + Sync>,
            mock_client_secondary: None,
            signing_secret: String::new(),
            webhook_secret: String::new(),
            workspace_id: String::new(),
            extras,
        }
    }

    async fn push_bare_connect(
        &self,
        _addr: SocketAddr,
        ctx: &ChatMatrixContext,
    ) -> anyhow::Result<()> {
        let shared = downcast_shared(ctx)?;
        let ergo_addr = ctx
            .extras
            .get("ergo_addr")
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("missing ergo_addr"))?;
        let alice_pass = ctx
            .extras
            .get("alice_pass")
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("missing alice_pass"))?;
        let bot_nick = ctx
            .extras
            .get("bot_nick")
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("missing bot_nick"))?;

        // First call: connect alice, JOIN the channel, wait for the
        // bot to appear in NAMES.  Subsequent calls reuse the session.
        let mut alice_guard = shared.alice.lock().await;
        let mut joined_guard = shared.joined.lock().await;
        if alice_guard.is_none() {
            let mut alice = RawIrcSession::connect(&ergo_addr).await;
            alice
                .handshake(&shared.alice_nick, Some((&shared.alice_nick, &alice_pass)))
                .await;
            alice.write_line(&format!("JOIN {}", shared.channel_name)).await;

            // Wait up to 8s for proof that the supervisor's worker has
            // JOINed: the `353 NAMES` reply to alice's JOIN lists the bot
            // when the bot joined first, and the bot's own `JOIN` reaches
            // alice when it joins after her (the server sends NAMES once,
            // at alice's join, so waiting for it alone races the bot).
            let deadline = std::time::Instant::now() + Duration::from_secs(8);
            let bot_join_prefix = format!(":{bot_nick}!");
            let mut saw_bot = false;
            while std::time::Instant::now() < deadline {
                let Some(line) = alice.read_line().await else {
                    continue;
                };
                respond_ping_if_any(&line, &mut alice.writer).await;
                let names_list_the_bot = line.contains(" 353 ")
                    && line.contains(&shared.channel_name)
                    && line.contains(&bot_nick);
                let bot_joined = line.starts_with(&bot_join_prefix)
                    && line.contains(" JOIN ")
                    && line.contains(&shared.channel_name);
                if names_list_the_bot || bot_joined {
                    saw_bot = true;
                    break;
                }
            }
            if !saw_bot {
                anyhow::bail!(
                    "bot {bot_nick} did not appear in NAMES for {} within 8s",
                    shared.channel_name
                );
            }
            *joined_guard = true;
            *alice_guard = Some(alice);
        }
        drop(joined_guard);
        let alice = alice_guard.as_mut().expect("alice session present");
        // Send the bare /connect.  The dispatcher PMs alice with the
        // picker — the scenario harvests those PMs via
        // `read_outbound_bodies`.
        alice.privmsg(&shared.channel_name, &format!("{bot_nick}: /connect")).await;
        // Give the bot up to 6s to PM the picker back.  We accumulate
        // into `alice.buffered` so `read_outbound_bodies` can scan.
        let deadline = std::time::Instant::now() + Duration::from_secs(6);
        alice.drain_until(deadline).await;
        Ok(())
    }

    async fn push_picker_selection(
        &self,
        _addr: SocketAddr,
        ctx: &ChatMatrixContext,
        index: usize,
    ) -> anyhow::Result<()> {
        let shared = downcast_shared(ctx)?;
        let bot_nick = ctx
            .extras
            .get("bot_nick")
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("missing bot_nick"))?;
        let mut alice_guard = shared.alice.lock().await;
        let alice = alice_guard
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("alice session not yet open"))?;
        alice.privmsg(&bot_nick, &format!("/connect {index}")).await;
        // Drain up to 5s so the binding completes + the confirmation
        // PM lands.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        alice.drain_until(deadline).await;
        Ok(())
    }

    async fn read_outbound_bodies(&self, ctx: &ChatMatrixContext) -> Vec<String> {
        let Ok(shared) = downcast_shared(ctx) else {
            return Vec::new();
        };
        let bot_nick = match ctx.extras.get("bot_nick") {
            Some(n) => n.clone(),
            None => return Vec::new(),
        };
        let guard = shared.alice.lock().await;
        let Some(ref alice) = *guard else {
            return Vec::new();
        };
        // The bot's PMs back to alice look like:
        //   :bot_nick!ident@host PRIVMSG alice :body
        // Extract the body for any PRIVMSG addressed to alice (the
        // picker is delivered as a sequence of PMs) OR back into the
        // channel (the confirmation reply after /connect N).
        let prefix = format!(":{}!", bot_nick);
        let pm_target = format!(" PRIVMSG {} :", shared.alice_nick);
        let chan_target = format!(" PRIVMSG {} :", shared.channel_name);
        alice
            .buffered
            .iter()
            .filter(|l| l.starts_with(&prefix))
            .filter_map(|l| {
                if let Some(idx) = l.find(&pm_target) {
                    Some(l[idx + pm_target.len()..].to_string())
                } else {
                    l.find(&chan_target).map(|idx| l[idx + chan_target.len()..].to_string())
                }
            })
            .collect()
    }
}

fn downcast_shared(ctx: &ChatMatrixContext) -> anyhow::Result<Arc<IrcMatrixState>> {
    ctx.mock_client
        .clone()
        .downcast::<IrcMatrixState>()
        .map_err(|_| anyhow::anyhow!("irc matrix shared-state downcast failed"))
}
