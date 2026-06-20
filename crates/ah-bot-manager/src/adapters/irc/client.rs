// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! IRC API client (`IrcApiClient` trait + `IrcConnection` + `RealIrcApiClient`).
//!
//! M1 of the IRC-Channel initiative.  The trait + connection abstractions
//! are network-agnostic; the real implementation speaks IRC over plain
//! TCP (TLS is M3) using `tokio::net::TcpStream` directly.
//!
//! ## OrgInstall conventions (M1)
//!
//! Each `connect` call takes an `&OrgInstall`.  This adapter reads
//! (all under `install.extra` for M1; M2 promotes them to typed
//! columns):
//!
//! - `server_host` — the IRC server host/IP
//! - `server_port` (number) — the IRC server port
//! - `use_tls` (boolean) — currently unused (M1 supports plain only;
//!   M3 wires `tokio-rustls`); the adapter logs a warning when set
//!   and falls back to plain TCP
//! - `sasl_username` — SASL PLAIN authcid
//! - `sasl_password` — SASL PLAIN password
//! - `bot_nick` — the IRC nick the bot registers as
//! - `bot_realname` — the IRC realname (optional; defaults to `bot_nick`)

use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};
use tokio::net::TcpStream;
use tokio::sync::Mutex;

use super::protocol::IrcMessage;
use super::sasl::build_sasl_plain_payload;
use crate::conversational_channel::{
    AttentionCapability, BodyFormat, ConversationUnit, ConversationalChannel, HeaderMap,
    InboundMessage, InboundTransport, InstallationAuthModel, MentionResolution, OnboardingStrategy,
    OrgInstall, WebhookSignatureScheme,
};

/// Channel-type identifier for this adapter.
pub const IRC_CHANNEL_TYPE: &str = "irc";

/// Errors returned by the IRC client.
#[derive(Debug, Clone, thiserror::Error)]
pub enum IrcError {
    /// Underlying TCP / IO error.
    #[error("IO error: {0}")]
    Io(String),
    /// Server returned an unexpected line during handshake.
    #[error("IRC protocol error: {0}")]
    Protocol(String),
    /// SASL authentication failed.
    #[error("SASL authentication failed: {0}")]
    Auth(String),
    /// The connection is closed.
    #[error("connection closed")]
    Disconnected,
}

impl From<std::io::Error> for IrcError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

/// Network-agnostic decoded IRC event.  Produced by the per-connection
/// read loop in [`IrcConnection::recv_event`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IrcEvent {
    /// `PRIVMSG <target> :<body>` — the workhorse delivery event.
    PrivMsg {
        /// IRCv3 message tags (empty when none present).
        tags: HashMap<String, String>,
        /// Sender's nick (parsed from the `prefix`).
        sender_nick: String,
        /// Sender's ident (the bit between `!` and `@`).  Empty when
        /// the prefix isn't user-shaped.
        sender_ident: String,
        /// Sender's host (after the `@`).  Empty when the prefix isn't
        /// user-shaped.
        sender_host: String,
        /// `<target>` — either a channel name (`#room`) or the bot's
        /// nick (for direct messages).
        target: String,
        /// Message body.
        body: String,
    },
    /// `NOTICE <target> :<body>`.  Distinct from PRIVMSG because the
    /// IRC convention says NOTICEs MUST NOT trigger replies.
    Notice {
        /// Sender's nick.
        sender_nick: String,
        /// Target name.
        target: String,
        /// Body.
        body: String,
    },
    /// `JOIN #channel` — somebody joined a channel.
    Join {
        /// Joining user's nick.
        nick: String,
        /// Channel name.
        channel: String,
    },
    /// `PART #channel [:reason]` — somebody left a channel.
    Part {
        /// Leaving user's nick.
        nick: String,
        /// Channel name.
        channel: String,
        /// Optional part reason.
        reason: Option<String>,
    },
    /// `NICK <new>` — somebody changed their nick.
    NickChange {
        /// Old nick (from the prefix).
        from: String,
        /// New nick (the first parameter).
        to: String,
    },
    /// `QUIT [:reason]` — somebody disconnected from the network.
    Quit {
        /// Quitting user's nick.
        nick: String,
        /// Optional quit reason.
        reason: Option<String>,
    },
    /// `PING :<server>` — server liveness probe.  The connection's
    /// reader auto-responds with a matching `PONG` and ALSO surfaces the
    /// event so observers can record liveness.
    Ping {
        /// Server token to echo back.
        server: String,
    },
    /// `001 RPL_WELCOME` — the handshake completed successfully.
    Welcome,
    /// `903 RPL_SASLSUCCESS` — SASL PLAIN accepted by the server.
    SaslSuccess,
    /// `904 ERR_SASLFAIL` (or 905/906/907) — SASL handshake failed.
    SaslFailure(String),
    /// Any other parsed IRC line — useful for diagnostics + tests.  The
    /// payload is the full raw line minus its `\r\n` terminator.
    Other(String),
}

