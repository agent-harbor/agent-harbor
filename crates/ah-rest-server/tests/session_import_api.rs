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
//! * sub-agent, fork and continuation links resolve in either order, and a
//!   parent Agent Harbor recorded links by its session id within the tenant;
//! * a re-import supersedes the upload in flight (recording generations),
//!   and the QUIC ingest path, which carries no generation, refuses an
//!   imported session (driven through `ingest_recording_stream` on the
//!   running server's database and writer registry).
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
use ah_rest_api_contract::{RECORDING_GENERATION_HEADER, SessionEvent, SessionLogLevel};
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig,
    ahr_events::{AhrEventWriterRegistry, events_ahr_path, reconstruct_session_events},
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
    /// The server's AHR writer registry, for the lock hooks of the
    /// interleaving tests.
    writers: Arc<AhrEventWriterRegistry>,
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
    let writers = state.ahr_event_writers.clone().expect("the server records AHR events");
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
        writers,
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

/// Upload frames `from..=to` naming `generation` (the recording generation a
/// registration returned; a live session ignores it).
async fn append(
    h: &Harness,
    auth: &Auth,
    session_id: &str,
    generation: u64,
    label: &str,
    from: u32,
    to: u32,
) -> (StatusCode, Value) {
    append_request(h, auth, session_id, Some(generation), label, from, to).await
}

/// [`append`], optionally without the recording-generation header.
async fn append_request(
    h: &Harness,
    auth: &Auth,
    session_id: &str,
    generation: Option<u64>,
    label: &str,
    from: u32,
    to: u32,
) -> (StatusCode, Value) {
    let mut request = auth
        .apply(h.client.post(format!(
            "{}/api/v1/sessions/{session_id}/recording/append",
            h.base_url
        )))
        .header("Content-Type", AHR_FRAMES_CONTENT_TYPE);
    if let Some(generation) = generation {
        request = request.header(RECORDING_GENERATION_HEADER, generation.to_string());
    }
    let response = request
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

async fn finalize(
    h: &Harness,
    auth: &Auth,
    session_id: &str,
    generation: u64,
    seq: u64,
) -> StatusCode {
    auth.apply(h.client.post(format!(
        "{}/api/v1/sessions/{session_id}/recording/finalize",
        h.base_url
    )))
    .header(RECORDING_GENERATION_HEADER, generation.to_string())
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

    /// The session's recording generation, read from its session row as the
    /// projection reads it (`SessionStore::recording_generation`).
    async fn recording_generation(&self, h: &Harness, session_id: &str) -> Option<i64> {
        let tenant = TenantContext::new(TenantId::new(self.org.clone()).expect("org"));
        SessionStore::for_database(&h.db, &tenant)
            .recording_generation(session_id)
            .await
            .expect("read the recording generation")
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
    assert_eq!(created["recording_generation"], 1);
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
    // FSA10: the registration's one session property, on the session row.
    assert_eq!(imp.recording_generation(h, &session_id).await, Some(1));

    // Upload, retransmit (dropped at or below the ack), finalize.
    let (status, ack) = append(h, &imp.auth, &session_id, 1, "v1", 1, 3).await;
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(3))
    );
    let (status, ack) = append(h, &imp.auth, &session_id, 1, "v1", 2, 3).await;
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(3))
    );
    assert_eq!(
        finalize(h, &imp.auth, &session_id, 1, 3).await,
        StatusCode::OK
    );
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
    let (status, _) = append(h, &imp.auth, &session_id, 1, "v1", 4, 4).await;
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
    assert_eq!(
        grown["recording_generation"], 2,
        "an append supersedes the earlier upload's requests"
    );
    assert_eq!(imp.recording_generation(h, &session_id).await, Some(2));
    let (status, refused) = append(h, &imp.auth, &session_id, 1, "v1", 4, 5).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "the earlier upload: {refused}"
    );
    assert_eq!(finalized(h, &session_id).await, Some(false), "reopened");
    assert_eq!(
        imp.imported(h, &session_id).await.native_len,
        i64::try_from(v2.bytes.len()).unwrap()
    );
    let (status, ack) = append(h, &imp.auth, &session_id, 2, "v1", 1, 5).await;
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(5))
    );
    assert_eq!(
        finalize(h, &imp.auth, &session_id, 2, 5).await,
        StatusCode::OK
    );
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
    append(h, &imp.auth, &session_id, 1, "v1", 1, 4).await;
    assert_eq!(
        finalize(h, &imp.auth, &session_id, 1, 4).await,
        StatusCode::OK
    );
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
    assert_eq!(bumped["recording_generation"], 2, "a new upload");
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
    let (status, ack) = append(h, &imp.auth, &session_id, 2, "v2", 1, 2).await;
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(2))
    );
    assert_eq!(
        finalize(h, &imp.auth, &session_id, 2, 2).await,
        StatusCode::OK
    );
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
    assert_eq!(after["recording_generation"], 2);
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
    append(h, &imp.auth, &session_id, 1, "first", 1, 3).await;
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
    assert_eq!(response["recording_generation"], 2);
    assert!(recorded(h, &session_id).is_empty());
    let (_, ack) = append(h, &imp.auth, &session_id, 2, "second", 1, 2).await;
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
    assert_eq!(response["recording_generation"], 3);
    assert!(recorded(h, &session_id).is_empty());

    // The same growth of a prefix-stable session appends.
    let stored = response["native_len"].as_u64().unwrap();
    append(h, &imp.auth, &session_id, 3, "third", 1, 2).await;
    let more = Native::lines(&[
        r#"{"type":"user","text":"b"}"#,
        r#"{"part":"x"}"#,
        r#"{"part":"y"}"#,
    ]);
    let (_, response) = imp.register(h, more.body_with_prefix("rewrite", 1, stored)).await;
    assert_eq!(response["action"], "append");
    assert_eq!(response["acknowledged_seq"], 2);
    assert_eq!(response["recording_generation"], 4);
    assert_eq!(recorded(h, &session_id), messages("third", 1, 2));

    // Shrunk below the stored length: the prefix is the whole file now, and
    // its hash is not the stored one.
    let stored = response["native_len"].as_u64().unwrap();
    let (_, response) = imp.register(h, original.body_with_prefix("rewrite", 1, stored)).await;
    assert_eq!(response["action"], "reimport");
    assert_eq!(response["recording_generation"], 5);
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
    append(&h, &imp.auth, &session_id, 1, "v1", 1, 3).await;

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
// Recording generations: a re-import supersedes the upload in flight
// =============================================================================

/// The recording's high-water mark, `None` without an index row.
async fn acknowledged(h: &Harness, session_id: &str) -> Option<i64> {
    RecordingsIndexStore::new(h.db.pool())
        .get(session_id)
        .await
        .expect("index row")
        .map(|row| row.acknowledged_seq)
}

/// Register a new imported session, upload `old` frames 1..=2 as
/// generation 1, and return its id and native file.
async fn uploaded_session(h: &Harness, imp: &Importer, native_id: &str) -> (String, Native) {
    let native = Native::lines(&[r#"{"type":"user"}"#]);
    let (status, created) = imp.register(h, native.body(native_id, 1)).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(created["recording_generation"], 1);
    let session_id = str_of(&created, "session_id").to_string();
    let (status, ack) = append(h, &imp.auth, &session_id, 1, "old", 1, 2).await;
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(2))
    );
    (session_id, native)
}

/// After a re-import, the superseded upload's append and finalize name the
/// old generation and are refused with 409 and the current one, leaving the
/// truncated recording and its high-water mark untouched; an upload without
/// the generation is 400. The new generation uploads, finalizes, and stays
/// clean of a late frame of the old one.
async fn stale_generation(h: &Harness, imp: &Importer, log: &mut TestLog) {
    let (session_id, native) = uploaded_session(h, imp, "stale").await;
    let (status, bumped) = imp.register(h, native.body("stale", 2)).await;
    log.record(format!("re-imported: {status} {bumped}"));
    assert_eq!(
        (
            bumped["action"].clone(),
            bumped["recording_generation"].clone()
        ),
        (json!("reimport"), json!(2))
    );
    assert!(recorded(h, &session_id).is_empty());

    let (status, refused) = append(h, &imp.auth, &session_id, 1, "old", 3, 4).await;
    log.record(format!("stale append: {status} {refused}"));
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["recording_generation"], 2);
    assert_eq!(refused["received_recording_generation"], 1);
    assert_eq!(
        finalize(h, &imp.auth, &session_id, 1, 0).await,
        StatusCode::CONFLICT,
        "a stale finalize"
    );
    let (status, missing) = append_request(h, &imp.auth, &session_id, None, "old", 3, 4).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "no generation: {missing}");
    assert!(
        recorded(h, &session_id).is_empty(),
        "no stale frame reached the new recording"
    );
    assert_eq!(acknowledged(h, &session_id).await, Some(0));
    assert_eq!(finalized(h, &session_id).await, Some(false));

    let (status, ack) = append(h, &imp.auth, &session_id, 2, "new", 1, 2).await;
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(2))
    );
    let (status, _) = append(h, &imp.auth, &session_id, 1, "old", 3, 3).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a late frame of the old upload"
    );
    assert_eq!(
        finalize(h, &imp.auth, &session_id, 2, 2).await,
        StatusCode::OK
    );
    assert_eq!(recorded(h, &session_id), messages("new", 1, 2));
    assert_eq!(acknowledged(h, &session_id).await, Some(2));
}

