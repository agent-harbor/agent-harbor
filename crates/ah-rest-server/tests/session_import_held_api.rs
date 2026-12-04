// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `POST /api/v1/sessions/import/held`: which of a host's own import keys the
//! server holds (`specs/Fleet-Session-Archive.md` §3, "Which of a host's
//! sessions the server holds"; Hub-Synced-Session-Search HSS1).
//!
//! * `held_lookup_answers_every_state_from_the_rows_alone` drives a real
//!   `ah-rest-server` over HTTP, on a real SQLite database and recordings
//!   directory: sessions registered and uploaded through the real import
//!   routes are answered held and finalized, held with their upload
//!   unfinished, or not held; the answer carries the stored native-file
//!   values; another machine's keys are not this one's; a `session_import`
//!   token is keyed under its executor. A held session whose `events.ahr` is
//!   gone is still answered, from its rows, so the route reads no recording.
//!   Nothing is written: the tables and the session's row are the same
//!   before and after the lookups.
//! * `held_lookup_is_bounded_and_validated`: 500 keys are answered, 501 are
//!   refused with `400` naming the bound, a malformed key and a missing
//!   device id are `400`, and no credential is `401`.
//! * `held_lookup_is_confined_to_the_tokens_tenant_and_executor`: on a
//!   multi-tenant server a `session_import` token sees its own executor's key
//!   in its own tenant only (the same key under another executor, or the same
//!   executor in another tenant, is not held); a user's JWT, the API key and
//!   an ownerless token are refused.
//! * `held_lookup_refuses_a_recording_upload_token`: a `recording_upload`
//!   token, which names one session, is refused on the lookup.
//! * `held_lookup_plans_are_key_lookups_on_sqlite` and
//!   `held_lookup_plans_are_key_lookups_on_postgres`: the statements the route
//!   runs (`ImportedSessions::by_key_sql`, `RecordingsIndexStore::GET_SQL`)
//!   are planned as lookups by the unique key and the primary keys, with no
//!   scan of a table, on a migrated database holding thousands of imports.
//!   The PostgreSQL test needs `DATABASE_URL` (the ephemeral cluster of
//!   `scripts/with-ephemeral-postgres.sh`, which the `just test-rust-package*`
//!   recipes provide); its absence fails it rather than skipping it. It
//!   connects as the cluster superuser, so row-level security does not apply
//!   to its plan; the route's transaction adds only the tenant's predicate.
//!
//! # Mocks
//!
//! None. Tokens are minted with the server's own signer, as the registration
//! tests do (`session_import_api.rs`), and the native files are byte strings
//! the tests hash: the server never sees native bytes.

use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Duration};

use ah_local_db::{
    Database, ImportedSessions, PoolConfig, PostgresConfig, RecordingsIndexStore, SslMode,
};
use ah_recorder::format::{RecAgentEvent, Record};
use ah_rest_api_contract::{
    RECORDING_GENERATION_HEADER, SESSION_IMPORT_HELD_MAX_KEYS, SessionEvent, SessionLogLevel,
};
use ah_rest_server::recording_upload_auth::RecordingUploadGrant;
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig,
    ahr_events::events_ahr_path,
    dependencies::DefaultServerDependencies,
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

const AHR_FRAMES_CONTENT_TYPE: &str = "application/vnd.ah.ahr-frames";
const TEST_JWT_SECRET: &str = "held-lookup-test-secret-do-not-use-in-production";
const OWNER_KEY: &str = "held-owner-api-key";
const ORG_A: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const ORG_B: &str = "bbbbbbbb-0000-4000-8000-000000000002";

// =============================================================================
// Harness
// =============================================================================

