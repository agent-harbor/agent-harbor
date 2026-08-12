// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! ergo IRC server test fixture — spawns a real `ergo` Go subprocess
//! for the IRC-Channel M1 integration tests.
//!
//! ## Why a real subprocess
//!
//! Per the IRC-Channel spec there is intentionally NO `MockIrcApiClient`.
//! Every M1 integration test runs against a real ergo instance: real
//! TCP, real RFC 1459 / IRCv3 wire format, real SASL PLAIN handshake.
//! Mirrors the Mailpit-real-server pattern from Email-Channel M1.
//!
//! ## ergo availability
//!
//! The fixture looks for the `ergo` binary on `PATH` via `which`.  When
//! absent, it `panic!`s with a clear install hint — tests are NOT
//! skipped when ergo is missing.  Install via:
//!
//! - Nix: enter the ah devshell (`ergochat` is included in
//!   `nix/devshell.nix`).
//! - macOS: `brew install ergo` (community formula) or download from
//!   <https://github.com/ergochat/ergo/releases>.
//! - Linux: the upstream tarball at
//!   <https://github.com/ergochat/ergo/releases>.
//!
//! ## What this fixture exposes
//!
//! - [`ErgoFixture::start().await`] — spawns the subprocess on a
//!   dynamic port; waits for the TCP listener to accept connections
//!   (cap 10 s).
//! - [`ErgoFixture::tcp_addr()`] — `127.0.0.1:<port>`.
//! - [`ErgoFixture::register_account()`] — drives the IRCv3 `REGISTER`
//!   command in a short-lived auxiliary connection so the bot has an
//!   account to SASL-auth against.
//! - Drop kills the subprocess.

#![allow(dead_code)]

use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

use ah_bot_manager::IrcMessage;

/// Return whether an IRC line proves that `nick` is present in `channel`.
///
/// IRC reports channel membership in two ordering-dependent ways: a client
/// joining after `nick` sees `nick` in its `353` NAMES reply, while a client
/// already in the channel sees `nick`'s subsequent `JOIN`. Tests must accept
/// both events or they turn asynchronous worker startup into a race.
pub fn line_confirms_channel_member(line: &str, channel: &str, nick: &str) -> bool {
    let Some(message) = IrcMessage::parse(line) else {
        return false;
    };

    match message.command.as_str() {
        "353" => {
            // RPL_NAMREPLY is `<client> <symbol> <channel> :<members>`.
            // Match the protocol-defined channel slot so an unrelated
            // parameter cannot make a reply for another channel pass.
            message.params.get(2).is_some_and(|listed| listed.eq_ignore_ascii_case(channel))
                && message.params.last().is_some_and(|members| {
                    members.split_ascii_whitespace().any(|member| {
                        member
                            .trim_start_matches(['~', '&', '@', '%', '+'])
                            .eq_ignore_ascii_case(nick)
                    })
                })
        }
        "JOIN" => {
            let (joining_nick, _, _) = message.split_user_prefix();
            joining_nick.eq_ignore_ascii_case(nick)
                && message
                    .params
                    .first()
                    .is_some_and(|joined| joined.eq_ignore_ascii_case(channel))
        }
        _ => false,
    }
}

/// Allocate an OS-assigned free port on 127.0.0.1.
pub fn pick_free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let port = listener.local_addr().expect("local_addr").port();
    drop(listener);
    port
}

/// One ergo subprocess + the TCP port it listens on + its tempdir.
pub struct ErgoFixture {
    tcp_port: u16,
    child: Option<Child>,
    /// Held so the temp dir lives as long as the fixture (the
    /// `ircd.db` file lives here).
    _tempdir: TempDir,
}

impl ErgoFixture {
    /// Spawn ergo on a dynamic port; return once the TCP listener
    /// accepts connections (max 10 s wait).
    pub async fn start() -> Self {
        Self::start_on_port(pick_free_port()).await
    }

