// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-credential request limits of the two session-import routes
//! (`specs/Fleet-Session-Archive.md` §3, "Request limits of the import
//! routes"; Hub-Synced-Session-Search HSS1): 12 held lookups and 120
//! registrations a minute per credential, `429` with `Retry-After` past
//! that, checked before the body or the database is read.
//!
//! * `held_lookup_admits_twelve_a_minute_per_token`: at the default limits,
//!   one `session_import` token's 13th lookup in a minute is `429` with a
//!   `Retry-After` within the minute; another token, and the owner's API key
//!   (the tenant's bucket), are not affected. The defaults themselves are 12
//!   and 120.
//! * `registration_admits_120_a_minute_per_credential`: at the default
//!   limits, the 121st registration of one credential in a minute is `429`.
//!   The 120 it admits are malformed (`400`): a request is counted whatever
//!   its answer, so the limit is reached without 120 real imports.
//! * `over_limit_requests_do_no_database_work_and_the_window_recovers`: on a
//!   server whose limits are lowered to a 2-second window, an over-limit
//!   registration with a malformed body is `429`, not `400` (the handler
//!   never ran), and an over-limit valid one creates no session (a later
//!   lookup does not hold it); a caller authenticated with the owner's key
//!   cannot escape its bucket by changing `device_id` or `X-User-Id`; and
//!   after the `Retry-After`, both routes admit the token again.
//!
//! The limiter's memory bound is a unit test of `SlidingWindowLimiter`
//! (`sliding_window_memory_is_bounded_by_its_key_bound` in
//! `src/middleware/rate_limit.rs`).
//!
//! # Mocks
//!
//! None. A real `ah-rest-server` over HTTP on a real SQLite database and
//! recordings directory; tokens are minted with the server's own signer, as
//! `session_import_api.rs` and `session_import_held_api.rs` do. The only
//! departure from a production server is the lowered limits of the recovery
//! test (`ServerConfig::session_import_rate_limit`), so it waits two seconds
//! instead of a minute.

use std::{collections::HashMap, sync::Arc, time::Duration};

use ah_local_db::Database;
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig,
    config::SessionImportRateLimitConfig,
    dependencies::DefaultServerDependencies,
    recording_upload_auth::{
        RECORDING_UPLOAD_TOKEN_TTL, RecordingUploadTokens, SessionImportGrant,
    },
};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::{net::TcpListener, task::JoinHandle};

const TEST_JWT_SECRET: &str = "import-limit-test-secret-do-not-use-in-production";
const OWNER_KEY: &str = "import-limit-owner-api-key";
const HELD: &str = "/api/v1/sessions/import/held";
const REGISTER: &str = "/api/v1/sessions/import";

// =============================================================================
// Harness
// =============================================================================

struct Harness {
    base_url: String,
    _db: Arc<Database>,
    handle: JoinHandle<()>,
    client: Client,
    _tmp: TempDir,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// A real single-user server with a recordings directory, the owner key, the
/// test session secret (which derives the recording-upload signer) and the
/// import limits `limits`.
async fn spawn_server(limits: SessionImportRateLimitConfig) -> Harness {
    let tmp = TempDir::new().expect("tempdir");
    let recordings_dir = tmp.path().join("recordings");
    std::fs::create_dir_all(&recordings_dir).expect("recordings dir");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let config = ServerConfig {
        bind_addr: addr,
        recordings_dir: Some(recordings_dir),
        deployment_mode: DeploymentMode::SingleUser,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        api_key: Some(OWNER_KEY.to_string()),
        api_keys: Some(HashMap::new()),
        session_import_rate_limit: limits,
        ..Default::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone())
        .await
        .expect("server deps");
    let (state, mut abort_handles) = deps.into_state_with_abort_handles();
    let db = state.db.clone();
    let server = Server::with_state(config, state).await.expect("server");
    let server = server.bind_with_listener(listener).await.expect("listener");
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        server.serve().await.expect("serve");
        for abort in abort_handles.drain(..) {
            abort.abort();
        }
    });
    let client = Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while client
        .get(format!("{base_url}/api/v1/healthz"))
        .send()
        .await
        .map(|r| !r.status().is_success())
        .unwrap_or(true)
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "server never healthy"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Harness {
        base_url,
        _db: db,
        handle,
        client,
        _tmp: tmp,
    }
}