struct Harness {
    base_url: String,
    db: Arc<Database>,
    recordings_dir: PathBuf,
    handle: JoinHandle<()>,
    client: Client,
    _tmp: TempDir,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// A real single-user server with a recordings directory, the owner key and
/// the test session secret (which also derives the recording-upload signer).
async fn spawn_server() -> Harness {
    spawn_server_in(DeploymentMode::SingleUser).await
}

/// [`spawn_server`] in deployment `mode`.
async fn spawn_server_in(mode: DeploymentMode) -> Harness {
    let tmp = TempDir::new().expect("tempdir");
    let recordings_dir = tmp.path().join("recordings");
    std::fs::create_dir_all(&recordings_dir).expect("recordings dir");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let config = ServerConfig {
        bind_addr: addr,
        recordings_dir: Some(recordings_dir.clone()),
        deployment_mode: mode,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        api_key: Some(OWNER_KEY.to_string()),
        api_keys: Some(HashMap::new()),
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
        db,
        recordings_dir,
        handle,
        client,
        _tmp: tmp,
    }
}

#[derive(Clone)]
enum Auth {
    None,
    ApiKey,
    Jwt(String),
    Token(String),
}

impl Auth {
    fn apply(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self {
            Auth::None => request,
            Auth::ApiKey => request.header("Authorization", format!("ApiKey {OWNER_KEY}")),
            Auth::Jwt(token) => request.header("Authorization", format!("Bearer {token}")),
            Auth::Token(token) => {
                request.header("Authorization", format!("AhRecordingToken {token}"))
            }
        }
    }
}

/// A `session_import` token of `executor_id`, minted with the server's own
/// signer, on behalf of no user (a single-user server).
fn import_token(executor_id: &str) -> Auth {
    let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    tenant_import_token(executor_id, &org, None)
}

/// A `session_import` token of `executor_id` in `org_id` on behalf of
/// `owner`, minted with the server's own signer.
fn tenant_import_token(executor_id: &str, org_id: &str, owner: Option<&str>) -> Auth {
    Auth::Token(
        RecordingUploadTokens::from_session_secret(TEST_JWT_SECRET)
            .mint_session_import(
                SessionImportGrant {
                    executor_id,
                    org_id,
                    owner_user_id: owner,
                },
                RECORDING_UPLOAD_TOKEN_TTL,
            )
            .expect("mint"),
    )
}

/// A user's access token for `org_id`, signed with the server's JWT secret.
fn user_jwt(org_id: &str) -> Auth {
    let claims = json!({
        "sub": "test-user",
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
    )
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// A registration of `native` (the covered bytes) under `native_session_id`.
fn registration(native_session_id: &str, native: &[u8], device_id: Option<&str>) -> Value {
    let mut body = json!({
        "agent": "claude-code",
        "native_session_id": native_session_id,
        "origin_host": "held-host",
        "converter_version": 1,
        "native_len": native.len(),
        "native_sha256": sha256_hex(native),
    });
    if let Some(device_id) = device_id {
        body["device_id"] = json!(device_id);
    }
    body
}

async fn post(h: &Harness, auth: &Auth, path: &str, body: &Value) -> (StatusCode, Value) {
    let response = auth
        .apply(h.client.post(format!("{}{path}", h.base_url)))
        .json(body)
        .send()
        .await
        .expect("request");
    let status = response.status();
    (
        status,
        response.json::<Value>().await.unwrap_or(Value::Null),
    )
}

/// Frames `1..=count`, each an `AgentEvent` carrying a log `SessionEvent`.
fn frames(count: u32) -> Vec<u8> {
    let mut out = Vec::new();
    for seq in 1..=count {
        let event = SessionEvent::log(
            SessionLogLevel::Info,
            format!("frame {seq}"),
            None,
            1_700_000_000_000 + u64::from(seq),
        );
        let record = Record::AgentEvent(RecAgentEvent::new(
            1_000 + u64::from(seq),
            seq,
            ah_recorder::format::session_event_kind_tag(&event),
            serde_json::to_vec(&event).expect("payload"),
        ));
        let mut body = Vec::new();
        record.write_to(&mut body).expect("record");
        out.extend_from_slice(&u32::try_from(body.len()).expect("frame").to_le_bytes());
        out.extend_from_slice(&body);
    }
    out
}

/// Register `native_session_id`, upload two frames and, when `finalize`,
/// finalize the recording. Returns the registration's answer.
async fn import(
    h: &Harness,
    auth: &Auth,
    native_session_id: &str,
    native: &[u8],
    device_id: Option<&str>,
    finalize: bool,
) -> Value {
    let (status, registered) = post(
        h,
        auth,
        "/api/v1/sessions/import",
        &registration(native_session_id, native, device_id),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "register: {registered}");
    let session_id = registered["session_id"].as_str().expect("session id").to_string();
    let generation = registered["recording_generation"].as_u64().expect("generation");
    let response = auth
        .apply(h.client.post(format!(
            "{}/api/v1/sessions/{session_id}/recording/append",
            h.base_url
        )))
        .header("Content-Type", AHR_FRAMES_CONTENT_TYPE)
        .header(RECORDING_GENERATION_HEADER, generation.to_string())
        .header("X-AH-Last-Event-Seq", "2")
        .header("X-AH-Frame-Count", "2")
        .body(frames(2))
        .send()
        .await
        .expect("append");
    assert_eq!(response.status(), StatusCode::OK, "append");
    if finalize {
        let status = auth
            .apply(h.client.post(format!(
                "{}/api/v1/sessions/{session_id}/recording/finalize",
                h.base_url
            )))
            .header(RECORDING_GENERATION_HEADER, generation.to_string())
            .json(&json!({"final_event_seq": 2}))
            .send()
            .await
            .expect("finalize")
            .status();
        assert_eq!(status, StatusCode::OK, "finalize");
    }
    registered
}

/// `POST /api/v1/sessions/import/held` for `claude-code` keys `natives`.
async fn held(
    h: &Harness,
    auth: &Auth,
    device_id: Option<&str>,
    natives: &[&str],
) -> (StatusCode, Value) {
    let mut body = json!({
        "sessions": natives
            .iter()
            .map(|native| json!({"agent": "claude-code", "native_session_id": native}))
            .collect::<Vec<_>>(),
    });
    if let Some(device_id) = device_id {
        body["device_id"] = json!(device_id);
    }
    post(h, auth, "/api/v1/sessions/import/held", &body).await
}

/// What the lookup must leave as it was: every imported row, every recording
/// index row and every session row's recording generation.
async fn snapshot(h: &Harness) -> Vec<String> {
    let mut rows = Vec::new();
    for sql in [
        "SELECT session_id || '|' || native_len || '|' || native_sha256 || '|' || updated_at \
         FROM imported_sessions ORDER BY session_id",
        "SELECT session_id || '|' || acknowledged_seq || '|' || finalized FROM recordings_index \
         ORDER BY session_id",
        "SELECT id || '|' || COALESCE(recording_generation, -1) FROM sessions ORDER BY id",
    ] {
        let found: Vec<String> = sqlx::query_scalar(sql)
            .fetch_all(h.db.pool())
            .await
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
        rows.extend(found);
    }
    rows
}

// =============================================================================
// The route
// =============================================================================

#[tokio::test(flavor = "multi_thread")]
async fn held_lookup_answers_every_state_from_the_rows_alone() {
    let h = spawn_server().await;
    let device = ah_device_id::DeviceId::random();
    let device = device.as_str();
    let done = import(
        &h,
        &Auth::ApiKey,
        "done",
        b"done-bytes\n",
        Some(device),
        true,
    )
    .await;
    let unfinished = import(
        &h,
        &Auth::ApiKey,
        "unfinished",
        b"unfinished-bytes\n",
        Some(device),
        false,
    )
    .await;
    let token = import_token("exec-held");
    let by_token = import(&h, &token, "by-token", b"token-bytes\n", None, true).await;
    let before = snapshot(&h).await;

    let (status, answer) = held(
        &h,
        &Auth::ApiKey,
        Some(device),
        &["done", "unfinished", "absent", "by-token"],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["origin_node"], done["origin_node"]);
    let sessions = answer["sessions"].as_array().expect("sessions");
    assert_eq!(sessions.len(), 4, "one entry per key, in order: {answer}");
    let names: Vec<&str> = sessions
        .iter()
        .map(|entry| entry["native_session_id"].as_str().expect("native id"))
        .collect();
    assert_eq!(names, ["done", "unfinished", "absent", "by-token"]);

    let done_entry = &sessions[0];
    assert_eq!(done_entry["held"], true);
    assert_eq!(done_entry["agent"], "claude-code");
    assert_eq!(done_entry["session_id"], done["session_id"]);
    assert_eq!(done_entry["converter_version"], 1);
    assert_eq!(done_entry["native_len"], b"done-bytes\n".len());
    assert_eq!(done_entry["native_sha256"], sha256_hex(b"done-bytes\n"));
    assert_eq!(
        done_entry["recording_generation"],
        done["recording_generation"]
    );
    assert_eq!(done_entry["acknowledged_seq"], 2);
    assert_eq!(done_entry["finalized"], true);

    let unfinished_entry = &sessions[1];
    assert_eq!(unfinished_entry["held"], true);
    assert_eq!(unfinished_entry["session_id"], unfinished["session_id"]);
    assert_eq!(unfinished_entry["acknowledged_seq"], 2);
    assert_eq!(unfinished_entry["finalized"], false, "{unfinished_entry}");

    for absent in [&sessions[2], &sessions[3]] {
        assert_eq!(absent["held"], false, "{absent}");
        for field in ["session_id", "native_len", "native_sha256", "finalized"] {
            assert!(
                absent.get(field).is_none(),
                "{field} only for a held key: {absent}"
            );
        }
    }

    // The token's executor is its origin node: its key is held there, and
    // the device's keys are not.
    let (status, answer) = held(&h, &token, None, &["by-token", "done"]).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["origin_node"], "exec-held");
    assert_eq!(answer["sessions"][0]["held"], true);
    assert_eq!(answer["sessions"][0]["session_id"], by_token["session_id"]);
    assert_eq!(answer["sessions"][1]["held"], false, "another origin's key");

    // Another machine holds none of this one's keys.
    let other = ah_device_id::DeviceId::random();
    let (status, answer) = held(&h, &Auth::ApiKey, Some(other.as_str()), &["done"]).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_ne!(answer["origin_node"], done["origin_node"]);
    assert_eq!(answer["sessions"][0]["held"], false);

    // No recording is read: with the recording gone, and its directory made
    // a file so nothing under it can be opened, the answer is the same.
    let done_id = done["session_id"].as_str().expect("id");
    let ahr = events_ahr_path(&h.recordings_dir, done_id);
    assert!(ahr.is_file(), "the upload wrote {}", ahr.display());
    let session_dir = ahr.parent().expect("session dir").to_path_buf();
    std::fs::remove_dir_all(&session_dir).expect("remove the recording");
    std::fs::write(&session_dir, b"not a directory").expect("block the recording path");
    let (status, answer) = held(&h, &Auth::ApiKey, Some(device), &["done"]).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["sessions"][0]["held"], true);
    assert_eq!(answer["sessions"][0]["finalized"], true);
    assert_eq!(answer["sessions"][0]["acknowledged_seq"], 2);

    assert_eq!(snapshot(&h).await, before, "the lookups wrote nothing");
}

#[tokio::test(flavor = "multi_thread")]
async fn held_lookup_is_bounded_and_validated() {
    let h = spawn_server().await;
    let device = ah_device_id::DeviceId::random();
    let device = device.as_str();
    import(
        &h,
        &Auth::ApiKey,
        "native-7",
        b"seven\n",
        Some(device),
        true,
    )
    .await;

    let names: Vec<String> =
        (0..=SESSION_IMPORT_HELD_MAX_KEYS).map(|n| format!("native-{n}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();

    let (status, answer) = held(
        &h,
        &Auth::ApiKey,
        Some(device),
        &refs[..SESSION_IMPORT_HELD_MAX_KEYS],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "the bound itself is answered");
    let sessions = answer["sessions"].as_array().expect("sessions");
    assert_eq!(sessions.len(), SESSION_IMPORT_HELD_MAX_KEYS);
    let held_count = sessions.iter().filter(|entry| entry["held"] == true).count();
    assert_eq!(held_count, 1, "only native-7 is held");
    assert_eq!(sessions[7]["held"], true);

    let (status, answer) = held(&h, &Auth::ApiKey, Some(device), &refs).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert!(
        answer.to_string().contains(&SESSION_IMPORT_HELD_MAX_KEYS.to_string()),
        "the refusal names the bound: {answer}"
    );

    let (status, answer) = post(
        &h,
        &Auth::ApiKey,
        "/api/v1/sessions/import/held",
        &json!({"device_id": device, "sessions": [{"agent": "", "native_session_id": "x"}]}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "empty agent: {answer}");
    let (status, answer) = post(
        &h,
        &Auth::ApiKey,
        "/api/v1/sessions/import/held",
        &json!({"device_id": device, "sessions": [{"agent": "codex", "native_session_id": " "}]}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "blank native id: {answer}");

    let (status, answer) = held(&h, &Auth::ApiKey, None, &["native-7"]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "no device id: {answer}");
    let (status, _) = held(&h, &Auth::None, Some(device), &["native-7"]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "no credential");

    let (status, answer) = held(&h, &Auth::ApiKey, Some(device), &[]).await;
    assert_eq!(status, StatusCode::OK, "an empty batch: {answer}");
    assert_eq!(answer["sessions"], json!([]));
    assert!(answer["origin_node"].as_str().is_some_and(|node| !node.is_empty()));
}

/// A multi-tenant server answers a token only for its own executor in its own
/// tenant, and refuses every other credential on the lookup.
#[tokio::test(flavor = "multi_thread")]
async fn held_lookup_is_confined_to_the_tokens_tenant_and_executor() {
    let h = spawn_server_in(DeploymentMode::MultiTenant).await;
    let token_a = tenant_import_token("exec-a", ORG_A, Some("alice"));
    let registered = import(&h, &token_a, "shared-key", b"tenant-a\n", None, true).await;
    let before = snapshot(&h).await;

    let (status, answer) = held(&h, &token_a, None, &["shared-key"]).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["origin_node"], "exec-a");
    assert_eq!(answer["sessions"][0]["held"], true, "{answer}");
    assert_eq!(
        answer["sessions"][0]["session_id"],
        registered["session_id"]
    );

    // The same key under another executor of the tenant, and under the same
    // executor id in another tenant, is not this caller's session.
    for (other, what) in [
        (
            tenant_import_token("exec-b", ORG_A, Some("alice")),
            "another executor of the tenant",
        ),
        (
            tenant_import_token("exec-a", ORG_B, Some("bob")),
            "the same executor id in another tenant",
        ),
    ] {
        let (status, answer) = held(&h, &other, None, &["shared-key"]).await;
        assert_eq!(status, StatusCode::OK, "{what}: {answer}");
        assert_eq!(answer["sessions"][0]["held"], false, "{what}: {answer}");
        assert!(
            answer["sessions"][0].get("session_id").is_none(),
            "{what}: {answer}"
        );
    }

    // A user's credential names no executor, and a device id does not make
    // it one: a multi-tenant server accepts only the token (as for the
    // registration, `session_import_api.rs`).
    let device = ah_device_id::DeviceId::random();
    for (credential, expected, what) in [
        (user_jwt(ORG_A), StatusCode::FORBIDDEN, "a user's JWT"),
        (
            Auth::ApiKey,
            StatusCode::UNAUTHORIZED,
            "the single-user API key",
        ),
        (
            tenant_import_token("exec-a", ORG_A, None),
            StatusCode::FORBIDDEN,
            "a token on behalf of no user",
        ),
    ] {
        let (status, answer) = held(&h, &credential, Some(device.as_str()), &["shared-key"]).await;
        assert_eq!(status, expected, "{what}: {answer}");
    }
    assert_eq!(snapshot(&h).await, before, "the lookups wrote nothing");
}

/// A `recording_upload` token names one session and is accepted only on its
/// recording routes: the held lookup refuses it.
#[tokio::test(flavor = "multi_thread")]
async fn held_lookup_refuses_a_recording_upload_token() {
    let h = spawn_server().await;
    let device = ah_device_id::DeviceId::random();
    let registered = import(
        &h,
        &Auth::ApiKey,
        "uploaded",
        b"uploaded\n",
        Some(device.as_str()),
        true,
    )
    .await;
    let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    let session_id = registered["session_id"].as_str().expect("session id");
    let upload = Auth::Token(
        RecordingUploadTokens::from_session_secret(TEST_JWT_SECRET)
            .mint(
                RecordingUploadGrant {
                    session_id,
                    executor_id: registered["origin_node"].as_str().expect("origin node"),
                    org_id: &org,
                },
                RECORDING_UPLOAD_TOKEN_TTL,
            )
            .expect("mint"),
    );
    let (status, answer) = held(&h, &upload, Some(device.as_str()), &["uploaded"]).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
}

// =============================================================================
// Query plans
// =============================================================================

/// How many imports the plan tests hold, so a scan would not be the cheaper
/// plan of a near-empty table.
const PLAN_ROWS: usize = 3000;

#[tokio::test(flavor = "multi_thread")]
async fn held_lookup_plans_are_key_lookups_on_sqlite() {
    let db = Database::open_in_memory().await.expect("database");
    let org = ah_local_db::TenantContext::default().org_id().as_str().to_string();
    let sha = "a".repeat(64);
    let mut tx = db.pool().begin().await.expect("tx");
    for n in 0..PLAN_ROWS {
        let session_id = format!("plan-{n}");
        sqlx::query(
            "INSERT INTO sessions (id, org_id, status, started_at, recording_generation) \
             VALUES (?, ?, 'completed', '2026-12-02T00:00:00Z', 1)",
        )
        .bind(&session_id)
        .bind(&org)
        .execute(&mut *tx)
        .await
        .expect("session row");
        sqlx::query(
            "INSERT INTO imported_sessions (session_id, org_id, origin_node, agent, \
             native_session_id, converter_version, native_len, native_sha256, imported_at, \
             updated_at) VALUES (?, ?, ?, 'codex', ?, 1, 10, ?, 'now', 'now')",
        )
        .bind(&session_id)
        .bind(&org)
        .bind(format!("node-{}", n % 7))
        .bind(format!("native-{n}"))
        .bind(&sha)
        .execute(&mut *tx)
        .await
        .expect("import row");
    }
    tx.commit().await.expect("commit");
    sqlx::query("ANALYZE").execute(db.pool()).await.expect("analyze");

    for sql in [
        ImportedSessions::by_key_sql(),
        RecordingsIndexStore::GET_SQL.to_string(),
    ] {
        let plan = sqlite_plan(&db, &sql).await;
        assert!(
            !plan.iter().any(|step| step.starts_with("SCAN")),
            "no table scan in {sql}: {plan:?}"
        );
        assert!(
            plan.iter().all(|step| step.starts_with("SEARCH")),
            "every step is a keyed search in {sql}: {plan:?}"
        );
    }
    let plan = sqlite_plan(&db, &ImportedSessions::by_key_sql()).await;
    assert!(
        plan.iter().any(|step| step.starts_with("SEARCH i USING INDEX")
            && step.contains("org_id=?")
            && step.contains("origin_node=?")
            && step.contains("agent=?")
            && step.contains("native_session_id=?")),
        "the import row by its unique key: {plan:?}"
    );
}

/// The `detail` column of `EXPLAIN QUERY PLAN` for `sql`, with every
/// placeholder bound to a value.
async fn sqlite_plan(db: &Database, sql: &str) -> Vec<String> {
    let placeholders = sql.matches('?').count();
    let explain = format!("EXPLAIN QUERY PLAN {sql}");
    let mut query = sqlx::query(&explain);
    for _ in 0..placeholders {
        query = query.bind("x");
    }
    use sqlx::Row as _;
    query
        .fetch_all(db.pool())
        .await
        .expect("plan")
        .iter()
        .map(|row| row.try_get::<String, _>("detail").expect("detail"))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn held_lookup_plans_are_key_lookups_on_postgres() {
    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the test recipes provide; \
         refusing a vacuous pass",
    );
    assert!(
        url.starts_with("postgres"),
        "DATABASE_URL must be PostgreSQL, got {url}"
    );
    let config = PostgresConfig {
        pool: PoolConfig {
            min_connections: 1,
            max_connections: 2,
            connect_timeout: 10,
            ..Default::default()
        },
        ssl_mode: SslMode::Prefer,
        require_ssl: false,
        ..Default::default()
    };
    let db = Database::open_postgres(&url, &config)
        .await
        .expect("postgres opens and migrates");
    let org = uuid::Uuid::new_v4().to_string();
    let run = uuid::Uuid::new_v4().simple().to_string();
    sqlx::query(&format!(
        "INSERT INTO orgs (id, name, slug) VALUES ('{org}', 'held', 'held-{org}')"
    ))
    .execute(db.pool())
    .await
    .expect("org row");
    sqlx::query(&format!(
        "INSERT INTO sessions (id, org_id, status, started_at, recording_generation) \
         SELECT 'plan-{run}-' || g, CAST('{org}' AS UUID), 'completed', \
         '2026-12-02T00:00:00Z', 1 FROM generate_series(1, {PLAN_ROWS}) g"
    ))
    .execute(db.pool())
    .await
    .expect("session rows");
    sqlx::query(&format!(
        "INSERT INTO imported_sessions (session_id, org_id, origin_node, agent, \
         native_session_id, converter_version, native_len, native_sha256, imported_at, \
         updated_at) SELECT 'plan-{run}-' || g, '{org}', 'node-' || (g % 7), 'codex', \
         'native-' || g, 1, 10, repeat('a', 64), 'now', 'now' \
         FROM generate_series(1, {PLAN_ROWS}) g"
    ))
    .execute(db.pool())
    .await
    .expect("import rows");
    sqlx::query(&format!(
        "INSERT INTO recordings_index (session_id, events_ahr_path) \
         SELECT 'plan-{run}-' || g, '/nowhere' FROM generate_series(1, {PLAN_ROWS}) g"
    ))
    .execute(db.pool())
    .await
    .expect("index rows");
    for table in ["sessions", "imported_sessions", "recordings_index"] {
        sqlx::query(&format!("ANALYZE {table}"))
            .execute(db.pool())
            .await
            .expect("analyze");
    }

    // The values of a key that exists, as a host's lookup names its own
    // keys: the planner judges the unique key against the real selectivity
    // of the row's tenant, node and agent, and the one session id.
    let session = format!("plan-{run}-10");
    let by_key = [org.as_str(), "node-3", "codex", "native-10"];
    for (sql, values, index) in [
        (
            ImportedSessions::by_key_sql(),
            &by_key[..],
            "imported_sessions_key",
        ),
        (
            RecordingsIndexStore::GET_SQL.to_string(),
            &[session.as_str()][..],
            "recordings_index_pkey",
        ),
    ] {
        // The placeholders written as literals, so EXPLAIN plans the values.
        let mut literal = String::new();
        let mut next = values.iter();
        for c in sql.chars() {
            if c == '?' {
                let value = next.next().expect("a value per placeholder");
                literal.push_str(&format!("'{value}'"));
            } else {
                literal.push(c);
            }
        }
        assert!(next.next().is_none(), "a placeholder per value");
        let plan: Vec<String> = sqlx::query_scalar(&format!("EXPLAIN {literal}"))
            .fetch_all(db.pool())
            .await
            .unwrap_or_else(|error| panic!("EXPLAIN {literal}: {error}"));
        let text = plan.join("\n");
        assert!(
            !text.contains("Seq Scan"),
            "no table scan in {sql}:\n{text}"
        );
        assert!(
            text.contains(&format!("Index Scan using {index} "))
                || text.contains(&format!("Index Only Scan using {index} ")),
            "the lookup uses {index} in {sql}:\n{text}"
        );
    }
}
