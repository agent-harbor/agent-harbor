// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Embedded fake-IMAP TCP listener for Email-Channel M2 credential
//! validation tests.
//!
//! Why: Mailpit 1.29.6 (the ah devshell version) has no IMAP listener,
//! and the M2 verification test for `email_install_validates_imap_smtp_creds`
//! needs an IMAP endpoint that accepts a fixed `LOGIN <user> <pass>`
//! pair and rejects others.  Spinning up Dovecot / inbucket / Greenmail
//! adds a runtime dep that's not worth the test surface — the
//! production code path being tested is just "open TCP, send LOGIN,
//! observe response", which the embedded listener exercises faithfully.
//!
//! The listener implements the minimum IMAP4rev1 surface
//! `async-imap::Client::login` walks:
//!   - server greeting `* OK ready`
//!   - parse `<tag> LOGIN <user> <pass>` from the client
//!   - reply `<tag> OK LOGIN completed` for the expected pair
//!   - reply `<tag> NO LOGIN failed` for any other pair
//!   - accept `<tag> LOGOUT` with `<tag> OK LOGOUT completed`
//!   - close on EOF
//!
//! Multi-connection: each accept spawns a fresh tokio task; the
//! listener keeps accepting until [`FakeImapServer`] is dropped (the
//! abort handle signals the accept loop).

#![allow(dead_code)]

use std::sync::Arc;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

/// Fake IMAP server that accepts a single fixed `(username, password)`
/// pair and rejects everything else with `NO LOGIN failed`.
pub struct FakeImapServer {
    /// Address the server is listening on (`127.0.0.1:<port>`).
    pub addr: String,
    /// Port portion of `addr` for convenience.
    pub port: u16,
    handle: Option<JoinHandle<()>>,
}

impl FakeImapServer {
    /// Start the listener on a random port and return immediately.
    /// `username` + `password` are the only credentials the listener
    /// will accept.
    pub async fn start(username: &str, password: &str) -> Self {
        let listener =
            TcpListener::bind("127.0.0.1:0").await.expect("bind fake IMAP listener");
        let local = listener.local_addr().expect("local_addr");
        let port = local.port();
        let addr = format!("127.0.0.1:{port}");
        let creds = Arc::new((username.to_string(), password.to_string()));

        let handle = tokio::spawn(async move {
            loop {
                let (socket, _peer) = match listener.accept().await {
                    Ok(p) => p,
                    Err(_) => break,
                };
                let creds = creds.clone();
                tokio::spawn(async move {
                    if let Err(err) = serve_session(socket, creds).await {
                        eprintln!("fake-imap session error: {err}");
                    }
                });
            }
        });

        Self {
            addr,
            port,
            handle: Some(handle),
        }
    }
}

impl Drop for FakeImapServer {
    fn drop(&mut self) {
        if let Some(h) = self.handle.take() {
            h.abort();
        }
    }
}

async fn serve_session(
    socket: tokio::net::TcpStream,
    expected: Arc<(String, String)>,
) -> std::io::Result<()> {
    let (read_half, mut write_half) = socket.into_split();
    let mut reader = BufReader::new(read_half);

    // Server greeting per RFC 9051 §7.1.1.
    write_half
        .write_all(b"* OK [CAPABILITY IMAP4rev1 LOGIN] ah-fake-imap ready\r\n")
        .await?;

    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line).await?;
        if read == 0 {
            return Ok(());
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            continue;
        }
        // Lines have the shape `<tag> <command> [args...]`.
        let mut parts = trimmed.splitn(3, ' ');
        let tag = parts.next().unwrap_or("");
        let command_raw = parts.next().unwrap_or("");
        let rest = parts.next().unwrap_or("");
        let command = command_raw.to_ascii_uppercase();
        match command.as_str() {
            "CAPABILITY" => {
                write_half
                    .write_all(b"* CAPABILITY IMAP4rev1 LOGIN\r\n")
                    .await?;
                let reply = format!("{tag} OK CAPABILITY completed\r\n");
                write_half.write_all(reply.as_bytes()).await?;
            }
            "LOGIN" => {
                let mut args = rest.split_whitespace();
                let user_raw = args.next().unwrap_or("").to_string();
                let pass_raw = args.next().unwrap_or("").to_string();
                let user = strip_quotes(&user_raw);
                let pass = strip_quotes(&pass_raw);
                if user == expected.0 && pass == expected.1 {
                    let reply = format!("{tag} OK LOGIN completed\r\n");
                    write_half.write_all(reply.as_bytes()).await?;
                } else {
                    let reply = format!("{tag} NO LOGIN failed: invalid credentials\r\n");
                    write_half.write_all(reply.as_bytes()).await?;
                }
            }
            "LOGOUT" => {
                write_half.write_all(b"* BYE ah-fake-imap signing off\r\n").await?;
                let reply = format!("{tag} OK LOGOUT completed\r\n");
                write_half.write_all(reply.as_bytes()).await?;
                return Ok(());
            }
            "NOOP" => {
                let reply = format!("{tag} OK NOOP completed\r\n");
                write_half.write_all(reply.as_bytes()).await?;
            }
            other => {
                let reply = format!("{tag} BAD unknown command {other}\r\n");
                write_half.write_all(reply.as_bytes()).await?;
            }
        }
    }
}

fn strip_quotes(s: &str) -> &str {
    s.trim_start_matches('"').trim_end_matches('"')
}
