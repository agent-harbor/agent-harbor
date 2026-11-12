// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! dendrite Matrix homeserver test fixture — spawns a real `dendrite`
//! Go subprocess for the Matrix-Channel M1 integration tests.
//!
//! ## Why a real subprocess
//!
//! Per the Matrix-Channel spec there is intentionally NO
//! `MockMatrixApiClient`.  Every M1 integration test runs against a
//! real dendrite instance: real HTTP, real Matrix Client-Server JSON,
//! real `/sync` long-poll.  Mirrors the Mailpit-real-server pattern from
//! Email-Channel M1 and the ergo-real-server pattern from IRC-Channel
//! M1.
//!
//! ## dendrite availability
//!
//! The fixture looks for `dendrite`, `generate-keys` and
//! `generate-config` on `PATH` via `which`.  When absent, it `panic!`s
//! with a clear install hint — tests are NOT skipped when dendrite is
//! missing.  Install via:
//!
//! - Nix: enter the ah devshell (`matrix-dendrite` is included in
//!   `nix/devshell.nix`).
//! - macOS / Linux: download the release archive from
//!   <https://github.com/element-hq/dendrite/releases>.
//!
//! ## What this fixture exposes
//!
//! - [`DendriteFixture::start().await`] — spawns the subprocess on a
//!   dynamic HTTP port; waits for `/_matrix/client/versions` to
//!   respond (cap [`DENDRITE_READY_TIMEOUT`] — dendrite's initial DB
//!   migration takes a few seconds, but full-suite CPU contention can
//!   stretch startup substantially).
//! - [`DendriteFixture::base_url`] — `http://127.0.0.1:<port>`.
//! - [`DendriteFixture::server_name`] — `test.local` (constant).
//! - [`DendriteFixture::create_user`] — registers a new user (open
//!   registration is enabled via the `--really-enable-open-registration`
//!   flag).
//! - [`DendriteFixture::create_room`] — creates a private room.
//! - [`DendriteFixture::invite_to_room`] — invites an mxid to a room.
//! - [`DendriteFixture::send_message`] — sends an `m.text` message to a
//!   room (used by the tests to play "alice" without touching the
//!   adapter under test).
//! - Drop kills the subprocess.

#![allow(dead_code)]

use ah_process_output::ReliableOutput;
use std::fs::{File, OpenOptions};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::Context;
use reqwest::StatusCode;
use tempfile::TempDir;

/// Stable server-name used by the fixture.  All test mxids are of the
/// form `@<localpart>:test.local`.
pub const FIXTURE_SERVER_NAME: &str = "test.local";

/// Allocate an OS-assigned free port on 127.0.0.1.
pub fn pick_free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    let port = listener.local_addr().expect("local_addr").port();
    drop(listener);
    port
}

#[derive(Debug)]
struct FixturePortReservation {
    port: u16,
    _lock: File,
}

fn port_lock_path(port: u16) -> PathBuf {
    std::env::temp_dir()
        .join("agent-harbor-test-port-locks")
        .join(format!("dendrite-{port}.lock"))
}

fn try_lock_fixture_port(port: u16) -> anyhow::Result<Option<File>> {
    let path = port_lock_path(port);
    let parent = path.parent().expect("fixture port lock has parent");
    std::fs::create_dir_all(parent)
        .with_context(|| format!("create fixture port lock directory {}", parent.display()))?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)
        .with_context(|| format!("open fixture port lock {}", path.display()))?;
    match lock.try_lock() {
        Ok(()) => Ok(Some(lock)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("reserve Dendrite fixture port {port}"))
        }
    }
}

fn reserve_bound_port(listener: TcpListener) -> anyhow::Result<Option<FixturePortReservation>> {
    let port = listener.local_addr().context("read reserved port")?.port();
    let Some(lock) = try_lock_fixture_port(port)? else {
        return Ok(None);
    };
    drop(listener);
    Ok(Some(FixturePortReservation { port, _lock: lock }))
}

fn reserve_free_port() -> anyhow::Result<FixturePortReservation> {
    const MAX_ATTEMPTS: usize = 32;
    for _ in 0..MAX_ATTEMPTS {
        let listener = TcpListener::bind("127.0.0.1:0").context("bind ephemeral fixture port")?;
        match reserve_bound_port(listener) {
            Ok(Some(reservation)) => return Ok(reservation),
            Ok(None) => continue,
            Err(error) => return Err(error),
        }
    }
    anyhow::bail!("reserve a Dendrite fixture port after {MAX_ATTEMPTS} attempts")
}

