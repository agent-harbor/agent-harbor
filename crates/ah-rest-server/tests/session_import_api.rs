// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Session-Archive FSA4: registering imported sessions and uploading
//! their recordings (`specs/Fleet-Session-Archive.md` §3).
//!
//! Every test but the last drives a real `ah-rest-server` over HTTP, on a real
//! SQLite database and a real recordings directory. The lifecycle, converter
//! and prefix scenarios run in both deployment modes ([`Importer`]: the API
//! key with a device id on a single-user server, the `session_import` token
//! on a multi-tenant one):
//!
//! * `POST /api/v1/sessions/import` creates a session without placement,
//!   keyed by `(origin_node, agent, native_session_id)` within the tenant, and
//!   answers the native-file check's actions (`created`, `verify`,
//!   `unchanged`, `append`, `reimport`) and `409` for an older converter;
//! * the recording uploads through the standard `recording/append` and
//!   `recording/finalize` routes, past the acknowledged sequence, and a
//!   finalized imported recording reopens when its native file grows;
//! * the `session_import` scope of the recording-upload token reaches only
//!   the import route and its executor's imported sessions, in both modes,
//!   with the tenant of its organization;
//! * sub-agent, fork and continuation links resolve in either order.
//!
//! The last test runs the same store operations on PostgreSQL
//! (`DATABASE_URL`, the ephemeral cluster `just test-rust-package-focused`
//! provides), so the hosted migration is exercised too; its absence fails the
//! test rather than skipping it. It connects as the cluster superuser; the
//! route itself on the hosted non-owner request login under forced
//! row-level security is proven by
//! `draft_store_request_role_pg::hosted_session_import_uses_signed_request_role_transactions`.
//!
//! # Mocks
//!
//! None. Tokens are minted with the server's own signer
//! (`RecordingUploadTokens` over the server's session secret), as the spec's
//! FSA4 milestone prescribes, instead of through a fleet connection: the
//! gateway's issuing function is tested on its own in
//! `recording_upload_auth`'s unit tests. The "native files" are byte strings
//! the tests hash; the server never sees native bytes.

use std::{collections::HashMap, fs::File, io::Write, path::PathBuf, sync::Arc, time::Duration};

use ah_local_db::{
    Database, ImportKey, ImportProvenanceFields, ImportedSessions, NativeFileState,
    NewImportedSession, PoolConfig, PostgresConfig, RecordingsIndexStore, SessionStore, SslMode,
    TenantContext, TenantId,
};
use ah_recorder::format::{RecAgentEvent, Record};
use ah_rest_api_contract::{SessionEvent, SessionLogLevel};
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig,
    ahr_events::{events_ahr_path, reconstruct_session_events},
    dependencies::DefaultServerDependencies,
    recording_upload_auth::{
        RECORDING_UPLOAD_TOKEN_TTL, RecordingUploadRefusal, RecordingUploadTokens,
        SessionImportGrant, issue_session_import_token,
    },
};
use jsonwebtoken::{EncodingKey, Header, encode};
use reqwest::{Client, StatusCode};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::{net::TcpListener, task::JoinHandle};

const AHR_FRAMES_CONTENT_TYPE: &str = "application/vnd.ah.ahr-frames";
const TEST_JWT_SECRET: &str = "test-secret-key-for-jwt-signing-do-not-use-in-production";
const OWNER_KEY: &str = "owner-api-key";
const ALICE_KEY: &str = "alice-api-key";
const ORG_A: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const ORG_B: &str = "bbbbbbbb-0000-4000-8000-000000000002";

// =============================================================================
// Harness
// =============================================================================

/// One log file per test; its path is printed only when the test fails.
struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-session-import-api");
        std::fs::create_dir_all(&dir).expect("create log dir");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = File::create(&path).expect("create log file");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write log line");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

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

