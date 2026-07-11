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

use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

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
    /// Held so the temp dir lives as long as the fixture (matrix_key.pem
    /// + dendrite.yaml + the SQLite databases live here).
    _tempdir: TempDir,
}

pub const DENDRITE_HTTP_TIMEOUT: Duration = Duration::from_secs(30);
pub const DENDRITE_READY_TIMEOUT: Duration = Duration::from_secs(300);
const DENDRITE_LOG_TAIL_BYTES: usize = 16 * 1024;

pub fn dendrite_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(DENDRITE_HTTP_TIMEOUT)
        .build()
        .expect("build dendrite fixture reqwest client")
}

impl DendriteFixture {
    /// Spawn dendrite on a dynamic port; return once
    /// `/_matrix/client/versions` responds (bounded by
    /// [`DENDRITE_READY_TIMEOUT`]).
    pub async fn start() -> Self {
        let port = pick_free_port();
        Self::start_on_port(port).await
    }

    /// Spawn dendrite on `port`.  Caller is responsible for ensuring
    /// the port is free.
    pub async fn start_on_port(port: u16) -> Self {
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
            .output()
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
        let body: serde_json::Value = resp.json().await?;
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
    /// transaction id is monotonic per-call so retries are safe.
    pub async fn send_message(
        &self,
        room_id: &str,
        sender_token: &str,
        body: &str,
    ) -> anyhow::Result<String> {
        // Per-call monotonic txn id using nanos to avoid collisions
        // across rapid sends.
        let txn = format!(
            "fixture-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let path = format!(
            "/_matrix/client/v3/rooms/{}/send/m.room.message/{}",
            urlencoding::encode(room_id),
            urlencoding::encode(&txn),
        );
        let resp = self
            .http
            .put(format!("{}{}", self.base_url(), path))
            .bearer_auth(sender_token)
            .json(&serde_json::json!({
                "msgtype": "m.text",
                "body": body,
            }))
            .send()
            .await?;
        let status = resp.status();
        let body: serde_json::Value = resp.json().await?;
        if !status.is_success() {
            anyhow::bail!("send_message failed ({status}): {body}");
        }
        let event_id = body
            .get("event_id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("missing event_id: {body}"))?
            .to_string();
        Ok(event_id)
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
    use super::{DENDRITE_READY_TIMEOUT, read_file_tail};
    use std::time::Duration;

    #[test]
    fn dendrite_readiness_timeout_leaves_nextest_fixture_headroom() {
        assert!(
            DENDRITE_READY_TIMEOUT >= Duration::from_secs(300),
            "Dendrite startup can be CPU-starved by the full Rust suite and \
             must have enough fixture-level headroom to emit diagnostics"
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
}