/// One IRC client connection.  The reader half is driven on demand by
/// [`Self::recv_event`]; the writer half is held under a mutex so
/// `join_channel` / `send_privmsg` / `disconnect` can all run
/// concurrently (sharing one connection across multiple sender tasks).
#[async_trait]
pub trait IrcConnection: Send {
    /// SASL PLAIN authentication.  Per IRCv3 (`sasl-3.1` extension) the
    /// real `connect` path also performs SASL during the CAP
    /// negotiation, in which case this method is a no-op — kept on the
    /// trait so adapters that want to issue a re-AUTH mid-session
    /// (M3) have a uniform entry point.
    async fn authenticate_sasl(&mut self, username: &str, password: &str) -> Result<(), IrcError>;

    /// Send `JOIN #channel`.  Does not block on the server's JOIN
    /// echo; callers that want to observe the JOIN should drain
    /// [`Self::recv_event`] until they see the corresponding event.
    async fn join_channel(&mut self, channel: &str) -> Result<(), IrcError>;

    /// Send `PRIVMSG <target> :<body>`.  No length-splitting is done at
    /// the M1 layer; production tenants will hit the 510-byte cap and
    /// the M3 outbound layer will wrap.
    async fn send_privmsg(&mut self, target: &str, body: &str) -> Result<(), IrcError>;

    /// Read the next event from the server.  Returns
    /// [`IrcError::Disconnected`] when the socket closes.  The reader
    /// auto-handles `PING` by writing a matching `PONG` BEFORE
    /// returning the [`IrcEvent::Ping`] notification, so the caller's
    /// liveness model only needs to observe; it never needs to reply.
    async fn recv_event(&mut self) -> Result<IrcEvent, IrcError>;

    /// Send `QUIT` and shut the connection down.
    async fn disconnect(&mut self) -> Result<(), IrcError>;
}

/// IRC API surface used by the supervisor / onboarding flow.  M1 only
/// exposes [`Self::connect`]; per-method send/receive primitives live
/// on the [`IrcConnection`] handle the connect returns.
#[async_trait]
pub trait IrcApiClient: Send + Sync {
    /// Open a TCP connection and complete the IRC handshake (CAP LS 302,
    /// SASL PLAIN if credentials are supplied, NICK, USER).  Returns
    /// a connected [`IrcConnection`] once `001 RPL_WELCOME` is seen.
    async fn connect(&self, install: &OrgInstall) -> Result<Box<dyn IrcConnection>, IrcError>;
}

// ---------------------------------------------------------------------------
// Real implementation
// ---------------------------------------------------------------------------

/// Production [`IrcApiClient`] backed by `tokio::net::TcpStream`.
#[derive(Debug, Clone, Default)]
pub struct RealIrcApiClient;

impl RealIrcApiClient {
    /// Construct a real client.  All connection state lives on the
    /// returned [`IrcConnection`] — the client itself is stateless.
    pub fn new() -> Self {
        Self
    }

    fn extra_str<'a>(install: &'a OrgInstall, key: &str) -> Option<&'a str> {
        install.extra.get(key).and_then(|v| v.as_str()).filter(|s| !s.is_empty())
    }

    fn extra_u16(install: &OrgInstall, key: &str) -> Option<u16> {
        install.extra.get(key).and_then(|v| {
            v.as_u64()
                .map(|n| n as u16)
                .or_else(|| v.as_str().and_then(|s| s.parse::<u16>().ok()))
        })
    }

    fn extra_bool(install: &OrgInstall, key: &str) -> bool {
        install.extra.get(key).and_then(|v| v.as_bool()).unwrap_or(false)
    }
}