/// A real server with a recordings directory, the test session secret (which
/// also derives the recording-upload signer), and, in single-user mode, an
/// owner key and a key mapped to the user `alice`.
async fn spawn_server(mode: DeploymentMode) -> Harness {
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
        api_keys: Some(HashMap::from([(
            ALICE_KEY.to_string(),
            "alice".to_string(),
        )])),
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
    ApiKey(&'static str),
    Jwt(String),
    Token(String),
}

impl Auth {
    fn apply(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self {
            Auth::None => request,
            Auth::ApiKey(key) => request.header("Authorization", format!("ApiKey {key}")),
            Auth::Jwt(token) => request.header("Authorization", format!("Bearer {token}")),
            Auth::Token(token) => {
                request.header("Authorization", format!("AhRecordingToken {token}"))
            }
        }
    }
}

#[derive(Serialize)]
struct JwtClaims {
    sub: String,
    exp: usize,
    org_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

fn jwt(org_id: &str) -> Auth {
    let claims = JwtClaims {
        sub: "test-user".to_string(),
        exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        org_id: Some(org_id.to_string()),
        project_id: None,
        roles: vec!["owner".to_string()],
    };
    Auth::Jwt(
        encode(
            &Header::default(),
            &claims,
            &EncodingKey::from_secret(TEST_JWT_SECRET.as_bytes()),
        )
        .expect("jwt"),
    )
}

/// A `session_import` token, minted with the server's own signer.
fn import_token(executor_id: &str, org_id: &str, owner: Option<&str>) -> Auth {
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

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// A synthetic native file: the registration fields for its covered bytes,
/// with a prefix check against `stored` (the length the server stored).
struct Native {
    bytes: Vec<u8>,
}

impl Native {
    fn lines(lines: &[&str]) -> Self {
        let mut bytes = Vec::new();
        for line in lines {
            bytes.extend_from_slice(line.as_bytes());
            bytes.push(b'\n');
        }
        Self { bytes }
    }

    fn body(&self, native_session_id: &str, converter_version: u32) -> Value {
        json!({
            "agent": "claude-code",
            "native_session_id": native_session_id,
            "origin_host": "test-host",
            "native_path": format!("/home/u/.claude/projects/p/{native_session_id}.jsonl"),
            "agent_version": "2.1.0",
            "model": "claude-test",
            "cwd": "/home/u/project",
            "vcs": {"repo_url": null, "branch": "feature/x", "commit": null},
            "converter_version": converter_version,
            "native_len": self.bytes.len(),
            "native_sha256": sha256_hex(&self.bytes),
        })
    }

    fn body_with_prefix(
        &self,
        native_session_id: &str,
        converter_version: u32,
        stored: u64,
    ) -> Value {
        let mut body = self.body(native_session_id, converter_version);
        let end = usize::try_from(stored).unwrap().min(self.bytes.len());
        body["native_prefix"] = json!({"len": stored, "sha256": sha256_hex(&self.bytes[..end])});
        body
    }
}

fn with_device(mut body: Value, device_id: &str) -> Value {
    body["device_id"] = json!(device_id);
    body
}

async fn register(h: &Harness, auth: &Auth, body: &Value) -> (StatusCode, Value) {
    let response = auth
        .apply(h.client.post(format!("{}/api/v1/sessions/import", h.base_url)))
        .json(body)
        .send()
        .await
        .expect("register request");
    let status = response.status();
    let body = response.json::<Value>().await.unwrap_or(Value::Null);
    (status, body)
}

/// Frames `from..=to`, each an `AgentEvent` whose payload is a `SessionEvent`
/// log naming `label` and its sequence number.
fn frames(label: &str, from: u32, to: u32) -> Vec<u8> {
    let mut out = Vec::new();
    for seq in from..=to {
        let event = SessionEvent::log(
            SessionLogLevel::Info,
            format!("{label} frame {seq}"),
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
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
        out.extend_from_slice(&body);
    }
    out
}

async fn append(
    h: &Harness,
    auth: &Auth,
    session_id: &str,
    label: &str,
    from: u32,
    to: u32,
) -> (StatusCode, Value) {
    let response = auth
        .apply(h.client.post(format!(
            "{}/api/v1/sessions/{session_id}/recording/append",
            h.base_url
        )))
        .header("Content-Type", AHR_FRAMES_CONTENT_TYPE)
        .header("X-AH-Last-Event-Seq", to.to_string())
        .header("X-AH-Frame-Count", (to - from + 1).to_string())
        .body(frames(label, from, to))
        .send()
        .await
        .expect("append request");
    let status = response.status();
    (
        status,
        response.json::<Value>().await.unwrap_or(Value::Null),
    )
}

async fn finalize(h: &Harness, auth: &Auth, session_id: &str, seq: u64) -> StatusCode {
    auth.apply(h.client.post(format!(
        "{}/api/v1/sessions/{session_id}/recording/finalize",
        h.base_url
    )))
    .json(&json!({"final_event_seq": seq}))
    .send()
    .await
    .expect("finalize request")
    .status()
}

/// The log messages of a session's `events.ahr`, in order; empty when the
/// file does not exist.
fn recorded(h: &Harness, session_id: &str) -> Vec<String> {
    let path = events_ahr_path(&h.recordings_dir, session_id);
    if !path.exists() {
        return Vec::new();
    }
    reconstruct_session_events(&path)
        .expect("read events.ahr")
        .into_iter()
        .filter_map(|event| match event {
            SessionEvent::Log(log) => Some(String::from_utf8_lossy(&log.message).into_owned()),
            _ => None,
        })
        .collect()
}

fn messages(label: &str, from: u32, to: u32) -> Vec<String> {
    (from..=to).map(|seq| format!("{label} frame {seq}")).collect()
}

async fn finalized(h: &Harness, session_id: &str) -> Option<bool> {
    RecordingsIndexStore::new(h.db.pool())
        .get(session_id)
        .await
        .expect("index row")
        .map(|row| row.finalized)
}

/// The `sessions` row of `session_id` in `org_id`.
async fn session_row(h: &Harness, org_id: &str, session_id: &str) -> ah_local_db::SessionRecord {
    let tenant = TenantContext::new(TenantId::new(org_id.to_string()).expect("org"));
    SessionStore::new(h.db.pool(), &tenant)
        .get(session_id)
        .await
        .expect("session lookup")
        .unwrap_or_else(|| panic!("session {session_id} in {org_id}"))
}

fn str_of<'a>(body: &'a Value, field: &str) -> &'a str {
    body[field].as_str().unwrap_or_else(|| panic!("{field} in {body}"))
}

fn default_org() -> String {
    TenantContext::default().org_id().as_str().to_string()
}

// =============================================================================
// Single-user mode
// =============================================================================

/// Register, re-register (same id, no change), append past the ack,
/// finalize, then a grown native file reopens the finalized recording and
/// appends only its new events. Unauthenticated, device-less and malformed
/// registrations are refused, the origin node is derived from the device id,
/// the owner key's sessions belong to the deployment owner, and a key mapped
/// to a user owns what it imports.
#[tokio::test(flavor = "multi_thread")]
async fn single_user_register_reregister_append_and_grow() {
    let mut log = TestLog::new("single-user-lifecycle");
    let h = spawn_server(DeploymentMode::SingleUser).await;
    let imp = Importer::single_user();
    let v1 = Native::lines(&[r#"{"type":"user"}"#, r#"{"type":"assistant"}"#]);

    // Unauthenticated, without a device id, and malformed.
    let (status, _) = register(&h, &Auth::None, &imp.body(v1.body("native-1", 1))).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "no credential");
    let (status, response) = register(&h, &imp.auth, &v1.body("native-1", 1)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "no device id: {response}");
    let mut bad = imp.body(v1.body("native-1", 1));
    bad["native_sha256"] = json!("ABC");
    let (status, response) = register(&h, &imp.auth, &bad).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "bad hash: {response}");
    let mut bad = imp.body(v1.body("native-1", 1));
    bad["parent_native_session_id"] = json!("parent");
    let (status, response) = register(&h, &imp.auth, &bad).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "no relation: {response}");
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM imported_sessions")
        .fetch_one(h.db.pool())
        .await
        .expect("count");
    assert_eq!(rows, 0, "a refused registration creates nothing");

    let session_id = lifecycle(&h, &imp, &mut log).await;
    let origin_node = imp.imported(&h, &session_id).await.origin_node;
    assert!(
        origin_node.starts_with("byo-"),
        "derived from the device id as self-enrollment derives it: {origin_node}"
    );

    // The same native id from another machine is another session; a key
    // mapped to a user owns what it imports.
    let other_device = ah_device_id::DeviceId::random();
    let (status, other) = register(
        &h,
        &Auth::ApiKey(ALICE_KEY),
        &with_device(v1.body("native-1", 1), other_device.as_str()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{other}");
    assert_eq!(other["action"], "created");
    assert_ne!(other["session_id"], session_id.as_str());
    assert_ne!(other["origin_node"], origin_node.as_str());
    let alice = imp.imported(&h, str_of(&other, "session_id")).await;
    assert_eq!(alice.owner_user_id.as_deref(), Some("alice"));
}

// =============================================================================
// Both modes
// =============================================================================

/// Who registers and uploads in a scenario that runs in both deployment
/// modes: on a single-user server the owner's API key with the machine's
/// device id, on a multi-tenant server org A's executor `exec-a` with a
/// `session_import` token for `alice` (the only credential a multi-tenant
/// server accepts there). `reader` is a user credential of the same tenant.
struct Importer {
    auth: Auth,
    device: Option<String>,
    reader: Auth,
    org: String,
    owner: Option<&'static str>,
}

impl Importer {
    fn single_user() -> Self {
        Self {
            auth: Auth::ApiKey(OWNER_KEY),
            device: Some(ah_device_id::DeviceId::random().as_str().to_string()),
            reader: Auth::ApiKey(OWNER_KEY),
            org: default_org(),
            owner: None,
        }
    }

    fn multi_tenant() -> Self {
        Self {
            auth: import_token("exec-a", ORG_A, Some("alice")),
            device: None,
            reader: jwt(ORG_A),
            org: ORG_A.to_string(),
            owner: Some("alice"),
        }
    }

    /// `body` as this importer sends it.
    fn body(&self, mut body: Value) -> Value {
        if let Some(device) = &self.device {
            body["device_id"] = json!(device);
        }
        body
    }

    async fn register(&self, h: &Harness, body: Value) -> (StatusCode, Value) {
        register(h, &self.auth, &self.body(body)).await
    }

    async fn imported(&self, h: &Harness, session_id: &str) -> ah_local_db::ImportedSessionRecord {
        let mut tx = h.db.begin_tenant_tx(&self.org).await.expect("tx");
        let row = ImportedSessions::get(tx.as_mut(), &self.org, session_id)
            .await
            .expect("imported row")
            .unwrap_or_else(|| panic!("{session_id} is an imported session of {}", self.org));
        tx.commit().await.expect("commit");
        row
    }
}

/// Register, re-register (same id, no change), append past the ack,
/// finalize, then a grown native file reopens the finalized recording and
/// appends only its new events. Returns the session id.
async fn lifecycle(h: &Harness, imp: &Importer, log: &mut TestLog) -> String {
    let v1 = Native::lines(&[r#"{"type":"user"}"#, r#"{"type":"assistant"}"#]);

    // Created.
    let (status, created) = imp.register(h, v1.body("native-1", 1)).await;
    log.record(format!("created: {status} {created}"));
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["action"], "created");
    assert_eq!(created["acknowledged_seq"], 0);
    assert_eq!(created["converter_version"], 1);
    assert_eq!(created["native_len"], v1.bytes.len());
    assert_eq!(created["native_sha256"], sha256_hex(&v1.bytes));
    let session_id = str_of(&created, "session_id").to_string();

    // A session row without placement, terminal, with the VcsInfo, the
    // provenance and the credential's owner.
    let row = session_row(h, &imp.org, &session_id).await;
    assert_eq!(row.status, "completed");
    assert_eq!(row.workspace_path.as_deref(), Some("/home/u/project"));
    let session: Value = imp
        .reader
        .apply(h.client.get(format!("{}/api/v1/sessions/{session_id}", h.base_url)))
        .send()
        .await
        .expect("get session")
        .json()
        .await
        .expect("session json");
    log.record(format!("session: {session}"));
    assert_eq!(session["vcs"]["branch"], "feature/x", "{session}");
    let stored = imp.imported(h, &session_id).await;
    assert_eq!(stored.owner_user_id.as_deref(), imp.owner);
    assert_eq!(stored.origin_node, str_of(&created, "origin_node"));
    assert_eq!(stored.origin_host.as_deref(), Some("test-host"));
    assert_eq!(stored.agent_version.as_deref(), Some("2.1.0"));
    assert_eq!(stored.native_sha256, sha256_hex(&v1.bytes));

    // Upload, retransmit (dropped at or below the ack), finalize.
    let (status, ack) = append(h, &imp.auth, &session_id, "v1", 1, 3).await;
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(3))
    );
    let (status, ack) = append(h, &imp.auth, &session_id, "v1", 2, 3).await;
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(3))
    );
    assert_eq!(finalize(h, &imp.auth, &session_id, 3).await, StatusCode::OK);
    assert_eq!(recorded(h, &session_id), messages("v1", 1, 3));

    // Re-register: same id; without a prefix the client is asked to verify,
    // with a matching prefix of the same length nothing changes.
    let (status, verify) = imp.register(h, v1.body("native-1", 1)).await;
    assert_eq!(status, StatusCode::OK, "{verify}");
    assert_eq!(verify["action"], "verify");
    assert_eq!(verify["session_id"], session_id.as_str());
    assert_eq!(verify["acknowledged_seq"], 3);
    let stored_len = verify["native_len"].as_u64().expect("native_len");
    let (status, unchanged) = imp.register(h, v1.body_with_prefix("native-1", 1, stored_len)).await;
    assert_eq!(status, StatusCode::OK, "{unchanged}");
    assert_eq!(unchanged["action"], "unchanged");
    assert_eq!(unchanged["session_id"], session_id.as_str());
    assert_eq!(unchanged["acknowledged_seq"], 3);
    assert_eq!(
        finalized(h, &session_id).await,
        Some(true),
        "unchanged keeps it final"
    );

    // The standard finalize: no append after it.
    let (status, _) = append(h, &imp.auth, &session_id, "v1", 4, 4).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a finalized recording takes no append"
    );

    // The native file grew: append, reopening the finalized recording.
    let v2 = Native::lines(&[
        r#"{"type":"user"}"#,
        r#"{"type":"assistant"}"#,
        r#"{"type":"user","more":true}"#,
    ]);
    let (status, grown) = imp.register(h, v2.body_with_prefix("native-1", 1, stored_len)).await;
    log.record(format!("grown: {status} {grown}"));
    assert_eq!(status, StatusCode::OK, "{grown}");
    assert_eq!(grown["action"], "append");
    assert_eq!(grown["session_id"], session_id.as_str());
    assert_eq!(grown["acknowledged_seq"], 3);
    assert_eq!(grown["native_len"], v2.bytes.len());
    assert_eq!(grown["native_sha256"], sha256_hex(&v2.bytes));
    assert_eq!(finalized(h, &session_id).await, Some(false), "reopened");
    assert_eq!(
        imp.imported(h, &session_id).await.native_len,
        i64::try_from(v2.bytes.len()).unwrap()
    );
    let (status, ack) = append(h, &imp.auth, &session_id, "v1", 1, 5).await;
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(5))
    );
    assert_eq!(finalize(h, &imp.auth, &session_id, 5).await, StatusCode::OK);
    assert_eq!(
        recorded(h, &session_id),
        messages("v1", 1, 5),
        "only the new events"
    );
    session_id
}