#[tokio::test(flavor = "multi_thread")]
async fn single_user_stale_generation_upload_is_refused_after_a_reimport() {
    let mut log = TestLog::new("single-user-stale-generation");
    let h = spawn_server(DeploymentMode::SingleUser).await;
    stale_generation(&h, &Importer::single_user(), &mut log).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn multi_tenant_stale_generation_upload_is_refused_after_a_reimport() {
    let mut log = TestLog::new("multi-tenant-stale-generation");
    let h = spawn_server(DeploymentMode::MultiTenant).await;
    stale_generation(&h, &Importer::multi_tenant(), &mut log).await;
}

/// How long an interleaving test waits for the server to reach a point the
/// fix guarantees it reaches. Never a synchronization: every step waits for
/// an event the server reports. Only a regression ever runs into it.
const INTERLEAVING_DEADLINE: Duration = Duration::from_secs(60);

async fn within<T>(what: &str, future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(INTERLEAVING_DEADLINE, future)
        .await
        .unwrap_or_else(|_| panic!("the server never reached: {what}"))
}

/// Wait until an acquisition of `session_id`'s events lock had to wait.
async fn lock_waited(waits: &mut tokio::sync::mpsc::UnboundedReceiver<String>, session_id: &str) {
    loop {
        let waiter = waits.recv().await.expect("the lock-wait observer is installed");
        if waiter == session_id {
            return;
        }
    }
}

/// A re-import that arrives while an append of the old generation is inside
/// its critical section waits for it: the append completes in the old
/// recording, the truncation then removes its frames, and the new
/// recording starts empty at generation 2.
///
/// Deterministic: the append is held right after it took the session's
/// events lock (the registry's test hook), and the test releases it only
/// once the re-import has been seen waiting for that lock.
#[tokio::test(flavor = "multi_thread")]
async fn a_reimport_waits_for_the_append_in_flight_and_removes_its_frames() {
    let mut log = TestLog::new("reimport-waits-for-append");
    let h = Arc::new(spawn_server(DeploymentMode::SingleUser).await);
    let imp = Arc::new(Importer::single_user());
    let (session_id, native) = uploaded_session(&h, &imp, "in-flight").await;

    let mut waits = h.writers.observe_lock_waits();
    let pause = h.writers.pause_next_lock_holder(&session_id);
    let append_task = tokio::spawn({
        let (h, imp, session_id) = (Arc::clone(&h), Arc::clone(&imp), session_id.clone());
        async move { append(&h, &imp.auth, &session_id, 1, "old", 3, 4).await }
    });
    within("the append holding the events lock", pause.held()).await;

    let reimport_task = tokio::spawn({
        let (h, imp, body) = (
            Arc::clone(&h),
            Arc::clone(&imp),
            native.body("in-flight", 2),
        );
        async move { imp.register(&h, body).await }
    });
    within(
        "the re-import waiting for the append's lock",
        lock_waited(&mut waits, &session_id),
    )
    .await;
    pause.release();

    let (status, ack) = append_task.await.expect("append task");
    log.record(format!("append in flight: {status} {ack}"));
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(4)),
        "it named the generation in force when it took the lock"
    );
    let (status, reimported) = reimport_task.await.expect("re-import task");
    log.record(format!("re-import: {status} {reimported}"));
    assert_eq!(status, StatusCode::OK, "{reimported}");
    assert_eq!(
        (
            reimported["action"].clone(),
            reimported["acknowledged_seq"].clone(),
            reimported["recording_generation"].clone()
        ),
        (json!("reimport"), json!(0), json!(2))
    );
    assert!(
        recorded(&h, &session_id).is_empty(),
        "the old upload's frames, including the ones in flight, are gone"
    );
    assert_eq!(acknowledged(&h, &session_id).await, Some(0));

    let (status, _) = append(&h, &imp.auth, &session_id, 2, "new", 1, 2).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(recorded(&h, &session_id), messages("new", 1, 2));
}

/// An append of the old generation that arrives while a re-import is
/// truncating the recording waits for it, then finds the new generation and
/// is refused: none of its frames lands in the new recording and the
/// high-water mark stays 0.
///
/// Deterministic: the re-import is held right after it took the session's
/// events lock, before its transaction, and the test releases it only once
/// the append has been seen waiting for that lock.
#[tokio::test(flavor = "multi_thread")]
async fn an_append_racing_a_reimport_cannot_reach_the_new_recording() {
    let mut log = TestLog::new("append-races-reimport");
    let h = Arc::new(spawn_server(DeploymentMode::SingleUser).await);
    let imp = Arc::new(Importer::single_user());
    let (session_id, native) = uploaded_session(&h, &imp, "racing").await;

    let mut waits = h.writers.observe_lock_waits();
    let pause = h.writers.pause_next_lock_holder(&session_id);
    let reimport_task = tokio::spawn({
        let (h, imp, body) = (Arc::clone(&h), Arc::clone(&imp), native.body("racing", 2));
        async move { imp.register(&h, body).await }
    });
    within("the re-import holding the events lock", pause.held()).await;

    let append_task = tokio::spawn({
        let (h, imp, session_id) = (Arc::clone(&h), Arc::clone(&imp), session_id.clone());
        async move { append(&h, &imp.auth, &session_id, 1, "old", 3, 4).await }
    });
    within(
        "the append waiting for the re-import's lock",
        lock_waited(&mut waits, &session_id),
    )
    .await;
    pause.release();

    let (status, reimported) = reimport_task.await.expect("re-import task");
    log.record(format!("re-import: {status} {reimported}"));
    assert_eq!(status, StatusCode::OK, "{reimported}");
    assert_eq!(reimported["recording_generation"], 2);
    let (status, refused) = append_task.await.expect("append task");
    log.record(format!("racing append: {status} {refused}"));
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["recording_generation"], 2);
    assert!(
        recorded(&h, &session_id).is_empty(),
        "no frame of the superseded upload reached the new recording"
    );
    assert_eq!(acknowledged(&h, &session_id).await, Some(0));

    let (status, ack) = append(&h, &imp.auth, &session_id, 2, "new", 1, 2).await;
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(2))
    );
    assert_eq!(recorded(&h, &session_id), messages("new", 1, 2));
}

/// A finalize of the earlier upload that arrives while an append
/// registration (the native file grew) is reopening the recording waits for
/// it, then finds the new generation and is refused: the reopened recording
/// stays open, so the grown file's frames upload instead of meeting a
/// finalized recording whose stored values no later registration would
/// reopen.
///
/// Deterministic: the registration is held right after it took the
/// session's events lock, before its reopen, and the test releases it only
/// once the finalize has been seen waiting for that lock.
#[tokio::test(flavor = "multi_thread")]
async fn a_finalize_racing_an_append_registration_cannot_close_the_reopened_recording() {
    let mut log = TestLog::new("finalize-races-append");
    let h = Arc::new(spawn_server(DeploymentMode::SingleUser).await);
    let imp = Arc::new(Importer::single_user());
    let (session_id, native) = uploaded_session(&h, &imp, "growing").await;
    let grown = Native::lines(&[r#"{"type":"user"}"#, r#"{"type":"assistant"}"#]);
    let stored_len = u64::try_from(native.bytes.len()).expect("length");

    let mut waits = h.writers.observe_lock_waits();
    let pause = h.writers.pause_next_lock_holder(&session_id);
    let register_task = tokio::spawn({
        let (h, imp, body) = (
            Arc::clone(&h),
            Arc::clone(&imp),
            grown.body_with_prefix("growing", 1, stored_len),
        );
        async move { imp.register(&h, body).await }
    });
    within("the registration holding the events lock", pause.held()).await;

    let finalize_task = tokio::spawn({
        let (h, imp, session_id) = (Arc::clone(&h), Arc::clone(&imp), session_id.clone());
        async move { finalize(&h, &imp.auth, &session_id, 1, 2).await }
    });
    within(
        "the finalize waiting for the registration's lock",
        lock_waited(&mut waits, &session_id),
    )
    .await;
    pause.release();

    let (status, registered) = register_task.await.expect("registration task");
    log.record(format!("append registration: {status} {registered}"));
    assert_eq!(status, StatusCode::OK, "{registered}");
    assert_eq!(
        (
            registered["action"].clone(),
            registered["acknowledged_seq"].clone(),
            registered["recording_generation"].clone()
        ),
        (json!("append"), json!(2), json!(2))
    );
    let status = finalize_task.await.expect("finalize task");
    log.record(format!("racing finalize: {status}"));
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "the earlier upload's finalize"
    );
    assert_eq!(finalized(&h, &session_id).await, Some(false), "still open");

    let (status, ack) = append(&h, &imp.auth, &session_id, 2, "old", 1, 3).await;
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(3))
    );
    assert_eq!(
        finalize(&h, &imp.auth, &session_id, 2, 3).await,
        StatusCode::OK
    );
    assert_eq!(recorded(&h, &session_id), messages("old", 1, 3));
}