#[async_trait]
impl IrcApiClient for RealIrcApiClient {
    async fn connect(&self, install: &OrgInstall) -> Result<Box<dyn IrcConnection>, IrcError> {
        let host = Self::extra_str(install, "server_host")
            .ok_or_else(|| IrcError::Protocol("install missing server_host".into()))?;
        let port = Self::extra_u16(install, "server_port")
            .ok_or_else(|| IrcError::Protocol("install missing server_port".into()))?;
        if Self::extra_bool(install, "use_tls") {
            tracing::warn!(
                install_id = %install.id,
                "IRC-Channel M1: use_tls=true is not yet supported (M3 wires tokio-rustls); falling back to plain TCP"
            );
        }
        let bot_nick = Self::extra_str(install, "bot_nick")
            .ok_or_else(|| IrcError::Protocol("install missing bot_nick".into()))?;
        let bot_realname = Self::extra_str(install, "bot_realname").unwrap_or(bot_nick).to_string();
        let sasl_username = Self::extra_str(install, "sasl_username").map(str::to_string);
        let sasl_password = Self::extra_str(install, "sasl_password").map(str::to_string);

        let stream = TcpStream::connect((host, port)).await.map_err(IrcError::from)?;
        // Disable Nagle so handshake lines hit the wire promptly.
        let _ = stream.set_nodelay(true);
        let (reader, writer) = tokio::io::split(stream);
        let reader = BufReader::new(reader);
        let writer = Arc::new(Mutex::new(writer));
        let mut conn = RealIrcConnection {
            reader,
            writer,
            bot_nick: bot_nick.to_string(),
        };

        // Handshake.
        conn.perform_handshake(
            bot_nick,
            &bot_realname,
            sasl_username.as_deref(),
            sasl_password.as_deref(),
        )
        .await?;
        Ok(Box::new(conn))
    }
}

// ---------------------------------------------------------------------------
// Real connection
// ---------------------------------------------------------------------------

/// Production [`IrcConnection`] backed by a split [`TcpStream`].
pub struct RealIrcConnection {
    reader: BufReader<ReadHalf<TcpStream>>,
    writer: Arc<Mutex<WriteHalf<TcpStream>>>,
    bot_nick: String,
}

impl RealIrcConnection {
    /// Read the next line from the socket.  Returns
    /// [`IrcError::Disconnected`] on EOF.
    async fn read_line_raw(&mut self) -> Result<String, IrcError> {
        let mut buf = String::new();
        let n = self.reader.read_line(&mut buf).await.map_err(IrcError::from)?;
        if n == 0 {
            return Err(IrcError::Disconnected);
        }
        Ok(buf)
    }

    /// Write a CRLF-terminated line, taking the writer lock for the
    /// duration of the write.
    ///
    /// Per RFC 2812 §2.3 the body of an IRC message MUST NOT contain any
    /// of `\r`, `\n`, or `\0` because the protocol uses `\r\n` as the
    /// message terminator. We refuse to send any line whose body
    /// (everything before the optional trailing `\r\n`) contains those
    /// bytes — that prevents a caller who forgets to sanitize from
    /// injecting an arbitrary second IRC command on the same TCP stream
    /// (CRLF protocol injection). Per-argument sanitization still lives
    /// in [`sanitize_irc_argument`]; this is a defense-in-depth backstop.
    async fn write_line(
        writer: &Arc<Mutex<WriteHalf<TcpStream>>>,
        line: &str,
    ) -> Result<(), IrcError> {
        let body = line.strip_suffix("\r\n").unwrap_or(line);
        if body.bytes().any(|b| b == b'\r' || b == b'\n' || b == b'\0') {
            return Err(IrcError::Protocol(
                "outbound line contains embedded CR/LF/NUL".to_string(),
            ));
        }
        let mut guard = writer.lock().await;
        guard.write_all(line.as_bytes()).await.map_err(IrcError::from)?;
        if !line.ends_with("\r\n") {
            guard.write_all(b"\r\n").await.map_err(IrcError::from)?;
        }
        guard.flush().await.map_err(IrcError::from)?;
        Ok(())
    }

