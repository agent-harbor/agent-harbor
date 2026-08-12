// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! IRC-Channel M2 integration tests.
//!
//! Five verification entries from `specs/Public/IRC-Channel.milestones.org`:
//!
//! 1. `irc_install_validates_sasl` — POST `/api/v1/chat/irc/install`
//!    opens a real TCP connection + runs SASL PLAIN against the
//!    ergo subprocess.  Valid creds → 200 + row inserted; invalid →
//!    400 with `"SASL authentication failed"`, no row.
//! 2. `irc_user_bind_via_pm_token` — Alice PMs the bot `/bind <token>`;
//!    the dispatcher consumes the token + inserts
//!    `chat_user_bindings` keyed by her nick; the bot PMs back a
//!    confirmation.
//! 3. `irc_channel_flow_a_token_bind` — Alice INVITEs the bot to
//!    `#testroom` + says "ahbot: /connect <project-token>"; the
//!    dispatcher consumes the token + inserts `chat_room_bindings`
//!    with `platform_chat_id="<server>#testroom"`.
//! 4. `irc_channel_flow_b_workspace_picker` — Bound alice says
//!    "ahbot: /connect" bare; the bot PMs her a numbered picker; she
//!    PMs "/connect 2"; the binding is inserted for workspace 2.
//! 5. `irc_unbound_sender_dropped_in_channel` — Unbound bob says
//!    "ahbot: hello" in `#testroom`; no agent dispatch, no PRIVMSG
//!    reply in the channel.  Bob's PM gets the bind hint instead.

#![allow(clippy::too_many_lines)]

mod irc_fixtures;

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

// `wait_for` removed — every test in this file polls inline via
// `wait_for_line` / `drain_until` from the raw IRC session helper.

use ah_bot_manager::{
    CHAT_PROJECT_BIND_SCOPE, CHAT_USER_BIND_SCOPE, ChannelStore, ChatBindingStore,
    ChatOrgInstallStore, ChatRoomBindingStore, CreateChannelParams, CreateOrgInstallParams,
    IRC_CHANNEL_TYPE, JtiSeenSet, StartTokenClaims, StartTokenSigner,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::Server;
use ah_rest_server::channel_inbound::{PickerState, WorkspaceChoice, WorkspaceListLookup};
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::irc_inbound::{
    IRC_BIND_HINT, IRC_BIND_SUCCESS_PREFIX, IRC_CONNECT_SUCCESS_PREFIX, ProductionIrcDispatcher,
    ScriptedIrcDispatcher,
};

use irc_fixtures::{ErgoFixture, line_confirms_channel_member};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};
use tokio::net::TcpStream;

// ---------------------------------------------------------------------------
// Test isolation helpers
// ---------------------------------------------------------------------------

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_irc_m2_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}

// ---------------------------------------------------------------------------
// Raw IRC client (lifted with minor tweaks from irc_m1.rs)
// ---------------------------------------------------------------------------

struct RawIrcSession {
    writer: WriteHalf<TcpStream>,
    reader: BufReader<ReadHalf<TcpStream>>,
}