/// A higher converter version truncates the recording for a full re-upload;
/// a lower one is refused with 409 and changes nothing.
async fn converter_bump(h: &Harness, imp: &Importer, log: &mut TestLog) {
    let native = Native::lines(&[r#"{"type":"user"}"#]);

    let (status, created) = imp.register(h, native.body("bump", 1)).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let session_id = str_of(&created, "session_id").to_string();
    append(h, &imp.auth, &session_id, "v1", 1, 4).await;
    assert_eq!(finalize(h, &imp.auth, &session_id, 4).await, StatusCode::OK);
    assert_eq!(recorded(h, &session_id), messages("v1", 1, 4));

    let (status, bumped) = imp.register(h, native.body("bump", 2)).await;
    log.record(format!("bumped: {status} {bumped}"));
    assert_eq!(status, StatusCode::OK, "{bumped}");
    assert_eq!(bumped["action"], "reimport");
    assert_eq!(
        bumped["session_id"],
        session_id.as_str(),
        "re-imported in place"
    );
    assert_eq!(bumped["acknowledged_seq"], 0);
    assert_eq!(bumped["converter_version"], 2);
    assert_eq!(bumped["native_sha256"], sha256_hex(&native.bytes));
    assert!(
        recorded(h, &session_id).is_empty(),
        "the recording was truncated"
    );
    assert_eq!(finalized(h, &session_id).await, Some(false));
    let stored = imp.imported(h, &session_id).await;
    assert_eq!(
        (stored.converter_version, stored.native_sha256.as_str()),
        (2, sha256_hex(&native.bytes).as_str()),
        "the placeholder is replaced by the new values"
    );

    // The full re-upload starts at frame 1 again.
    let (status, ack) = append(h, &imp.auth, &session_id, "v2", 1, 2).await;
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(2))
    );
    assert_eq!(finalize(h, &imp.auth, &session_id, 2).await, StatusCode::OK);
    assert_eq!(recorded(h, &session_id), messages("v2", 1, 2));

    // An older converter cannot undo the re-import.
    let (status, refused) = imp.register(h, native.body("bump", 1)).await;
    log.record(format!("older: {status} {refused}"));
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["converter_version"], 2);
    assert_eq!(refused["received_converter_version"], 1);
    let (_, after) = imp.register(h, native.body("bump", 2)).await;
    assert_eq!(after["action"], "verify");
    assert_eq!(after["converter_version"], 2);
    assert_eq!(after["acknowledged_seq"], 2, "nothing changed");
    assert_eq!(finalized(h, &session_id).await, Some(true));
    assert_eq!(recorded(h, &session_id), messages("v2", 1, 2));
}