    /// Drive the handshake — CAP LS 302, SASL PLAIN (when creds
    /// supplied), NICK, USER, wait for `001 RPL_WELCOME`.
    async fn perform_handshake(
        &mut self,
        bot_nick: &str,
        bot_realname: &str,
        sasl_username: Option<&str>,
        sasl_password: Option<&str>,
    ) -> Result<(), IrcError> {
        let want_sasl = sasl_username.is_some() && sasl_password.is_some();
        // 1. CAP LS 302
        Self::write_line(&self.writer, "CAP LS 302").await?;
        // 2. NICK + USER
        Self::write_line(&self.writer, &format!("NICK {bot_nick}")).await?;
        Self::write_line(
            &self.writer,
            &format!("USER {bot_nick} 0 * :{bot_realname}"),
        )
        .await?;

        let mut sasl_state = SaslState::Idle;
        let mut sent_cap_end = false;
        // Aggregate across multi-line CAP LS replies — set to true
        // once we've seen the SASL capability mentioned anywhere.
        let mut seen_sasl = false;

        // Drive the handshake state machine until we see RPL_WELCOME
        // (001) or a SASL failure.
        loop {
            let raw = self.read_line_raw().await?;
            let Some(msg) = IrcMessage::parse(&raw) else {
                continue;
            };
            tracing::trace!(target: "irc::handshake", line = %raw.trim_end(), "rx");

            match msg.command.as_str() {
                "PING" => {
                    // Respond to PING during handshake too.
                    let token = msg.params.first().cloned().unwrap_or_default();
                    Self::write_line(&self.writer, &format!("PONG :{token}")).await?;
                }
                "CAP" => {
                    // CAP messages have shape:
                    //   :server CAP <client> <subcmd> [*] :payload
                    // The optional `*` middle marks a continuation line
                    // (the server is breaking a long CAP LS reply into
                    // multiple lines).  We accumulate `seen_sasl` across
                    // lines so the negotiation works whether the server
                    // sends 1 or N continuation lines.
                    let subcmd = msg.params.get(1).cloned().unwrap_or_default();
                    // The advertised capability list is ALWAYS the LAST
                    // param (the trailing).  Multi-line replies put `*`
                    // in an intermediate position; we don't care about
                    // it for parsing — the trailing param carries the
                    // capabilities for THIS line.
                    let payload = msg.params.last().cloned().unwrap_or_default();
                    let is_continuation = msg.params.get(2).map(|s| s == "*").unwrap_or(false)
                        && msg.params.len() > 3;
                    if subcmd == "LS" {
                        let mentions_sasl =
                            payload.split(' ').any(|c| c.split('=').next() == Some("sasl"));
                        if mentions_sasl {
                            seen_sasl = true;
                        }
                        if is_continuation {
                            // Wait for more CAP LS lines.
                            continue;
                        }
                        if want_sasl && seen_sasl {
                            Self::write_line(&self.writer, "CAP REQ :sasl").await?;
                        } else if !want_sasl && !sent_cap_end {
                            Self::write_line(&self.writer, "CAP END").await?;
                            sent_cap_end = true;
                        } else if want_sasl && !seen_sasl {
                            return Err(IrcError::Auth(
                                "server did not advertise the SASL capability".into(),
                            ));
                        }
                    } else if subcmd == "ACK" {
                        if payload.split(' ').any(|c| c.trim_start_matches('-') == "sasl") {
                            Self::write_line(&self.writer, "AUTHENTICATE PLAIN").await?;
                            sasl_state = SaslState::AwaitingChallenge;
                        }
                    } else if subcmd == "NAK" {
                        return Err(IrcError::Auth(format!("CAP NAK: {payload}")));
                    }
                }
                "AUTHENTICATE" => {
                    // Server prompts with `AUTHENTICATE +` to indicate
                    // it expects the client credential.
                    if msg.params.first().map(String::as_str) == Some("+")
                        && matches!(sasl_state, SaslState::AwaitingChallenge)
                    {
                        let (Some(user), Some(pass)) = (sasl_username, sasl_password) else {
                            return Err(IrcError::Auth(
                                "AUTHENTICATE + received but no SASL credentials configured".into(),
                            ));
                        };
                        let payload = build_sasl_plain_payload(user, pass);
                        Self::write_line(&self.writer, &format!("AUTHENTICATE {payload}")).await?;
                        sasl_state = SaslState::AwaitingResult;
                    }
                }
                "903" => {
                    // RPL_SASLSUCCESS — close CAP negotiation.
                    if !sent_cap_end {
                        Self::write_line(&self.writer, "CAP END").await?;
                        sent_cap_end = true;
                    }
                    sasl_state = SaslState::Succeeded;
                }
                "902" | "904" | "905" | "906" | "907" => {
                    let detail = msg.params.last().cloned().unwrap_or_default();
                    return Err(IrcError::Auth(format!(
                        "SASL handshake failed (numeric {}): {}",
                        msg.command, detail
                    )));
                }
                "001" => {
                    // RPL_WELCOME — handshake done.
                    if want_sasl && !matches!(sasl_state, SaslState::Succeeded) {
                        tracing::debug!(
                            target: "irc::handshake",
                            "RPL_WELCOME observed before SASL success — assuming server accepted auth"
                        );
                    }
                    return Ok(());
                }
                "432" | "433" | "436" => {
                    // ERR_ERRONEUSNICKNAME / ERR_NICKNAMEINUSE / ERR_NICKCOLLISION
                    let detail = msg.params.last().cloned().unwrap_or_default();
                    return Err(IrcError::Protocol(format!(
                        "nick rejected (numeric {}): {}",
                        msg.command, detail
                    )));
                }
                "451" => {
                    let detail = msg.params.last().cloned().unwrap_or_default();
                    return Err(IrcError::Protocol(format!("not registered: {detail}")));
                }
                _ => {
                    // Ignore.  Servers chatter freely during the
                    // handshake (NOTICEs, CAPs we don't request).
                }
            }
            let _ = &self.bot_nick; // suppress dead-code in fields used only by Drop / send paths
        }
    }
}