fn reserve_specific_port(port: u16) -> anyhow::Result<FixturePortReservation> {
    let listener = TcpListener::bind(("127.0.0.1", port))
        .with_context(|| format!("bind fixture port {port}"))?;
    reserve_bound_port(listener)?
        .ok_or_else(|| anyhow::anyhow!("Dendrite fixture port {port} is already reserved"))
}

fn read_file_tail(path: &std::path::Path, max_bytes: usize) -> String {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) => return format!("unavailable: {err}"),
    };
    let start = bytes.len().saturating_sub(max_bytes);
    String::from_utf8_lossy(&bytes[start..]).into_owned()
}

/// One dendrite subprocess + the HTTP port it listens on + its tempdir.
pub struct DendriteFixture {
    http_port: u16,
    child: Option<Child>,
    http: reqwest::Client,
    /// Prevent another test process from selecting this port between the
    /// availability probe and Dendrite binding it.
    _port_reservation: FixturePortReservation,
    /// Held so the temp dir lives as long as the fixture (matrix_key.pem
    /// + dendrite.yaml + the SQLite databases live here).
    _tempdir: TempDir,
}

pub const DENDRITE_HTTP_TIMEOUT: Duration = Duration::from_secs(60);
pub const DENDRITE_READY_TIMEOUT: Duration = Duration::from_secs(300);
const DENDRITE_SEND_MESSAGE_MAX_ATTEMPTS: usize = 3;
const DENDRITE_SEND_MESSAGE_RETRY_DELAY: Duration = Duration::from_millis(250);
const DENDRITE_LOG_TAIL_BYTES: usize = 16 * 1024;

pub fn dendrite_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(DENDRITE_HTTP_TIMEOUT)
        .build()
        .expect("build dendrite fixture reqwest client")
}

#[derive(Clone, Copy, Debug)]
struct SendMessageRetryPolicy {
    max_attempts: usize,
    retry_delay: Duration,
}

impl Default for SendMessageRetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: DENDRITE_SEND_MESSAGE_MAX_ATTEMPTS,
            retry_delay: DENDRITE_SEND_MESSAGE_RETRY_DELAY,
        }
    }
}

fn fresh_fixture_transaction_id() -> String {
    format!(
        "fixture-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    )
}

async fn send_message_with_retry(
    http: &reqwest::Client,
    base_url: &str,
    room_id: &str,
    sender_token: &str,
    body_text: &str,
    txn: &str,
    policy: SendMessageRetryPolicy,
) -> anyhow::Result<String> {
    let attempts = policy.max_attempts.max(1);
    let path = format!(
        "/_matrix/client/v3/rooms/{}/send/m.room.message/{}",
        urlencoding::encode(room_id),
        urlencoding::encode(txn),
    );
    let url = format!("{base_url}{path}");
    let payload = serde_json::json!({
        "msgtype": "m.text",
        "body": body_text,
    });
    let mut last_timeout: Option<String> = None;

    for attempt in 1..=attempts {
        let resp = http.put(&url).bearer_auth(sender_token).json(&payload).send().await;

        let resp = match resp {
            Ok(resp) => resp,
            Err(err) if err.is_timeout() && attempt < attempts => {
                last_timeout = Some(err.to_string());
                tokio::time::sleep(policy.retry_delay).await;
                continue;
            }
            Err(err) if err.is_timeout() => {
                let previous = last_timeout.as_deref().unwrap_or("none");
                anyhow::bail!(
                    "send_message timed out after {attempts} attempt(s) to {path}; \
                     previous_timeout={previous}; final_error={err}"
                );
            }
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "send_message HTTP request failed on attempt {attempt}/{attempts} to {path}"
                    )
                });
            }
        };

        let status = resp.status();
        let body = resp
            .text()
            .await
            .with_context(|| format!("read send_message response body from {path}"))?;
        let body: serde_json::Value = serde_json::from_str(&body).with_context(|| {
            format!("send_message returned non-JSON response ({status}) from {path}: {body}")
        })?;
        if !status.is_success() {
            anyhow::bail!("send_message failed ({status}) at {path}: {body}");
        }
        let event_id = body
            .get("event_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("missing event_id: {body}"))?
            .to_string();
        return Ok(event_id);
    }

    unreachable!("attempts is clamped to at least one");
}