/// The credential a request carries.
#[derive(Clone)]
enum Auth {
    /// The owner's API key, with an optional cooperative `X-User-Id`.
    ApiKey(Option<&'static str>),
    /// A recording-upload token.
    Token(String),
}

impl Auth {
    fn apply(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self {
            Auth::ApiKey(user) => {
                let request = request.header("Authorization", format!("ApiKey {OWNER_KEY}"));
                match user {
                    Some(user) => request.header("X-User-Id", *user),
                    None => request,
                }
            }
            Auth::Token(token) => {
                request.header("Authorization", format!("AhRecordingToken {token}"))
            }
        }
    }
}

/// A `session_import` token of `executor_id` in tenant zero, minted with the
/// server's own signer.
fn import_token(executor_id: &str) -> Auth {
    let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    Auth::Token(
        RecordingUploadTokens::from_session_secret(TEST_JWT_SECRET)
            .mint_session_import(
                SessionImportGrant {
                    executor_id,
                    org_id: &org,
                    owner_user_id: None,
                },
                RECORDING_UPLOAD_TOKEN_TTL,
            )
            .expect("mint"),
    )
}

/// A valid registration of `native_session_id` (`device_id` for the owner's
/// key; a token ignores it).
fn registration(native_session_id: &str, device_id: Option<&str>) -> Value {
    let native = native_session_id.as_bytes();
    let mut body = json!({
        "agent": "claude-code",
        "native_session_id": native_session_id,
        "origin_host": "limit-host",
        "converter_version": 1,
        "native_len": native.len(),
        "native_sha256": hex::encode(Sha256::digest(native)),
    });
    if let Some(device_id) = device_id {
        body["device_id"] = json!(device_id);
    }
    body
}

/// A held lookup of the `claude-code` keys `natives`.
fn lookup(natives: &[&str], device_id: Option<&str>) -> Value {
    let mut body = json!({
        "sessions": natives
            .iter()
            .map(|native| json!({"agent": "claude-code", "native_session_id": native}))
            .collect::<Vec<_>>(),
    });
    if let Some(device_id) = device_id {
        body["device_id"] = json!(device_id);
    }
    body
}

/// `POST path` with `auth` and a JSON `body` (or the raw `raw` bytes): the
/// status, the `Retry-After` in seconds, and the JSON answer.
async fn send(
    h: &Harness,
    auth: &Auth,
    path: &str,
    body: Result<&Value, &'static str>,
) -> (StatusCode, Option<u64>, Value) {
    let request = auth.apply(h.client.post(format!("{}{path}", h.base_url)));
    let request = match body {
        Ok(body) => request.json(body),
        Err(raw) => request.header("Content-Type", "application/json").body(raw),
    };
    let response = request.send().await.expect("request");
    let status = response.status();
    let retry_after = response.headers().get(reqwest::header::RETRY_AFTER).map(|value| {
        value
            .to_str()
            .expect("Retry-After is text")
            .parse::<u64>()
            .expect("Retry-After is delay-seconds")
    });
    let answer = response.json::<Value>().await.unwrap_or(Value::Null);
    (status, retry_after, answer)
}

/// Assert a `429` with a `Retry-After` of 1 to `window_secs` seconds, and
/// return it.
fn assert_limited(
    (status, retry_after, answer): (StatusCode, Option<u64>, Value),
    window_secs: u64,
    what: &str,
) -> u64 {
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{what}: {answer}");
    let retry_after = retry_after.unwrap_or_else(|| panic!("{what}: no Retry-After"));
    assert!(
        (1..=window_secs).contains(&retry_after),
        "{what}: Retry-After {retry_after} is not within the {window_secs}-second window"
    );
    retry_after
}

// =============================================================================
// Tests
// =============================================================================

#[tokio::test(flavor = "multi_thread")]
async fn held_lookup_admits_twelve_a_minute_per_token() {
    let defaults = SessionImportRateLimitConfig::default();
    assert_eq!(defaults.held_per_window, 12, "the decided held limit");
    assert_eq!(
        defaults.register_per_window, 120,
        "the decided registration limit"
    );
    assert_eq!(defaults.window, Duration::from_secs(60), "a minute");
    let h = spawn_server(defaults).await;
    let host_a = import_token("limit-executor-a");
    let host_b = import_token("limit-executor-b");

    for n in 1..=12 {
        let (status, _, answer) = send(&h, &host_a, HELD, Ok(&lookup(&["k"], None))).await;
        assert_eq!(status, StatusCode::OK, "lookup {n} of 12: {answer}");
    }
    let refused = send(&h, &host_a, HELD, Ok(&lookup(&["k"], None))).await;
    assert!(
        refused.2.to_string().contains("12 requests per 60 s"),
        "the refusal names the limit: {}",
        refused.2
    );
    assert_limited(refused, 60, "the 13th lookup in a minute");
    // A token of the same executor, minted again, is the same bucket.
    assert_limited(
        send(
            &h,
            &import_token("limit-executor-a"),
            HELD,
            Ok(&lookup(&["k"], None)),
        )
        .await,
        60,
        "a new token of the same executor",
    );
    // Another executor's token, and the owner's key, have buckets of their own.
    let (status, _, answer) = send(&h, &host_b, HELD, Ok(&lookup(&["k"], None))).await;
    assert_eq!(status, StatusCode::OK, "another token: {answer}");
    let device = ah_device_id::DeviceId::random();
    let (status, _, answer) = send(
        &h,
        &Auth::ApiKey(None),
        HELD,
        Ok(&lookup(&["k"], Some(device.as_str()))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "the owner's key: {answer}");
    // The registration counts in its own buckets.
    let (status, _, answer) = send(&h, &host_a, REGISTER, Ok(&registration("a-1", None))).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the token still registers: {answer}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn registration_admits_120_a_minute_per_credential() {
    let h = spawn_server(SessionImportRateLimitConfig::default()).await;
    let host = import_token("limit-executor-r");
    // Malformed registrations: counted, answered `400` by the handler.
    for n in 1..=120 {
        let (status, _, answer) = send(&h, &host, REGISTER, Ok(&json!({"agent": ""}))).await;
        assert!(
            status == StatusCode::BAD_REQUEST || status == StatusCode::UNPROCESSABLE_ENTITY,
            "registration {n} of 120 reaches the handler: {status} {answer}"
        );
    }
    assert_limited(
        send(&h, &host, REGISTER, Ok(&registration("r-121", None))).await,
        60,
        "the 121st registration in a minute",
    );
    let (status, _, answer) = send(
        &h,
        &import_token("limit-executor-other"),
        REGISTER,
        Ok(&registration("other-1", None)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "another token: {answer}");
}

#[tokio::test(flavor = "multi_thread")]
async fn over_limit_requests_do_no_database_work_and_the_window_recovers() {
    let h = spawn_server(SessionImportRateLimitConfig {
        held_per_window: 2,
        register_per_window: 3,
        window: Duration::from_secs(2),
    })
    .await;
    let host = import_token("limit-executor-w");
    let other = import_token("limit-executor-x");

    for n in 1..=3 {
        let native = format!("w-{n}");
        let (status, _, answer) = send(&h, &host, REGISTER, Ok(&registration(&native, None))).await;
        assert_eq!(status, StatusCode::OK, "registration {n} of 3: {answer}");
    }
    // Over the limit, a malformed body is not even parsed: `429`, not `400`.
    assert_limited(
        send(&h, &host, REGISTER, Err("{ not json")).await,
        2,
        "an over-limit malformed registration",
    );
    // A valid over-limit registration writes nothing.
    assert_limited(
        send(&h, &host, REGISTER, Ok(&registration("w-refused", None))).await,
        2,
        "an over-limit registration",
    );
    // Another token is not affected.
    let (status, _, answer) = send(&h, &other, REGISTER, Ok(&registration("x-1", None))).await;
    assert_eq!(status, StatusCode::OK, "another token: {answer}");

    // The owner's key: one bucket for the tenant, whatever the device id or
    // the cooperative user id says.
    for n in 1..=3 {
        let device = ah_device_id::DeviceId::random();
        let (status, _, answer) = send(
            &h,
            &Auth::ApiKey(None),
            REGISTER,
            Ok(&registration(&format!("key-{n}"), Some(device.as_str()))),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "key registration {n}: {answer}");
    }
    let fresh_device = ah_device_id::DeviceId::random();
    assert_limited(
        send(
            &h,
            &Auth::ApiKey(None),
            REGISTER,
            Ok(&registration("key-4", Some(fresh_device.as_str()))),
        )
        .await,
        2,
        "another device id under the same key",
    );
    assert_limited(
        send(
            &h,
            &Auth::ApiKey(Some("someone-else")),
            REGISTER,
            Ok(&registration("key-5", Some(fresh_device.as_str()))),
        )
        .await,
        2,
        "another X-User-Id under the same key",
    );

    // The held lookup: two admitted, the third refused.
    for n in 1..=2 {
        let (status, _, answer) = send(&h, &host, HELD, Ok(&lookup(&["w-1"], None))).await;
        assert_eq!(status, StatusCode::OK, "lookup {n} of 2: {answer}");
    }
    let wait = assert_limited(
        send(&h, &host, HELD, Ok(&lookup(&["w-1"], None))).await,
        2,
        "the third lookup",
    );

    // After the Retry-After (both routes' windows started before it), the
    // token is admitted again on both routes, and the refused registration
    // left nothing behind.
    tokio::time::sleep(Duration::from_secs(wait) + Duration::from_millis(100)).await;
    let (status, _, answer) = send(&h, &host, HELD, Ok(&lookup(&["w-1", "w-refused"], None))).await;
    assert_eq!(status, StatusCode::OK, "the window recovered: {answer}");
    assert_eq!(answer["sessions"][0]["held"], true, "{answer}");
    assert_eq!(
        answer["sessions"][1]["held"], false,
        "the refused registration created nothing: {answer}"
    );
    let (status, _, answer) = send(&h, &host, REGISTER, Ok(&registration("w-4", None))).await;
    assert_eq!(status, StatusCode::OK, "registration recovered: {answer}");
}