#[derive(Debug)]
enum SaslState {
    Idle,
    AwaitingChallenge,
    AwaitingResult,
    Succeeded,
}

#[async_trait]
impl IrcConnection for RealIrcConnection {
    async fn authenticate_sasl(
        &mut self,
        _username: &str,
        _password: &str,
    ) -> Result<(), IrcError> {
        // SASL ran during the handshake; mid-session re-AUTH is M3.
        Ok(())
    }

    async fn join_channel(&mut self, channel: &str) -> Result<(), IrcError> {
        let channel = sanitize_irc_argument(channel);
        Self::write_line(&self.writer, &format!("JOIN {channel}")).await
    }

    async fn send_privmsg(&mut self, target: &str, body: &str) -> Result<(), IrcError> {
        let target = sanitize_irc_argument(target);
        let body = sanitize_irc_argument(body);
        Self::write_line(&self.writer, &format!("PRIVMSG {target} :{body}")).await
    }

    async fn recv_event(&mut self) -> Result<IrcEvent, IrcError> {
        loop {
            let raw = self.read_line_raw().await?;
            let Some(msg) = IrcMessage::parse(&raw) else {
                continue;
            };
            tracing::trace!(target: "irc::connection", line = %raw.trim_end(), "rx");

            // Auto-pong PING.
            if msg.command == "PING" {
                let token = msg.params.first().cloned().unwrap_or_default();
                Self::write_line(&self.writer, &format!("PONG :{token}")).await?;
                return Ok(IrcEvent::Ping { server: token });
            }

            if let Some(event) = decode_event(&msg) {
                return Ok(event);
            }
        }
    }

    async fn disconnect(&mut self) -> Result<(), IrcError> {
        let _ = Self::write_line(&self.writer, "QUIT :ah-shutdown").await;
        // Best-effort close.  The read half drops with `self`.
        let mut guard = self.writer.lock().await;
        let _ = guard.shutdown().await;
        Ok(())
    }
}

