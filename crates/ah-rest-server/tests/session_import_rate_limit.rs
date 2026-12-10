// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-host request limits of the two session-import routes
//! (`specs/Fleet-Session-Archive.md` §3, "Request limits of the import
//! routes"; Hub-Synced-Session-Search HSS1): 12 held lookups and 120
//! registrations a minute per device or per `session_import` token, the
//! backstop's 60 and 600 for the unknown device (an owner credential's
//! requests without `X-AH-Device-Id`), a tenant-wide backstop of 60 and 600
//! for the owner credential's devices together, `429` with `Retry-After` past
//! any of them, checked before the body or the database is read; on a
//! multi-tenant server an owner credential is `403` before anything else.
//!
//! * `held_lookup_admits_twelve_a_minute_per_token`: at the default limits
//!   (asserted: 12, 120, 60 and 600 a minute), one token's 13th lookup in a
//!   minute is `429` with a `Retry-After` within the minute, and so is a new
//!   token of the same executor; another token, and the owner's key, are not
//!   affected.
//! * `registration_admits_120_a_minute_per_credential`: at the default
//!   limits, a token's 121st registration in a minute is `429`. The 120 it
//!   admits are malformed (`400`): a request is counted whatever its answer.
//! * `over_limit_requests_do_no_database_work_and_the_window_recovers`: an
//!   over-limit registration with a malformed body is `429`, not `400` (the
//!   handler never ran), and a valid one creates no session; tokens are not
//!   counted in the owner's backstop; once the clock passes the window, both
//!   routes admit the token again.
//! * `owner_devices_have_their_own_buckets_under_a_tenant_backstop`: with the
//!   owner's key, each `X-AH-Device-Id` device has its own limit, one device
//!   being limited does not limit another, the backstop limits the sum
//!   across devices, and neither the body's `device_id` nor `X-User-Id`
//!   changes the bucket.
//! * `the_unknown_device_has_the_backstops_size_under_the_same_backstop`:
//!   without the header, requests share the unknown device's bucket whatever
//!   their body says, which admits past the per-device limit up to the
//!   backstop's size; a named device is still held to the per-device limit,
//!   and the unknown device and the named devices together to the backstop,
//!   on both routes.
//! * `a_malformed_device_header_is_refused_and_counted_nowhere`: on a
//!   single-user server a header that is not a device id is `400`, counted
//!   nowhere; a token's request ignores the header.
//! * `a_multi_tenant_server_refuses_owner_credentials_before_the_header`: on
//!   a multi-tenant server a user's JWT is `403`, not `400`, even with a
//!   malformed header, and none of its requests counts in a bucket, so past
//!   every limit it is still `403`, never `429`.
//!
//! The limiter's memory bound, the two-bucket admission and the clock are
//! unit tests of `SlidingWindowLimiter` and `LimiterClock`
//! (`src/middleware/rate_limit.rs`).
//!
//! # Mocks
//!
//! None. A real `ah-rest-server` over HTTP on a real SQLite database and
//! recordings directory; tokens and JWTs are signed with the server's own
//! secret, as
//! `session_import_api.rs` and `session_import_held_api.rs` do. Two
//! departures from a production server: lowered limits
//! (`ServerConfig::session_import_rate_limit`), so a test reaches them in a
//! few requests, and a manual limiter clock (`LimiterClock::manual`), which a
//! test moves past the window instead of sleeping, so no assertion depends on
//! how fast a loaded host answers.

use std::{collections::HashMap, sync::Arc, time::Duration};

use ah_local_db::Database;
use ah_rest_api_contract::SESSION_IMPORT_DEVICE_ID_HEADER;
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig,
    config::SessionImportRateLimitConfig,
    dependencies::DefaultServerDependencies,
    middleware::rate_limit::LimiterClock,
    recording_upload_auth::{
        RECORDING_UPLOAD_TOKEN_TTL, RecordingUploadTokens, SessionImportGrant,
    },
};
use jsonwebtoken::{EncodingKey, Header, encode};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::{net::TcpListener, task::JoinHandle};

