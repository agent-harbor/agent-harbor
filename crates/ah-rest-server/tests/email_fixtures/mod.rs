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
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use tempfile::TempDir;

/// Allocate an OS-assigned free port on 127.0.0.1.  The port is
/// returned immediately after the listener is dropped, so there's a
/// tiny TOCTOU window — fine for tests.
pub fn pick_free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port for fixture");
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
    /// Per-fixture scratch directory holding Mailpit's SQLite store.
    /// Kept alive for the lifetime of the fixture so the database file
    /// is removed only after `Drop` kills the subprocess.
    _database_dir: TempDir,
    log_path: PathBuf,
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

        // Mailpit binds its `--smtp` / `--listen` ports itself, *after* we chose
        // them with `pick_free_port()` and released the probe listeners — an
        // inherent TOCTOU window. Under the fully parallel test run another
        // process can grab a port before mailpit binds it; mailpit then logs
        // `bind: ... address already in use` and exits 1. Retry with fresh ports
        // so a lost port race self-heals instead of failing the test (see
        // docs/contributors/how-to-solve-test-concurrency-issues.md).
        const MAX_ATTEMPTS: usize = 5;
        let mut last_err = String::new();
        for _attempt in 0..MAX_ATTEMPTS {
            match Self::try_start(&bin).await {
                Ok(fixture) => return fixture,
                Err(reason) => {
                    last_err = reason;
                    tokio::time::sleep(Duration::from_millis(150)).await;
                }
            }
        }
        panic!(
            "mailpit subprocess did not become ready after {MAX_ATTEMPTS} attempts; \
             last error: {last_err}"
        );
    }

    /// A single spawn attempt on freshly picked ports. Returns `Err` when mailpit
    /// exits early (e.g. a lost port race) or does not become ready in time, so
    /// [`MailpitFixture::start`] can retry with fresh ports. The discarded
    /// fixture's `Drop` reaps the failed child.
    async fn try_start(bin: &std::path::Path) -> Result<Self, String> {
        let smtp_port = pick_free_port();
        let http_port = pick_free_port();

        let smtp_bind = format!("127.0.0.1:{smtp_port}");
        let http_bind = format!("127.0.0.1:{http_port}");
        let http_api = format!("http://127.0.0.1:{http_port}");

        // Per-fixture SQLite database under a TempDir. Two reasons we
        // can't use Mailpit's default (a file next to the binary):
        //
        //   1. In the Nix dev-shell the binary lives in a read-only
        //      store path; the default would error out at startup.
        //   2. Parallel tests would cross-contaminate each other's
        //      outbox.
        //
        // We previously passed `--database :memory:` to dodge both,
        // but mailpit's Windows builds (1.29.7 and 1.30.1 confirmed,
        // probably all current Go builds on Windows) crash with
        // `panic: invalid memory address or nil pointer dereference`
        // inside `internal/storage.isFile` when the SQLite path is
        // `:memory:` — `isFile()` calls a Win32 stat helper that
        // can't handle the sentinel string and dereferences a nil
        // FileInfo. Linux escapes the bug because `isFile()` goes
        // through a different code path.
        //
        // Pointing `--database` at a real file inside a per-fixture
        // TempDir gives the same isolation as `:memory:` (each
        // fixture has its own dir, dropped when the test ends),
        // avoids the read-only-binary-dir issue, and stays on
        // mailpit's tested code path on every platform.
        let database_dir = tempfile::Builder::new()
            .prefix("mailpit-fixture-")
            .tempdir()
            .expect("create mailpit fixture tempdir");
        let database_path = database_dir.path().join("mailpit.db");
        let log_dir = std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join("target")
            .join("test-logs")
            .join("mailpit-fixture");
        std::fs::create_dir_all(&log_dir).expect("create mailpit fixture log dir");
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
        let log_path = log_dir.join(format!("mailpit-{http_port}-{stamp}.log"));

        let child = Command::new(&bin)
            .arg("--smtp")
            .arg(&smtp_bind)
            .arg("--listen")
            .arg(&http_bind)
            .arg("--database")
            .arg(&database_path)
            // Avoid extra SQLite WAL side files in heavily concurrent test
            // runs. The fixture database is per-test and disposable, so WAL
            // throughput is not useful here.
            .arg("--disable-wal")
            // Disable upgrade-check chatter on stderr.
            .arg("--disable-version-check")
            .arg("--log-file")
            .arg(&log_path)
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
            _database_dir: database_dir,
            log_path,
        };

        // Poll until the HTTP API responds. Under full-package runs, fixture
        // startup can contend with many other subprocesses and SQLite users; a
        // longer readiness budget keeps the assertion on "Mailpit becomes
        // usable" without turning load spikes into false negatives.
        let readiness_timeout = Duration::from_secs(30);
        let deadline = Instant::now() + readiness_timeout;
        let probe_url = format!("{}/api/v1/info", fixture.http_api);
        let mut fixture = fixture;
        loop {
            // Fail fast so the caller can retry with fresh ports when mailpit has
            // already exited — the lost-port-race case, where the `--listen` bind
            // failed and mailpit returned non-zero within the first moments.
            if let Some(status) =
                fixture.child.as_mut().and_then(|child| child.try_wait().ok()).flatten()
            {
                let log_size = std::fs::metadata(&fixture.log_path).map(|m| m.len()).unwrap_or(0);
                return Err(format!(
                    "mailpit exited early ({}) before becoming ready \
                     (HTTP API at {}, log: {} ({} bytes))",
                    status,
                    fixture.http_api,
                    fixture.log_path.display(),
                    log_size
                ));
            }
            if Instant::now() > deadline {
                let log_size = std::fs::metadata(&fixture.log_path).map(|m| m.len()).unwrap_or(0);
                return Err(format!(
                    "mailpit subprocess did not become ready within {:?} \
                     (HTTP API at {}, log: {} ({} bytes))",
                    readiness_timeout,
                    fixture.http_api,
                    fixture.log_path.display(),
                    log_size
                ));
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

        Ok(fixture)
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
        Ok(value.get("ID").and_then(|v| v.as_str()).unwrap_or_default().to_string())
    }

    /// Inject a fully-formed RFC 5322 message by speaking SMTP at
    /// the listener directly.  This path lets tests preserve a
    /// DKIM-signed Message-ID exactly (the `POST /send` endpoint
    /// rewrites + re-signs).
    pub async fn inject_raw(&self, from: &str, to: &str, raw: &[u8]) -> anyhow::Result<()> {
        use lettre::message::Mailbox;
        use lettre::{AsyncSmtpTransport, AsyncTransport, Tokio1Executor};

        let transport: AsyncSmtpTransport<Tokio1Executor> =
            AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&self.smtp_host)
                .port(self.smtp_port)
                .timeout(Some(Duration::from_secs(5)))
                .build();
        let from_mb: Mailbox = from.parse().map_err(|e| anyhow::anyhow!("from: {e}"))?;
        let to_mb: Mailbox = to.parse().map_err(|e| anyhow::anyhow!("to: {e}"))?;
        let envelope = lettre::address::Envelope::new(Some(from_mb.email), vec![to_mb.email])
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
            anyhow::bail!("GET {url} → {status} ({})", String::from_utf8_lossy(&bytes));
        }
        let value: serde_json::Value = serde_json::from_slice(&bytes)?;
        let messages =
            value.get("messages").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let mut out = Vec::new();
        for m in messages {
            let summary: MailpitMessageSummary = serde_json::from_value(m).unwrap_or_default();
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
            anyhow::bail!("GET {url} → {status} ({})", String::from_utf8_lossy(&bytes));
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
    #[serde(
        rename = "From",
        default,
        deserialize_with = "deserialize_null_default"
    )]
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