    /// Spawn ergo on `port` (the IRC-Channel M3 test calls this to
    /// boot a SECOND ergo on the SAME port the first one used, so the
    /// supervisor's reconnect loop hits the new instance on its next
    /// retry without needing a metadata mutation).  Caller is
    /// responsible for ensuring the port is free when called.
    pub async fn start_on_port(port: u16) -> Self {
        let bin = which::which("ergo").unwrap_or_else(|err| {
            panic!(
                "ergo binary not found on PATH (which::which error: {err}).\n\n\
                 Install via:\n  - Nix:   enter the ah devshell (includes ergochat)\n\
                 \n  - macOS: brew install ergo (community formula) or release tarball\n\
                 \n  - Linux: download from https://github.com/ergochat/ergo/releases"
            )
        });

        let tempdir = TempDir::new().expect("tempdir");

        let config_path = tempdir.path().join("ergo.yaml");
        let lock_path = tempdir.path().join("ircd.lock");
        let db_path = tempdir.path().join("ircd.db");

        // The ergo config is a YAML document and the paths land in
        // double-quoted strings. On Windows `tempdir.path()` resolves to
        // something like `C:\Users\…\Temp\xyz` and YAML treats `\` as
        // an escape introducer inside `"..."` — `\U` is the start of a
        // 32-bit unicode escape `\Uxxxxxxxx`, so `\Users` errors with
        // `did not find expected hexdecimal number` and `ergo initdb`
        // exits 1 before it even touches disk. Replacing backslashes
        // with forward slashes side-steps the YAML escape rules; the
        // Windows file APIs accept `/` as a separator so ergo opens
        // the lock file and SQLite database the same way it would
        // with native separators.
        let lock_str = lock_path.to_string_lossy().replace('\\', "/");
        let db_str = db_path.to_string_lossy().replace('\\', "/");

        let config = build_ergo_config(port, &lock_str, &db_str);
        std::fs::write(&config_path, config).expect("write ergo.yaml");

        // 1. Init the datastore (creates ircd.db at the configured path).
        let init_status = Command::new(&bin)
            .arg("initdb")
            .arg("--conf")
            .arg(&config_path)
            .arg("--quiet")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap_or_else(|e| panic!("spawn ergo initdb: {e}"));
        if !init_status.success() {
            panic!("ergo initdb failed with status {init_status}");
        }

        // 2. Spawn the long-running server.
        let child = Command::new(&bin)
            .arg("run")
            .arg("--conf")
            .arg(&config_path)
            .arg("--quiet")
            .current_dir(tempdir.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap_or_else(|e| panic!("spawn ergo run: {e}"));

        let fixture = Self {
            tcp_port: port,
            child: Some(child),
            _tempdir: tempdir,
        };

        // 3. Poll until the TCP port accepts connections; cap at 10s.
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if Instant::now() > deadline {
                panic!(
                    "ergo subprocess did not become ready within 10s (TCP at {})",
                    fixture.tcp_addr()
                );
            }
            if TcpStream::connect(fixture.tcp_addr()).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        // Brief extra wait — ergo may accept the connection before it's
        // fully ready to process REGISTER / SASL.
        tokio::time::sleep(Duration::from_millis(150)).await;
        fixture
    }

    /// The fixture's plain-TCP listener address.
    pub fn tcp_addr(&self) -> String {
        format!("127.0.0.1:{}", self.tcp_port)
    }

    /// The port half of [`Self::tcp_addr`].
    pub fn tcp_port(&self) -> u16 {
        self.tcp_port
    }

    /// Pre-register an account via the IRCv3 `REGISTER` command (issued
    /// before the client completes registration — ergo's
    /// `accounts.registration.allow-before-connect = true` knob enables
    /// this).  Opens a fresh TCP connection, walks through CAP LS,
    /// issues `REGISTER`, waits for `RPL_REG_SUCCESS` (920 or
    /// `REGISTER SUCCESS`), then QUITs.
    pub async fn register_account(&self, nick: &str, password: &str) -> anyhow::Result<()> {
        let stream = TcpStream::connect(self.tcp_addr())
            .await
            .map_err(|e| anyhow::anyhow!("connect: {e}"))?;
        let _ = stream.set_nodelay(true);
        let (reader, mut writer) = tokio::io::split(stream);
        let mut reader = BufReader::new(reader);

        // Send CAP LS + NICK + USER, then REGISTER, then CAP END.
        write_line(&mut writer, "CAP LS 302").await?;
        write_line(&mut writer, &format!("NICK {nick}")).await?;
        write_line(&mut writer, &format!("USER {nick} 0 * :{nick}")).await?;
        write_line(&mut writer, &format!("REGISTER * * {password}")).await?;
        write_line(&mut writer, "CAP END").await?;

        // Read until we see the success / failure response.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut buf = String::new();
        loop {
            if Instant::now() > deadline {
                anyhow::bail!("timed out waiting for REGISTER response");
            }
            buf.clear();
            let n = tokio::time::timeout(Duration::from_secs(1), reader.read_line(&mut buf))
                .await
                .ok()
                .and_then(|r| r.ok())
                .unwrap_or(0);
            if n == 0 {
                continue;
            }
            let trimmed = buf.trim_end();
            // RPL_REG_SUCCESS = 920 (ergo's older form); ergo 2.16 emits
            // `REGISTER SUCCESS <nick> :Account created`.  We also
            // tolerate the case where the account already exists.
            if trimmed.contains("920")
                || trimmed.contains("REGISTER SUCCESS")
                || trimmed.contains("REGISTER VERIFICATION_REQUIRED")
            {
                let _ = write_line(&mut writer, "QUIT").await;
                let _ = writer.shutdown().await;
                return Ok(());
            }
            if trimmed.contains("FAIL REGISTER") && trimmed.contains("ACCOUNT_EXISTS") {
                // Already registered — treat as success.
                let _ = write_line(&mut writer, "QUIT").await;
                let _ = writer.shutdown().await;
                return Ok(());
            }
            if trimmed.contains("FAIL REGISTER")
                || (trimmed.contains(" 433 ") && !trimmed.contains("ACCOUNT_EXISTS"))
            {
                anyhow::bail!("REGISTER failed: {trimmed}");
            }
        }
    }
}

impl Drop for ErgoFixture {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

async fn write_line<W>(writer: &mut W, line: &str) -> anyhow::Result<()>
where
    W: tokio::io::AsyncWriteExt + Unpin,
{
    writer.write_all(line.as_bytes()).await?;
    writer.write_all(b"\r\n").await?;
    writer.flush().await?;
    Ok(())
}

/// Build a minimal `ergo.yaml` config for the test fixture.  Inlines a
/// single plain-TCP listener, SASL PLAIN + REGISTER enabled, and points
/// the datastore at the supplied paths so the read-only Nix store
/// doesn't leak into the test runtime.
fn build_ergo_config(port: u16, lock_path: &str, db_path: &str) -> String {
    // The full ergo schema is large.  We hand-roll a known-good subset
    // covering: network name, server name, one listener, accounts with
    // registration + SASL PLAIN, channel registration, lock file +
    // datastore, history disabled.  The remaining defaults are filled
    // by ergo's `config.LoadConfig` zero-values.
    format!(
        r#"network:
    name: ahtest

server:
    name: ah.test.local
    listeners:
        "127.0.0.1:{port}":
    casemapping: "ascii"
    enforce-utf8: true
    websockets:
        allowed-origins: []
    max-sendq: "16k"
    compatibility:
        force-trailing: true
        send-unprefixed-sasl: true
        allow-truncation: false
    ip-limits:
        count: false
        throttle: false
    relaymsg:
        enabled: false

accounts:
    authentication-enabled: true
    require-sasl:
        enabled: false
    registration:
        enabled: true
        allow-before-connect: true
        throttling:
            enabled: false
        bcrypt-cost: 4
        verify-timeout: "32h"
        email-verification:
            enabled: false
    multiclient:
        enabled: true
        allowed-by-default: true
        always-on: "disabled"
        auto-away: "disabled"
    nick-reservation:
        enabled: false
    login-throttling:
        enabled: false
    vhosts:
        enabled: false

channels:
    default-modes: ""
    max-channels-per-client: 100
    operator-only-creation: false
    registration:
        enabled: true
        operator-only: false
        max-channels-per-account: 15
    invite-expiration: "24h"
    list-delay: 0
    auto-join: []

oper-classes: {{}}
opers: {{}}

logging:
    -
        method: stderr
        level: error
        type: "* -localconnect -localconnect-ip"

debug:
    recover-from-errors: true

lock-file: "{lock_path}"

datastore:
    path: "{db_path}"
    autoupgrade: true
    mysql:
        enabled: false

languages:
    enabled: false

limits:
    nicklen: 32
    identlen: 20
    realnamelen: 150
    channellen: 64
    awaylen: 390
    kicklen: 390
    topiclen: 390
    monitor-entries: 100
    whowas-entries: 100
    chan-list-modes: 100
    registration-messages: 1024
    multiline:
        max-bytes: 4096
        max-lines: 100

fakelag:
    enabled: false
    window: 1s
    burst-limit: 5
    messages-per-window: 2
    cooldown: 2s

roleplay:
    enabled: false

extjwt:
    enabled: false

history:
    enabled: false
    channel-length: 0
    client-length: 0
    autoresize-window: 0
    autoreplay-on-join: 0
    chathistory-maxmessages: 0
    znc-maxmessages: 0
    restrictions:
        expire-time: 0
        query-cutoff: "none"
        grace-period: 0
    persistent:
        enabled: false
        unregistered-channels: false
        registered-channels: "disabled"
        direct-messages: "disabled"
    retention:
        allow-individual-delete: false
        enable-account-indexing: false
    tagmsg-storage:
        default: false
"#
    )
}