const TEST_JWT_SECRET: &str = "import-limit-test-secret-do-not-use-in-production";
const OWNER_KEY: &str = "import-limit-owner-api-key";
const HELD: &str = "/api/v1/sessions/import/held";
const REGISTER: &str = "/api/v1/sessions/import";
/// Past one default window: the limiter's clock is moved by this to recover.
const PAST_THE_WINDOW: Duration = Duration::from_secs(61);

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
    spawn_server_in(DeploymentMode::SingleUser, limits).await
}

/// [`spawn_server`] in the deployment mode `mode`.
async fn spawn_server_in(mode: DeploymentMode, limits: SessionImportRateLimitConfig) -> Harness {
    let tmp = TempDir::new().expect("tempdir");
    let recordings_dir = tmp.path().join("recordings");
    std::fs::create_dir_all(&recordings_dir).expect("recordings dir");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let config = ServerConfig {
        bind_addr: addr,
        recordings_dir: Some(recordings_dir),
        deployment_mode: mode,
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
    /// The owner's API key, with an optional `X-AH-Device-Id` (sent as is, so
    /// a test can send a malformed one) and an optional cooperative
    /// `X-User-Id`.
    Owner {
        device: Option<String>,
        user: Option<&'static str>,
    },
    /// A recording-upload token, with an optional device header.
    Token(String, Option<String>),
    /// A user's JWT (an owner credential of a multi-tenant server's tenant),
    /// with an optional device header.
    Jwt(String, Option<String>),
}

impl Auth {
    /// The owner's key naming `device` in the device header.
    fn device(device: &str) -> Self {
        Auth::Owner {
            device: Some(device.to_string()),
            user: None,
        }
    }

    /// The owner's key without the device header.
    fn no_device() -> Self {
        Auth::Owner {
            device: None,
            user: None,
        }
    }

    fn apply(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        let (request, device) = match self {
            Auth::Owner { device, user } => {
                let request = request.header("Authorization", format!("ApiKey {OWNER_KEY}"));
                let request = match user {
                    Some(user) => request.header("X-User-Id", *user),
                    None => request,
                };
                (request, device)
            }
            Auth::Token(token, device) => (
                request.header("Authorization", format!("AhRecordingToken {token}")),
                device,
            ),
            Auth::Jwt(jwt, device) => (request.bearer_auth(jwt), device),
        };
        match device {
            Some(device) => request.header(SESSION_IMPORT_DEVICE_ID_HEADER, device.as_str()),
            None => request,
        }
    }
}

/// A fresh device id.
fn new_device() -> String {
    ah_device_id::DeviceId::random().as_str().to_string()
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
        None,
    )
}