/// Strip bytes that would terminate or split an IRC protocol line.
///
/// Per RFC 2812 §2.3 (and matching RFC 1459) IRC arguments MUST NOT
/// contain `\r`, `\n`, or `\0`. If an attacker-controlled string
/// reaches `JOIN`/`PRIVMSG`/etc. with a literal `\r\n`, the server
/// happily treats the suffix as a second IRC command issued by the
/// authenticated bot (`KICK`, `MODE`, `OPER`, etc.) — a classic CRLF
/// injection. Strip those bytes here before formatting so the IRC
/// protocol layer's CRLF framing remains unforgeable.
fn sanitize_irc_argument(s: &str) -> String {
    s.chars().filter(|&c| c != '\r' && c != '\n' && c != '\0').collect()
}

/// Translate one parsed [`IrcMessage`] into an [`IrcEvent`].  Returns
/// `None` for lines the dispatcher doesn't surface (e.g. CAP chatter
/// after the handshake).
fn decode_event(msg: &IrcMessage) -> Option<IrcEvent> {
    match msg.command.as_str() {
        "PRIVMSG" => {
            let target = msg.params.first()?.clone();
            let body = msg.params.get(1)?.clone();
            let (sender_nick, sender_ident, sender_host) = msg.split_user_prefix();
            Some(IrcEvent::PrivMsg {
                tags: msg.tags.clone(),
                sender_nick,
                sender_ident,
                sender_host,
                target,
                body,
            })
        }
        "NOTICE" => {
            let target = msg.params.first()?.clone();
            let body = msg.params.get(1)?.clone();
            let (sender_nick, _, _) = msg.split_user_prefix();
            Some(IrcEvent::Notice {
                sender_nick,
                target,
                body,
            })
        }
        "JOIN" => {
            let channel = msg.params.first()?.clone();
            let (nick, _, _) = msg.split_user_prefix();
            Some(IrcEvent::Join { nick, channel })
        }
        "PART" => {
            let channel = msg.params.first()?.clone();
            let reason = msg.params.get(1).cloned();
            let (nick, _, _) = msg.split_user_prefix();
            Some(IrcEvent::Part {
                nick,
                channel,
                reason,
            })
        }
        "NICK" => {
            let to = msg.params.first()?.clone();
            let (from, _, _) = msg.split_user_prefix();
            Some(IrcEvent::NickChange { from, to })
        }
        "QUIT" => {
            let reason = msg.params.first().cloned();
            let (nick, _, _) = msg.split_user_prefix();
            Some(IrcEvent::Quit { nick, reason })
        }
        "001" => Some(IrcEvent::Welcome),
        "903" => Some(IrcEvent::SaslSuccess),
        "902" | "904" | "905" | "906" | "907" => {
            let detail = msg.params.last().cloned().unwrap_or_default();
            Some(IrcEvent::SaslFailure(detail))
        }
        _ => {
            // Surface the raw line so tests / diagnostics can observe.
            let mut summary = String::new();
            if let Some(prefix) = &msg.prefix {
                summary.push(':');
                summary.push_str(prefix);
                summary.push(' ');
            }
            summary.push_str(&msg.command);
            for p in &msg.params {
                summary.push(' ');
                summary.push_str(p);
            }
            Some(IrcEvent::Other(summary))
        }
    }
}

// ---------------------------------------------------------------------------
// ConversationalChannel impl
// ---------------------------------------------------------------------------