/// A live session's recording routes are unchanged by imported sessions:
/// no generation is required, and one a client sends anyway is ignored.
#[tokio::test(flavor = "multi_thread")]
async fn live_session_uploads_are_unaffected_by_recording_generations() {
    let mut log = TestLog::new("live-session-unaffected");
    let h = spawn_server(DeploymentMode::SingleUser).await;
    let owner = Auth::ApiKey(OWNER_KEY);
    ah_local_db::test_insert_minimal_session_row(h.db.pool(), "live-upload", &default_org())
        .await
        .expect("live session");

    let (status, ack) = append_request(&h, &owner, "live-upload", None, "live", 1, 2).await;
    log.record(format!("without a generation: {status} {ack}"));
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(2))
    );
    let (status, ack) = append(&h, &owner, "live-upload", 7, "live", 3, 3).await;
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(3)),
        "an arbitrary generation is ignored on a live session"
    );
    let status = owner
        .apply(h.client.post(format!(
            "{}/api/v1/sessions/live-upload/recording/finalize",
            h.base_url
        )))
        .json(&json!({"final_event_seq": 3}))
        .send()
        .await
        .expect("finalize request")
        .status();
    assert_eq!(status, StatusCode::OK, "finalized without a generation");
    let (status, _) = append_request(&h, &owner, "live-upload", None, "live", 4, 4).await;
    assert_eq!(status, StatusCode::CONFLICT, "the one-way finalize");
    assert_eq!(recorded(&h, "live-upload"), messages("live", 1, 3));
}

/// FSA10: the upload rules follow the session property, not how the session
/// was created. A session with no `imported_sessions` row whose row is put
/// under recording generations (as a registration would) needs the header,
/// is refused for another generation, and is accepted for its own; the QUIC
/// ingest refuses it too.
#[tokio::test(flavor = "multi_thread")]
async fn the_recording_generation_property_alone_gates_uploads() {
    use ah_rest_server::quic_recording_ingest::ingest_recording_stream;

    let mut log = TestLog::new("property-gates-uploads");
    let h = spawn_server(DeploymentMode::SingleUser).await;
    let owner = Auth::ApiKey(OWNER_KEY);
    let org = default_org();
    ah_local_db::test_insert_minimal_session_row(h.db.pool(), "property-only", &org)
        .await
        .expect("session row");
    let mut tx = h.db.begin_tenant_tx(&org).await.expect("tx");
    ah_local_db::RecordingGenerations::start(tx.as_mut(), &org, "property-only")
        .await
        .expect("start");
    assert_eq!(
        ah_local_db::RecordingGenerations::advance(tx.as_mut(), &org, "property-only")
            .await
            .expect("advance"),
        Some(2)
    );
    let no_registration =
        ImportedSessions::get(tx.as_mut(), &org, "property-only").await.expect("read");
    tx.commit().await.expect("commit");
    assert!(no_registration.is_none(), "no imported_sessions row");

    let (status, body) = append_request(&h, &owner, "property-only", None, "p", 1, 2).await;
    log.record(format!("without a generation: {status} {body}"));
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = append(&h, &owner, "property-only", 1, "p", 1, 2).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["recording_generation"], 2, "{body}");
    let (status, body) = append(&h, &owner, "property-only", 2, "p", 1, 2).await;
    assert_eq!(
        (status, body["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(2)),
        "{body}"
    );

    let mut reader: &[u8] = &[];
    let refused = ingest_recording_stream(
        Arc::clone(&h.db),
        Arc::clone(&h.writers),
        &h.recordings_dir,
        &TenantContext::default(),
        "property-only",
        &mut reader,
    )
    .await;
    let refused = refused.expect_err("the QUIC ingest refuses it");
    assert!(
        refused.to_string().contains("under recording generations"),
        "the refusal names the property: {refused}"
    );
    assert_eq!(recorded(&h, "property-only"), messages("p", 1, 2));
}

/// The QUIC ingest path carries no recording generation, so it refuses an
/// imported session of its tenant before writing anything: the recording
/// and its high-water mark are those of the HTTP upload
/// (`quic_recording_ingest`'s module docs; Fleet-Session-Archive.md §3,
/// "Recording generation").
async fn quic_ingest_refused(h: &Harness, imp: &Importer, log: &mut TestLog) {
    use ah_rest_server::quic_recording_ingest::ingest_recording_stream;
    use tokio::io::AsyncWriteExt;

    let (session_id, _) = uploaded_session(h, imp, "quic").await;
    let (mut sender, mut receiver) = tokio::io::duplex(64 * 1024);
    let stream = frames("quic", 3, 4);
    let writer = tokio::spawn(async move {
        // The ingest may refuse before reading, closing its end.
        let _ = sender.write_all(&stream).await;
        let _ = sender.shutdown().await;
    });
    let tenant = TenantContext::new(TenantId::new(imp.org.clone()).expect("tenant id"));
    let result = ingest_recording_stream(
        Arc::clone(&h.db),
        Arc::clone(&h.writers),
        &h.recordings_dir,
        &tenant,
        &session_id,
        &mut receiver,
    )
    .await;
    drop(receiver);
    writer.await.expect("stream writer");
    log.record(format!("QUIC ingest of an imported session: {result:?}"));
    let error = result.expect_err("an imported session is refused on the QUIC path");
    assert!(
        error.to_string().contains("under recording generations"),
        "the refusal names why: {error}"
    );
    assert_eq!(recorded(h, &session_id), messages("old", 1, 2));
    assert_eq!(acknowledged(h, &session_id).await, Some(2));
}

#[tokio::test(flavor = "multi_thread")]
async fn single_user_quic_ingest_refuses_an_imported_session() {
    let mut log = TestLog::new("single-user-quic-refuses-imported");
    let h = spawn_server(DeploymentMode::SingleUser).await;
    quic_ingest_refused(&h, &Importer::single_user(), &mut log).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn multi_tenant_quic_ingest_refuses_an_imported_session() {
    let mut log = TestLog::new("multi-tenant-quic-refuses-imported");
    let h = spawn_server(DeploymentMode::MultiTenant).await;
    quic_ingest_refused(&h, &Importer::multi_tenant(), &mut log).await;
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

    let (status, ack) = append(&h, &exec_a, &a_id, 1, "a", 1, 2).await;
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(2))
    );
    assert_eq!(finalize(&h, &exec_a, &a_id, 1, 2).await, StatusCode::OK);

    // Another executor's import, and a live session.
    let (status, _) = append(&h, &exec_a, &b_id, 1, "a", 1, 1).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "another executor's import");
    assert_eq!(
        finalize(&h, &exec_a, &b_id, 1, 0).await,
        StatusCode::FORBIDDEN
    );
    ah_local_db::test_insert_minimal_session_row(h.db.pool(), "live-session", &org)
        .await
        .expect("live session");
    let (status, _) = append(&h, &exec_a, "live-session", 1, "a", 1, 1).await;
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
    let (status, ack) = append(&h, &token_a, &a_id, 1, "a", 1, 3).await;
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(3))
    );
    assert_eq!(finalize(&h, &token_a, &a_id, 1, 3).await, StatusCode::OK);

    // Another executor of org A cannot upload to exec-a's import.
    let (status, _) = append(
        &h,
        &import_token("exec-b", ORG_A, Some("alice")),
        &a_id,
        1,
        "b",
        4,
        4,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "another executor's import");

    // Org B: its token is refused, its user does not find the session.
    let (status, _) = append(&h, &token_b, &a_id, 1, "b", 4, 4).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "another tenant's token finds no such session"
    );
    let (status, _) = append(&h, &jwt(ORG_B), &a_id, 1, "b", 4, 4).await;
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
    let (status, _) = append(&h, &upload_token, &a_id, 1, "a", 4, 4).await;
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

