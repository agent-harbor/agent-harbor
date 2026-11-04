// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![cfg(unix)]

//! Self-Hosted-Fleet.md §3.3, default token-signing key: an OSS hub with
//! API-key authentication, no `AH_JWT_SECRET` and no `--server-token-key`
//! provisions `token-signing.key` in its agent-harbor state directory, so the
//! `ah login` session exchange works out of the box and its sessions survive
//! restarts, instead of answering the exchange with the
//! `session_signing_unavailable` 503 it used to return.
//!
//! Nothing is mocked. Every test starts a real `ah server start` process
//! through the shared OSS hub harness (`common/oss_hub_harness.rs`), with
//! `AH_HOME` pointing at a temporary directory. The state directory
//! resolution, the key file on disk (mode and content), the session secret
//! derived from that key and the REST exchange are all production code paths.
//! No executor enrolls, so the fleet listener runs idle.
//!
//! Tests:
//! * `test_api_key_hub_provisions_default_token_key`: (a) the first start with
//!   an API key and no flag writes `<AH_HOME>/token-signing.key`, mode 0600,
//!   holding 32 random bytes hex-encoded.
//! * `test_default_token_key_keeps_sessions_across_restart`: (b) a session
//!   exchanged before a restart is accepted after it. The key file is not
//!   regenerated, so the session secret derived from it is the same. A bogus
//!   bearer token is refused, so the acceptance is not vacuous.
//! * `test_hub_without_api_key_provisions_no_token_key`: (c) a hub with no REST
//!   API-key authentication creates no file.
//! * `test_explicit_server_token_key_wins_over_default`: an explicit
//!   `--server-token-key` names the key file, and the default is not created.
//! * `test_unusable_default_token_key_fails_startup`: the default path cannot
//!   be read, so startup fails, and the error names the path and the flag.
//!
//! Mocks: none. The only stand-ins are the harness's `/bin/echo` ACP agent
//! and its loopback ports, which the shared harness uses for every hub suite.

#[path = "common/oss_hub_harness.rs"]
mod oss_hub_harness;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use oss_hub_harness::{Hub, TestLog};
use reqwest::StatusCode;

const SUITE: &str = "oss-hub-default-token-key";

/// The file name the access point provisions under the state directory
/// (`DEFAULT_TOKEN_SIGNING_KEY_FILE` in `ah-cli`'s `access_point.rs`).
const DEFAULT_KEY_FILE: &str = "token-signing.key";

fn default_key_path(ah_home: &Path) -> PathBuf {
    ah_home.join(DEFAULT_KEY_FILE)
}

fn mode(path: &Path) -> Result<u32> {
    use std::os::unix::fs::PermissionsExt as _;
    Ok(std::fs::metadata(path)
        .with_context(|| format!("stat {}", path.display()))?
        .permissions()
        .mode()
        & 0o777)
}

/// Exchange the hub's API key for a session and return its access token.
async fn exchange_session(hub: &Hub) -> Result<String> {
    let session: serde_json::Value = reqwest::Client::new()
        .post(format!("{}/api/v1/auth/api-key/session", hub.rest_base()))
        .header(
            reqwest::header::AUTHORIZATION,
            format!("ApiKey {}", hub.api_key),
        )
        .json(&serde_json::json!({ "device_name": "default-token-key-test", "scopes": [] }))
        .send()
        .await
        .context("POST /api/v1/auth/api-key/session")?
        .error_for_status()
        .context("the API-key session exchange must work without AH_JWT_SECRET")?
        .json()
        .await
        .context("decode the session")?;
    Ok(session["access_token"]
        .as_str()
        .context("the session has no access_token")?
        .to_string())
}

/// The status of an authenticated read made with a bearer token.
async fn bearer_status(hub: &Hub, token: &str) -> Result<StatusCode> {
    let response = reqwest::Client::new()
        .get(format!("{}/api/v1/executors", hub.rest_base()))
        .bearer_auth(token)
        .send()
        .await
        .context("GET /api/v1/executors")?;
    Ok(response.status())
}

/// (a) An API-key hub with no flag and no `AH_JWT_SECRET` provisions the
/// default key on first start, private to its owner.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_api_key_hub_provisions_default_token_key() -> Result<()> {
    let mut log = TestLog::create(SUITE, "test_api_key_hub_provisions_default_token_key")?;
    let tmp = tempfile::tempdir().context("tempdir")?;
    let hub = Hub::new(tmp.path().join("ah-home"), "default-key")?;
    let key_path = default_key_path(&hub.ah_home);
    ensure!(!key_path.exists(), "no key exists before the first start");

    let mut server = hub.start(&[], &mut log, "phase 1 (api key, no flag)").await?;
    server.stop();

    ensure!(
        key_path.is_file(),
        "the first start provisions {}; {}",
        key_path.display(),
        log.context()
    );
    assert_eq!(mode(&key_path)?, 0o600, "the default key is private (0600)");
    let content = std::fs::read_to_string(&key_path)?;
    let hex = content.trim_end();
    assert_eq!(
        hex.len(),
        64,
        "32 random bytes, hex-encoded; {}",
        log.context()
    );
    assert!(
        hex.bytes().all(|b| b.is_ascii_hexdigit()),
        "the key is hex-encoded; {}",
        log.context()
    );
    Ok(())
}