impl ConversationalChannel for RealIrcApiClient {
    fn channel_type(&self) -> &str {
        IRC_CHANNEL_TYPE
    }
    fn conversation_unit(&self) -> ConversationUnit {
        ConversationUnit::SlidingWindow
    }
    fn body_format(&self) -> BodyFormat {
        BodyFormat::PlainText
    }
    fn mention_resolution(&self) -> MentionResolution {
        // The trait-level value is informational — the dispatcher
        // resolves the actual bot nick per-install at runtime.  See
        // [`super::dispatcher::is_mention`] for the matcher used on the
        // hot path.
        MentionResolution::StringMatch {
            bot_handle: String::new(),
        }
    }
    fn auth_model(&self) -> InstallationAuthModel {
        InstallationAuthModel::Credentials
    }
    fn webhook_signature_scheme(&self) -> WebhookSignatureScheme {
        WebhookSignatureScheme::NoWebhook
    }
    fn bot_handle(&self) -> &str {
        ""
    }
    fn recommended_inbound_transport(&self) -> InboundTransport {
        InboundTransport::IrcGateway
    }
    fn attention_capability(&self) -> AttentionCapability {
        AttentionCapability::FullReadActOnMention
    }
    fn user_onboarding(&self, _install: &OrgInstall, jwt: &str) -> OnboardingStrategy {
        // M2 wires the real "PM the bot /bind <token>" flow.  For M1
        // the strategy is a placeholder deep-link string so the trait
        // type-checks.
        OnboardingStrategy::DeepLink {
            url: format!("irc:///?bind={jwt}"),
        }
    }
    fn open_user_chat_url(&self, _install: &OrgInstall) -> String {
        // IRC has no canonical "open a chat with this nick" URL scheme
        // that every client honors; return empty so the WebUI knows to
        // render the instruction text instead.
        String::new()
    }
    fn parse_inbound(&self, _raw: &serde_json::Value) -> Option<InboundMessage> {
        None
    }
    fn extract_delivery_id(&self, _headers: &HeaderMap) -> Option<String> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CRLF-injection regression. A reply body containing `\r\n` would
    /// otherwise reach `format!("PRIVMSG {target} :{body}")` and let the
    /// suffix execute as a second IRC command issued by the bot
    /// (`KICK`, `MODE +o`, `OPER`, etc.). After the fix the sanitizer
    /// strips CR/LF/NUL so the formatted protocol line carries exactly
    /// one IRC command before the writer-supplied trailing `\r\n`.
    #[test]
    fn sanitize_irc_argument_strips_crlf_injection_payload() {
        let attack = "hello\r\nKICK #target attacker :pwn3d";
        let sanitized = sanitize_irc_argument(attack);
        assert!(
            !sanitized.contains('\r'),
            "CR survived sanitization: {sanitized:?}"
        );
        assert!(
            !sanitized.contains('\n'),
            "LF survived sanitization: {sanitized:?}"
        );
        assert_eq!(sanitized, "helloKICK #target attacker :pwn3d");
    }

    /// A trailing-only CRLF (legitimate framing produced by callers
    /// that pre-format their own line) MUST be stripped intact — the
    /// sanitizer is only used on individual arguments, not on framed
    /// lines, so this asserts the helper does not leave dangling CR/LF
    /// that the formatter would then re-terminate.
    #[test]
    fn sanitize_irc_argument_strips_embedded_nul() {
        let attack = "body\0\r\nQUIT :pwn";
        let sanitized = sanitize_irc_argument(attack);
        assert!(!sanitized.contains('\0'));
        assert!(!sanitized.contains('\r'));
        assert!(!sanitized.contains('\n'));
    }

    /// Property: the formatted PRIVMSG protocol line for any sanitized
    /// `target` + `body` MUST contain exactly one `\r\n` or none (when
    /// the caller relies on `write_line` to append the terminator),
    /// never two — i.e., it is a single IRC command.
    #[test]
    fn privmsg_line_with_attack_body_has_no_embedded_crlf() {
        let target = "#room";
        let body = "hi\r\nKICK #room admin";
        let safe_target = sanitize_irc_argument(target);
        let safe_body = sanitize_irc_argument(body);
        let line = format!("PRIVMSG {safe_target} :{safe_body}");
        assert!(
            !line.contains("\r\n"),
            "formatted line contains embedded CRLF: {line:?}"
        );
        // And the suffix after `:` is the (sanitized) body, not a second command.
        assert!(line.ends_with(":hiKICK #room admin"));
    }

    /// Property: joining a maliciously named channel can no longer
    /// inject a `JOIN` follow-up command.
    #[test]
    fn join_line_with_attack_channel_has_no_embedded_crlf() {
        let channel = "#legit\r\nMODE #legit +o attacker";
        let safe = sanitize_irc_argument(channel);
        let line = format!("JOIN {safe}");
        assert!(
            !line.contains("\r\n"),
            "formatted JOIN line contains embedded CRLF: {line:?}"
        );
    }
}