/// A parent Agent Harbor recorded is never imported, so the registration
/// names it by its session id (`parent_session_id`, Fleet-Session-Archive.md
/// §3, "Sub-agents and forks"):
///
/// * a session of the caller's tenant becomes the parent, also in place of an
///   imported parent of the same native id;
/// * another tenant's session or an id no session has registers the session
///   unlinked, never refused;
/// * a later registration that names a parent links a session registered
///   without one;
/// * `parent_session_id` without `parent_native_session_id` is `400`.
#[tokio::test(flavor = "multi_thread")]
async fn a_recorded_parent_is_linked_by_its_session_id_within_the_tenant() {
    let mut log = TestLog::new("recorded-parent");
    let h = spawn_server(DeploymentMode::MultiTenant).await;
    let token = import_token("exec-recorded", ORG_A, Some("alice"));
    for (id, org) in [("recorded-a", ORG_A), ("recorded-b", ORG_B)] {
        ah_local_db::test_insert_minimal_session_row(h.db.pool(), id, org)
            .await
            .expect("recorded session");
    }
    let native = Native::lines(&[r#"{"type":"user"}"#]);
    let child_of = |id: &str, parent_native: &str, parent: Option<&str>| {
        let mut body = native.body(id, 1);
        body["parent_native_session_id"] = json!(parent_native);
        body["parent_relation"] = json!("sub_agent");
        if let Some(parent) = parent {
            body["parent_session_id"] = json!(parent);
        }
        body
    };
    let parents = |session_id: String| {
        let h = &h;
        async move {
            ah_local_db::SpawnParentage::decode(
                session_row(h, ORG_A, &session_id).await.parent_session_ids.as_deref(),
            )
            .ids()
            .to_vec()
        }
    };
    let registered = |status: StatusCode, body: &Value| {
        assert_eq!(status, StatusCode::OK, "{body}");
        str_of(body, "session_id").to_string()
    };

    let (status, linked) = register(
        &h,
        &token,
        &child_of("agent-r1", "recorded-native", Some("recorded-a")),
    )
    .await;
    log.record(format!("linked: {status} {linked}"));
    let linked = registered(status, &linked);
    assert_eq!(parents(linked).await, ["recorded-a"]);

    for (native_id, parent) in [("agent-r2", "recorded-b"), ("agent-r3", "absent")] {
        let (status, body) = register(
            &h,
            &token,
            &child_of(native_id, "recorded-native", Some(parent)),
        )
        .await;
        log.record(format!("{parent}: {status} {body}"));
        let unlinked = registered(status, &body);
        assert!(
            parents(unlinked).await.is_empty(),
            "{parent} is not a session of the caller's tenant"
        );
    }

    // A session registered unlinked is linked by a registration that names
    // the parent (an `unchanged` one too).
    let (status, body) = register(&h, &token, &child_of("agent-r4", "recorded-native", None)).await;
    let later = registered(status, &body);
    assert!(parents(later.clone()).await.is_empty());
    let mut again = child_of("agent-r4", "recorded-native", Some("recorded-a"));
    again["native_prefix"] =
        native.body_with_prefix("agent-r4", 1, native.bytes.len() as u64)["native_prefix"].clone();
    let (status, body) = register(&h, &token, &again).await;
    log.record(format!("re-registered: {status} {body}"));
    assert_eq!(body["action"], "unchanged", "{body}");
    assert_eq!(registered(status, &body), later);
    assert_eq!(parents(later).await, ["recorded-a"]);

    // The named parent wins over an imported one of the same native id.
    let (status, body) = register(&h, &token, &native.body("imported-native", 1)).await;
    registered(status, &body);
    let (status, body) = register(
        &h,
        &token,
        &child_of("agent-r5", "imported-native", Some("recorded-a")),
    )
    .await;
    let named = registered(status, &body);
    assert_eq!(parents(named).await, ["recorded-a"]);

    let mut orphan = native.body("agent-r6", 1);
    orphan["parent_session_id"] = json!("recorded-a");
    let (status, body) = register(&h, &token, &orphan).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

/// The bytes of a session's `events.ahr`, empty when it does not exist.
fn recording_bytes(h: &Harness, session_id: &str) -> Vec<u8> {
    std::fs::read(events_ahr_path(&h.recordings_dir, session_id)).unwrap_or_default()
}

/// Create a live session through `POST /api/v1/sessions`, naming `parent` as
/// its fan-out parent (`parentSessionId`), as every live creation route
/// registers one.
async fn live_child_of(h: &Harness, auth: &Auth, parent: &str) -> String {
    let response = auth
        .apply(h.client.post(format!("{}/api/v1/sessions", h.base_url)))
        .json(&json!({"prompt": "a live sub-session", "parentSessionId": parent}))
        .send()
        .await
        .expect("create session request");
    let status = response.status();
    let body = response.json::<Value>().await.unwrap_or(Value::Null);
    assert!(status.is_success(), "create session: {status} {body}");
    str_of(&body, "session_id").to_string()
}

/// No sub-agent's events are projected into an imported session's recording
/// (Fleet-Session-Archive.md §3, "Sub-agents and forks"): the recording is
/// the conversion of its native file alone, numbered and stored by its
/// uploads under the recording generation, and a server-written `SubAgent`
/// frame would take a sequence number the next upload needs and move the
/// high-water mark past frames that were never uploaded.
///
/// * An imported sub-agent linked to its imported parent uploads its own
///   recording, and the parent's `events.ahr` stays byte-identical, with the
///   same high-water mark.
/// * A live session naming the imported session as its parent
///   (`parentSessionId`, which registers the fan-out) uploads events, and
///   the imported parent's recording is again byte-identical.
/// * A live session naming a live parent still projects into it: the
///   parent's recording gains the wrapped `SubAgent` event.
#[tokio::test(flavor = "multi_thread")]
async fn sub_agent_events_are_never_projected_into_an_imported_recording() {
    let mut log = TestLog::new("no-projection-into-imported");
    let h = spawn_server(DeploymentMode::SingleUser).await;
    let imp = Importer::single_user();
    let owner = Auth::ApiKey(OWNER_KEY);

    // The imported parent: uploaded and finalized.
    let (parent, _) = uploaded_session(&h, &imp, "parent").await;
    let (status, ack) = append(&h, &imp.auth, &parent, 1, "parent", 3, 3).await;
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(3))
    );
    assert_eq!(finalize(&h, &imp.auth, &parent, 1, 3).await, StatusCode::OK);
    let parent_bytes = recording_bytes(&h, &parent);
    assert!(!parent_bytes.is_empty(), "the parent's recording exists");

    // An imported sub-agent, linked to it, uploads its own recording.
    let native = Native::lines(&[r#"{"type":"user"}"#]);
    let mut body = native.body("agent-a1", 1);
    body["parent_native_session_id"] = json!("parent");
    body["parent_relation"] = json!("sub_agent");
    let (status, child) = imp.register(&h, body).await;
    log.record(format!("imported child: {status} {child}"));
    assert_eq!(status, StatusCode::OK, "{child}");
    let child = str_of(&child, "session_id").to_string();
    assert_eq!(
        ah_local_db::SpawnParentage::decode(
            session_row(&h, &imp.org, &child).await.parent_session_ids.as_deref()
        )
        .ids(),
        std::slice::from_ref(&parent),
        "the sub-agent is linked to its parent"
    );
    let (status, ack) = append(&h, &imp.auth, &child, 1, "child", 1, 4).await;
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(4))
    );
    assert_eq!(finalize(&h, &imp.auth, &child, 1, 4).await, StatusCode::OK);
    assert_eq!(recorded(&h, &child), messages("child", 1, 4));
    assert!(
        recording_bytes(&h, &parent) == parent_bytes,
        "an imported sub-agent's upload changed its imported parent's recording"
    );
    assert_eq!(acknowledged(&h, &parent).await, Some(3));

    // A live session naming the imported session as its fan-out parent.
    let live_child = live_child_of(&h, &owner, &parent).await;
    let (status, ack) = append_request(&h, &owner, &live_child, None, "live", 1, 2).await;
    log.record(format!("live child of the imported parent: {status} {ack}"));
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(2))
    );
    assert!(
        recording_bytes(&h, &parent) == parent_bytes,
        "a live sub-session's events were projected into an imported recording: {:?}",
        recorded(&h, &parent)
    );
    assert_eq!(acknowledged(&h, &parent).await, Some(3));
    let mut expected = messages("old", 1, 2);
    expected.extend(messages("parent", 3, 3));
    assert_eq!(recorded(&h, &parent), expected);

    // A live parent still receives its live sub-session's events.
    ah_local_db::test_insert_minimal_session_row(h.db.pool(), "live-parent", &default_org())
        .await
        .expect("live parent");
    let live_parent_child = live_child_of(&h, &owner, "live-parent").await;
    let (status, _) = append_request(&h, &owner, &live_parent_child, None, "projected", 1, 1).await;
    assert_eq!(status, StatusCode::OK);
    let path = events_ahr_path(&h.recordings_dir, "live-parent");
    let projected = reconstruct_session_events(&path).expect("the live parent's recording");
    log.record(format!("live parent: {projected:?}"));
    assert!(
        projected.iter().any(|event| matches!(
            event,
            SessionEvent::SubAgent(sub_agent)
                if sub_agent.sub_agent_id == live_parent_child.as_bytes()
                    && sub_agent.parent_session_id == b"live-parent"
        )),
        "a live parent receives its sub-session's events: {projected:?}"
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
/// the native-file values compare and set, the recording generation
/// advances, the index row truncates and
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
    // A re-import raises the recording generation, in its tenant only.
    assert_eq!(
        ah_local_db::RecordingGenerations::advance(tx.as_mut(), &org_a, &parent)
            .await
            .expect("advance"),
        Some(2)
    );
    assert_eq!(
        ah_local_db::RecordingGenerations::advance(tx.as_mut(), &org_b, &parent)
            .await
            .expect("advance in another tenant"),
        None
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
        origin_front_end: Default::default(),
        governing_data_sources: Vec::new(),
    }
}

