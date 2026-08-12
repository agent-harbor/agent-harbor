// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! IRC-Channel M1 integration tests.
//!
//! Three verification entries from the spec land here:
//!
//! - `irc_m1_ergo_inbound_to_outbound` — boot AH against a real
//!   `ergo` subprocess; seed a `chat_org_installs` row pointing at
//!   ergo's address with SASL credentials; the AH server's
//!   `IrcGatewaySupervisor` connects, authenticates, JOINs
//!   `#testroom`; a SECOND raw TCP connection (acting as user "alice")
//!   joins the same channel + sends "ahbot: hello"; the scripted
//!   dispatcher records one inbound; the bot's reply lands in
//!   alice's connection.
//! - `irc_m1_pm_inbound_to_outbound` — as above but the message is a
//!   PM directly to the bot's nick.
//! - `irc_m1_mention_detection` — table-driven unit test over the
//!   mention parser.

#![allow(clippy::too_many_lines)]

mod irc_fixtures;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use ah_bot_manager::{
    ChannelStore, ChatOrgInstallStore, CreateChannelParams, CreateOrgInstallParams,
    IRC_CHANNEL_TYPE,
};
use ah_local_db::{DEFAULT_TENANT_ID, TenantContext};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::irc_inbound::{ScriptedIrcDispatcher, is_channel_mention};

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
    let p = std::env::temp_dir().join(format!("ah_irc_m1_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}

// ---------------------------------------------------------------------------
// Raw IRC client for the "alice" side of the round-trip
// ---------------------------------------------------------------------------

/// A minimal IRC client used by the integration tests to script
/// alice's interactions: connect, register an account (or skip), JOIN,
/// PRIVMSG, and read events from the server.  Hand-rolled to keep the
/// dependency surface tiny.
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

    /// Drive the SASL PLAIN registration + handshake.  When
    /// `sasl_creds` is `Some((user, pass))`, we negotiate CAP REQ
    /// :sasl and AUTHENTICATE.  Otherwise we just NICK + USER and read
    /// past `001 RPL_WELCOME`.
    async fn handshake(&mut self, nick: &str, sasl_creds: Option<(&str, &str)>) {
        self.write_line("CAP LS 302").await;
        self.write_line(&format!("NICK {nick}")).await;
        self.write_line(&format!("USER {nick} 0 * :{nick}")).await;
        if let Some((user, pass)) = sasl_creds {
            self.write_line("CAP REQ :sasl").await;
            // Wait for ACK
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
            // Wait for `AUTHENTICATE +`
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
            // Wait for 903 SASLSUCCESS or 904/905/906/907 failure.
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
        // Wait for 001 RPL_WELCOME.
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

    /// Read lines until one matches `pred`, or the deadline elapses.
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
}

async fn respond_ping_if_any(line: &str, writer: &mut WriteHalf<TcpStream>) {
    if let Some(rest) = line.strip_prefix("PING ") {
        let token = rest.trim_start_matches(':');
        let _ = writer.write_all(format!("PONG :{token}\r\n").as_bytes()).await;
        let _ = writer.flush().await;
    }
}

// ---------------------------------------------------------------------------
// Install seeding
// ---------------------------------------------------------------------------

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

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

const BOT_NICK: &str = "ahbot";
const BOT_PASSWORD: &str = "botpass1";

#[tokio::test(flavor = "multi_thread")]
async fn irc_m1_ergo_inbound_to_outbound() {
    let _ = tracing_subscriber::fmt::try_init();

    let ergo = ErgoFixture::start().await;
    let host = "127.0.0.1";
    let port = ergo.tcp_port();

    // Pre-register the bot's SASL account on ergo so the supervisor
    // can SASL-PLAIN authenticate as it.
    ergo.register_account(BOT_NICK, BOT_PASSWORD).await.expect("register ahbot");

    // Pre-register alice — only needed because Flow B of the test
    // exercises SASL on the alice side too (so JOIN echoes carry an
    // `account=alice` tag).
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

    let dispatcher = ScriptedIrcDispatcher::new("ack — irc-channel m1 scripted reply");
    state.irc_dispatcher = Some(dispatcher.clone());

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // Open alice's connection, join #testroom, and confirm the bot is
    // in the channel through either ordering-dependent membership event.
    let mut alice = RawIrcSession::connect(&ergo.tcp_addr()).await;
    alice.handshake("alice", Some(("alice", "alicepass1"))).await;
    alice.write_line("JOIN #testroom").await;

    // Wait up to 5s for the bot's membership to become observable.
    let membership_deadline = std::time::Instant::now() + Duration::from_secs(5);
    let membership_line = alice
        .wait_for_line(membership_deadline, |line| {
            line_confirms_channel_member(line, "#testroom", BOT_NICK)
        })
        .await;
    assert!(
        membership_line.is_some(),
        "bot membership in alice's #testroom must be observable within 5s — \
         confirms the supervisor's worker connected + joined"
    );

    // Now send the channel-mention.
    alice.privmsg("#testroom", "ahbot: hello").await;

    // Wait up to 5s for the dispatcher to record the inbound AND for
    // alice's connection to observe the bot's PRIVMSG reply.
    let reply_deadline = std::time::Instant::now() + Duration::from_secs(5);
    let reply_line = alice
        .wait_for_line(reply_deadline, |line| {
            line.contains(&format!(":{BOT_NICK}!")) && line.contains(" PRIVMSG #testroom :")
        })
        .await;

    let inbounds = dispatcher.seen();
    assert!(
        !inbounds.is_empty(),
        "scripted dispatcher must record at least one inbound after alice's mention"
    );
    assert!(
        inbounds.iter().any(|m| m.body == "ahbot: hello"
            && m.reply_target == "#testroom"
            && m.sender_nick == "alice"),
        "expected inbound (body=\"ahbot: hello\", reply_target=\"#testroom\", sender=\"alice\"); got {:?}",
        inbounds
    );
    assert!(
        reply_line.is_some(),
        "alice's connection must observe the bot's PRIVMSG reply within 5s"
    );
    let reply_line = reply_line.unwrap();
    assert!(
        reply_line.contains("ack — irc-channel m1 scripted reply"),
        "reply must carry the scripted body; got: {reply_line}"
    );

    serve.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn irc_m1_pm_inbound_to_outbound() {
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
        vec![], // No channel join — this test is PM-only.
    )
    .await;

    let dispatcher = ScriptedIrcDispatcher::new("pm-ack");
    state.irc_dispatcher = Some(dispatcher.clone());

    let server = Server::with_state(config, state.clone()).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });

    // Brief wait for the supervisor's worker to finish its IRC
    // handshake.  We can't observe a JOIN echo here (the PM test
    // doesn't bind to a channel) so we poll for the bot's nick being
    // visible via ISON.
    let mut alice = RawIrcSession::connect(&ergo.tcp_addr()).await;
    alice.handshake("alice", Some(("alice", "alicepass1"))).await;

    // Poll ISON until the bot appears.
    let bot_ready_deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut bot_ready = false;
    while std::time::Instant::now() < bot_ready_deadline {
        alice.write_line(&format!("ISON {BOT_NICK}")).await;
        let resp = alice
            .wait_for_line(
                std::time::Instant::now() + Duration::from_millis(500),
                |line| line.contains(" 303 "),
            )
            .await;
        if let Some(line) = resp {
            if line.contains(BOT_NICK) {
                bot_ready = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(
        bot_ready,
        "bot nick must be visible on the network within 5s"
    );

    alice.privmsg(BOT_NICK, "hello bot, this is a PM").await;

    let reply_deadline = std::time::Instant::now() + Duration::from_secs(5);
    let reply_line = alice
        .wait_for_line(reply_deadline, |line| {
            line.contains(&format!(":{BOT_NICK}!")) && line.contains(" PRIVMSG alice :")
        })
        .await;

    let inbounds = dispatcher.seen();
    assert!(
        !inbounds.is_empty(),
        "scripted dispatcher must record at least one inbound after alice's PM"
    );
    let pm = inbounds
        .iter()
        .find(|m| m.body == "hello bot, this is a PM")
        .expect("must observe alice's exact PM body");
    assert_eq!(
        pm.reply_target, "alice",
        "PM reply target must be the sender's nick (not a channel)"
    );
    assert_eq!(pm.sender_nick, "alice");

    assert!(
        reply_line.is_some(),
        "alice's connection must observe the bot's PRIVMSG reply within 5s"
    );
    let reply_line = reply_line.unwrap();
    assert!(
        reply_line.contains("pm-ack"),
        "reply must carry the scripted body; got: {reply_line}"
    );

    serve.abort();
}

/// Table-driven test of the mention parser.
#[test]
fn irc_m1_mention_detection() {
    let bot = "agentbot";

    // Positive cases: bot mentioned at the start with one of the
    // accepted separators (`:`, `,`, ` `, `\t`, EOL) or the IRC
    // convention's `@` prefix.
    let positives = [
        "agentbot: foo",
        "agentbot, foo",
        "agentbot foo",
        "agentbot\tfoo",
        "agentbot",
        "@agentbot foo",
        "@agentbot",
        "AGENTBOT: foo",   // case-insensitive
        "  agentbot: foo", // leading whitespace OK
    ];
    for body in positives {
        assert!(is_channel_mention(body, bot), "expected mention: {body:?}",);
    }

    // Negative cases: bot is NOT at the start, or the prefix is part
    // of a longer word.
    let negatives = [
        "hello agentbot",     // not at start
        "say hi to agentbot", // not at start
        "agentbotty: foo",    // longer word
        "agentbot2",          // bare alphanumeric extension
        "",                   // empty body
        "  ",                 // whitespace only
    ];
    for body in negatives {
        assert!(
            !is_channel_mention(body, bot),
            "expected NOT a mention: {body:?}",
        );
    }

    // Empty bot nick never matches.
    assert!(!is_channel_mention("agentbot: foo", ""));
}