impl DendriteFixture {
    /// Spawn dendrite on a dynamic port; return once
    /// `/_matrix/client/versions` responds (bounded by
    /// [`DENDRITE_READY_TIMEOUT`]).
    pub async fn start() -> Self {
        let reservation = reserve_free_port().expect("reserve dynamic Dendrite fixture port");
        Self::start_with_reservation(reservation).await
    }

    /// Spawn Dendrite on `port`, retaining a cross-process reservation until
    /// the fixture is dropped.
    pub async fn start_on_port(port: u16) -> Self {
        let reservation =
            reserve_specific_port(port).expect("reserve requested Dendrite fixture port");
        Self::start_with_reservation(reservation).await
    }

    async fn start_with_reservation(port_reservation: FixturePortReservation) -> Self {
        let port = port_reservation.port;
        let dendrite_bin = which::which("dendrite").unwrap_or_else(|err| {
            panic!(
                "dendrite binary not found on PATH (which::which error: {err}).\n\n\
                 Install via:\n  \
                 - Nix:   enter the ah devshell (includes matrix-dendrite)\n  \
                 - Linux / macOS: download from \
                   https://github.com/element-hq/dendrite/releases"
            )
        });
        let generate_keys_bin = which::which("generate-keys")
            .unwrap_or_else(|err| panic!("generate-keys binary not found on PATH: {err}"));
        let generate_config_bin = which::which("generate-config")
            .unwrap_or_else(|err| panic!("generate-config binary not found on PATH: {err}"));

        let tempdir = TempDir::new().expect("tempdir");
        let dir_path = tempdir.path();

        // 1. Generate the Ed25519 server signing key (matrix_key.pem).
        let key_path = dir_path.join("matrix_key.pem");
        let key_status = Command::new(&generate_keys_bin)
            .arg("-private-key")
            .arg(&key_path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap_or_else(|e| panic!("spawn generate-keys: {e}"));
        if !key_status.success() {
            panic!("generate-keys failed with status {key_status}");
        }

        // 2. Generate the dendrite.yaml config (with -ci defaults +
        //    -server test.local).  generate-config writes to stdout.
        let config_path = dir_path.join("dendrite.yaml");
        let config_out = Command::new(&generate_config_bin)
            .arg("-dir")
            .arg(dir_path)
            .arg("-ci")
            .arg("-server")
            .arg(FIXTURE_SERVER_NAME)
            .stderr(Stdio::null())
            .reliable_output()
            .unwrap_or_else(|e| panic!("spawn generate-config: {e}"));
        if !config_out.status.success() {
            panic!("generate-config failed with status {}", config_out.status);
        }

        // Sanitise the generated config: dendrite's `generate-config -ci`
        // emits `type: std` in the logging block, but the Windows build
        // of dendrite registers only `file` (and the file-rotating
        // variants) — `log_windows.go::SetupHookLogging` aborts with
        //   level=fatal msg="Unrecognised logging hook type: std"
        // before the HTTP listener binds, and the fixture then trips its
        // 20 s readiness probe with "dendrite subprocess did not become
        // ready". Replacing `type: std` with `type: file` is sufficient
        // — dendrite still writes to the log path the config carries,
        // it just goes through the cross-platform file hook.
        let mut config_text =
            String::from_utf8(config_out.stdout).expect("generate-config produced non-UTF-8 yaml");
        if cfg!(windows) {
            config_text = config_text.replace("- type: std", "- type: file");
        }
        std::fs::write(&config_path, &config_text).expect("write dendrite.yaml");

        // generate-config writes `params.path: <dir>/log` for the file
        // hook but does NOT create the directory itself; dendrite then
        // spams stderr with `Error writing to logfile: The system cannot
        // find the path specified` on every log statement. Those errors
        // are not fatal (the HTTP listener still binds and tests still
        // pass), but they balloon the test output and would mask real
        // startup failures. Pre-creating the dir keeps the run quiet.
        let _ = std::fs::create_dir_all(dir_path.join("log"));

        let stdout_log = dir_path.join("dendrite.stdout.log");
        let stderr_log = dir_path.join("dendrite.stderr.log");

        // 3. Spawn the long-running dendrite server.  Run from the
        //    tempdir so the relative `matrix_key.pem` path in the
        //    config resolves.
        let child = Command::new(&dendrite_bin)
            .arg("--config")
            .arg(&config_path)
            .arg("--http-bind-address")
            .arg(format!("127.0.0.1:{port}"))
            .arg("--really-enable-open-registration")
            .current_dir(dir_path)
            .stdout(Stdio::from(
                std::fs::File::create(&stdout_log).expect("create dendrite stdout log"),
            ))
            .stderr(Stdio::from(
                std::fs::File::create(&stderr_log).expect("create dendrite stderr log"),
            ))
            .spawn()
            .unwrap_or_else(|e| panic!("spawn dendrite: {e}"));

        let http = dendrite_http_client();

        let mut fixture = Self {
            http_port: port,
            child: Some(child),
            http,
            _port_reservation: port_reservation,
            _tempdir: tempdir,
        };

        // 4. Poll `/_matrix/client/versions` until it responds 200.
        //    dendrite's initial DB migration takes a few seconds, but on a
        //    heavily-loaded host the subprocess + migration is CPU-starved and
        //    can take much longer; keep this readiness wait robust under
        //    full-workspace contention while still failing loudly if dendrite
        //    never comes up.
        let deadline = Instant::now() + DENDRITE_READY_TIMEOUT;
        let mut last_http_error: Option<String> = None;
        loop {
            if Instant::now() > deadline {
                let diagnostics = fixture.readiness_diagnostics(last_http_error.as_deref());
                panic!(
                    "dendrite subprocess did not become ready within {:?} (HTTP at {}). {diagnostics}",
                    DENDRITE_READY_TIMEOUT,
                    fixture.base_url(),
                );
            }
            if let Some(status) = fixture.poll_child_exit_status() {
                let diagnostics = fixture.readiness_diagnostics(last_http_error.as_deref());
                panic!("dendrite subprocess exited before readiness with {status}. {diagnostics}");
            }
            let resp = fixture
                .http
                .get(format!("{}/_matrix/client/versions", fixture.base_url()))
                .send()
                .await;
            match resp {
                Ok(r) => {
                    if r.status().is_success() {
                        break;
                    }
                    last_http_error = Some(format!("versions endpoint returned {}", r.status()));
                }
                Err(err) => {
                    last_http_error = Some(err.to_string());
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        fixture
    }

    fn poll_child_exit_status(&mut self) -> Option<std::process::ExitStatus> {
        self.child
            .as_mut()
            .and_then(|child| child.try_wait().expect("poll dendrite child status"))
    }

    fn readiness_diagnostics(&mut self, last_http_error: Option<&str>) -> String {
        let child_status = match self.child.as_mut() {
            Some(child) => match child.try_wait() {
                Ok(Some(status)) => status.to_string(),
                Ok(None) => "still running".to_string(),
                Err(err) => format!("status unavailable: {err}"),
            },
            None => "child handle missing".to_string(),
        };
        let stdout_path = self._tempdir.path().join("dendrite.stdout.log");
        let stderr_path = self._tempdir.path().join("dendrite.stderr.log");
        format!(
            "child_status={child_status}; last_http_error={last_http_error:?}; stdout_log={}; stdout_tail={:?}; stderr_log={}; stderr_tail={:?}",
            stdout_path.display(),
            read_file_tail(&stdout_path, DENDRITE_LOG_TAIL_BYTES),
            stderr_path.display(),
            read_file_tail(&stderr_path, DENDRITE_LOG_TAIL_BYTES)
        )
    }

    /// Base URL `http://127.0.0.1:<port>` (no trailing slash).
    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.http_port)
    }

    /// Matrix user id for `localpart` on this fixture's server.
    pub fn mxid_for(localpart: &str) -> String {
        format!("@{localpart}:{FIXTURE_SERVER_NAME}")
    }

    /// HTTP port half of [`Self::base_url`].
    pub fn http_port(&self) -> u16 {
        self.http_port
    }

    /// The server-name dendrite is configured with.  All mxids issued
    /// by the fixture are of the form `@<localpart>:test.local`.
    pub fn server_name(&self) -> &str {
        FIXTURE_SERVER_NAME
    }

    /// Register a new user via `POST /_matrix/client/v3/register`
    /// using `m.login.dummy` auth (open registration is enabled at
    /// dendrite startup).  Returns `(mxid, access_token)`.
    pub async fn create_user(
        &self,
        localpart: &str,
        password: &str,
    ) -> anyhow::Result<(String, String)> {
        let resp = self
            .http
            .post(format!("{}/_matrix/client/v3/register", self.base_url()))
            .json(&serde_json::json!({
                "username": localpart,
                "password": password,
                "auth": { "type": "m.login.dummy" },
            }))
            .send()
            .await?;
        let status = resp.status();
        let body_text = resp.text().await.context("read register response body")?;
        let body: serde_json::Value = serde_json::from_str(&body_text).with_context(|| {
            format!("register returned non-JSON response ({status}): {body_text:?}")
        })?;
        if !status.is_success() {
            if body.get("errcode").and_then(|v| v.as_str()) == Some("M_USER_IN_USE") {
                return self.login_user(localpart, password).await;
            }
            anyhow::bail!("register failed ({status}): {body}");
        }
        let user_id = body
            .get("user_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("missing user_id in register response: {body}"))?
            .to_string();
        let access_token = body
            .get("access_token")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("missing access_token in register response: {body}"))?
            .to_string();
        Ok((user_id, access_token))
    }

    /// Login an existing fixture user. Used when a homeserver already has the
    /// requested localpart, which can happen after a previous failed test left
    /// a Dendrite process alive long enough for a later fixture to interact
    /// with it.
    pub async fn login_user(
        &self,
        localpart: &str,
        password: &str,
    ) -> anyhow::Result<(String, String)> {
        let resp = self
            .http
            .post(format!("{}/_matrix/client/v3/login", self.base_url()))
            .json(&serde_json::json!({
                "type": "m.login.password",
                "identifier": {
                    "type": "m.id.user",
                    "user": localpart,
                },
                "password": password,
            }))
            .send()
            .await?;
        let status = resp.status();
        let body: serde_json::Value = resp.json().await?;
        if !status.is_success() {
            anyhow::bail!("login failed ({status}): {body}");
        }
        let user_id = body
            .get("user_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("missing user_id in login response: {body}"))?
            .to_string();
        let access_token = body
            .get("access_token")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("missing access_token in login response: {body}"))?
            .to_string();
        Ok((user_id, access_token))
    }

    /// Create a private chat room.  Returns the new `!room_id:server`.
    pub async fn create_room(&self, creator_token: &str) -> anyhow::Result<String> {
        let resp = self
            .http
            .post(format!("{}/_matrix/client/v3/createRoom", self.base_url()))
            .bearer_auth(creator_token)
            .json(&serde_json::json!({ "preset": "private_chat" }))
            .send()
            .await?;
        let status = resp.status();
        let body: serde_json::Value = resp.json().await?;
        if !status.is_success() {
            anyhow::bail!("createRoom failed ({status}): {body}");
        }
        let room_id = body
            .get("room_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("missing room_id: {body}"))?
            .to_string();
        Ok(room_id)
    }

    /// Invite `target_mxid` to `room_id` as `inviter_token`.
    pub async fn invite_to_room(
        &self,
        room_id: &str,
        inviter_token: &str,
        target_mxid: &str,
    ) -> anyhow::Result<()> {
        let path = format!(
            "/_matrix/client/v3/rooms/{}/invite",
            urlencoding::encode(room_id),
        );
        let resp = self
            .http
            .post(format!("{}{}", self.base_url(), path))
            .bearer_auth(inviter_token)
            .json(&serde_json::json!({ "user_id": target_mxid }))
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            anyhow::bail!("invite failed ({status}): {body}");
        }
        Ok(())
    }

    /// Send an `m.text` message into `room_id` as `sender_token`.  The
    /// transaction id is monotonic per-call and stable across bounded
    /// retries so request timeouts remain idempotent.
    pub async fn send_message(
        &self,
        room_id: &str,
        sender_token: &str,
        body: &str,
    ) -> anyhow::Result<String> {
        let txn = fresh_fixture_transaction_id();
        send_message_with_retry(
            &self.http,
            &self.base_url(),
            room_id,
            sender_token,
            body,
            &txn,
            SendMessageRetryPolicy::default(),
        )
        .await
    }

    /// Perform an authenticated `/sync` long-poll for the caller (used
    /// by the test to verify the bot's reply landed in alice's stream).
    pub async fn sync_once(
        &self,
        access_token: &str,
        since: Option<&str>,
        timeout_ms: u32,
    ) -> anyhow::Result<serde_json::Value> {
        let mut req = self
            .http
            .get(format!("{}/_matrix/client/v3/sync", self.base_url()))
            .bearer_auth(access_token)
            .query(&[("timeout", timeout_ms.to_string())]);
        if let Some(s) = since {
            if !s.is_empty() {
                req = req.query(&[("since", s.to_string())]);
            }
        }
        let resp = req.send().await?;
        let status = resp.status();
        let body: serde_json::Value = resp.json().await?;
        if !status.is_success() {
            anyhow::bail!("sync failed ({status}): {body}");
        }
        Ok(body)
    }

    /// Return the current membership state event for `user_id` in
    /// `room_id`, as visible to `access_token`.
    pub async fn room_member_state(
        &self,
        access_token: &str,
        room_id: &str,
        user_id: &str,
    ) -> anyhow::Result<Option<serde_json::Value>> {
        let path = format!(
            "/_matrix/client/v3/rooms/{}/state/m.room.member/{}",
            urlencoding::encode(room_id),
            urlencoding::encode(user_id),
        );
        let resp = self
            .http
            .get(format!("{}{}", self.base_url(), path))
            .bearer_auth(access_token)
            .send()
            .await?;
        let status = resp.status();
        let body: serde_json::Value = resp.json().await?;
        if status == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !status.is_success() {
            anyhow::bail!("room member state failed ({status}): {body}");
        }
        Ok(Some(body))
    }
}

impl Drop for DendriteFixture {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod readiness_budget_tests {
    use super::{
        DENDRITE_HTTP_TIMEOUT, DENDRITE_READY_TIMEOUT, DENDRITE_SEND_MESSAGE_MAX_ATTEMPTS,
        DENDRITE_SEND_MESSAGE_RETRY_DELAY, SendMessageRetryPolicy, read_file_tail,
        reserve_free_port, reserve_specific_port, send_message_with_retry,
    };
    use std::path::PathBuf;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn write_test_log(test_name: &str, contents: &str) -> PathBuf {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock should be after epoch")
            .as_nanos();
        let dir = PathBuf::from("target/test-logs/ah-rest-server/matrix-fixture");
        std::fs::create_dir_all(&dir).expect("create Matrix fixture test log directory");
        let path = dir.join(format!("{test_name}-{}-{now}.log", std::process::id()));
        std::fs::write(&path, contents).expect("write Matrix fixture test log");
        path
    }

    fn send_message_worst_case_timeout_budget() -> Duration {
        let mut budget = Duration::ZERO;
        for _ in 0..DENDRITE_SEND_MESSAGE_MAX_ATTEMPTS {
            budget += DENDRITE_HTTP_TIMEOUT;
        }
        for _ in 1..DENDRITE_SEND_MESSAGE_MAX_ATTEMPTS {
            budget += DENDRITE_SEND_MESSAGE_RETRY_DELAY;
        }
        budget
    }

    fn retry_attempt_budget_includes_a_retry(max_attempts: usize) -> bool {
        max_attempts >= 2
    }

    #[test]
    fn dendrite_readiness_timeout_leaves_nextest_fixture_headroom() {
        assert!(
            DENDRITE_READY_TIMEOUT >= Duration::from_secs(300),
            "Dendrite startup can be CPU-starved by the full Rust suite and \
             must have enough fixture-level headroom to emit diagnostics"
        );
    }

    #[test]
    fn dendrite_send_message_retry_budget_has_full_suite_headroom() {
        assert!(
            DENDRITE_HTTP_TIMEOUT >= Duration::from_secs(60),
            "individual Dendrite HTTP calls can be CPU-starved under the full \
             Rust suite and need more than the old 30s budget"
        );
        assert!(
            retry_attempt_budget_includes_a_retry(DENDRITE_SEND_MESSAGE_MAX_ATTEMPTS),
            "Matrix sends are idempotent by transaction id, so transient \
             request timeouts should get at least one retry"
        );
        assert!(
            send_message_worst_case_timeout_budget() < DENDRITE_READY_TIMEOUT,
            "send retries must remain bounded below the fixture readiness budget"
        );
    }

    #[test]
    fn dendrite_log_tail_reports_recent_output() {
        let tempdir = tempfile::TempDir::new().expect("tempdir");
        let path = tempdir.path().join("dendrite.stderr.log");
        std::fs::write(&path, "old diagnostic\nrecent diagnostic\n").expect("write test log");

        assert_eq!(
            read_file_tail(&path, "recent diagnostic\n".len()),
            "recent diagnostic\n"
        );
        assert!(
            read_file_tail(&tempdir.path().join("missing.log"), 128).starts_with("unavailable:"),
            "missing logs should be reported as unavailable"
        );
    }

    #[test]
    fn dendrite_port_reservation_excludes_competing_fixture() {
        let reservation = reserve_free_port().expect("reserve first fixture port");
        let competing = reserve_specific_port(reservation.port);
        let details = match &competing {
            Ok(other) => format!(
                "unexpected duplicate reservations on port {} and {}",
                reservation.port, other.port
            ),
            Err(error) => format!(
                "second reservation on port {} was rejected: {error:#}",
                reservation.port
            ),
        };
        let log = write_test_log(
            "dendrite-port-reservation-excludes-competing-fixture",
            &details,
        );
        assert!(
            competing.is_err(),
            "a live fixture port reservation must exclude competing test processes; log={}",
            log.display()
        );
    }

    #[tokio::test]
    async fn send_message_retries_timeout_with_stable_transaction_id() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind local HTTP listener");
        let base_url = format!("http://{}", listener.local_addr().expect("local addr"));
        let seen_paths = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let server_paths = seen_paths.clone();

        let server = tokio::spawn(async move {
            let mut valid_attempt = 0;
            while valid_attempt < 2 {
                let (mut stream, _) = listener.accept().await.expect("accept request");
                let Some(path) = read_request_path(&mut stream).await.expect("read request path")
                else {
                    // Under full-suite CPU saturation reqwest can exhaust a very
                    // short request deadline before it writes the HTTP head. That
                    // transport-only connection is not a Matrix send attempt and
                    // must not consume one of the two valid request slots.
                    continue;
                };
                server_paths.lock().expect("seen paths lock").push(path);
                let attempt = valid_attempt;
                valid_attempt += 1;
                tokio::spawn(async move {
                    serve_retry_probe_response(stream, attempt).await;
                });
            }
        });

        let http = reqwest::Client::builder()
            .timeout(Duration::from_millis(250))
            .build()
            .expect("build short-timeout client");
        let event_id = send_message_with_retry(
            &http,
            &base_url,
            "!room:test.local",
            "fixture-token",
            "/bind fixture",
            "stable-txn",
            SendMessageRetryPolicy {
                max_attempts: 3,
                retry_delay: Duration::from_millis(1),
            },
        )
        .await
        .expect("retrying send_message should succeed");

        assert_eq!(event_id, "$event:test.local");
        server.await.expect("server accept loop completes");

        let paths = seen_paths.lock().expect("seen paths lock").clone();
        assert_eq!(paths.len(), 2, "expected one timeout and one retry");
        assert_eq!(
            paths[0], paths[1],
            "retries must reuse the same Matrix transaction id path"
        );
        assert!(
            paths[0].ends_with("/send/m.room.message/stable-txn"),
            "unexpected send path: {}",
            paths[0]
        );
    }

    async fn serve_retry_probe_response(mut stream: tokio::net::TcpStream, attempt: usize) {
        if attempt == 0 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            return;
        }

        let body = r#"{"event_id":"$event:test.local"}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\n\
             content-type: application/json\r\n\
             content-length: {}\r\n\
             connection: close\r\n\
             \r\n\
             {}",
            body.len(),
            body
        );
        stream.write_all(response.as_bytes()).await.expect("write response");
    }

    async fn read_request_path(
        stream: &mut tokio::net::TcpStream,
    ) -> anyhow::Result<Option<String>> {
        let mut buf = Vec::new();
        let mut chunk = [0_u8; 1024];
        loop {
            let n = stream.read(&mut chunk).await?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if buf.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }

        if buf.is_empty() {
            return Ok(None);
        }

        let request = String::from_utf8_lossy(&buf);
        let first_line = request
            .lines()
            .next()
            .ok_or_else(|| anyhow::anyhow!("non-empty HTTP request has no request line"))?;
        let path = first_line
            .split_whitespace()
            .nth(1)
            .ok_or_else(|| anyhow::anyhow!("request line missing path: {first_line}"))?;
        Ok(Some(path.to_string()))
    }
}