/// (b) Sessions survive a restart because the restarted hub reads the same
/// key file and derives the same session secret from it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_default_token_key_keeps_sessions_across_restart() -> Result<()> {
    let mut log = TestLog::create(
        SUITE,
        "test_default_token_key_keeps_sessions_across_restart",
    )?;
    let tmp = tempfile::tempdir().context("tempdir")?;
    let hub = Hub::new(tmp.path().join("ah-home"), "restart-key")?;
    let key_path = default_key_path(&hub.ah_home);

    let mut server = hub.start(&[], &mut log, "phase 1 (first start)").await?;
    let token = exchange_session(&hub).await?;
    ensure!(
        bearer_status(&hub, &token).await? == StatusCode::OK,
        "the session is accepted before the restart; {}",
        log.context()
    );
    ensure!(
        bearer_status(&hub, "not-a-session").await? == StatusCode::UNAUTHORIZED,
        "a bogus bearer token is refused, so the check discriminates; {}",
        log.context()
    );
    let key_before = std::fs::read(&key_path)?;
    server.stop();

    let mut server = hub.start(&[], &mut log, "phase 2 (restart)").await?;
    ensure!(
        std::fs::read(&key_path)? == key_before,
        "the restart reuses the key file rather than regenerating it; {}",
        log.context()
    );
    ensure!(
        bearer_status(&hub, &token).await? == StatusCode::OK,
        "the session exchanged before the restart is still accepted after it; {}",
        log.context()
    );
    server.stop();
    Ok(())
}

/// (c) A hub with no REST API-key authentication provisions no key file: the
/// default exists for the API-key session exchange only.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_hub_without_api_key_provisions_no_token_key() -> Result<()> {
    let mut log = TestLog::create(SUITE, "test_hub_without_api_key_provisions_no_token_key")?;
    let tmp = tempfile::tempdir().context("tempdir")?;
    let hub = Hub::new(tmp.path().join("ah-home"), "no-auth")?.without_api_key();
    let key_path = default_key_path(&hub.ah_home);

    let mut server = hub.start(&[], &mut log, "phase 1 (no api key)").await?;
    server.stop();

    ensure!(
        !key_path.exists(),
        "a hub without API-key authentication creates no default key; {}",
        log.context()
    );
    Ok(())
}

/// An explicit `--server-token-key` names the file the hub uses, so the
/// default is not created next to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_explicit_server_token_key_wins_over_default() -> Result<()> {
    let mut log = TestLog::create(SUITE, "test_explicit_server_token_key_wins_over_default")?;
    let tmp = tempfile::tempdir().context("tempdir")?;
    let hub = Hub::new(tmp.path().join("ah-home"), "explicit-key")?;
    let key_path = default_key_path(&hub.ah_home);
    let explicit = tmp.path().join("identity").join("token.key");

    let mut server = hub
        .start(
            &[
                "--server-token-key".to_string(),
                explicit.to_string_lossy().into_owned(),
            ],
            &mut log,
            "phase 1 (explicit key)",
        )
        .await?;
    server.stop();

    ensure!(
        explicit.is_file(),
        "the explicit key file is generated; {}",
        log.context()
    );
    ensure!(
        !key_path.exists(),
        "the default key is not created when a key is given explicitly; {}",
        log.context()
    );
    Ok(())
}

/// A default path that exists but cannot be read as a key stops startup. The
/// error names the file and `--server-token-key`, and the hub does not start
/// without a session key.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_unusable_default_token_key_fails_startup() -> Result<()> {
    let mut log = TestLog::create(SUITE, "test_unusable_default_token_key_fails_startup")?;
    let tmp = tempfile::tempdir().context("tempdir")?;
    let hub = Hub::new(tmp.path().join("ah-home"), "broken-key")?;
    let key_path = default_key_path(&hub.ah_home);
    // A directory where the key file must be: present, so it is loaded, and
    // not readable as key material.
    std::fs::create_dir_all(&key_path)?;

    let outcome = hub.start(&[], &mut log, "phase 1 (unusable default key)").await;
    ensure!(
        outcome.is_err(),
        "startup must fail without a usable token-signing key; {}",
        log.context()
    );
    let output = std::fs::read_to_string(log.path())?;
    ensure!(
        output.contains(&key_path.display().to_string()),
        "the startup error names the default key path; {}",
        log.context()
    );
    ensure!(
        output.contains("--server-token-key"),
        "the startup error names the --server-token-key flag; {}",
        log.context()
    );
    Ok(())
}