/// A user's JWT in tenant `org_id`, signed with the server's secret, naming
/// `device` in the device header.
fn user_jwt(org_id: &str, device: Option<String>) -> Auth {
    let claims = json!({
        "sub": "limit-user",
        "exp": (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp(),
        "org_id": org_id,
        "project_id": null,
        "roles": ["owner"],
    });
    Auth::Jwt(
        encode(
            &Header::default(),
            &claims,
            &EncodingKey::from_secret(TEST_JWT_SECRET.as_bytes()),
        )
        .expect("jwt"),
        device,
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

/// Assert `200`.
fn assert_admitted((status, _, answer): (StatusCode, Option<u64>, Value), what: &str) {
    assert_eq!(status, StatusCode::OK, "{what}: {answer}");
}

/// Assert a `429` with a `Retry-After` of 1 to 60 seconds, and return it.
fn assert_limited(
    (status, retry_after, answer): (StatusCode, Option<u64>, Value),
    what: &str,
) -> u64 {
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{what}: {answer}");
    let retry_after = retry_after.unwrap_or_else(|| panic!("{what}: no Retry-After"));
    assert!(
        (1..=60).contains(&retry_after),
        "{what}: Retry-After {retry_after} is not within the minute"
    );
    retry_after
}

/// Lowered limits on a manual clock: 3 registrations and 2 lookups per
/// device or token, and backstops of `register_backstop` and `held_backstop`.
fn lowered(
    clock: &LimiterClock,
    register_backstop: u32,
    held_backstop: u32,
) -> SessionImportRateLimitConfig {
    SessionImportRateLimitConfig {
        register_per_window: 3,
        held_per_window: 2,
        register_backstop_per_window: register_backstop,
        held_backstop_per_window: held_backstop,
        clock: clock.clone(),
        ..SessionImportRateLimitConfig::default()
    }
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
    assert_eq!(
        defaults.held_backstop_per_window, 60,
        "the decided held backstop"
    );
    assert_eq!(
        defaults.register_backstop_per_window, 600,
        "the decided registration backstop"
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
        refused.2.to_string().contains("12 requests per 60 s per token"),
        "the refusal names the limit: {}",
        refused.2
    );
    assert_limited(refused, "the 13th lookup in a minute");
    // A token of the same executor, minted again, is the same bucket.
    assert_limited(
        send(
            &h,
            &import_token("limit-executor-a"),
            HELD,
            Ok(&lookup(&["k"], None)),
        )
        .await,
        "a new token of the same executor",
    );
    // Another executor's token, and the owner's key, have buckets of their own.
    assert_admitted(
        send(&h, &host_b, HELD, Ok(&lookup(&["k"], None))).await,
        "another token",
    );
    let device = new_device();
    assert_admitted(
        send(
            &h,
            &Auth::device(&device),
            HELD,
            Ok(&lookup(&["k"], Some(&device))),
        )
        .await,
        "the owner's key",
    );
    // The registration counts in its own buckets.
    assert_admitted(
        send(&h, &host_a, REGISTER, Ok(&registration("a-1", None))).await,
        "the token still registers",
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
        "the 121st registration in a minute",
    );
    assert_admitted(
        send(
            &h,
            &import_token("limit-executor-other"),
            REGISTER,
            Ok(&registration("other-1", None)),
        )
        .await,
        "another token",
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn over_limit_requests_do_no_database_work_and_the_window_recovers() {
    let clock = LimiterClock::manual();
    // A backstop of 2: the tokens' six registrations below would exceed it
    // if tokens counted in it.
    let h = spawn_server(lowered(&clock, 2, 2)).await;
    let host = import_token("limit-executor-w");
    let other = import_token("limit-executor-x");

    for n in 1..=3 {
        assert_admitted(
            send(
                &h,
                &host,
                REGISTER,
                Ok(&registration(&format!("w-{n}"), None)),
            )
            .await,
            &format!("registration {n} of 3"),
        );
    }
    // Over the limit, a malformed body is not even parsed: `429`, not `400`.
    assert_limited(
        send(&h, &host, REGISTER, Err("{ not json")).await,
        "an over-limit malformed registration",
    );
    // A valid over-limit registration writes nothing.
    assert_limited(
        send(&h, &host, REGISTER, Ok(&registration("w-refused", None))).await,
        "an over-limit registration",
    );
    // Another token is not affected.
    for n in 1..=3 {
        assert_admitted(
            send(
                &h,
                &other,
                REGISTER,
                Ok(&registration(&format!("x-{n}"), None)),
            )
            .await,
            &format!("another token's registration {n}"),
        );
    }
    // Tokens are not counted in the owner's backstop: after six token
    // registrations, the owner's devices still have the whole backstop.
    let device = new_device();
    for n in 1..=2 {
        assert_admitted(
            send(
                &h,
                &Auth::device(&device),
                REGISTER,
                Ok(&registration(&format!("owner-{n}"), Some(&device))),
            )
            .await,
            &format!("the owner's registration {n} after the tokens'"),
        );
    }

    // The held lookup: two admitted, the third refused.
    for n in 1..=2 {
        assert_admitted(
            send(&h, &host, HELD, Ok(&lookup(&["w-1"], None))).await,
            &format!("lookup {n} of 2"),
        );
    }
    assert_limited(
        send(&h, &host, HELD, Ok(&lookup(&["w-1"], None))).await,
        "the third lookup",
    );

    // Past the window, the token is admitted again on both routes, and the
    // refused registration left nothing behind.
    clock.advance(PAST_THE_WINDOW);
    let (status, _, answer) = send(&h, &host, HELD, Ok(&lookup(&["w-1", "w-refused"], None))).await;
    assert_eq!(status, StatusCode::OK, "the window recovered: {answer}");
    assert_eq!(answer["sessions"][0]["held"], true, "{answer}");
    assert_eq!(
        answer["sessions"][1]["held"], false,
        "the refused registration created nothing: {answer}"
    );
    assert_admitted(
        send(&h, &host, REGISTER, Ok(&registration("w-4", None))).await,
        "registration recovered",
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn owner_devices_have_their_own_buckets_under_a_tenant_backstop() {
    let clock = LimiterClock::manual();
    // 3 registrations and 2 lookups per device; 5 and 3 for all together.
    let h = spawn_server(lowered(&clock, 5, 3)).await;
    let (a, b, c) = (new_device(), new_device(), new_device());

    // Device a: three registrations, then refused.
    for n in 1..=3 {
        assert_admitted(
            send(
                &h,
                &Auth::device(&a),
                REGISTER,
                Ok(&registration(&format!("a-{n}"), Some(&a))),
            )
            .await,
            &format!("device a's registration {n}"),
        );
    }
    let refused = send(
        &h,
        &Auth::device(&a),
        REGISTER,
        Ok(&registration("a-4", Some(&a))),
    )
    .await;
    assert!(
        refused
            .2
            .to_string()
            .contains("3 requests per 60 s per device, and 5 for all devices together"),
        "the refusal names both limits: {}",
        refused.2
    );
    assert_limited(refused, "device a's fourth registration");
    // Neither the body's device id nor X-User-Id moves a request out of
    // device a's bucket.
    assert_limited(
        send(
            &h,
            &Auth::device(&a),
            REGISTER,
            Ok(&registration("a-5", Some(&c))),
        )
        .await,
        "device a's header with another device in the body",
    );
    assert_limited(
        send(
            &h,
            &Auth::Owner {
                device: Some(a.clone()),
                user: Some("someone-else"),
            },
            REGISTER,
            Ok(&registration("a-6", Some(&a))),
        )
        .await,
        "device a's header with another X-User-Id",
    );

    // Device b is not limited by device a: two registrations.
    for n in 1..=2 {
        assert_admitted(
            send(
                &h,
                &Auth::device(&b),
                REGISTER,
                Ok(&registration(&format!("b-{n}"), Some(&b))),
            )
            .await,
            &format!("device b's registration {n}"),
        );
    }
    // Five in all: the backstop refuses device b, which has room, and device
    // c, which has made none.
    assert_limited(
        send(
            &h,
            &Auth::device(&b),
            REGISTER,
            Ok(&registration("b-3", Some(&b))),
        )
        .await,
        "device b at the backstop",
    );
    assert_limited(
        send(
            &h,
            &Auth::device(&c),
            REGISTER,
            Ok(&registration("c-1", Some(&c))),
        )
        .await,
        "device c at the backstop",
    );

    // The held lookup the same way, in buckets of its own: two per device,
    // three in all.
    for n in 1..=2 {
        assert_admitted(
            send(&h, &Auth::device(&a), HELD, Ok(&lookup(&["a-1"], Some(&a)))).await,
            &format!("device a's lookup {n}"),
        );
    }
    assert_limited(
        send(&h, &Auth::device(&a), HELD, Ok(&lookup(&["a-1"], Some(&a)))).await,
        "device a's third lookup",
    );
    assert_admitted(
        send(&h, &Auth::device(&b), HELD, Ok(&lookup(&["b-1"], Some(&b)))).await,
        "device b's lookup",
    );
    assert_limited(
        send(&h, &Auth::device(&c), HELD, Ok(&lookup(&["c-1"], Some(&c)))).await,
        "device c's lookup at the held backstop",
    );

    // Past the window every bucket has room again.
    clock.advance(PAST_THE_WINDOW);
    assert_admitted(
        send(
            &h,
            &Auth::device(&c),
            REGISTER,
            Ok(&registration("c-1", Some(&c))),
        )
        .await,
        "device c after the window",
    );
    assert_admitted(
        send(
            &h,
            &Auth::device(&a),
            REGISTER,
            Ok(&registration("a-4", Some(&a))),
        )
        .await,
        "device a after the window",
    );
    assert_admitted(
        send(&h, &Auth::device(&c), HELD, Ok(&lookup(&["c-1"], Some(&c)))).await,
        "device c's lookup after the window",
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_unknown_device_has_the_backstops_size_under_the_same_backstop() {
    let clock = LimiterClock::manual();
    // 3 registrations and 2 lookups per device; backstops (and so the
    // unknown device) of 6 and 4.
    let h = spawn_server(lowered(&clock, 6, 4)).await;

    // Without the header, every request is the unknown device, whatever its
    // body names, and it admits past the per-device limit of 3 up to the
    // backstop's 6.
    for n in 1..=6 {
        let body_device = new_device();
        assert_admitted(
            send(
                &h,
                &Auth::no_device(),
                REGISTER,
                Ok(&registration(&format!("u-{n}"), Some(&body_device))),
            )
            .await,
            &format!("unknown device's registration {n} of 6"),
        );
    }
    let body_device = new_device();
    let refused = send(
        &h,
        &Auth::no_device(),
        REGISTER,
        Ok(&registration("u-7", Some(&body_device))),
    )
    .await;
    assert!(
        refused.2.to_string().contains(
            "6 requests per 60 s per device (none named: the unknown device), \
             and 6 for all devices together"
        ),
        "the refusal names the unknown device's limit: {}",
        refused.2
    );
    assert_limited(refused, "the unknown device's seventh registration");
    // The unknown device is counted in the backstop: a named device that has
    // made none is refused too.
    let d = new_device();
    assert_limited(
        send(
            &h,
            &Auth::device(&d),
            REGISTER,
            Ok(&registration("d-0", Some(&d))),
        )
        .await,
        "a named device once the unknown device filled the backstop",
    );

    // Past the window: a named device is still held to the per-device 3.
    clock.advance(PAST_THE_WINDOW);
    for n in 1..=3 {
        assert_admitted(
            send(
                &h,
                &Auth::device(&d),
                REGISTER,
                Ok(&registration(&format!("d-{n}"), Some(&d))),
            )
            .await,
            &format!("device d's registration {n} of 3"),
        );
    }
    let refused = send(
        &h,
        &Auth::device(&d),
        REGISTER,
        Ok(&registration("d-4", Some(&d))),
    )
    .await;
    assert!(
        refused
            .2
            .to_string()
            .contains("3 requests per 60 s per device, and 6 for all devices together"),
        "a named device's refusal names the per-device limit: {}",
        refused.2
    );
    assert_limited(refused, "device d's fourth registration");
    // The unknown device and the named device together are capped by the
    // backstop: 3 of the 6 are device d's, so the unknown device gets 3.
    for n in 1..=3 {
        let body_device = new_device();
        assert_admitted(
            send(
                &h,
                &Auth::no_device(),
                REGISTER,
                Ok(&registration(&format!("v-{n}"), Some(&body_device))),
            )
            .await,
            &format!("unknown device's registration {n} beside device d"),
        );
    }
    assert_limited(
        send(
            &h,
            &Auth::no_device(),
            REGISTER,
            Ok(&registration("v-4", Some(&d))),
        )
        .await,
        "the unknown device at the backstop it shares with device d",
    );

    // The held lookup the same way, in buckets of its own: the unknown
    // device admits 4 (past the per-device 2), a named device 2 of the 4.
    for n in 1..=4 {
        assert_admitted(
            send(
                &h,
                &Auth::no_device(),
                HELD,
                Ok(&lookup(&["u-1"], Some(&body_device))),
            )
            .await,
            &format!("unknown device's lookup {n} of 4"),
        );
    }
    assert_limited(
        send(
            &h,
            &Auth::no_device(),
            HELD,
            Ok(&lookup(&["u-1"], Some(&body_device))),
        )
        .await,
        "the unknown device's fifth lookup",
    );
    clock.advance(PAST_THE_WINDOW);
    for n in 1..=2 {
        assert_admitted(
            send(&h, &Auth::device(&d), HELD, Ok(&lookup(&["d-1"], Some(&d)))).await,
            &format!("device d's lookup {n} of 2"),
        );
    }
    assert_limited(
        send(&h, &Auth::device(&d), HELD, Ok(&lookup(&["d-1"], Some(&d)))).await,
        "device d's third lookup",
    );
    for n in 1..=2 {
        assert_admitted(
            send(
                &h,
                &Auth::no_device(),
                HELD,
                Ok(&lookup(&["u-1"], Some(&body_device))),
            )
            .await,
            &format!("unknown device's lookup {n} beside device d"),
        );
    }
    assert_limited(
        send(
            &h,
            &Auth::no_device(),
            HELD,
            Ok(&lookup(&["u-1"], Some(&body_device))),
        )
        .await,
        "the unknown device at the held backstop it shares with device d",
    );
}

/// The device headers that are not a device id: not hex, upper case, one
/// digit short, empty.
fn malformed_device_headers(device: &str) -> [String; 4] {
    [
        "not-a-device".to_string(),
        device.to_uppercase(),
        device[1..].to_string(),
        String::new(),
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn a_malformed_device_header_is_refused_and_counted_nowhere() {
    let clock = LimiterClock::manual();
    // Backstops of 3 registrations and 1 lookup: exactly what the admitted
    // requests below use, so a refused request counted in a backstop (or in
    // device d's bucket) would turn a later admission into a `429`.
    let h = spawn_server(lowered(&clock, 3, 1)).await;
    let d = new_device();
    assert_admitted(
        send(
            &h,
            &Auth::device(&d),
            REGISTER,
            Ok(&registration("d-1", Some(&d))),
        )
        .await,
        "device d's first registration",
    );

    // A header that is not a device id is `400`, on both routes, and counted
    // in no bucket.
    for bad in malformed_device_headers(&d) {
        for (path, body) in [
            (REGISTER, registration("bad", Some(&d))),
            (HELD, lookup(&["bad"], Some(&d))),
        ] {
            let (status, _, answer) = send(&h, &Auth::device(&bad), path, Ok(&body)).await;
            assert_eq!(
                status,
                StatusCode::BAD_REQUEST,
                "{path} with {bad:?}: {answer}"
            );
            assert!(
                answer.to_string().contains("X-AH-Device-Id"),
                "the refusal names the header: {answer}"
            );
        }
    }
    for n in 2..=3 {
        assert_admitted(
            send(
                &h,
                &Auth::device(&d),
                REGISTER,
                Ok(&registration(&format!("d-{n}"), Some(&d))),
            )
            .await,
            &format!("device d's registration {n}: the 400s were not counted"),
        );
    }
    // The backstop of 1 lookup: the malformed lookups were not counted in it.
    assert_admitted(
        send(&h, &Auth::device(&d), HELD, Ok(&lookup(&["d-1"], Some(&d)))).await,
        "device d's lookup: the 400s were not counted in the backstop",
    );

    // A token's request is counted under its executor; the device header,
    // even a malformed one, is not read, and the full backstop (3 of 3) does
    // not refuse it.
    let Auth::Token(token, _) = import_token("limit-executor-h") else {
        unreachable!("a token")
    };
    assert_admitted(
        send(
            &h,
            &Auth::Token(token, Some("not-a-device".to_string())),
            REGISTER,
            Ok(&registration("t-1", None)),
        )
        .await,
        "a token with a malformed device header",
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_multi_tenant_server_refuses_owner_credentials_before_the_header() {
    let clock = LimiterClock::manual();
    // One request of each kind per device and in all: a refused request
    // counted anywhere would make the next one `429` instead of `403`.
    let h = spawn_server_in(
        DeploymentMode::MultiTenant,
        SessionImportRateLimitConfig {
            register_per_window: 1,
            held_per_window: 1,
            register_backstop_per_window: 1,
            held_backstop_per_window: 1,
            clock: clock.clone(),
            ..SessionImportRateLimitConfig::default()
        },
    )
    .await;
    let org = "aaaaaaaa-0000-4000-8000-000000000001";
    let d = new_device();
    let mut headers: Vec<Option<String>> =
        malformed_device_headers(&d).into_iter().map(Some).collect();
    // A well-formed header and none, each sent past every limit: still `403`.
    headers.extend([Some(d.clone()), Some(d.clone()), None, None]);
    for header in headers {
        for (path, body) in [
            (REGISTER, registration("mt", Some(&d))),
            (HELD, lookup(&["mt"], Some(&d))),
        ] {
            let auth = user_jwt(org, header.clone());
            let (status, retry_after, answer) = send(&h, &auth, path, Ok(&body)).await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "{path} with a user's JWT and the header {header:?}: {answer}"
            );
            assert!(
                retry_after.is_none(),
                "{path}: a 403 carries no Retry-After"
            );
            assert!(
                answer.to_string().contains("session_import token"),
                "{path}: the handlers' refusal: {answer}"
            );
        }
    }
}