impl RawIrcSession {
    async fn connect(addr: &str) -> Self {
        let stream = TcpStream::connect(addr).await.expect("connect ergo");
        let _ = stream.set_nodelay(true);
        let (r, w) = tokio::io::split(stream);
        Self {
            writer: w,
            reader: BufReader::new(r),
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

    async fn wait_for_line<F>(
        &mut self,
        deadline: std::time::Instant,
        mut pred: F,
    ) -> Option<String>
    where
        F: FnMut(&str) -> bool,
    {
        while std::time::Instant::now() < deadline {
            let Some(line) = self.read_line().await else {
                continue;
            };
            respond_ping_if_any(&line, &mut self.writer).await;
            if pred(&line) {
                return Some(line);
            }
        }
        None
    }

    /// Collect every line until the deadline.  Useful for assertions
    /// that need to inspect the bot's full traffic.
    async fn drain_until(&mut self, deadline: std::time::Instant) -> Vec<String> {
        let mut lines = Vec::new();
        while std::time::Instant::now() < deadline {
            let Some(line) = self.read_line().await else {
                continue;
            };
            respond_ping_if_any(&line, &mut self.writer).await;
            lines.push(line);
        }
        lines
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
// Install seeding (mirrors the M1 helper but keyed on M2's bot creds)
// ---------------------------------------------------------------------------

const BOT_NICK: &str = "ahbot";
const BOT_PASSWORD: &str = "botpass1";

/// Verifies membership readiness accepts both IRC event orderings.
///
/// @tag irc
/// @tag regression
#[test]
fn channel_membership_accepts_names_and_late_join() {
    assert!(line_confirms_channel_member(
        ":ah.test.local 353 bob = #TESTROOM :@AhBoT bob",
        "#testroom",
        BOT_NICK,
    ));
    assert!(line_confirms_channel_member(
        ":AHBOT!ahbot@localhost JOIN :#TESTROOM",
        "#testroom",
        BOT_NICK,
    ));
}

/// Verifies membership readiness requires an exact nick and channel match.
///
/// @tag irc
/// @tag regression
#[test]
fn channel_membership_rejects_lookalikes_and_other_channels() {
    assert!(!line_confirms_channel_member(
        ":ah.test.local 353 bob = #testroom :ahbot-helper bob",
        "#testroom",
        BOT_NICK,
    ));
    assert!(!line_confirms_channel_member(
        ":ah.test.local 353 bob = #other :ahbot bob",
        "#testroom",
        BOT_NICK,
    ));
    assert!(!line_confirms_channel_member(
        ":ahbot!ahbot@localhost JOIN :#other",
        "#testroom",
        BOT_NICK,
    ));
}

// reason: this test seed helper aggregates the IRC install fixture
// inputs; collapsing them into a struct would just duplicate the
// fields without simplifying the call sites.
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

/// Workspace lookup that returns a fixed list.  Tests inject this so
/// the picker has known choices regardless of any other state.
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
// 1. irc_install_validates_sasl
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn irc_install_validates_sasl() {
    let _ = tracing_subscriber::fmt::try_init();

    let ergo = ErgoFixture::start().await;
    let host = "127.0.0.1";
    let port = ergo.tcp_port();

    ergo.register_account(BOT_NICK, BOT_PASSWORD).await.expect("register ahbot");

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    // Good credentials → 200 + row.
    let good = serde_json::json!({
        "org_id": DEFAULT_TENANT_ID,
        "server_host": host,
        "server_port": port,
        "use_tls": false,
        "sasl_username": BOT_NICK,
        "sasl_password": BOT_PASSWORD,
        "bot_nick": BOT_NICK,
        "bot_realname": "Agent Harbor Bot",
    });
    let resp = http
        .post(format!("{base}/api/v1/chat/irc/install"))
        .json(&good)
        .send()
        .await
        .expect("send install");
    assert_eq!(resp.status(), 200, "good creds must yield 200");
    let body: serde_json::Value = resp.json().await.expect("install response json");
    let install_id = body["install_id"].as_i64().expect("install_id");
    assert!(install_id > 0, "install_id must be positive");

    // Row inserted with encrypted password.
    let installs = state
        .chat_org_installs
        .list_active_by_channel_type(IRC_CHANNEL_TYPE)
        .await
        .expect("list installs");
    assert_eq!(installs.len(), 1, "expect one install row");
    let metadata = installs[0].metadata_json();
    assert!(
        metadata.get("sasl_password_enc_ciphertext").is_some(),
        "metadata must carry encrypted SASL password ciphertext"
    );
    assert!(
        metadata.get("sasl_password_enc_nonce").is_some(),
        "metadata must carry encrypted SASL password nonce"
    );

    // Bad credentials → 400 + no new row.
    let bad = serde_json::json!({
        "org_id": DEFAULT_TENANT_ID,
        "server_host": host,
        "server_port": port,
        "use_tls": false,
        "sasl_username": BOT_NICK,
        "sasl_password": "wrong-password",
        "bot_nick": BOT_NICK,
        "bot_realname": "Agent Harbor Bot",
    });
    let resp = http
        .post(format!("{base}/api/v1/chat/irc/install"))
        .json(&bad)
        .send()
        .await
        .expect("send install bad");
    assert_eq!(resp.status(), 400, "wrong password must yield 400");
    let body_text = resp.text().await.expect("body text");
    assert!(
        body_text.contains("SASL authentication failed"),
        "400 body must mention 'SASL authentication failed'; got {body_text}"
    );
    let installs = state
        .chat_org_installs
        .list_active_by_channel_type(IRC_CHANNEL_TYPE)
        .await
        .expect("list installs after bad");
    assert_eq!(
        installs.len(),
        1,
        "no new row may be created on a failed install"
    );

    serve.abort();
}

// ---------------------------------------------------------------------------
// Shared production-dispatcher setup for tests 2 / 3 / 4 / 5
// ---------------------------------------------------------------------------

struct DispatcherWiring {
    dispatcher: ProductionIrcDispatcher,
    inner_scripted: Arc<ScriptedIrcDispatcher>,
}

/// Build a production dispatcher wired to the state's stores +
/// signer.  The inner dispatcher is a scripted dispatcher that
/// replies with `inner_reply` for bound senders.
fn build_dispatcher(
    chat_bindings: Arc<ChatBindingStore>,
    chat_room_bindings: Arc<ChatRoomBindingStore>,
    signer: Arc<StartTokenSigner>,
    seen: Arc<dyn JtiSeenSet>,
    picker_state: PickerState,
    inner_reply: &str,
) -> DispatcherWiring {
    let inner_scripted = ScriptedIrcDispatcher::new(inner_reply);
    let dispatcher = ProductionIrcDispatcher::new(
        chat_bindings,
        chat_room_bindings,
        signer,
        seen,
        picker_state,
        inner_scripted.clone(),
    );
    DispatcherWiring {
        dispatcher,
        inner_scripted,
    }
}

// ---------------------------------------------------------------------------
// 2. irc_user_bind_via_pm_token
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn irc_user_bind_via_pm_token() {
    let _ = tracing_subscriber::fmt::try_init();

    let ergo = ErgoFixture::start().await;
    let host = "127.0.0.1";
    let port = ergo.tcp_port();

    ergo.register_account(BOT_NICK, BOT_PASSWORD).await.expect("register ahbot");
    ergo.register_account("alice", "alicepass1").await.expect("register alice");

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    seed_irc_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        host,
        port,
        BOT_NICK,
        BOT_NICK,
        BOT_PASSWORD,
        vec![],
    )
    .await;

    // Mint a user-bind token directly via the signer (the WebUI route
    // is exercised separately via the chat_onboarding tests).
    let now = chrono::Utc::now().timestamp();
    let claims = StartTokenClaims {
        network: "irc".to_string(),
        org_id: DEFAULT_TENANT_ID.to_string(),
        ah_user_id: "ah-user-alice".to_string(),
        scope: CHAT_USER_BIND_SCOPE.to_string(),
        exp: now + 600,
        iat: now,
        jti: ah_bot_manager::fresh_jti(),
        bot_channel_id: None,
        workspace_id: None,
    };
    let token = state.start_token_signer.sign(&claims).expect("sign");

    // Wire production dispatcher.
    let wiring = build_dispatcher(
        state.chat_bindings.clone(),
        state.chat_room_bindings.clone(),
        state.start_token_signer.clone(),
        state.start_token_seen.clone() as Arc<dyn JtiSeenSet>,
        state.chat_picker_state.clone(),
        "inner-bound-reply",
    );
    state.irc_dispatcher = Some(Arc::new(wiring.dispatcher));

    let chat_bindings = state.chat_bindings.clone();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // Connect alice; PM the bot `/bind <token>`.
    let mut alice = RawIrcSession::connect(&ergo.tcp_addr()).await;
    alice.handshake("alice", Some(("alice", "alicepass1"))).await;

    // Brief wait for the bot to register on the server.
    let ready_deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut ready = false;
    while std::time::Instant::now() < ready_deadline {
        alice.write_line(&format!("ISON {BOT_NICK}")).await;
        let line = alice
            .wait_for_line(
                std::time::Instant::now() + Duration::from_millis(500),
                |l| l.contains(" 303 "),
            )
            .await;
        if let Some(l) = line {
            if l.contains(BOT_NICK) {
                ready = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    assert!(ready, "bot must register within 5s");

    alice.privmsg(BOT_NICK, &format!("/bind {token}")).await;

    // Wait for the confirmation PRIVMSG.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let confirm = alice
        .wait_for_line(deadline, |line| {
            line.contains(&format!(":{BOT_NICK}!"))
                && line.contains(" PRIVMSG alice :")
                && line.contains(IRC_BIND_SUCCESS_PREFIX)
        })
        .await;
    assert!(confirm.is_some(), "bot must PM alice the bind confirmation");

    // Binding row inserted, keyed by alice's nick (no SASL account
    // tag on PM — ergo doesn't surface it through the default tag
    // negotiation here).
    let binding = chat_bindings.get_active(IRC_CHANNEL_TYPE, "alice").await.expect("get_active");
    assert!(binding.is_some(), "binding row must exist for alice");
    let binding = binding.unwrap();
    assert_eq!(binding.org_id, DEFAULT_TENANT_ID);
    assert_eq!(binding.ah_user_id, "ah-user-alice");

    serve.abort();
}

// ---------------------------------------------------------------------------
// 3. irc_channel_flow_a_token_bind
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn irc_channel_flow_a_token_bind() {
    let _ = tracing_subscriber::fmt::try_init();

    let ergo = ErgoFixture::start().await;
    let host = "127.0.0.1";
    let port = ergo.tcp_port();

    ergo.register_account(BOT_NICK, BOT_PASSWORD).await.expect("register ahbot");
    ergo.register_account("alice", "alicepass1").await.expect("register alice");

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    seed_irc_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        host,
        port,
        BOT_NICK,
        BOT_NICK,
        BOT_PASSWORD,
        vec!["#testroom".to_string()],
    )
    .await;

    // Mint a project-bind token.
    let workspace_id = "ws-acme-web";
    let now = chrono::Utc::now().timestamp();
    let claims = StartTokenClaims {
        network: "irc".to_string(),
        org_id: DEFAULT_TENANT_ID.to_string(),
        ah_user_id: "ah-user-alice".to_string(),
        scope: CHAT_PROJECT_BIND_SCOPE.to_string(),
        exp: now + 600,
        iat: now,
        jti: ah_bot_manager::fresh_jti(),
        bot_channel_id: None,
        workspace_id: Some(workspace_id.to_string()),
    };
    let token = state.start_token_signer.sign(&claims).expect("sign");

    let wiring = build_dispatcher(
        state.chat_bindings.clone(),
        state.chat_room_bindings.clone(),
        state.start_token_signer.clone(),
        state.start_token_seen.clone() as Arc<dyn JtiSeenSet>,
        state.chat_picker_state.clone(),
        "inner-bound-reply",
    );
    state.irc_dispatcher = Some(Arc::new(wiring.dispatcher));

    let chat_room_bindings = state.chat_room_bindings.clone();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let mut alice = RawIrcSession::connect(&ergo.tcp_addr()).await;
    alice.handshake("alice", Some(("alice", "alicepass1"))).await;
    alice.write_line("JOIN #testroom").await;

    // Wait for the bot to appear in the channel.
    let membership_deadline = std::time::Instant::now() + Duration::from_secs(5);
    let membership = alice
        .wait_for_line(membership_deadline, |line| {
            line_confirms_channel_member(line, "#testroom", BOT_NICK)
        })
        .await;
    assert!(
        membership.is_some(),
        "bot membership in #testroom must be observable within 5s"
    );

    // Send the /connect with the project-bind token.
    alice.privmsg("#testroom", &format!("{BOT_NICK}: /connect {token}")).await;

    let reply_deadline = std::time::Instant::now() + Duration::from_secs(5);
    let reply = alice
        .wait_for_line(reply_deadline, |line| {
            line.contains(&format!(":{BOT_NICK}!"))
                && line.contains(" PRIVMSG #testroom :")
                && line.contains(IRC_CONNECT_SUCCESS_PREFIX)
                && line.contains(workspace_id)
        })
        .await;
    assert!(
        reply.is_some(),
        "bot must PRIVMSG the channel-bind confirmation"
    );

    // Room binding row inserted.
    let platform_chat_id = format!("{host}:{port}#testroom");
    let binding = chat_room_bindings
        .get_active(IRC_CHANNEL_TYPE, &platform_chat_id)
        .await
        .expect("get_active");
    assert!(binding.is_some(), "room binding must exist");
    let binding = binding.unwrap();
    assert_eq!(binding.workspace_id, workspace_id);
    assert_eq!(binding.org_id, DEFAULT_TENANT_ID);

    serve.abort();
}

// ---------------------------------------------------------------------------
// 4. irc_channel_flow_b_workspace_picker
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn irc_channel_flow_b_workspace_picker() {
    let _ = tracing_subscriber::fmt::try_init();

    let ergo = ErgoFixture::start().await;
    let host = "127.0.0.1";
    let port = ergo.tcp_port();

    ergo.register_account(BOT_NICK, BOT_PASSWORD).await.expect("register ahbot");
    ergo.register_account("alice", "alicepass1").await.expect("register alice");

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    seed_irc_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        host,
        port,
        BOT_NICK,
        BOT_NICK,
        BOT_PASSWORD,
        vec!["#testroom".to_string()],
    )
    .await;

    // Pre-bind alice's nick to ah-user-alice so the dispatcher
    // recognizes her on bare /connect.
    let ah_user_alice = "ah-user-alice";
    state
        .chat_bindings
        .upsert(
            IRC_CHANNEL_TYPE,
            "alice",
            "alice",
            DEFAULT_TENANT_ID,
            ah_user_alice,
        )
        .await
        .expect("pre-bind alice");

    // Wire a workspace list with two choices.
    let choices = vec![
        WorkspaceChoice {
            org_id: DEFAULT_TENANT_ID.to_string(),
            workspace_id: "ws-acme-web".to_string(),
            display_name: "acme/web".to_string(),
        },
        WorkspaceChoice {
            org_id: DEFAULT_TENANT_ID.to_string(),
            workspace_id: "ws-acme-infra".to_string(),
            display_name: "acme/infra".to_string(),
        },
    ];
    let workspace_list: Arc<dyn WorkspaceListLookup> = Arc::new(FixedWorkspaceList {
        choices: choices.clone(),
    });

    let wiring = build_dispatcher(
        state.chat_bindings.clone(),
        state.chat_room_bindings.clone(),
        state.start_token_signer.clone(),
        state.start_token_seen.clone() as Arc<dyn JtiSeenSet>,
        state.chat_picker_state.clone(),
        "inner-bound-reply",
    );
    let inner_scripted = wiring.inner_scripted.clone();
    let _ = inner_scripted;
    let dispatcher_with_list = wiring.dispatcher.with_workspace_list(workspace_list);
    state.irc_dispatcher = Some(Arc::new(dispatcher_with_list));

    let chat_room_bindings = state.chat_room_bindings.clone();
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let mut alice = RawIrcSession::connect(&ergo.tcp_addr()).await;
    alice.handshake("alice", Some(("alice", "alicepass1"))).await;
    alice.write_line("JOIN #testroom").await;

    let membership_deadline = std::time::Instant::now() + Duration::from_secs(5);
    let membership = alice
        .wait_for_line(membership_deadline, |line| {
            line_confirms_channel_member(line, "#testroom", BOT_NICK)
        })
        .await;
    assert!(
        membership.is_some(),
        "bot membership in #testroom must be observable"
    );

    // Bare /connect in-channel — bot PMs the picker to alice.
    alice.privmsg("#testroom", &format!("{BOT_NICK}: /connect")).await;

    let picker_deadline = std::time::Instant::now() + Duration::from_secs(5);
    let lines = alice.drain_until(picker_deadline).await;

    // Filter to PRIVMSGs the bot sent us.
    let bot_pms: Vec<&str> = lines
        .iter()
        .filter(|l| l.contains(&format!(":{BOT_NICK}!")) && l.contains(" PRIVMSG alice :"))
        .map(|s| s.as_str())
        .collect();
    assert!(
        bot_pms.iter().any(|l| l.contains("acme/web")),
        "picker must list acme/web; got: {bot_pms:?}"
    );
    assert!(
        bot_pms.iter().any(|l| l.contains("acme/infra")),
        "picker must list acme/infra; got: {bot_pms:?}"
    );

    // Alice PMs back /connect 2.
    alice.privmsg(BOT_NICK, "/connect 2").await;

    let reply_deadline = std::time::Instant::now() + Duration::from_secs(5);
    let reply = alice
        .wait_for_line(reply_deadline, |line| {
            line.contains(&format!(":{BOT_NICK}!"))
                && line.contains(" PRIVMSG alice :")
                && line.contains(IRC_CONNECT_SUCCESS_PREFIX)
                && line.contains("ws-acme-infra")
        })
        .await;
    assert!(
        reply.is_some(),
        "bot must PM the bind confirmation for workspace 2 (acme/infra)"
    );

    let platform_chat_id = format!("{host}:{port}#testroom");
    let binding = chat_room_bindings
        .get_active(IRC_CHANNEL_TYPE, &platform_chat_id)
        .await
        .expect("get_active");
    assert!(binding.is_some(), "room binding must exist");
    let binding = binding.unwrap();
    assert_eq!(binding.workspace_id, "ws-acme-infra");

    serve.abort();
}

// ---------------------------------------------------------------------------
// 5. irc_unbound_sender_dropped_in_channel
// ---------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
async fn irc_unbound_sender_dropped_in_channel() {
    let _ = tracing_subscriber::fmt::try_init();

    let ergo = ErgoFixture::start().await;
    let host = "127.0.0.1";
    let port = ergo.tcp_port();

    ergo.register_account(BOT_NICK, BOT_PASSWORD).await.expect("register ahbot");
    ergo.register_account("bob", "bobpass1").await.expect("register bob");

    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let mut state =
        DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();

    seed_irc_install(
        state.channel_store.as_ref(),
        state.chat_org_installs.as_ref(),
        host,
        port,
        BOT_NICK,
        BOT_NICK,
        BOT_PASSWORD,
        vec!["#testroom".to_string()],
    )
    .await;

    let wiring = build_dispatcher(
        state.chat_bindings.clone(),
        state.chat_room_bindings.clone(),
        state.start_token_signer.clone(),
        state.start_token_seen.clone() as Arc<dyn JtiSeenSet>,
        state.chat_picker_state.clone(),
        "inner-bound-reply",
    );
    let inner_scripted = wiring.inner_scripted.clone();
    state.irc_dispatcher = Some(Arc::new(wiring.dispatcher));

    // Join before starting the AH server so this regression deterministically
    // exercises the valid ordering where Bob sees the bot's later JOIN event,
    // not a NAMES reply that already contains the bot.
    let mut bob = RawIrcSession::connect(&ergo.tcp_addr()).await;
    bob.handshake("bob", Some(("bob", "bobpass1"))).await;
    bob.write_line("JOIN #testroom").await;
    let bob_joined = bob
        .wait_for_line(std::time::Instant::now() + Duration::from_secs(5), |line| {
            ah_bot_manager::IrcMessage::parse(line).is_some_and(|message| {
                message.command == "366"
                    && message
                        .params
                        .get(1)
                        .is_some_and(|channel| channel.eq_ignore_ascii_case("#testroom"))
            })
        })
        .await;
    assert!(
        bob_joined.is_some(),
        "bob must join #testroom before AH starts"
    );

    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    let membership_deadline = std::time::Instant::now() + Duration::from_secs(5);
    let membership = bob
        .wait_for_line(membership_deadline, |line| {
            line_confirms_channel_member(line, "#testroom", BOT_NICK)
        })
        .await;
    assert!(
        membership.is_some(),
        "bot membership in #testroom must be observable"
    );

    // Bob is NOT bound — channel mention must be dropped silently.
    bob.privmsg("#testroom", &format!("{BOT_NICK}: hello")).await;

    // Wait ~2s and assert no bot PRIVMSG arrives in the channel.
    let quiet_until = std::time::Instant::now() + Duration::from_secs(2);
    let lines = bob.drain_until(quiet_until).await;
    let stray_channel_msg = lines
        .iter()
        .find(|l| l.contains(&format!(":{BOT_NICK}!")) && l.contains(" PRIVMSG #testroom :"));
    assert!(
        stray_channel_msg.is_none(),
        "bot must NOT reply in the channel for an unbound sender; got: {stray_channel_msg:?}"
    );
    // And the inner scripted dispatcher must NOT have observed any
    // inbound — the production dispatcher dropped before calling it.
    assert!(
        inner_scripted.seen().is_empty(),
        "inner dispatcher must not have observed the unbound channel mention; got: {:?}",
        inner_scripted.seen()
    );

    // Now bob PMs the bot — should get the bind hint back.
    bob.privmsg(BOT_NICK, "hello there").await;

    let hint_deadline = std::time::Instant::now() + Duration::from_secs(5);
    let hint = bob
        .wait_for_line(hint_deadline, |line| {
            line.contains(&format!(":{BOT_NICK}!"))
                && line.contains(" PRIVMSG bob :")
                && line.contains("not yet bound")
        })
        .await;
    assert!(
        hint.is_some(),
        "unbound PM must receive the bind hint reply; expected substring `not yet bound`"
    );
    let hint = hint.unwrap();
    assert!(
        hint.contains("/bind"),
        "bind hint must mention `/bind`; got: {hint}"
    );
    // Touch IRC_BIND_HINT so the import doesn't warn on unused even
    // when the hint substring assertion path is short-circuit.
    let _ = IRC_BIND_HINT;

    serve.abort();
}