// =============================================================================
// The server keeps serving while uploads wait (hub freeze, 2026-11-20)
// =============================================================================
//
// On the fleet hub an upload to a session whose cached writer had been evicted
// reopened its 480 MB recording (reading and decoding every block) on an async
// worker while holding the writer registry's one mutex, and every other upload
// then blocked a further worker on that mutex; finalizes waited inline for the
// server's one index-rebuild turn and their uploaders retried every 30 s. With
// all four async workers blocked the hub answered nothing, registration and
// authentication included, for 85-98 s every few minutes. These tests run the
// server on a runtime of its own with two async workers, so a server that
// blocks its workers cannot also stop the test's own timers: a regression is a
// failed deadline, never a hung test.

/// A fixed chat-history master key, so the server can open its session index
/// (the tests above run without one, so they never index).
#[derive(Debug)]
struct FixedHistoryKey;

impl ah_local_db::ChatHistoryKeySource for FixedHistoryKey {
    fn load_master_key(
        &self,
    ) -> ah_local_db::chat_history::ChatHistoryResult<ah_local_db::SymmetricKey> {
        Ok(ah_local_db::SymmetricKey::from_bytes([0x5a; 32]))
    }
}

/// A server on its own runtime with `workers` async workers.
struct OwnRuntimeServer {
    base_url: String,
    state: ah_rest_server::state::AppState,
    client: Client,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
    _tmp: TempDir,
}

impl Drop for OwnRuntimeServer {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Start a single-user server with `workers` async workers on a runtime of its
/// own; with `index` it indexes uploads (`index_recordings_on_upload`) under
/// [`FixedHistoryKey`].
async fn spawn_own_runtime_server(workers: usize, index: bool) -> OwnRuntimeServer {
    let tmp = TempDir::new().expect("tempdir");
    let recordings_dir = tmp.path().join("recordings");
    std::fs::create_dir_all(&recordings_dir).expect("recordings dir");
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    std_listener.set_nonblocking(true).expect("nonblocking");
    let addr = std_listener.local_addr().expect("addr");
    let config = ServerConfig {
        bind_addr: addr,
        recordings_dir: Some(recordings_dir),
        deployment_mode: DeploymentMode::SingleUser,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        api_key: Some(OWNER_KEY.to_string()),
        index_recordings_on_upload: index,
        ..Default::default()
    };
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let thread = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(workers)
            .enable_all()
            .build()
            .expect("server runtime");
        runtime.block_on(async move {
            let deps = DefaultServerDependencies::new_read_only(config.clone())
                .await
                .expect("server deps");
            let (mut state, mut abort_handles) = deps.into_state_with_abort_handles();
            state.chat_history_keys = Arc::new(FixedHistoryKey);
            let server = Server::with_state(config, state.clone()).await.expect("server");
            let listener = TcpListener::from_std(std_listener).expect("listener");
            let server = server.bind_with_listener(listener).await.expect("bind");
            let _ = ready_tx.send(state);
            tokio::select! {
                _ = server.serve() => {}
                _ = stop_rx => {}
            }
            for abort in abort_handles.drain(..) {
                abort.abort();
            }
        });
        runtime.shutdown_background();
    });
    let state = ready_rx.await.expect("the server started");
    let base_url = format!("http://{addr}");
    let client = Client::builder().timeout(INTERLEAVING_DEADLINE).build().expect("client");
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
    OwnRuntimeServer {
        base_url,
        state,
        client,
        stop: Some(stop_tx),
        thread: Some(thread),
        _tmp: tmp,
    }
}

impl OwnRuntimeServer {
    fn writers(&self) -> Arc<AhrEventWriterRegistry> {
        self.state.ahr_event_writers.clone().expect("the server records AHR events")
    }

    /// `GET /api/v1/healthz` answers within `limit`.
    async fn answers_within(&self, limit: Duration) -> bool {
        tokio::time::timeout(
            limit,
            self.client.get(format!("{}/api/v1/healthz", self.base_url)).send(),
        )
        .await
        .is_ok_and(|response| response.is_ok_and(|r| r.status().is_success()))
    }

    async fn append(
        &self,
        session_id: &str,
        generation: Option<u64>,
        from: u32,
        to: u32,
    ) -> (StatusCode, Value) {
        let mut request = Auth::ApiKey(OWNER_KEY)
            .apply(self.client.post(format!(
                "{}/api/v1/sessions/{session_id}/recording/append",
                self.base_url
            )))
            .header("Content-Type", AHR_FRAMES_CONTENT_TYPE);
        if let Some(generation) = generation {
            request = request.header(RECORDING_GENERATION_HEADER, generation.to_string());
        }
        let response = request
            .header("X-AH-Last-Event-Seq", to.to_string())
            .header("X-AH-Frame-Count", (to - from + 1).to_string())
            .body(frames("freeze", from, to))
            .send()
            .await
            .expect("append request");
        let status = response.status();
        (
            status,
            response.json::<Value>().await.unwrap_or(Value::Null),
        )
    }

    async fn finalize(&self, session_id: &str, generation: Option<u64>, seq: u64) -> StatusCode {
        let mut request = Auth::ApiKey(OWNER_KEY).apply(self.client.post(format!(
            "{}/api/v1/sessions/{session_id}/recording/finalize",
            self.base_url
        )));
        if let Some(generation) = generation {
            request = request.header(RECORDING_GENERATION_HEADER, generation.to_string());
        }
        request
            .json(&json!({"final_event_seq": seq}))
            .send()
            .await
            .expect("finalize request")
            .status()
    }
}

