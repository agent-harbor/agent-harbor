// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mailpit test fixture — spawns a real `mailpit` Go subprocess for
//! the Email-Channel M1 integration tests.
//!
//! ## Why a real subprocess
//!
//! Per the Email-Channel spec (and the brief that landed M1), there
//! is intentionally NO `MockEmailApiClient`.  Every M1 integration
//! test runs against a real Mailpit instance with real SMTP +
//! real HTTP API.  See `crates/ah-bot-manager/src/adapters/email/mod.rs`.
//!
//! ## Mailpit availability
//!
//! The fixture looks for the `mailpit` binary on `PATH` (via
//! `which`).  When absent, it `panic!`s with a clear install hint —
//! tests are NOT skipped when Mailpit is missing.  Install via:
//!
//! - Nix: enter the ah devshell (`mailpit` is included in
//!   `nix/devshell.nix`).
//! - macOS: `brew install mailpit`.
//! - Ubuntu/Debian: `apt-get install mailpit` (or the official
//!   release binary at https://mailpit.axllent.org/).
//!
//! ## What this fixture exposes
//!
//! - `MailpitFixture::start().await` — spawns the subprocess on
//!   dynamic ports (SMTP + HTTP API).  IMAP is NOT enabled because
//!   Mailpit 1.29.6 has no IMAP listener; the M1 integration tests
//!   poll via the HTTP API instead (see
//!   `MailpitHttpEmailApiClient`).
//! - `inject(from, to, subject, body)` — uses Mailpit's
//!   `POST /api/v1/send` endpoint to insert a synthetic message.
//! - `inject_raw(raw_mime)` — accepts a fully-formed RFC 5322 blob
//!   so the tests can inject pre-signed DKIM messages.
//! - `list_messages()` — `GET /api/v1/messages` to read the outbox.
//! - Drop kills the subprocess.

#![allow(dead_code, unused_imports)]

pub mod fake_imap;
pub use fake_imap::FakeImapServer;

use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde::Deserialize;

/// Allocate an OS-assigned free port on 127.0.0.1.  The port is
/// returned immediately after the listener is dropped, so there's a
/// tiny TOCTOU window — fine for tests.
pub fn pick_free_port() -> u16 {
    let listener =
        TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port for fixture");
    let port = listener.local_addr().expect("local_addr").port();
    drop(listener);
    port
}

/// One Mailpit subprocess + the ports it listens on.
pub struct MailpitFixture {
    pub smtp_host: String,
    pub smtp_port: u16,
    pub http_api: String,
    child: Option<Child>,
}