/// A native file whose stored prefix no longer matches (rewritten in place)
/// is re-imported; so is a grown session whose conversion is not
/// prefix-stable (a store session), which is never appended to; and a
/// shrunk file.
async fn prefix_mismatch(h: &Harness, imp: &Importer, log: &mut TestLog) {
    let original = Native::lines(&[r#"{"type":"user","text":"a"}"#]);

    let (status, created) = imp.register(h, original.body("rewrite", 1)).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let session_id = str_of(&created, "session_id").to_string();
    let stored = created["native_len"].as_u64().unwrap();
    append(h, &imp.auth, &session_id, "first", 1, 3).await;
    assert_eq!(recorded(h, &session_id), messages("first", 1, 3));

    // Rewritten: same length, different bytes.
    let rewritten = Native::lines(&[r#"{"type":"user","text":"b"}"#]);
    assert_eq!(rewritten.bytes.len(), original.bytes.len());
    let (status, response) =
        imp.register(h, rewritten.body_with_prefix("rewrite", 1, stored)).await;
    log.record(format!("rewritten: {status} {response}"));
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["action"], "reimport");
    assert_eq!(response["session_id"], session_id.as_str());
    assert_eq!(response["acknowledged_seq"], 0);
    assert_eq!(response["native_sha256"], sha256_hex(&rewritten.bytes));
    assert!(recorded(h, &session_id).is_empty());
    let (_, ack) = append(h, &imp.auth, &session_id, "second", 1, 2).await;
    assert_eq!(ack["acknowledged_seq"], 2);
    assert_eq!(recorded(h, &session_id), messages("second", 1, 2));

    // A store session that grew: its prefix matches, but it is not
    // prefix-stable, so it is re-imported rather than appended to.
    let grown = Native::lines(&[r#"{"type":"user","text":"b"}"#, r#"{"part":"x"}"#]);
    let mut body = grown.body_with_prefix("rewrite", 1, stored);
    body["prefix_stable"] = json!(false);
    let (status, response) = imp.register(h, body).await;
    log.record(format!("unstable growth: {status} {response}"));
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["action"], "reimport");
    assert_eq!(response["acknowledged_seq"], 0);
    assert!(recorded(h, &session_id).is_empty());

    // The same growth of a prefix-stable session appends.
    let stored = response["native_len"].as_u64().unwrap();
    append(h, &imp.auth, &session_id, "third", 1, 2).await;
    let more = Native::lines(&[
        r#"{"type":"user","text":"b"}"#,
        r#"{"part":"x"}"#,
        r#"{"part":"y"}"#,
    ]);
    let (_, response) = imp.register(h, more.body_with_prefix("rewrite", 1, stored)).await;
    assert_eq!(response["action"], "append");
    assert_eq!(response["acknowledged_seq"], 2);
    assert_eq!(recorded(h, &session_id), messages("third", 1, 2));

    // Shrunk below the stored length: the prefix is the whole file now, and
    // its hash is not the stored one.
    let stored = response["native_len"].as_u64().unwrap();
    let (_, response) = imp.register(h, original.body_with_prefix("rewrite", 1, stored)).await;
    assert_eq!(response["action"], "reimport");
    assert!(recorded(h, &session_id).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn multi_tenant_register_reregister_append_and_grow() {
    let mut log = TestLog::new("multi-tenant-lifecycle");
    let h = spawn_server(DeploymentMode::MultiTenant).await;
    let imp = Importer::multi_tenant();
    let session_id = lifecycle(&h, &imp, &mut log).await;
    assert_eq!(imp.imported(&h, &session_id).await.origin_node, "exec-a");
}

#[tokio::test(flavor = "multi_thread")]
async fn single_user_converter_bump_reimports_and_an_older_converter_is_refused() {
    let mut log = TestLog::new("single-user-converter-bump");
    let h = spawn_server(DeploymentMode::SingleUser).await;
    converter_bump(&h, &Importer::single_user(), &mut log).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn multi_tenant_converter_bump_reimports_and_an_older_converter_is_refused() {
    let mut log = TestLog::new("multi-tenant-converter-bump");
    let h = spawn_server(DeploymentMode::MultiTenant).await;
    converter_bump(&h, &Importer::multi_tenant(), &mut log).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn single_user_prefix_mismatch_and_unstable_growth_reimport() {
    let mut log = TestLog::new("single-user-prefix-mismatch");
    let h = spawn_server(DeploymentMode::SingleUser).await;
    prefix_mismatch(&h, &Importer::single_user(), &mut log).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn multi_tenant_prefix_mismatch_and_unstable_growth_reimport() {
    let mut log = TestLog::new("multi-tenant-prefix-mismatch");
    let h = spawn_server(DeploymentMode::MultiTenant).await;
    prefix_mismatch(&h, &Importer::multi_tenant(), &mut log).await;
}

/// A re-import interrupted after its claim (the server stored the
/// placeholder hash and died before storing the new values) is repeated by
/// the next registration, even one whose prefix matches the values the
/// client last saw: the recording is never left half-truncated behind an
/// `unchanged`.
#[tokio::test(flavor = "multi_thread")]
async fn an_interrupted_reimport_is_repeated() {
    let mut log = TestLog::new("interrupted-reimport");
    let h = spawn_server(DeploymentMode::SingleUser).await;
    let imp = Importer::single_user();
    let native = Native::lines(&[r#"{"type":"user"}"#]);
    let (_, created) = imp.register(&h, native.body("interrupted", 1)).await;
    let session_id = str_of(&created, "session_id").to_string();
    append(&h, &imp.auth, &session_id, "v1", 1, 3).await;

    // The claim of a re-import that crashed before completing it.
    let sha = sha256_hex(&native.bytes);
    let len = i64::try_from(native.bytes.len()).unwrap();
    let mut tx = h.db.begin_tenant_tx(&imp.org).await.expect("tx");
    assert!(
        ImportedSessions::update_native_state(
            tx.as_mut(),
            &imp.org,
            &session_id,
            NativeFileState {
                converter_version: 1,
                native_len: len,
                native_sha256: &sha,
            },
            NativeFileState {
                converter_version: 1,
                native_len: len,
                native_sha256: &"0".repeat(64),
            },
            ImportProvenanceFields::default(),
        )
        .await
        .expect("claim")
    );
    tx.commit().await.expect("commit");

    let (status, response) = imp
        .register(
            &h,
            native.body_with_prefix("interrupted", 1, native.bytes.len() as u64),
        )
        .await;
    log.record(format!("after the crash: {status} {response}"));
    assert_eq!(status, StatusCode::OK, "{response}");
    assert_eq!(response["action"], "reimport");
    assert_eq!(response["acknowledged_seq"], 0);
    assert_eq!(response["native_sha256"], sha.as_str());
    assert!(recorded(&h, &session_id).is_empty());

    // A registration may never carry the placeholder itself.
    let mut body = native.body("interrupted", 1);
    body["native_sha256"] = json!("0".repeat(64));
    let (status, _) = imp.register(&h, body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

// =============================================================================
// The session_import token
// =============================================================================

/// On a single-user server the token's executor is the origin node, and the
/// token reaches the import route and the recording routes of that
/// executor's imported sessions only: not a live session, not another
/// executor's import, not any other route.
#[tokio::test(flavor = "multi_thread")]
async fn session_import_token_reaches_only_its_executors_imports() {
    let mut log = TestLog::new("token-scope");
    let h = spawn_server(DeploymentMode::SingleUser).await;
    let org = default_org();
    let exec_a = import_token("exec-a", &org, None);
    let exec_b = import_token("exec-b", &org, None);
    let native = Native::lines(&[r#"{"type":"user"}"#]);

    let (status, a) = register(&h, &exec_a, &native.body("token-native", 1)).await;
    log.record(format!("exec-a: {status} {a}"));
    assert_eq!(status, StatusCode::OK, "{a}");
    assert_eq!(
        a["origin_node"], "exec-a",
        "the token's executor, not a device"
    );
    let a_id = str_of(&a, "session_id").to_string();
    let (_, b) = register(&h, &exec_b, &native.body("token-native", 1)).await;
    let b_id = str_of(&b, "session_id").to_string();
    assert_ne!(a_id, b_id, "another executor's key");

    let (status, ack) = append(&h, &exec_a, &a_id, "a", 1, 2).await;
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(2))
    );
    assert_eq!(finalize(&h, &exec_a, &a_id, 2).await, StatusCode::OK);

    // Another executor's import, and a live session.
    let (status, _) = append(&h, &exec_a, &b_id, "a", 1, 1).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "another executor's import");
    assert_eq!(finalize(&h, &exec_a, &b_id, 0).await, StatusCode::FORBIDDEN);
    ah_local_db::test_insert_minimal_session_row(h.db.pool(), "live-session", &org)
        .await
        .expect("live session");
    let (status, _) = append(&h, &exec_a, "live-session", "a", 1, 1).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a live session");
    assert!(recorded(&h, "live-session").is_empty());
    assert!(recorded(&h, &b_id).is_empty());

    // Any other route.
    for (method, path) in [
        (reqwest::Method::GET, format!("/api/v1/sessions/{a_id}")),
        (reqwest::Method::GET, "/api/v1/sessions".to_string()),
        (
            reqwest::Method::POST,
            format!("/api/v1/sessions/{a_id}/prompt"),
        ),
        (reqwest::Method::GET, "/api/v1/tasks".to_string()),
    ] {
        let status = exec_a
            .apply(h.client.request(method.clone(), format!("{}{path}", h.base_url)))
            .send()
            .await
            .expect("request")
            .status();
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
    }

    // A forged or foreign-signed token is not a credential.
    let foreign = Auth::Token(
        RecordingUploadTokens::from_session_secret("another-hub")
            .mint_session_import(
                SessionImportGrant {
                    executor_id: "exec-a",
                    org_id: &org,
                    owner_user_id: None,
                },
                RECORDING_UPLOAD_TOKEN_TTL,
            )
            .expect("mint"),
    );
    let (status, _) = register(&h, &foreign, &native.body("forged", 1)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // A placed session's recording_upload token cannot register imports.
    let upload_token = Auth::Token(
        RecordingUploadTokens::from_session_secret(TEST_JWT_SECRET)
            .mint(
                ah_rest_server::recording_upload_auth::RecordingUploadGrant {
                    session_id: "live-session",
                    executor_id: "exec-a",
                    org_id: &org,
                },
                RECORDING_UPLOAD_TOKEN_TTL,
            )
            .expect("mint"),
    );
    let (status, response) = register(&h, &upload_token, &native.body("upload", 1)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{response}");
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM imported_sessions")
        .fetch_one(h.db.pool())
        .await
        .expect("count");
    assert_eq!(rows, 2, "only exec-a's and exec-b's registrations");
}

/// On a multi-tenant server only the token registers: its organization is
/// the tenant, its owner the session's owner, and the key is unique within
/// the tenant. Another tenant's credentials neither see nor upload to it.
#[tokio::test(flavor = "multi_thread")]
async fn multi_tenant_import_is_tenant_isolated() {
    let mut log = TestLog::new("multi-tenant");
    let h = spawn_server(DeploymentMode::MultiTenant).await;
    let native = Native::lines(&[r#"{"type":"user"}"#]);
    let device = ah_device_id::DeviceId::random();
    let body = with_device(native.body("mt-native", 1), device.as_str());

    // No credential, an API key, a user's JWT, and a token without an owner.
    for (auth, expected) in [
        (Auth::None, StatusCode::UNAUTHORIZED),
        (Auth::ApiKey(OWNER_KEY), StatusCode::UNAUTHORIZED),
        (jwt(ORG_A), StatusCode::FORBIDDEN),
        (import_token("exec-a", ORG_A, None), StatusCode::FORBIDDEN),
    ] {
        let (status, response) = register(&h, &auth, &body).await;
        log.record(format!("refused: {status} {response}"));
        assert_eq!(status, expected, "{response}");
    }

    let token_a = import_token("exec-a", ORG_A, Some("alice"));
    let (status, a) = register(&h, &token_a, &body).await;
    log.record(format!("org A: {status} {a}"));
    assert_eq!(status, StatusCode::OK, "{a}");
    assert_eq!(a["action"], "created");
    assert_eq!(a["origin_node"], "exec-a");
    let a_id = str_of(&a, "session_id").to_string();
    let row = session_row(&h, ORG_A, &a_id).await;
    assert_eq!(row.status, "completed");
    let mut tx = h.db.begin_tenant_tx(ORG_A).await.expect("tx");
    let imported = ImportedSessions::get(tx.as_mut(), ORG_A, &a_id)
        .await
        .expect("row")
        .expect("imported in org A");
    tx.commit().await.expect("commit");
    assert_eq!(imported.owner_user_id.as_deref(), Some("alice"));

    // Re-registering in org A finds the same session; the same key in org B
    // is another tenant's session.
    let (_, again) = register(&h, &token_a, &body).await;
    assert_eq!(
        (again["action"].clone(), again["session_id"].clone()),
        (json!("verify"), json!(a_id))
    );
    let token_b = import_token("exec-a", ORG_B, Some("bob"));
    let (status, b) = register(&h, &token_b, &body).await;
    assert_eq!(status, StatusCode::OK, "{b}");
    assert_eq!(b["action"], "created");
    assert_ne!(b["session_id"], a_id.as_str());

    // Upload in org A.
    let (status, ack) = append(&h, &token_a, &a_id, "a", 1, 3).await;
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(3))
    );
    assert_eq!(finalize(&h, &token_a, &a_id, 3).await, StatusCode::OK);

    // Another executor of org A cannot upload to exec-a's import.
    let (status, _) = append(
        &h,
        &import_token("exec-b", ORG_A, Some("alice")),
        &a_id,
        "b",
        4,
        4,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "another executor's import");

    // Org B: its token is refused, its user does not find the session.
    let (status, _) = append(&h, &token_b, &a_id, "b", 4, 4).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "another tenant's token finds no such session"
    );
    let (status, _) = append(&h, &jwt(ORG_B), &a_id, "b", 4, 4).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "another tenant's user");
    let status = jwt(ORG_B)
        .apply(h.client.get(format!("{}/api/v1/sessions/{a_id}", h.base_url)))
        .send()
        .await
        .expect("get")
        .status();
    assert_eq!(status, StatusCode::NOT_FOUND);
    let status = jwt(ORG_A)
        .apply(h.client.get(format!("{}/api/v1/sessions/{a_id}", h.base_url)))
        .send()
        .await
        .expect("get")
        .status();
    assert_eq!(
        status,
        StatusCode::OK,
        "org A's user sees its imported session"
    );
    assert_eq!(recorded(&h, &a_id), messages("a", 1, 3));

    // A recording_upload token is single-user only, as before.
    let upload_token = Auth::Token(
        RecordingUploadTokens::from_session_secret(TEST_JWT_SECRET)
            .mint(
                ah_rest_server::recording_upload_auth::RecordingUploadGrant {
                    session_id: &a_id,
                    executor_id: "exec-a",
                    org_id: ORG_A,
                },
                RECORDING_UPLOAD_TOKEN_TTL,
            )
            .expect("mint"),
    );
    let (status, _) = append(&h, &upload_token, &a_id, "a", 4, 4).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

// =============================================================================
// Links
// =============================================================================

/// Sub-agent and fork parents resolve to `parent_session_ids`, and a
/// `continued-in` link to the continuation's `continues_from`, whichever end
/// registers first, and only under the same origin node and agent.
#[tokio::test(flavor = "multi_thread")]
async fn links_resolve_in_either_order() {
    let mut log = TestLog::new("links");
    let h = spawn_server(DeploymentMode::SingleUser).await;
    let org = default_org();
    let token = import_token("exec-links", &org, None);
    let native = Native::lines(&[r#"{"type":"user"}"#]);
    let register_with = |id: &str, extra: Value| {
        let mut body = native.body(id, 1);
        for (key, value) in extra.as_object().expect("object") {
            body[key] = value.clone();
        }
        body
    };
    let id_of = |body: &Value| str_of(body, "session_id").to_string();

    // Parent first.
    let (_, parent) = register(&h, &token, &register_with("parent", json!({}))).await;
    let (_, child) = register(
        &h,
        &token,
        &register_with(
            "agent-a1",
            json!({"parent_native_session_id": "parent", "parent_relation": "sub_agent"}),
        ),
    )
    .await;
    log.record(format!("parent {parent} child {child}"));
    let row = session_row(&h, &org, &id_of(&child)).await;
    assert_eq!(
        ah_local_db::SpawnParentage::decode(row.parent_session_ids.as_deref()).ids(),
        [id_of(&parent)]
    );

    // Child first: a fork registered before its origin.
    let (_, fork) = register(
        &h,
        &token,
        &register_with(
            "fork",
            json!({"parent_native_session_id": "origin", "parent_relation": "fork"}),
        ),
    )
    .await;
    let row = session_row(&h, &org, &id_of(&fork)).await;
    assert!(
        ah_local_db::SpawnParentage::decode(row.parent_session_ids.as_deref())
            .ids()
            .is_empty(),
        "unresolved until the origin arrives"
    );
    let (_, origin) = register(&h, &token, &register_with("origin", json!({}))).await;
    let row = session_row(&h, &org, &id_of(&fork)).await;
    assert_eq!(
        ah_local_db::SpawnParentage::decode(row.parent_session_ids.as_deref()).ids(),
        [id_of(&origin)]
    );

    // Another executor's session with the same parent id is not linked.
    let (_, stranger) = register(
        &h,
        &import_token("exec-other", &org, None),
        &register_with(
            "agent-a1",
            json!({"parent_native_session_id": "parent", "parent_relation": "sub_agent"}),
        ),
    )
    .await;
    let row = session_row(&h, &org, &id_of(&stranger)).await;
    assert!(
        ah_local_db::SpawnParentage::decode(row.parent_session_ids.as_deref())
            .ids()
            .is_empty()
    );
    // Nor is the same executor's session of another agent.
    let mut other_agent = register_with(
        "agent-a2",
        json!({"parent_native_session_id": "parent", "parent_relation": "sub_agent"}),
    );
    other_agent["agent"] = json!("codex");
    let (_, other_agent) = register(&h, &token, &other_agent).await;
    let row = session_row(&h, &org, &id_of(&other_agent)).await;
    assert!(
        ah_local_db::SpawnParentage::decode(row.parent_session_ids.as_deref())
            .ids()
            .is_empty(),
        "a parent id resolves under the same agent only"
    );

    // Continuation, predecessor first: `old` names `new` in a continued-in
    // record; `new` continues from `old` once it registers.
    let (_, old) = register(
        &h,
        &token,
        &register_with("old", json!({"continued_in_native_session_id": "new"})),
    )
    .await;
    let (_, new) = register(&h, &token, &register_with("new", json!({}))).await;
    assert_eq!(
        session_row(&h, &org, &id_of(&new)).await.continues_from,
        Some(id_of(&old))
    );

    // Continuation first: the predecessor's file grows by its continued-in
    // record after the continuation was imported; the append resolves it.
    let (_, next) = register(&h, &token, &register_with("next", json!({}))).await;
    let (_, prev) = register(&h, &token, &register_with("prev", json!({}))).await;
    assert_eq!(
        session_row(&h, &org, &id_of(&next)).await.continues_from,
        None
    );
    let grown = Native::lines(&[r#"{"type":"user"}"#, r#"{"type":"continued-in"}"#]);
    let mut body = grown.body_with_prefix("prev", 1, prev["native_len"].as_u64().unwrap());
    body["continued_in_native_session_id"] = json!("next");
    let (_, appended) = register(&h, &token, &body).await;
    assert_eq!(appended["action"], "append");
    assert_eq!(
        session_row(&h, &org, &id_of(&next)).await.continues_from,
        Some(id_of(&prev))
    );
}

// =============================================================================
// PostgreSQL
// =============================================================================

async fn open_postgres() -> Database {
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
            max_connections: 4,
            connect_timeout: 10,
            ..Default::default()
        },
        ssl_mode: SslMode::Prefer,
        require_ssl: false,
        ..Default::default()
    };
    Database::open_postgres(&url, &config)
        .await
        .expect("postgres opens and migrates")
}

/// The hosted migration: the store operations the registration route runs,
/// on PostgreSQL. The key is unique within a tenant only, links resolve,
/// the native-file values compare and set, the index row truncates and
/// reopens, and the gateway refuses a `session_import` token to an SVID
/// without an owner there.
#[tokio::test(flavor = "multi_thread")]
async fn postgres_store_operations() {
    let mut log = TestLog::new("postgres");
    let db = open_postgres().await;
    let (org_a, org_b) = (
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
    );
    // `sessions.org_id` references `orgs` on PostgreSQL.
    for org in [&org_a, &org_b] {
        sqlx::query(&format!(
            "INSERT INTO orgs (id, name, slug) VALUES ('{org}', 'fsa4', 'fsa4-{org}')"
        ))
        .execute(db.pool())
        .await
        .expect("org row");
    }
    let sha = "c".repeat(64);
    let insert =
        |org: String, session: String, native: &'static str, parent: Option<&'static str>| {
            let db = db.clone();
            let sha = sha.clone();
            async move {
                let tenant = TenantContext::new(TenantId::new(org.clone()).expect("org"));
                let mut tx = db.pool().begin().await.expect("tx");
                let record = ah_local_db::SessionRecord {
                    id: session.clone(),
                    status: "completed".to_string(),
                    started_at: "2026-10-23T00:00:00Z".to_string(),
                    ..empty_session()
                };
                SessionStore::new(db.pool(), &tenant)
                    .insert_on(tx.as_mut(), &record)
                    .await
                    .expect("session row");
                let inserted = ImportedSessions::insert(
                    tx.as_mut(),
                    &org,
                    &NewImportedSession {
                        session_id: &session,
                        key: ImportKey {
                            origin_node: "exec-pg",
                            agent: "codex",
                            native_session_id: native,
                        },
                        state: NativeFileState {
                            converter_version: 1,
                            native_len: 10,
                            native_sha256: &sha,
                        },
                        provenance: ImportProvenanceFields {
                            parent_native_session_id: parent,
                            parent_relation: parent.map(|_| "sub_agent"),
                            ..Default::default()
                        },
                        owner_user_id: Some("alice"),
                    },
                )
                .await
                .expect("insert");
                if inserted {
                    let row = ImportedSessions::get(tx.as_mut(), &org, &session)
                        .await
                        .expect("get")
                        .expect("row");
                    ImportedSessions::resolve_links(tx.as_mut(), &org, &row).await.expect("links");
                    tx.commit().await.expect("commit");
                }
                inserted
            }
        };
    let fresh = || uuid::Uuid::new_v4().to_string();

    let (child, parent) = (fresh(), fresh());
    assert!(insert(org_a.clone(), child.clone(), "child", Some("parent")).await);
    assert!(insert(org_a.clone(), parent.clone(), "parent", None).await);
    assert!(
        !insert(org_a.clone(), fresh(), "parent", None).await,
        "the key is taken in org A"
    );
    assert!(
        insert(org_b.clone(), fresh(), "parent", None).await,
        "but not in org B"
    );
    let tenant_a = TenantContext::new(TenantId::new(org_a.clone()).expect("org"));
    let row = SessionStore::new(db.pool(), &tenant_a)
        .get(&child)
        .await
        .expect("get")
        .expect("child");
    log.record(format!("child parents: {:?}", row.parent_session_ids));
    assert_eq!(
        ah_local_db::SpawnParentage::decode(row.parent_session_ids.as_deref()).ids(),
        std::slice::from_ref(&parent)
    );

    // Compare and set.
    let mut tx = db.pool().begin().await.expect("tx");
    let current = NativeFileState {
        converter_version: 1,
        native_len: 10,
        native_sha256: &sha,
    };
    let grown_sha = "d".repeat(64);
    let grown = NativeFileState {
        converter_version: 1,
        native_len: 20,
        native_sha256: &grown_sha,
    };
    assert!(
        ImportedSessions::update_native_state(
            tx.as_mut(),
            &org_a,
            &parent,
            current,
            grown,
            ImportProvenanceFields::default()
        )
        .await
        .expect("update")
    );
    assert!(
        !ImportedSessions::update_native_state(
            tx.as_mut(),
            &org_a,
            &parent,
            current,
            grown,
            ImportProvenanceFields::default()
        )
        .await
        .expect("stale update"),
        "a stale expectation changes nothing"
    );
    tx.commit().await.expect("commit");

    // Truncate and reopen the index row.
    let index = RecordingsIndexStore::new(db.pool());
    index.ensure_row(&parent, "/r/events.ahr").await.expect("row");
    index.bump_acknowledged_seq(&parent, 7).await.expect("bump");
    index.mark_finalized(&parent, 7, "2026-10-23T00:00:00Z").await.expect("final");
    index.reopen(&parent).await.expect("reopen");
    let row = index.get(&parent).await.expect("get").expect("row");
    assert!(!row.finalized && row.acknowledged_seq == 7 && row.final_event_seq.is_none());
    index.truncate(&parent).await.expect("truncate");
    let row = index.get(&parent).await.expect("get").expect("row");
    assert!(!row.finalized && row.acknowledged_seq == 0);

    // A multi-tenant (PostgreSQL) gateway issues no ownerless token.
    let tokens = RecordingUploadTokens::from_session_secret("pg-hub");
    assert_eq!(
        issue_session_import_token(Some(&db), Some(&tokens), "exec-pg", &org_a, "feedface")
            .await
            .expect_err("no owner"),
        RecordingUploadRefusal::NoOwner
    );
}

fn empty_session() -> ah_local_db::SessionRecord {
    ah_local_db::SessionRecord {
        id: String::new(),
        task_id: None,
        role: None,
        project_id: None,
        repo_id: None,
        workspace_id: None,
        agent_id: None,
        runtime_id: None,
        multiplexer_kind: None,
        mux_session: None,
        mux_window: None,
        pane_left: None,
        pane_right: None,
        pid_agent: None,
        status: String::new(),
        log_path: None,
        workspace_path: None,
        started_at: String::new(),
        ended_at: None,
        agent_config: None,
        runtime_config: None,
        parent_session_ids: None,
        continues_from: None,
        forked_from_session_id: None,
        forked_from_moment_id: None,
        forked_from_snapshot_id: None,
        agentharborfs_branch_id: None,
        base_snapshot_id: None,
        head_snapshot_id: None,
        starting_point_selection_kind: None,
        starting_point_artifact_identity: None,
        starting_point_fallback_reason: None,
        associated_account: None,
        associated_provider: None,
        account_lineage: Vec::new(),
        effective_allowed_providers: None,
        effective_allowed_accounts: None,
        history_exposed_repositories: Vec::new(),
        priority: Default::default(),
        governing_data_sources: Vec::new(),
    }
}