/// Uploads that wait for their session's events lock wait off the async
/// workers: while another holder keeps the locks of three live sessions, an
/// append to each is in flight on a server with two async workers, and the
/// server still answers. Before the fix each append blocked an async worker
/// in `flock`, so two of them stopped the server; the 10 s deadline only
/// detects that, it is not a latency bound. Once the locks are released the
/// appends land.
#[tokio::test(flavor = "multi_thread")]
async fn appends_waiting_for_their_session_lock_leave_the_server_answering() {
    let server = Arc::new(spawn_own_runtime_server(2, false).await);
    let sessions = ["live-lock-held-1", "live-lock-held-2", "live-lock-held-3"];
    for session_id in sessions {
        ah_local_db::test_insert_minimal_session_row(
            server.state.db.pool(),
            session_id,
            &default_org(),
        )
        .await
        .expect("live session");
        let (status, ack) = server.append(session_id, None, 1, 1).await;
        assert_eq!(
            (status, ack["acknowledged_seq"].clone()),
            (StatusCode::OK, json!(1))
        );
    }

    let mut waits = server.writers().observe_lock_waits();
    let mut held = Vec::new();
    for session_id in sessions {
        held.push(server.writers().lock_session(session_id).await.expect("hold the events lock"));
    }
    let appends: Vec<_> = sessions
        .iter()
        .map(|session_id| {
            let (server, session_id) = (Arc::clone(&server), session_id.to_string());
            tokio::spawn(async move { server.append(&session_id, None, 2, 2).await })
        })
        .collect();
    // As many appends waiting as the server has async workers: before the
    // fix that is every worker blocked, and the third append is never even
    // read off its connection.
    let mut waiting = std::collections::HashSet::new();
    within("two appends waiting for their held locks", async {
        while waiting.len() < 2 {
            waiting.insert(waits.recv().await.expect("the lock-wait observer is installed"));
        }
    })
    .await;
    let answered = server.answers_within(Duration::from_secs(10)).await;
    drop(held);
    for append in appends {
        let (status, body) = within("an append after the locks were released", append)
            .await
            .expect("append task");
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    assert!(
        answered,
        "the server stopped answering while uploads waited for their sessions' events locks"
    );
}

/// A finalize answers without waiting for its session's index rebuild, and a
/// session gets one rebuild scheduled however often it is finalized meanwhile.
///
/// The test holds the server's one rebuild turn (as the background catch-up
/// holds it for minutes on the fleet hub) and finalizes an imported recording
/// three times, as its uploader did every 30 s: the retries of a finalized
/// recording schedule nothing. The native file then grows, the recording
/// reopens under generation 2 and is finalized again, a real finalize while
/// the first rebuild is still pending: it schedules none either. Every
/// finalize answers; once the turn is released the one rebuild runs. Before
/// the fix the first finalize waited for the turn and never answered.
#[tokio::test(flavor = "multi_thread")]
async fn a_finalize_answers_while_the_rebuild_turn_is_held_and_schedules_one_rebuild() {
    let server = spawn_own_runtime_server(2, true).await;
    let imp = Importer::single_user();
    let register = |body: Value| {
        let request = imp
            .auth
            .apply(server.client.post(format!("{}/api/v1/sessions/import", server.base_url)))
            .json(&imp.body(body));
        async move {
            let response = request.send().await.expect("register");
            let status = response.status();
            let body: Value = response.json().await.unwrap_or(Value::Null);
            assert_eq!(status, StatusCode::OK, "{body}");
            body
        }
    };
    let v1 = Native::lines(&[r#"{"type":"user"}"#]);
    let created = register(v1.body("finalize-turn", 1)).await;
    let session_id = str_of(&created, "session_id").to_string();
    let (status, ack) = server.append(&session_id, Some(1), 1, 2).await;
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(2)),
        "{ack}"
    );

    let index = Arc::clone(&server.state.session_index);
    let turn = index.rebuild_turn().await.expect("rebuild turn");
    let finalize = |generation: u64, seq: u64, what: &'static str| {
        let finalized = server.finalize(&session_id, Some(generation), seq);
        async move {
            let status = tokio::time::timeout(Duration::from_secs(20), finalized)
                .await
                .unwrap_or_else(|_| panic!("{what} waited for the index rebuild turn"));
            assert_eq!(status, StatusCode::OK, "{what}");
        }
    };
    finalize(1, 2, "the finalize").await;
    finalize(1, 2, "a retried finalize").await;
    finalize(1, 2, "another retried finalize").await;
    assert_eq!(
        index.rebuilds_scheduled(&session_id),
        1,
        "retried finalizes of a finalized recording schedule no rebuild"
    );

    let v2 = Native::lines(&[r#"{"type":"user"}"#, r#"{"type":"assistant"}"#]);
    let grown = register(v2.body_with_prefix("finalize-turn", 1, v1.bytes.len() as u64)).await;
    assert_eq!(
        (
            grown["action"].clone(),
            grown["recording_generation"].clone()
        ),
        (json!("append"), json!(2)),
        "{grown}"
    );
    let (status, ack) = server.append(&session_id, Some(2), 3, 3).await;
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(3)),
        "{ack}"
    );
    finalize(2, 3, "the finalize of the reopened recording").await;
    assert_eq!(
        index.rebuilds_scheduled(&session_id),
        1,
        "a finalize while the session's rebuild is pending schedules none"
    );

    drop(turn);
    within("the scheduled rebuild", async {
        while index.rebuilds_done(&session_id) < 1 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert_eq!(index.rebuilds_scheduled(&session_id), 1);
}

/// A rebuild waiting for the server's rebuild turn holds no events lock: the
/// session's uploads go on meanwhile. Before the fix it took the session's
/// lock first and kept it while it waited, so a rebuild queued behind a long
/// catch-up held up its session's appends for as long.
#[tokio::test(flavor = "multi_thread")]
async fn a_rebuild_waiting_for_its_turn_holds_no_events_lock() {
    let server = spawn_own_runtime_server(2, true).await;
    let session_id = "live-rebuild-wait";
    ah_local_db::test_insert_minimal_session_row(
        server.state.db.pool(),
        session_id,
        &default_org(),
    )
    .await
    .expect("live session");
    let (status, _) = server.append(session_id, None, 1, 2).await;
    assert_eq!(status, StatusCode::OK);

    let index = Arc::clone(&server.state.session_index);
    let mut turn_waits = index.observe_turn_waits();
    let turn = index.rebuild_turn().await.expect("rebuild turn");
    let rebuild = tokio::spawn({
        let state = server.state.clone();
        async move {
            let store =
                ah_rest_server::session_index::index_store(&state).await.expect("index store");
            ah_rest_server::session_index::index_session_full(
                &state,
                &store,
                &default_org(),
                session_id,
                true,
                ah_rest_server::session_index::RebuildCause::SearchCatchUp,
            )
            .await
        }
    });
    within("the rebuild waiting for its turn", async {
        while turn_waits.recv().await.expect("turn-wait observer") != session_id {}
    })
    .await;
    let lock = tokio::time::timeout(
        Duration::from_secs(10),
        server.writers().lock_session(session_id),
    )
    .await
    .expect("a rebuild waiting for its turn held its session's events lock")
    .expect("events lock");
    drop(lock);
    drop(turn);
    within("the rebuild", rebuild).await.expect("join").expect("rebuild");
}

/// Whether the server at `addr` answers `GET /api/v1/healthz` within five
/// seconds. Plain blocking sockets on the calling thread: it must work while
/// the server's async workers are stuck, which a timer or client driven by
/// the same runtime could not report.
fn answers_healthz(addr: &str) -> bool {
    use std::io::{Read, Write};
    let Ok(mut stream) = std::net::TcpStream::connect(addr) else {
        return false;
    };
    let limit = Some(Duration::from_secs(5));
    let _ = stream.set_read_timeout(limit);
    let _ = stream.set_write_timeout(limit);
    let request =
        format!("GET /api/v1/healthz HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut head = [0u8; 12];
    stream.read_exact(&mut head).is_ok() && head.starts_with(b"HTTP/1.1 200")
}

/// The first appends to four new recordings, each opening its writer (which
/// recovers the recording's block tail, minutes of CPU for a large one), do
/// not stall the server: all four opens run at once, and the server keeps
/// answering while they do.
///
/// On the fleet hub every append ran its open on an async worker, and the
/// registry's one mutex made the other workers wait behind it. All four
/// workers sat in `append_recording`, the listen queue filled, and the hub
/// refused connections every 4-6 minutes (2026-11-24). The server here has
/// two workers; each open is held just before it opens its file (the
/// registry's test hook), standing in for the slow read. The test body runs
/// on the test thread, not on a worker, so it can observe a stalled server:
/// the probe uses plain sockets, and every wait is on a blocking thread.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn four_first_appends_do_not_stall_the_servers_workers() {
    let mut log = TestLog::new("four-first-appends");
    let h = Arc::new(spawn_server(DeploymentMode::SingleUser).await);
    let imp = Arc::new(Importer::single_user());
    let mut sessions = Vec::new();
    for n in 0..4 {
        let native = Native::lines(&[r#"{"type":"user"}"#]);
        let (status, created) = imp.register(&h, native.body(&format!("first-{n}"), 1)).await;
        assert_eq!(status, StatusCode::OK, "{created}");
        sessions.push(str_of(&created, "session_id").to_string());
    }
    let pauses: Vec<_> = sessions.iter().map(|id| h.writers.pause_next_writer_open(id)).collect();
    let appends: Vec<_> = sessions
        .iter()
        .map(|id| {
            tokio::spawn({
                let (h, imp, id) = (Arc::clone(&h), Arc::clone(&imp), id.clone());
                async move { append(&h, &imp.auth, &id, 1, "first", 1, 2).await }
            })
        })
        .collect();

    let opens_started = tokio::task::spawn_blocking({
        let pauses = pauses.clone();
        move || pauses.iter().all(|pause| pause.wait_held(Duration::from_secs(30)))
    })
    .await
    .expect("waiting for the opens");
    let addr = h.base_url.trim_start_matches("http://").to_string();
    let answered = tokio::task::spawn_blocking(move || answers_healthz(&addr))
        .await
        .expect("probing the server");
    log.record(format!(
        "all four opens started: {opens_started}; /healthz answered: {answered}"
    ));
    // Released before the assertions, so a regression fails the test rather
    // than hanging it on the held opens.
    for pause in &pauses {
        pause.release();
    }
    assert!(
        opens_started,
        "an open waited for another session's: the server's workers or registry were held; log: {}",
        log.path.display()
    );
    assert!(
        answered,
        "the server stopped answering while writers opened; log: {}",
        log.path.display()
    );
    for (session_id, task) in sessions.iter().zip(appends) {
        let (status, ack) = task.await.expect("append task");
        assert_eq!(
            (status, ack["acknowledged_seq"].clone()),
            (StatusCode::OK, json!(2)),
            "append to {session_id}"
        );
        assert_eq!(recorded(&h, session_id), messages("first", 1, 2));
    }
}

// --- 0.6.18 HF-finalize-current: a finalize rebuilds an entry only when it is behind.

/// The entry of `session_id` in the default tenant: its recording sequence
/// and its metadata.
async fn index_entry(
    server: &OwnRuntimeServer,
    session_id: &str,
) -> (Option<i64>, Option<ah_local_db::SessionIndexMetadata>) {
    let org = default_org();
    let store = ah_rest_server::session_index::index_store_when_ready(
        &server.state,
        Duration::from_secs(30),
    )
    .await
    .expect("index store");
    let mut tx = server.state.db.begin_tenant_tx(&org).await.expect("tenant tx");
    let seq = store
        .session_index_source_seq(tx.as_mut(), &org, session_id)
        .await
        .expect("source seq");
    let entry = store.session_index_entry(tx.as_mut(), &org, session_id).await.expect("entry");
    tx.commit().await.expect("commit");
    (
        seq,
        entry.as_ref().map(ah_local_db::SessionIndexMetadata::read_back),
    )
}

/// Wait until `session_id` has at least `scheduled` rebuilds scheduled, all
/// of them done, and no frames queued for its entry.
async fn rebuilds_settled(server: &OwnRuntimeServer, session_id: &str, scheduled: usize) {
    let index = Arc::clone(&server.state.session_index);
    within("the session's scheduled rebuilds", async {
        loop {
            let now = index.rebuilds_scheduled(session_id);
            if now >= scheduled
                && index.rebuilds_done(session_id) >= now
                && !index.append_queued(session_id)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
}

/// Register an import with the single-user importer and return the answer.
async fn register_import(server: &OwnRuntimeServer, imp: &Importer, body: Value) -> Value {
    let response = imp
        .auth
        .apply(server.client.post(format!("{}/api/v1/sessions/import", server.base_url)))
        .json(&imp.body(body))
        .send()
        .await
        .expect("register");
    let status = response.status();
    let body: Value = response.json().await.unwrap_or(Value::Null);
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

/// An ordinary live session whose appends already reached its entry: its
/// finalize refreshes the entry's metadata and runs no whole rebuild, and
/// the entry stays current. Before the fix every finalize rebuilt the entry
/// whole under the rebuild turn (10-12 min for a capped one).
///
/// Revert check: the finalize always rebuilds (`&& false` before the guard),
/// and one more whole rebuild runs.
#[tokio::test(flavor = "multi_thread")]
async fn a_live_session_finalize_of_a_current_entry_runs_no_whole_rebuild() {
    let server = spawn_own_runtime_server(2, true).await;
    let index = Arc::clone(&server.state.session_index);
    let session_id = "live-finalize-current";
    ah_local_db::test_insert_minimal_session_row(
        server.state.db.pool(),
        session_id,
        &default_org(),
    )
    .await
    .expect("live session");
    let (status, ack) = server.append(session_id, None, 1, 3).await;
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(3)),
        "{ack}"
    );
    within("the live entry", async {
        while index_entry(&server, session_id).await.0 != Some(3) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    let rebuilt = index.whole_rebuilds(session_id);
    let scheduled = index.rebuilds_scheduled(session_id);
    assert_eq!(server.finalize(session_id, None, 3).await, StatusCode::OK);
    rebuilds_settled(&server, session_id, scheduled + 1).await;
    assert_eq!(
        index.whole_rebuilds(session_id),
        rebuilt,
        "a live session's finalize of a current entry runs no whole rebuild"
    );
    assert_eq!(index.rebuilds_skipped_current(session_id), 1);
    assert_eq!(index_entry(&server, session_id).await.0, Some(3));
}

/// A re-import (a native file that no longer matches its prefix) removes the
/// entry and moves the recording to a new generation: its upload and
/// finalize still rebuild the entry whole, and it reaches the new recording.
#[tokio::test(flavor = "multi_thread")]
async fn a_reimport_finalize_still_rebuilds_the_entry() {
    let server = spawn_own_runtime_server(2, true).await;
    let imp = Importer::single_user();
    let index = Arc::clone(&server.state.session_index);
    let v1 = Native::lines(&[r#"{"type":"user"}"#]);
    let created = register_import(&server, &imp, v1.body("finalize-reimport", 1)).await;
    let session_id = str_of(&created, "session_id").to_string();
    let (status, _) = server.append(&session_id, Some(1), 1, 2).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        server.finalize(&session_id, Some(1), 2).await,
        StatusCode::OK
    );
    rebuilds_settled(&server, &session_id, 1).await;
    let rebuilt = index.whole_rebuilds(&session_id);

    let other = Native::lines(&[
        r#"{"type":"system"}"#,
        r#"{"type":"user"}"#,
        r#"{"type":"assistant"}"#,
    ]);
    let mut body = other.body("finalize-reimport", 1);
    body["native_prefix"] =
        json!({"len": v1.bytes.len(), "sha256": sha256_hex(b"not the stored prefix")});
    let again = register_import(&server, &imp, body).await;
    assert_eq!(
        (
            again["action"].clone(),
            again["recording_generation"].clone()
        ),
        (json!("reimport"), json!(2)),
        "{again}"
    );
    let (status, ack) = server.append(&session_id, Some(2), 1, 3).await;
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(3)),
        "{ack}"
    );
    let scheduled = index.rebuilds_scheduled(&session_id);
    assert_eq!(
        server.finalize(&session_id, Some(2), 3).await,
        StatusCode::OK
    );
    rebuilds_settled(&server, &session_id, scheduled).await;
    assert!(
        index.whole_rebuilds(&session_id) > rebuilt,
        "a re-import's upload and finalize rebuild the entry"
    );
    assert_eq!(
        index_entry(&server, &session_id).await.0,
        Some(3),
        "the entry reaches the new recording"
    );
}
/// The production case (hff12, 2026-12-04): an importer re-registers a
/// growing store session (action `append`), uploads the new frames and
/// finalizes again. The frames already reached the entry through the live
/// appends, so the finalize refreshes the entry's metadata (the new
/// registration's agent version and model) and runs no whole rebuild. (The
/// update time is not asserted: this harness's events are stamped
/// nanoseconds after the epoch, below the entry's millisecond precision.)
/// Before the fix each such finalize rebuilt the entry whole under
/// the rebuild turn (10-12 min for a capped entry).
///
/// Revert check: the finalize always rebuilds (`if false {` for the guard),
/// and one more whole rebuild runs.
#[tokio::test(flavor = "multi_thread")]
async fn an_append_reregistration_finalize_refreshes_a_current_entry_without_a_rebuild() {
    let server = spawn_own_runtime_server(2, true).await;
    let imp = Importer::single_user();
    let index = Arc::clone(&server.state.session_index);
    let v1 = Native::lines(&[r#"{"type":"user"}"#]);
    let created = register_import(&server, &imp, v1.body("finalize-current", 1)).await;
    let session_id = str_of(&created, "session_id").to_string();
    let (status, ack) = server.append(&session_id, Some(1), 1, 2).await;
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(2)),
        "{ack}"
    );
    assert_eq!(
        server.finalize(&session_id, Some(1), 2).await,
        StatusCode::OK
    );
    rebuilds_settled(&server, &session_id, 1).await;
    let rebuilt = index.whole_rebuilds(&session_id);
    assert!(rebuilt >= 1, "the first finalize built the entry");
    let (seq, before) = index_entry(&server, &session_id).await;
    assert_eq!(seq, Some(2), "the entry reaches the first upload");
    let before = before.expect("an entry");
    assert_eq!(before.agent_version.as_deref(), Some("2.1.0"));

    let v2 = Native::lines(&[r#"{"type":"user"}"#, r#"{"type":"assistant"}"#]);
    let mut body = v2.body_with_prefix("finalize-current", 1, v1.bytes.len() as u64);
    body["agent_version"] = json!("2.2.0");
    body["model"] = json!("claude-test-2");
    let grown = register_import(&server, &imp, body).await;
    assert_eq!(
        (
            grown["action"].clone(),
            grown["recording_generation"].clone()
        ),
        (json!("append"), json!(2)),
        "{grown}"
    );
    let (status, ack) = server.append(&session_id, Some(2), 3, 4).await;
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(4)),
        "{ack}"
    );
    let scheduled = index.rebuilds_scheduled(&session_id);
    assert_eq!(
        server.finalize(&session_id, Some(2), 4).await,
        StatusCode::OK
    );
    rebuilds_settled(&server, &session_id, scheduled + 1).await;

    assert_eq!(
        index.whole_rebuilds(&session_id),
        rebuilt,
        "a finalize of a current entry runs no whole rebuild"
    );
    assert_eq!(
        index.rebuilds_skipped_current(&session_id),
        1,
        "the finalize was skipped as current"
    );
    let (seq, after) = index_entry(&server, &session_id).await;
    assert_eq!(seq, Some(4), "the entry reaches the recording");
    let after = after.expect("an entry");
    assert_eq!(
        after.agent_version.as_deref(),
        Some("2.2.0"),
        "the re-registration's provenance reached the entry"
    );
    assert_eq!(
        after.model.as_deref(),
        Some("claude-test-2"),
        "the re-registration's model reached the entry"
    );
}

// --- 0.6.18 HF-import-append: an imported append adds its frames to the entry.

/// The text of the entry of `session_id` in the default tenant.
async fn entry_text(server: &OwnRuntimeServer, session_id: &str) -> String {
    let org = default_org();
    let store = ah_rest_server::session_index::index_store_when_ready(
        &server.state,
        Duration::from_secs(30),
    )
    .await
    .expect("index store");
    let mut tx = server.state.db.begin_tenant_tx(&org).await.expect("tenant tx");
    let entry = store.session_index_entry(tx.as_mut(), &org, session_id).await.expect("entry");
    tx.commit().await.expect("commit");
    entry
        .map(|entry| {
            entry
                .payload
                .turns
                .iter()
                .map(|turn| turn.content.clone())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// After an `append` re-registration the importer uploads the grown
/// session's new events: they reach the session's entry through the live
/// append queue, without a rebuild and before any finalize. Before the fix an
/// upload under a recording generation wrote its events but never queued
/// them for the entry, which stayed behind until a rebuild.
///
/// Revert check: imported uploads collect no events for the index again
/// (`collect_for_index` only for live uploads), and the entry stays behind.
#[tokio::test(flavor = "multi_thread")]
async fn an_imported_append_reaches_the_entry_without_a_rebuild() {
    let server = spawn_own_runtime_server(2, true).await;
    let imp = Importer::single_user();
    let index = Arc::clone(&server.state.session_index);
    let v1 = Native::lines(&[r#"{"type":"user"}"#]);
    let created = register_import(&server, &imp, v1.body("import-append", 1)).await;
    let session_id = str_of(&created, "session_id").to_string();
    let (status, _) = server.append(&session_id, Some(1), 1, 2).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        server.finalize(&session_id, Some(1), 2).await,
        StatusCode::OK
    );
    rebuilds_settled(&server, &session_id, 1).await;
    assert_eq!(
        index_entry(&server, &session_id).await.0,
        Some(2),
        "the entry reaches the first upload"
    );
    let rebuilt = index.whole_rebuilds(&session_id);

    let v2 = Native::lines(&[r#"{"type":"user"}"#, r#"{"type":"assistant"}"#]);
    let grown = register_import(
        &server,
        &imp,
        v2.body_with_prefix("import-append", 1, v1.bytes.len() as u64),
    )
    .await;
    assert_eq!(grown["action"], "append", "{grown}");
    let (status, ack) = server.append(&session_id, Some(2), 3, 4).await;
    assert_eq!(
        (status, ack["acknowledged_seq"].clone()),
        (StatusCode::OK, json!(4)),
        "{ack}"
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let mut reached = false;
    while tokio::time::Instant::now() < deadline {
        if index_entry(&server, &session_id).await.0 == Some(4) {
            reached = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        reached,
        "an imported append's frames reach its entry (the entry stayed at {:?})",
        index_entry(&server, &session_id).await.0
    );
    assert!(
        entry_text(&server, &session_id).await.contains("freeze frame 4"),
        "the new event's text is in the entry"
    );
    assert_eq!(
        index.whole_rebuilds(&session_id),
        rebuilt,
        "no rebuild brought it there"
    );
}

/// A re-import restarts the recording's event numbers under a new
/// generation: an event queued under the old generation (here handed to the
/// entry update directly, as a flusher that took it before the re-import
/// would) never reaches the new entry.
///
/// Revert check: the update keeps every event whatever its generation, and
/// the old generation's event lands in the new entry.
#[tokio::test(flavor = "multi_thread")]
async fn no_event_of_an_older_recording_generation_reaches_the_entry() {
    let server = spawn_own_runtime_server(2, true).await;
    let imp = Importer::single_user();
    let v1 = Native::lines(&[r#"{"type":"user"}"#]);
    let created = register_import(&server, &imp, v1.body("import-generation", 1)).await;
    let session_id = str_of(&created, "session_id").to_string();
    let (status, _) = server.append(&session_id, Some(1), 1, 2).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        server.finalize(&session_id, Some(1), 2).await,
        StatusCode::OK
    );
    rebuilds_settled(&server, &session_id, 1).await;

    let other = Native::lines(&[
        r#"{"type":"system"}"#,
        r#"{"type":"user"}"#,
        r#"{"type":"assistant"}"#,
    ]);
    let mut body = other.body("import-generation", 1);
    body["native_prefix"] =
        json!({"len": v1.bytes.len(), "sha256": sha256_hex(b"not the stored prefix")});
    let again = register_import(&server, &imp, body).await;
    assert_eq!(
        (
            again["action"].clone(),
            again["recording_generation"].clone()
        ),
        (json!("reimport"), json!(2)),
        "{again}"
    );
    let (status, _) = server.append(&session_id, Some(2), 1, 3).await;
    assert_eq!(status, StatusCode::OK);
    let scheduled = server.state.session_index.rebuilds_scheduled(&session_id);
    assert_eq!(
        server.finalize(&session_id, Some(2), 3).await,
        StatusCode::OK
    );
    rebuilds_settled(&server, &session_id, scheduled).await;
    assert_eq!(
        index_entry(&server, &session_id).await.0,
        Some(3),
        "the entry reaches the new recording"
    );

    let stale = SessionEvent::log(
        SessionLogLevel::Info,
        "stale generation one frame 7".to_string(),
        None,
        1_700_000_000_007,
    );
    let frame = ah_rest_server::session_index::IndexedFrame {
        event_idx: 7,
        ts_ns: 1_700_000_000_007,
        payload: serde_json::to_vec(&stale).expect("payload"),
        generation: Some(1),
    };
    ah_rest_server::session_index::index_appended_frames(
        &server.state,
        &default_org(),
        &session_id,
        &[frame],
        7,
    )
    .await;
    let (seq, _) = index_entry(&server, &session_id).await;
    let text = entry_text(&server, &session_id).await;
    assert!(
        seq == Some(3) && !text.contains("stale generation one"),
        "no event of an older recording generation reaches the entry (source_seq {seq:?})"
    );
}

/// The generation filter drops only events of another generation: an event
/// with none (a live append's) still reaches an entry whose session is under
/// a recording generation. Over HTTP an upload without the generation is
/// refused for such a session (`the_recording_generation_property_alone_gates_uploads`),
/// so the event is handed to the entry update directly.
#[tokio::test(flavor = "multi_thread")]
async fn an_event_without_a_generation_still_reaches_an_imported_entry() {
    let server = spawn_own_runtime_server(2, true).await;
    let imp = Importer::single_user();
    let v1 = Native::lines(&[r#"{"type":"user"}"#]);
    let created = register_import(&server, &imp, v1.body("import-live-event", 1)).await;
    let session_id = str_of(&created, "session_id").to_string();
    let (status, _) = server.append(&session_id, Some(1), 1, 2).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        server.finalize(&session_id, Some(1), 2).await,
        StatusCode::OK
    );
    rebuilds_settled(&server, &session_id, 1).await;
    assert_eq!(index_entry(&server, &session_id).await.0, Some(2));

    let live = SessionEvent::log(
        SessionLogLevel::Info,
        "live event without a generation".to_string(),
        None,
        1_700_000_000_003,
    );
    let frame = ah_rest_server::session_index::IndexedFrame {
        event_idx: 3,
        ts_ns: 1_700_000_000_003,
        payload: serde_json::to_vec(&live).expect("payload"),
        generation: None,
    };
    ah_rest_server::session_index::index_appended_frames(
        &server.state,
        &default_org(),
        &session_id,
        &[frame],
        3,
    )
    .await;
    let (seq, _) = index_entry(&server, &session_id).await;
    assert!(
        seq == Some(3)
            && entry_text(&server, &session_id)
                .await
                .contains("live event without a generation"),
        "an event without a generation reaches the entry of a session under recording generations (source_seq {seq:?})"
    );
}