impl MailpitFixture {
    /// Spawn Mailpit on dynamic ports; return once SMTP + HTTP API
    /// are both accepting connections (max 10 s wait).
    pub async fn start() -> Self {
        let bin = which::which("mailpit").unwrap_or_else(|err| {
            panic!(
                "mailpit binary not found on PATH (which::which error: {err}).\n\n\
                 Install via:\n\
                   - Nix:    enter the ah devshell (includes mailpit)\n\
                   - macOS:  brew install mailpit\n\
                   - Linux:  apt-get install mailpit (or download from \
                             https://mailpit.axllent.org/)"
            )
        });

        let smtp_port = pick_free_port();
        let http_port = pick_free_port();

        let smtp_bind = format!("127.0.0.1:{smtp_port}");
        let http_bind = format!("127.0.0.1:{http_port}");
        let http_api = format!("http://127.0.0.1:{http_port}");

        let child = Command::new(&bin)
            .arg("--smtp")
            .arg(&smtp_bind)
            .arg("--listen")
            .arg(&http_bind)
            // In-memory DB — Mailpit's default behavior tries to
            // write the SQLite DB next to the binary, which fails in
            // the read-only Nix store (and would cross-contaminate
            // parallel tests anyway).
            .arg("--database")
            .arg(":memory:")
            // Disable upgrade-check chatter on stderr.
            .arg("--disable-version-check")
            // Mailpit's SMTP listener accepts unauthenticated SMTP by
            // default — no auth flags are needed.  The dispatcher's
            // outbound SMTP (via lettre's `builder_dangerous`) connects
            // plaintext and runs EHLO → MAIL FROM → RCPT TO → DATA.
            .arg("--quiet")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap_or_else(|e| panic!("spawn mailpit: {e}"));

        let fixture = Self {
            smtp_host: "127.0.0.1".to_string(),
            smtp_port,
            http_api,
            child: Some(child),
        };

        // Poll until the HTTP API responds; cap at 10 s.
        let deadline = Instant::now() + Duration::from_secs(10);
        let probe_url = format!("{}/api/v1/info", fixture.http_api);
        loop {
            if Instant::now() > deadline {
                panic!(
                    "mailpit subprocess did not become ready within 10s (HTTP API at {})",
                    fixture.http_api
                );
            }
            let ok = reqwest::Client::new()
                .get(&probe_url)
                .timeout(Duration::from_millis(200))
                .send()
                .await
                .map(|r| r.status().is_success())
                .unwrap_or(false);
            if ok {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        fixture
    }

    /// Inject a synthetic email via Mailpit's `POST /api/v1/send`
    /// endpoint.  Returns the assigned Message-ID.
    pub async fn inject(
        &self,
        from: &str,
        to: &str,
        subject: &str,
        body: &str,
    ) -> anyhow::Result<String> {
        let url = format!("{}/api/v1/send", self.http_api);
        let payload = serde_json::json!({
            "From": { "Email": from },
            "To": [{ "Email": to }],
            "Subject": subject,
            "Text": body,
        });
        let resp = reqwest::Client::new().post(&url).json(&payload).send().await?;
        let status = resp.status();
        let bytes = resp.bytes().await?;
        if !status.is_success() {
            anyhow::bail!(
                "POST {url} → {status} ({})",
                String::from_utf8_lossy(&bytes)
            );
        }
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
        Ok(value
            .get("ID")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string())
    }

    /// Inject a fully-formed RFC 5322 message by speaking SMTP at
    /// the listener directly.  This path lets tests preserve a
    /// DKIM-signed Message-ID exactly (the `POST /send` endpoint
    /// rewrites + re-signs).
    pub async fn inject_raw(&self, from: &str, to: &str, raw: &[u8]) -> anyhow::Result<()> {
        use lettre::{AsyncSmtpTransport, AsyncTransport, Tokio1Executor};
        use lettre::message::Mailbox;

        let transport: AsyncSmtpTransport<Tokio1Executor> =
            AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&self.smtp_host)
                .port(self.smtp_port)
                .timeout(Some(Duration::from_secs(5)))
                .build();
        let from_mb: Mailbox = from.parse().map_err(|e| anyhow::anyhow!("from: {e}"))?;
        let to_mb: Mailbox = to.parse().map_err(|e| anyhow::anyhow!("to: {e}"))?;
        let envelope = lettre::address::Envelope::new(
            Some(from_mb.email),
            vec![to_mb.email],
        )
        .map_err(|e| anyhow::anyhow!("envelope: {e}"))?;
        transport
            .send_raw(&envelope, raw)
            .await
            .map_err(|e| anyhow::anyhow!("SMTP send: {e}"))?;
        Ok(())
    }

    /// Fetch the current outbox via `GET /api/v1/messages`.
    pub async fn list_messages(&self) -> anyhow::Result<Vec<MailpitMessageSummary>> {
        let url = format!("{}/api/v1/messages?limit=200", self.http_api);
        let resp = reqwest::Client::new().get(&url).send().await?;
        let status = resp.status();
        let bytes = resp.bytes().await?;
        if !status.is_success() {
            anyhow::bail!(
                "GET {url} → {status} ({})",
                String::from_utf8_lossy(&bytes)
            );
        }
        let value: serde_json::Value = serde_json::from_slice(&bytes)?;
        let messages = value
            .get("messages")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let mut out = Vec::new();
        for m in messages {
            let summary: MailpitMessageSummary =
                serde_json::from_value(m).unwrap_or_default();
            out.push(summary);
        }
        Ok(out)
    }

    /// Fetch the raw RFC 5322 source of a message by Mailpit id.
    pub async fn get_raw(&self, id: &str) -> anyhow::Result<Vec<u8>> {
        let url = format!("{}/api/v1/message/{}/raw", self.http_api, id);
        let resp = reqwest::Client::new().get(&url).send().await?;
        let status = resp.status();
        let bytes = resp.bytes().await?;
        if !status.is_success() {
            anyhow::bail!(
                "GET {url} → {status} ({})",
                String::from_utf8_lossy(&bytes)
            );
        }
        Ok(bytes.to_vec())
    }

    /// Convenience: returns the Mailpit message whose Subject matches
    /// `subject`.  Used by the assertion path of the round-trip tests.
    pub async fn first_message_with_subject(
        &self,
        subject: &str,
    ) -> anyhow::Result<Option<MailpitMessageSummary>> {
        let list = self.list_messages().await?;
        Ok(list.into_iter().find(|m| m.subject == subject))
    }
}

impl Drop for MailpitFixture {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct MailpitMessageSummary {
    #[serde(rename = "ID", default)]
    pub id: String,
    #[serde(rename = "MessageID", default)]
    pub message_id: String,
    #[serde(rename = "From", default, deserialize_with = "deserialize_null_default")]
    pub from: MailpitAddress,
    #[serde(rename = "To", default, deserialize_with = "deserialize_null_default")]
    pub to: Vec<MailpitAddress>,
    #[serde(rename = "Cc", default, deserialize_with = "deserialize_null_default")]
    pub cc: Vec<MailpitAddress>,
    #[serde(rename = "Subject", default)]
    pub subject: String,
    #[serde(rename = "Snippet", default)]
    pub snippet: String,
    #[serde(rename = "Read", default)]
    pub read: bool,
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    let opt = Option::<T>::deserialize(deserializer)?;
    Ok(opt.unwrap_or_default())
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct MailpitAddress {
    #[serde(rename = "Address", default)]
    pub address: String,
    #[serde(rename = "Name", default)]
    pub name: String,
}
