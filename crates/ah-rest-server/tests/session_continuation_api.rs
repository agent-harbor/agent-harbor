// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Session-Archive FSA7: the two server routes an archived resume uses
//! (`specs/Fleet-Session-Archive.md` §5, `specs/REST-Service/API.md`):
//!
//! * `GET /api/v1/sessions/{id}/recording?format=ahr` answers the session's
//!   `events.ahr` byte for byte, `404` naming an unknown session or saying
//!   that a session has no recording, and `400` for another format;
//! * `POST /api/v1/sessions/{id}/continuations` registers a new session whose
//!   `continuesFrom` is `{id}`, with a terminal status and no placement, whose
//!   recording then uploads through `recording/append` and `finalize`;
//!   `404` names an unknown source and `400` refuses a malformed body;
//! * an executor's recording credential for a continuation placed on it
//!   downloads the AHR of the session that continuation continues and
//!   nothing else (the reach `ah session resume --executor` needs);
//! * `POST /api/v1/sessions/{id}/continuations/launch` places nothing it
//!   may not: another tenant's session is `404`, a malformed body `400`, a
//!   server without enrolled executors `503`. Its success path, with a real
//!   hub and a real enrolled executor, is `ah-cli`'s
//!   `archived_resume_on_executor`.
//!
//! All run against a real `ah-rest-server` over HTTP, on a real SQLite
//! database and recordings directory, in single-user mode (an API key) and in
//! multi-tenant mode (users' JWTs of two organizations; the source is
//! imported with an executor's `session_import` token, as FSA4 builds it),
//! where neither route reaches another tenant's session.
//!
//! # Mocks
//!
//! None. Tokens are minted with the server's own signer, as
//! `session_import_api` does; the recording frames are real AHR records. The
//! placement of a continuation on an executor is written to the server's own
//! database with the store the launch route uses, since this in-process
//! server has no enrolled executor to place it on; the route itself is driven
//! end to end by `archived_resume_on_executor`.

use std::{collections::HashMap, path::PathBuf, time::Duration};

use ah_recorder::format::{RecAgentEvent, Record};
use ah_rest_api_contract::RECORDING_GENERATION_HEADER;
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
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::{net::TcpListener, task::JoinHandle};

const TEST_JWT_SECRET: &str = "test-secret-key-for-jwt-signing-do-not-use-in-production";
const OWNER_KEY: &str = "owner-api-key";
const ORG_A: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const ORG_B: &str = "bbbbbbbb-0000-4000-8000-000000000002";

struct Harness {
    base_url: String,
    recordings_dir: PathBuf,
    db: std::sync::Arc<ah_local_db::Database>,
    handle: JoinHandle<()>,
    client: Client,
    _tmp: TempDir,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn spawn_server(mode: DeploymentMode) -> Harness {
    spawn_server_with(mode, |_| {}).await
}

/// [`spawn_server`], optionally placing sessions on enrolled executors
/// (`platform.byo_executor_enabled`), which `continuations/launch` requires.
async fn spawn_server_placing(mode: DeploymentMode, byo_executor_enabled: bool) -> Harness {
    spawn_server_with(mode, |config| {
        config.platform.byo_executor_enabled = byo_executor_enabled;
    })
    .await
}

/// [`spawn_server`] with `configure` applied to the server's configuration
/// (its database, the BYO executor fleet).
async fn spawn_server_with(
    mode: DeploymentMode,
    configure: impl FnOnce(&mut ServerConfig),
) -> Harness {
    let tmp = TempDir::new().expect("tempdir");
    let recordings_dir = tmp.path().join("recordings");
    std::fs::create_dir_all(&recordings_dir).expect("recordings dir");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let mut config = ServerConfig {
        bind_addr: addr,
        recordings_dir: Some(recordings_dir.clone()),
        deployment_mode: mode,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        api_key: Some(OWNER_KEY.to_string()),
        api_keys: Some(HashMap::new()),
        ..Default::default()
    };
    configure(&mut config);
    let deps = DefaultServerDependencies::new_read_only(config.clone()).await.expect("deps");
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
        recordings_dir,
        db,
        handle,
        client,
        _tmp: tmp,
    }
}

#[derive(Clone)]
enum Auth {
    ApiKey(&'static str),
    Jwt(String),
    Token(String),
}

impl Auth {
    fn apply(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match self {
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

fn import_token(executor_id: &str, org_id: &str) -> Auth {
    Auth::Token(
        RecordingUploadTokens::from_session_secret(TEST_JWT_SECRET)
            .mint_session_import(
                SessionImportGrant {
                    executor_id,
                    org_id,
                    owner_user_id: Some("test-user"),
                },
                RECORDING_UPLOAD_TOKEN_TTL,
            )
            .expect("mint"),
    )
}

impl Harness {
    async fn post(&self, path: &str, auth: &Auth, body: &Value) -> (StatusCode, Value) {
        let response = auth
            .apply(self.client.post(format!("{}{path}", self.base_url)))
            .json(body)
            .send()
            .await
            .expect("post");
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::String(text)),
        )
    }

    async fn get(&self, path: &str, auth: &Auth) -> reqwest::Response {
        auth.apply(self.client.get(format!("{}{path}", self.base_url)))
            .send()
            .await
            .expect("get")
    }

    /// Append `count` agent-event frames numbered from 1 and finalize. An
    /// imported session's uploads name the `recording_generation` its
    /// registration returned (`generation`, FSA4's fence); a continuation is
    /// not an imported session and names none.
    async fn upload(&self, session_id: &str, auth: &Auth, count: u32, generation: Option<u64>) {
        let with_generation = |request: reqwest::RequestBuilder| match generation {
            Some(generation) => request.header(RECORDING_GENERATION_HEADER, generation.to_string()),
            None => request,
        };
        let mut body = Vec::new();
        for seq in 1..=count {
            let payload = json!({"type": "log", "level": "info",
                "message": format!("frame {seq}"), "timestamp": seq});
            let record = Record::AgentEvent(RecAgentEvent::new(
                u64::from(seq),
                seq,
                0,
                serde_json::to_vec(&payload).unwrap(),
            ));
            let mut bytes = Vec::new();
            record.write_to(&mut bytes).expect("encode");
            body.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            body.extend_from_slice(&bytes);
        }
        let response = with_generation(auth.apply(self.client.post(format!(
            "{}/api/v1/sessions/{session_id}/recording/append",
            self.base_url
        ))))
        .header("Content-Type", "application/vnd.ah.ahr-frames")
        .header("X-AH-Last-Event-Seq", count.to_string())
        .header("X-AH-Frame-Count", count.to_string())
        .body(body)
        .send()
        .await
        .expect("append");
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "{:?}",
            response.text().await
        );
        let response = with_generation(auth.apply(self.client.post(format!(
            "{}/api/v1/sessions/{session_id}/recording/finalize",
            self.base_url
        ))))
        .json(&json!({"final_event_seq": count}))
        .send()
        .await
        .expect("finalize");
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "{:?}",
            response.text().await
        );
    }
}

/// Register an imported session (the archived source) with `auth`; returns
/// its id and the `recording_generation` its uploads name.
async fn import(harness: &Harness, auth: &Auth, native_id: &str, device: bool) -> (String, u64) {
    let native = format!("native bytes of {native_id}\n");
    let mut body = json!({
        "agent": "claude-code",
        "native_session_id": native_id,
        "cwd": "/home/u/project",
        "converter_version": 1,
        "native_len": native.len(),
        "native_sha256": hex::encode(Sha256::digest(native.as_bytes())),
    });
    if device {
        body["device_id"] = json!(ah_device_id::DeviceId::random().as_str());
    }
    let (status, response) = harness.post("/api/v1/sessions/import", auth, &body).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    (
        response["session_id"].as_str().expect("session_id").to_string(),
        response["recording_generation"].as_u64().expect("recording_generation"),
    )
}

fn continuation_body() -> Value {
    json!({
        "agent": "claude-code",
        "agent_version": "2.1.300",
        "cwd": "/home/u/project",
        "native_session_id": "4a0c0000-0000-4000-8000-000000000000",
        "origin_host": "test-host",
        "started_at": "2026-10-25T10:00:00Z",
        "ended_at": "2026-10-25T10:20:00Z",
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn raw_recording_download_is_the_stored_events_ahr() {
    let harness = spawn_server(DeploymentMode::SingleUser).await;
    let auth = Auth::ApiKey(OWNER_KEY);
    let (session, generation) = import(&harness, &auth, "native-download", true).await;

    // No frames yet: the session exists but has no recording.
    let response = harness
        .get(
            &format!("/api/v1/sessions/{session}/recording?format=ahr"),
            &auth,
        )
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    let text = response.text().await.unwrap();
    assert!(
        text.contains(&format!("session {session} has no recording")),
        "{text}"
    );

    harness.upload(&session, &auth, 5, Some(generation)).await;
    let response = harness
        .get(
            &format!("/api/v1/sessions/{session}/recording?format=ahr"),
            &auth,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()["content-type"],
        ah_rest_api_contract::SESSION_RECORDING_AHR_CONTENT_TYPE
    );
    assert_eq!(response.headers()["x-ah-recording-format"], "ahr");
    let bytes = response.bytes().await.unwrap();
    let stored = std::fs::read(events_ahr_path(&harness.recordings_dir, &session)).unwrap();
    assert_eq!(bytes.as_ref(), stored.as_slice(), "byte for byte");
    let downloaded = harness.recordings_dir.join("downloaded.ahr");
    std::fs::write(&downloaded, &bytes).unwrap();
    let records = ah_recorder::AhrReader::new(&downloaded).unwrap().read_all_records().unwrap();
    assert_eq!(records.len(), 5, "a readable AHR with every uploaded frame");

    // The JSON playback document is still the default.
    let response = harness.get(&format!("/api/v1/sessions/{session}/recording"), &auth).await;
    assert_eq!(response.status(), StatusCode::OK);
    let document: Value = response.json().await.unwrap();
    assert_eq!(document["format"], "ahr-json");

    let response = harness
        .get(
            &format!("/api/v1/sessions/{session}/recording?format=mp4"),
            &auth,
        )
        .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let unknown = "00000000-dead-4bee-8f00-000000000000";
    let response = harness
        .get(
            &format!("/api/v1/sessions/{unknown}/recording?format=ahr"),
            &auth,
        )
        .await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(
        response.text().await.unwrap().contains(unknown),
        "the 404 names the session"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn continuation_links_its_source_and_takes_its_recording() {
    let harness = spawn_server(DeploymentMode::SingleUser).await;
    let auth = Auth::ApiKey(OWNER_KEY);
    let (source, _) = import(&harness, &auth, "native-source", true).await;

    let (status, response) = harness
        .post(
            &format!("/api/v1/sessions/{source}/continuations"),
            &auth,
            &continuation_body(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let continuation = response["session_id"].as_str().expect("id").to_string();
    assert_ne!(continuation, source);
    assert_eq!(response["continues_from"], source);

    let session: Value = harness
        .get(&format!("/api/v1/sessions/{continuation}"), &auth)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(session["continuesFrom"], source, "{session}");
    assert_eq!(
        session["status"], "completed",
        "terminal, never queued: {session}"
    );

    // Its recording uploads through the standard routes.
    harness.upload(&continuation, &auth, 3, None).await;
    let response = harness
        .get(
            &format!("/api/v1/sessions/{continuation}/recording?format=ahr"),
            &auth,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);

    // A failed run is a failed session.
    let mut failed = continuation_body();
    failed["outcome"] = json!("failed");
    let (status, response) = harness
        .post(
            &format!("/api/v1/sessions/{source}/continuations"),
            &auth,
            &failed,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let id = response["session_id"].as_str().unwrap();
    let session: Value = harness
        .get(&format!("/api/v1/sessions/{id}"), &auth)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(session["status"], "failed", "{session}");

    let unknown = "00000000-dead-4bee-8f00-000000000000";
    let (status, response) = harness
        .post(
            &format!("/api/v1/sessions/{unknown}/continuations"),
            &auth,
            &continuation_body(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(response.to_string().contains(unknown), "{response}");

    let mut malformed = continuation_body();
    malformed["agent"] = json!("claude code");
    let (status, _) = harness
        .post(
            &format!("/api/v1/sessions/{source}/continuations"),
            &auth,
            &malformed,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// Multi-tenant: a user of the source's organization may download it and
/// continue it, and upload the continuation's recording; a user of another
/// organization reaches neither the source nor the continuation.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn neither_route_reaches_another_tenants_session() {
    let harness = spawn_server(DeploymentMode::MultiTenant).await;
    let token = import_token("byo-executor-a", ORG_A);
    let (source, generation) = import(&harness, &token, "native-tenant", false).await;
    harness.upload(&source, &token, 2, Some(generation)).await;
    let (owner, other) = (jwt(ORG_A), jwt(ORG_B));

    let path = format!("/api/v1/sessions/{source}/recording?format=ahr");
    assert_eq!(harness.get(&path, &owner).await.status(), StatusCode::OK);
    let response = harness.get(&path, &other).await;
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    let route = format!("/api/v1/sessions/{source}/continuations");
    let (status, _) = harness.post(&route, &other, &continuation_body()).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "no continuation across tenants"
    );
    let (status, response) = harness.post(&route, &owner, &continuation_body()).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let continuation = response["session_id"].as_str().unwrap().to_string();
    harness.upload(&continuation, &owner, 2, None).await;
    let session: Value = harness
        .get(&format!("/api/v1/sessions/{continuation}"), &owner)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(session["continuesFrom"], source);
    assert_eq!(
        harness.get(&format!("/api/v1/sessions/{continuation}"), &other).await.status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        harness
            .get(
                &format!("/api/v1/sessions/{continuation}/recording?format=ahr"),
                &other
            )
            .await
            .status(),
        StatusCode::NOT_FOUND
    );
}

/// Place the continuation `continuation` on `executor_id`, as
/// `POST …/continuations/launch` does, and mint that executor's recording
/// credential for it with the server's own signer.
async fn place_on(harness: &Harness, continuation: &str, executor_id: &str) -> Auth {
    let tenant = ah_local_db::TenantContext::default();
    let org_id = tenant.org_id().as_str().to_string();
    let mut tx = harness.db.begin_tenant_tx(&org_id).await.expect("tenant tx");
    ah_local_db::HostedExecutorAssignmentStore::for_database(harness.db.as_ref(), &tenant)
        .assign_on(
            tx.as_mut(),
            ah_local_db::NewHostedExecutorAssignment {
                session_id: continuation,
                org_id: &org_id,
                team_id: None,
                executor_id,
                executor_session_id: continuation,
                command_id: &uuid::Uuid::new_v4().to_string(),
                request_payload: "{}",
            },
        )
        .await
        .expect("assign");
    tx.commit().await.expect("commit");
    upload_token(continuation, executor_id, &org_id)
}

fn upload_token(session_id: &str, executor_id: &str, org_id: &str) -> Auth {
    Auth::Token(
        RecordingUploadTokens::from_session_secret(TEST_JWT_SECRET)
            .mint(
                ah_rest_server::recording_upload_auth::RecordingUploadGrant {
                    session_id,
                    executor_id,
                    org_id,
                },
                RECORDING_UPLOAD_TOKEN_TTL,
            )
            .expect("mint"),
    )
}

/// FSA7, an executor resuming an archived session: its recording credential
/// for the continuation placed on it downloads the AHR of the session that
/// continuation continues, and nothing else — not another session's (the
/// executor refuses a request whose source it cannot read:
/// `resume_source_refused`), not the JSON document, and not with the
/// credential of an executor the continuation is not placed on, nor once the
/// continuation's run has ended. It still uploads the continuation's own
/// recording.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_executor_credential_downloads_only_the_source_its_continuation_continues() {
    let harness = spawn_server(DeploymentMode::SingleUser).await;
    let owner = Auth::ApiKey(OWNER_KEY);
    let (source, generation) = import(&harness, &owner, "native-source", true).await;
    harness.upload(&source, &owner, 3, Some(generation)).await;
    let (other, generation) = import(&harness, &owner, "native-other", true).await;
    harness.upload(&other, &owner, 2, Some(generation)).await;
    let (status, response) = harness
        .post(
            &format!("/api/v1/sessions/{source}/continuations"),
            &owner,
            &continuation_body(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let continuation = response["session_id"].as_str().expect("id").to_string();
    let executor = place_on(&harness, &continuation, "exec-a").await;

    let ahr = |id: &str| format!("/api/v1/sessions/{id}/recording?format=ahr");
    let response = harness.get(&ahr(&source), &executor).await;
    assert_eq!(response.status(), StatusCode::OK);
    let downloaded = response.bytes().await.unwrap();
    let expected = harness.get(&ahr(&source), &owner).await.bytes().await.unwrap();
    assert_eq!(
        downloaded, expected,
        "the source's events.ahr, byte for byte"
    );

    for (path, auth, what) in [
        (ahr(&other), &executor, "another session's recording"),
        (
            format!("/api/v1/sessions/{source}/recording"),
            &executor,
            "the JSON document",
        ),
        (
            ahr(&source),
            &upload_token(
                &continuation,
                "exec-b",
                ah_local_db::TenantContext::default().org_id().as_str(),
            ),
            "the source, with the credential of an executor the continuation is not placed on",
        ),
        (
            ahr(&continuation),
            &executor,
            "the continuation itself (it continues nothing of its own)",
        ),
    ] {
        let response = harness.get(&path, auth).await;
        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "{what} is refused: {:?}",
            response.text().await
        );
    }

    // The credential still uploads the continuation's own recording.
    harness.upload(&continuation, &executor, 2, None).await;

    // Once the continuation's run has ended, its credential reads the source
    // no more: the executor read it before the run, and a credential replayed
    // after the run (or leaked from it) reaches nothing.
    let assignments = ah_local_db::HostedExecutorAssignmentStore::for_database(
        harness.db.as_ref(),
        &ah_local_db::TenantContext::default(),
    );
    for ended in ["succeeded", "failed", "cancelled"] {
        assert!(
            assignments.set_status(&continuation, ended).await.expect("set status"),
            "the continuation's placement is recorded {ended}"
        );
        let response = harness.get(&ahr(&source), &executor).await;
        assert_eq!(
            response.status(),
            StatusCode::FORBIDDEN,
            "a {ended} continuation's credential is refused the source: {:?}",
            response.text().await
        );
    }
    assert!(assignments.set_status(&continuation, "running").await.expect("set status"));
    let response = harness.get(&ahr(&source), &executor).await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "a running continuation's credential reads the source"
    );
}

/// `POST …/continuations/launch` refuses before placing anything: a session
/// of another tenant (`404` naming it, whatever the executor), a malformed
/// body (`400`), and a server that places no sessions on enrolled executors
/// (`503`) — so naming another tenant's executor reaches nothing, and no
/// session is created.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn launching_a_continuation_places_nothing_it_may_not() {
    let harness = spawn_server(DeploymentMode::MultiTenant).await;
    let token = import_token("byo-executor-a", ORG_A);
    let (source, _) = import(&harness, &token, "native-launch", false).await;
    let (owner, other) = (jwt(ORG_A), jwt(ORG_B));
    let route = format!("/api/v1/sessions/{source}/continuations/launch");
    let body = json!({"executor": "byo-executor-a", "agent": "claude-code", "prompt": "go on"});
    let sessions = |auth: Auth| {
        let harness = &harness;
        async move {
            let listed: Value =
                harness.get("/api/v1/sessions?all=true", &auth).await.json().await.unwrap();
            listed["items"].as_array().map(Vec::len).unwrap_or_default()
        }
    };
    let (before_a, before_b) = (sessions(owner.clone()).await, sessions(other.clone()).await);

    let (status, response) = harness.post(&route, &other, &body).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{response}");
    assert!(response.to_string().contains(&source), "{response}");

    for (field, value) in [
        ("agent", json!("goose")),
        ("prompt", json!(" ")),
        ("executor", json!("a/b")),
        ("continuation_id", json!("not-a-uuid")),
    ] {
        let mut malformed = body.clone();
        malformed[field] = value;
        let (status, response) = harness.post(&route, &owner, &malformed).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{field}: {response}");
    }

    let (status, response) = harness.post(&route, &owner, &body).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{response}");
    assert_eq!(sessions(owner).await, before_a, "nothing placed for A");
    assert_eq!(sessions(other).await, before_b, "nothing placed for B");

    let single = spawn_server(DeploymentMode::SingleUser).await;
    let owner = Auth::ApiKey(OWNER_KEY);
    let (source, _) = import(&single, &owner, "native-single", true).await;
    let (status, response) = single
        .post(
            &format!("/api/v1/sessions/{source}/continuations/launch"),
            &owner,
            &body,
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{response}");
    assert!(
        response.to_string().contains("places no sessions on enrolled executors"),
        "{response}"
    );
}

// =============================================================================
// Native session in place (FSA7b): not available in this release
// =============================================================================

/// Enroll `executor_id` as an executor that resumes archived and native
/// sessions.
async fn enroll_native_executor(db: &ah_local_db::Database, executor_id: &str) {
    use ah_domain_types::executor_features::{
        FeatureDescriptor, FeatureHealth, FeatureScope, canonical,
    };
    enroll_executor(db, executor_id, false).await;
    let feature = FeatureDescriptor {
        name: canonical::SESSIONS_RESUME.clone(),
        version: ah_executor_control_proto::SESSION_RESUME_FEATURE_VERSION.to_string(),
        attributes: std::collections::BTreeMap::from([(
            ah_executor_control_proto::SESSION_RESUME_SOURCES_ATTRIBUTE.to_string(),
            json!([
                ah_executor_control_proto::RESUME_SOURCE_ARCHIVED,
                ah_executor_control_proto::RESUME_SOURCE_NATIVE
            ]),
        )]),
        scope: FeatureScope::SystemWide,
        health: FeatureHealth::Available,
    };
    ah_local_db::ExecutorFeaturesStore::new(db.pool())
        .replace_features_for_org(
            executor_id,
            ah_local_db::DEFAULT_TENANT_ID,
            std::slice::from_ref(&feature),
        )
        .await
        .expect("the executor's advertised features");
}

fn native_resume_body(continuation: &str) -> Value {
    json!({
        "executor": "native-executor",
        "agent": "claude-code",
        "native_session_id": "11111111-2222-4333-8444-555555555555",
        "prompt": "go on",
        "continuation_id": continuation,
    })
}

/// `POST /native-sessions/resume` is refused in this release with a sentence
/// for the person, on a hub whose connected executor resumes native sessions.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_native_resume_is_refused_in_this_release() {
    let harness = spawn_server_placing(DeploymentMode::SingleUser, true).await;
    enroll_native_executor(&harness.db, "native-executor").await;
    let body = native_resume_body(&uuid::Uuid::new_v4().to_string());
    let (status, response) = harness
        .post(
            "/api/v1/native-sessions/resume",
            &Auth::ApiKey(OWNER_KEY),
            &body,
        )
        .await;
    assert_eq!(
        status,
        StatusCode::SERVICE_UNAVAILABLE,
        "a native resume was not refused: {response}"
    );
    assert_eq!(
        response["detail"],
        ah_rest_api_contract::NATIVE_SESSION_RESUME_UNAVAILABLE,
        "{response}"
    );
}

/// The refused resume leaves nothing behind: no session, no launch parameters
/// and no placement on the executor.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_native_resume_records_and_places_nothing() {
    let harness = spawn_server_placing(DeploymentMode::SingleUser, true).await;
    enroll_native_executor(&harness.db, "native-executor").await;
    let rows = async || -> (i64, i64, i64) {
        sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM sessions),              (SELECT COUNT(*) FROM task_launch_params),              (SELECT COUNT(*) FROM hosted_executor_assignments)",
        )
        .fetch_one(harness.db.pool())
        .await
        .expect("count the sessions, launch parameters and placements")
    };
    let before = rows().await;
    let continuation = uuid::Uuid::new_v4().to_string();
    let (status, response) = harness
        .post(
            "/api/v1/native-sessions/resume",
            &Auth::ApiKey(OWNER_KEY),
            &native_resume_body(&continuation),
        )
        .await;
    assert_eq!(
        rows().await,
        before,
        "the refused resume left something behind: {status} {response}"
    );
    let read = harness
        .get(
            &format!("/api/v1/sessions/{continuation}"),
            &Auth::ApiKey(OWNER_KEY),
        )
        .await;
    assert_eq!(read.status(), StatusCode::NOT_FOUND, "no such session");
}

/// The refusal comes before anything is read from the request or asked of the
/// server: a hosted server, a hub without enrolled executors and a request the
/// route would find malformed all answer the same sentence.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_server_refuses_a_native_resume_alike() {
    let hosted = spawn_server(DeploymentMode::MultiTenant).await;
    let single = spawn_server(DeploymentMode::SingleUser).await;
    let plain = native_resume_body(&uuid::Uuid::new_v4().to_string());
    let mut malformed = plain.clone();
    malformed["native_session_id"] = json!("not-a-uuid");
    for (label, harness, auth, body) in [
        ("hosted", &hosted, jwt(ORG_A), &plain),
        ("no executors", &single, Auth::ApiKey(OWNER_KEY), &plain),
        ("malformed", &single, Auth::ApiKey(OWNER_KEY), &malformed),
    ] {
        let (status, response) = harness.post("/api/v1/native-sessions/resume", &auth, body).await;
        assert_eq!(
            (status, response["detail"].as_str()),
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Some(ah_rest_api_contract::NATIVE_SESSION_RESUME_UNAVAILABLE)
            ),
            "{label}: another answer than the refusal: {response}"
        );
    }
}

/// `POST …/continuations/launch`, which resumes a recorded session, still
/// places its continuation on the same executor.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_archived_continuation_is_still_placed() {
    let harness = spawn_server_placing(DeploymentMode::SingleUser, true).await;
    enroll_native_executor(&harness.db, "native-executor").await;
    let owner = Auth::ApiKey(OWNER_KEY);
    let (source, _) = import(&harness, &owner, "native-still-placed", true).await;
    let continuation = uuid::Uuid::new_v4().to_string();
    let (status, response) = harness
        .post(
            &format!("/api/v1/sessions/{source}/continuations/launch"),
            &owner,
            &json!({"executor": "native-executor", "agent": "claude-code",
                    "prompt": "go on", "continuation_id": continuation}),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::ACCEPTED,
        "the archived continuation was not placed: {response}"
    );
    assert_eq!(response["session_id"], continuation.as_str(), "{response}");
    assert_eq!(response["continues_from"], source.as_str(), "{response}");
    let (placed,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM hosted_executor_assignments WHERE session_id = ?")
            .bind(&continuation)
            .fetch_one(harness.db.pool())
            .await
            .expect("count the placement");
    assert_eq!(placed, 1, "one placement for the continuation");
}

// =============================================================================
// Enabled-Practices EP2: the continuation's assembled prompt (a single-user hub on SQLite)
// =============================================================================

/// A per-test log file under `target/test-logs/ah-rest-server`; assertions
/// name it when they fail.
fn create_test_log(test_name: &str) -> PathBuf {
    let dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-rest-server");
    std::fs::create_dir_all(&dir).expect("create the test log directory");
    let path = dir.join(format!(
        "session-continuation-{test_name}-{}-{}.log",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::write(&path, format!("test_name={test_name}\n")).expect("write the test log");
    path
}

fn append_log(path: &std::path::Path, line: impl AsRef<str>) {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new().append(true).open(path).expect("open the test log");
    writeln!(file, "{}", line.as_ref()).expect("write the test log");
}

/// A prompt snapshot as the hub records one for a session that ran with an
/// assembled prompt: the system text on Claude Code's append channel.
fn recorded_snapshot_json(system_text: &str) -> String {
    json!({
        "format": ah_prompt_assembly::snapshot::PROMPT_SNAPSHOT_FORMAT,
        "role": "implementation",
        "tier": "lite",
        "delivery": "append",
        "system_text": system_text,
        "system_sha256": ah_prompt_assembly::sha256_hex(system_text),
        "task_text": "",
        "base_reference": "ah-lib://AH-lite-system-prompt.md",
        "role_reference": "ah-lib://roles/implementation/lite-prompt.md",
    })
    .to_string()
}

/// Enroll `executor_id` in the hub's fleet as its fleet listener would on a
/// `Hello` (Executor-Enrollment §6.8): an issued SVID, a live gateway lease
/// and the advertised `features` — `sessions.resume` for archived sources,
/// and `sessions.prompt_snapshot` when `delivers_prompts`.
async fn enroll_executor(db: &ah_local_db::Database, executor_id: &str, delivers_prompts: bool) {
    use ah_domain_types::executor_features::{
        FeatureDescriptor, FeatureHealth, FeatureScope, canonical,
    };
    let org_id = ah_local_db::DEFAULT_TENANT_ID;
    let now = chrono::Utc::now().timestamp();
    let gateway = format!("gateway-{executor_id}");
    let serial = format!("serial-{executor_id}");
    ah_local_db::ServerNodeStore::new(db.pool())
        .register(&gateway, "test", &format!("internal-{gateway}"))
        .await
        .expect("register the gateway node");
    ah_local_db::IssuedSvidStore::new(db.pool())
        .record_issued(&ah_local_db::IssuedSvidRow {
            serial_hex: serial.clone(),
            tenant: org_id.to_string(),
            team_id: None,
            owner_user_id: None,
            project: None,
            vm_id: executor_id.to_string(),
            spiffe_id: format!("spiffe://example.test/ah/executor/{executor_id}"),
            issued_at: now - 1,
            expires_at: now + 3_600,
            revoked_at: None,
            session: None,
            managed: None,
        })
        .await
        .expect("record the executor's SVID");
    ah_local_db::ExecutorGatewayStore::new(db.pool())
        .claim_authorized(
            ah_local_db::DEFAULT_CELL_ID,
            executor_id,
            org_id,
            &gateway,
            300,
            &serial,
        )
        .await
        .expect("the executor's live gateway lease");
    let mut resume_sources = std::collections::BTreeMap::new();
    resume_sources.insert(
        ah_executor_control_proto::SESSION_RESUME_SOURCES_ATTRIBUTE.to_string(),
        json!([ah_executor_control_proto::RESUME_SOURCE_ARCHIVED]),
    );
    let mut features = vec![FeatureDescriptor {
        name: canonical::SESSIONS_RESUME.clone(),
        version: ah_executor_control_proto::SESSION_RESUME_FEATURE_VERSION.to_string(),
        attributes: resume_sources,
        scope: FeatureScope::SystemWide,
        health: FeatureHealth::Available,
    }];
    if delivers_prompts {
        features.push(FeatureDescriptor {
            name: canonical::SESSIONS_PROMPT_SNAPSHOT.clone(),
            version: ah_executor_control_proto::PROMPT_SNAPSHOT_FEATURE_VERSION.to_string(),
            attributes: std::collections::BTreeMap::new(),
            scope: FeatureScope::SystemWide,
            health: FeatureHealth::Available,
        });
    }
    ah_local_db::ExecutorFeaturesStore::new(db.pool())
        .replace_features_for_org(executor_id, org_id, &features)
        .await
        .expect("the executor's advertised features");
}

/// Enabled-Practices EP2 (`specs/Enabled-Practices.md` § "Prompt assembly":
/// a resumed session reuses its snapshot; `specs/Fleet-Session-Archive.md`
/// §5): `POST …/continuations/launch` of an archived session that ran with an
/// assembled prompt resumes it with that prompt.
///
/// * An executor that resumes archived sessions but does not advertise
///   `sessions.prompt_snapshot` (one built before `ResumeAgent` carried the
///   prompt) is refused (`409`, naming the capability) and nothing is placed.
/// * On an executor that advertises it, the continuation records exactly the
///   source's `session_prompt_snapshots` row, and the `ResumeAgent` command
///   the hub enqueues for the executor carries that same document in its
///   `prompt_snapshot`; the placement's stored request carries none (one
///   record of the prompt).
///
/// A single-user hub with BYO executors enabled, on its SQLite database: the
/// continuation route places only on a single-user hub (a hosted deployment
/// answers `503`, `require_executor_placement`), and a single-user server on
/// PostgreSQL refuses every tenant transaction (it has no org-context
/// provider), so this is the one deployment the route runs in; the same
/// `place_session` recording on hosted PostgreSQL under forced row-level
/// security is `hosted_executor_workspace`'s
/// `hosted_task_prompt_is_recorded_when_placed_and_survives_a_restart`. Real
/// server, real route, real placement and real durable command queue; the
/// executor is enrolled by writing what its `Hello` writes (SVID, lease,
/// features), since what is under test is what the hub places and sends —
/// the executor's delivery is `archived_resume_executor`'s
/// `resume_agent_delivers_the_continuations_system_text`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn continuation_launch_carries_the_sources_recorded_prompt_snapshot() {
    let log = create_test_log("prompt-snapshot");
    let harness = spawn_server_with(DeploymentMode::SingleUser, |config| {
        config.platform.byo_executor_enabled = true;
    })
    .await;
    let owner = Auth::ApiKey(OWNER_KEY);
    let (source, _) = import(&harness, &owner, "native-ep2-prompt", true).await;
    let system_text = format!(
        "# EP2 base\n\nEP2-CONTINUATION-{}",
        uuid::Uuid::new_v4().simple()
    );
    let source_snapshot = recorded_snapshot_json(&system_text);
    let org_id = ah_local_db::DEFAULT_TENANT_ID;
    let snapshots = ah_local_db::PromptSnapshotStore::for_database(harness.db.as_ref());
    snapshots
        .record(&ah_local_db::StoredPromptSnapshot {
            session_id: source.clone(),
            org_id: org_id.to_string(),
            role: "implementation".to_string(),
            system_sha256: ah_prompt_assembly::sha256_hex(&system_text),
            snapshot: source_snapshot.clone(),
            created_at: chrono::Utc::now().timestamp_millis(),
        })
        .await
        .expect("record the source's snapshot");
    enroll_executor(&harness.db, "ep2-old-executor", false).await;
    enroll_executor(&harness.db, "ep2-executor", true).await;
    let route = format!("/api/v1/sessions/{source}/continuations/launch");

    let refused_id = uuid::Uuid::new_v4().to_string();
    let (status, response) = harness
        .post(
            &route,
            &owner,
            &json!({"executor": "ep2-old-executor", "agent": "claude-code",
                    "prompt": "go on", "continuation_id": refused_id}),
        )
        .await;
    append_log(
        &log,
        format!("launch on the old executor: {status} {response}"),
    );
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "{response}; log: {}",
        log.display()
    );
    assert!(
        response.to_string().contains("sessions.prompt_snapshot"),
        "the refusal names the capability: {response}; log: {}",
        log.display()
    );
    assert!(
        snapshots.get(org_id, &refused_id).await.expect("read").is_none(),
        "nothing was recorded for the refused continuation; log: {}",
        log.display()
    );

    let continuation = uuid::Uuid::new_v4().to_string();
    let (status, response) = harness
        .post(
            &route,
            &owner,
            &json!({"executor": "ep2-executor", "agent": "claude-code",
                    "prompt": "go on", "continuation_id": continuation}),
        )
        .await;
    append_log(&log, format!("launch: {status} {response}"));
    assert_eq!(
        status,
        StatusCode::ACCEPTED,
        "{response}; log: {}",
        log.display()
    );
    let recorded = snapshots
        .get(org_id, &continuation)
        .await
        .expect("read the continuation's snapshot")
        .unwrap_or_else(|| {
            panic!(
                "the continuation recorded no snapshot; log: {}",
                log.display()
            )
        });
    assert_eq!(
        recorded.snapshot,
        source_snapshot,
        "the continuation records its source's snapshot byte for byte; log: {}",
        log.display()
    );

    // The placement's stored request carries no prompt; the command its
    // dispatch enqueued for the executor carries the recorded one.
    let (command_id, stored): (String, String) = sqlx::query_as(
        "SELECT command_id, request_payload FROM hosted_executor_assignments \
         WHERE session_id = ?",
    )
    .bind(&continuation)
    .fetch_one(harness.db.pool())
    .await
    .expect("the continuation's placement");
    append_log(&log, format!("stored request: {stored}"));
    assert!(
        !stored.contains("prompt_snapshot"),
        "the stored request carries no prompt: {stored}; log: {}",
        log.display()
    );
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    let payload = loop {
        let row: Option<(Option<String>,)> =
            sqlx::query_as("SELECT payload FROM commands WHERE command_id = ?")
                .bind(&command_id)
                .fetch_optional(harness.db.pool())
                .await
                .expect("read the enqueued command");
        if let Some((Some(payload),)) = row {
            break payload;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the continuation's ResumeAgent was never enqueued; log: {}",
            log.display()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    append_log(&log, format!("enqueued command: {payload}"));
    let command: Value = serde_json::from_str(&payload).expect("the command payload is JSON");
    let request: ah_executor_control_proto::PullRpcRequest =
        serde_json::from_value(command["request"].clone()).expect("a pull-RPC request");
    let ah_executor_control_proto::PullRpcRequest::ResumeAgent(resume) = request else {
        panic!(
            "the continuation's command is a ResumeAgent: {payload}; log: {}",
            log.display()
        );
    };
    assert_eq!(
        resume.prompt_snapshot.as_deref(),
        Some(recorded.snapshot.as_str()),
        "the ResumeAgent carries the recorded snapshot; log: {}",
        log.display()
    );
    assert_eq!(
        resume.source,
        ah_executor_control_proto::ResumeSource::Archived {
            session_id: source.clone()
        }
    );
}

/// `POST …/continuations/launch` refuses a source session that ran under a
/// tool allow-list (`allowedTools`): an executor's resume launches the agent
/// with no list, so the continuation would hold every tool the source was
/// denied. The same request for a source with no list is not refused for that
/// reason (it goes on to placement, which finds no executor here).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn launching_a_continuation_of_an_allow_listed_session_is_refused() {
    let harness = spawn_server_placing(DeploymentMode::SingleUser, true).await;
    let owner = Auth::ApiKey(OWNER_KEY);
    let body = json!({"executor": "byo-executor-a", "agent": "claude-code", "prompt": "go on"});
    let (bounded, _) = import(&harness, &owner, "native-allow-listed", true).await;
    let (plain, _) = import(&harness, &owner, "native-plain", true).await;
    sqlx::query("UPDATE sessions SET runtime_config = ? WHERE id = ?")
        .bind(r#"{"allowed_tools":["Read","Grep"]}"#)
        .bind(&bounded)
        .execute(harness.db.pool())
        .await
        .expect("mark the source as allow-listed");

    let (status, response) = harness
        .post(
            &format!("/api/v1/sessions/{bounded}/continuations/launch"),
            &owner,
            &body,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{response}");
    assert!(
        response.to_string().contains("tool allow-list"),
        "{response}"
    );

    let (status, response) = harness
        .post(
            &format!("/api/v1/sessions/{plain}/continuations/launch"),
            &owner,
            &body,
        )
        .await;
    assert!(
        !response.to_string().contains("tool allow-list"),
        "a source with no list is not refused for one: {status} {response}"
    );
}

/// `POST …/continuations/launch` refuses a source session whose sandbox asks
/// for a restriction an executor's resume does not carry, naming its key: the
/// continuation would run without it. A source whose sandbox asks for none
/// of them goes on to placement, which finds no executor here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_continuation_of_a_session_with_a_dropped_restriction_is_refused() {
    let harness = spawn_server_placing(DeploymentMode::SingleUser, true).await;
    let owner = Auth::ApiKey(OWNER_KEY);
    let body = json!({"executor": "byo-executor-a", "agent": "claude-code", "prompt": "go on"});
    for (label, sandbox, key) in [
        (
            "hidden",
            json!({"mode": "static", "blacklist-paths": ["/srv/hidden"]}),
            Some("sandbox.blacklist-paths"),
        ),
        (
            "read-only",
            json!({"ro-paths": ["/srv/reference"]}),
            Some("sandbox.ro-paths"),
        ),
        (
            "read-only-workspace",
            json!({"read-only-workspace": true}),
            Some("sandbox.read-only-workspace"),
        ),
        (
            "defaults",
            json!({"mode": "dynamic", "allow-network": false, "rw-paths": ["/srv/out"]}),
            None,
        ),
    ] {
        let (source, _) = import(&harness, &owner, &format!("native-{label}"), true).await;
        sqlx::query("UPDATE sessions SET runtime_config = ? WHERE id = ?")
            .bind(json!({ "sandbox": sandbox }).to_string())
            .bind(&source)
            .execute(harness.db.pool())
            .await
            .expect("record the source's sandbox");
        let (status, response) = harness
            .post(
                &format!("/api/v1/sessions/{source}/continuations/launch"),
                &owner,
                &body,
            )
            .await;
        match key {
            Some(key) => {
                assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: {response}");
                assert!(
                    response.to_string().contains(key)
                        && response.to_string().contains("enrolled executor"),
                    "{label}: {response}"
                );
            }
            None => assert!(
                !response.to_string().contains("enrolled executor: the executor's launch"),
                "{label}: the server's own defaults are accepted: {status} {response}"
            ),
        }
    }
}

/// `POST …/continuations/launch` refuses a source that records no limit
/// itself when its task has one, or when its own sandbox cannot be read: the
/// executor's resume carries neither. The same source in a task without
/// limits goes on to placement, which finds no executor here.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_continuation_in_a_task_with_a_limit_is_refused() {
    let harness = spawn_server_placing(DeploymentMode::SingleUser, true).await;
    let owner = Auth::ApiKey(OWNER_KEY);
    let body = json!({"executor": "byo-executor-a", "agent": "claude-code", "prompt": "go on"});
    let tenant = ah_local_db::TenantContext::default();
    let hidden = json!({"sandbox": {"mode": "static", "blacklist-paths": ["/srv/hidden"]}});
    for (task, sibling, source, limit) in [
        (
            "limited",
            hidden,
            json!({}),
            Some("sandbox.blacklist-paths"),
        ),
        (
            "unreadable",
            json!({}),
            json!({"sandbox": 7}),
            Some("cannot be read"),
        ),
        ("plain", json!({}), json!({}), None),
    ] {
        ah_local_db::TaskStore::for_database(harness.db.as_ref(), &tenant)
            .create(&ah_local_db::CreateTaskParams {
                id: Some(ah_local_db::TaskId(task.to_string())),
                prompt: "a task".to_string(),
                workspace_path: Some("/home/u/project".to_string()),
                created_by_user_id: None,
            })
            .await
            .expect("the task");
        let (sibling_id, _) = import(&harness, &owner, &format!("{task}-sibling"), true).await;
        let (source_id, _) = import(&harness, &owner, &format!("{task}-source"), true).await;
        for (id, config) in [(&sibling_id, sibling), (&source_id, source)] {
            sqlx::query("UPDATE sessions SET task_id = ?, runtime_config = ? WHERE id = ?")
                .bind(task)
                .bind(config.to_string())
                .bind(id)
                .execute(harness.db.pool())
                .await
                .expect("put the session in the task");
        }
        let (status, response) = harness
            .post(
                &format!("/api/v1/sessions/{source_id}/continuations/launch"),
                &owner,
                &body,
            )
            .await;
        let text = response.to_string();
        match limit {
            Some(limit) => {
                assert_eq!(status, StatusCode::BAD_REQUEST, "{task}: {text}");
                assert!(
                    text.contains(limit) && text.contains("limit of its task"),
                    "{task}: the refusal names the limit: {text}"
                );
            }
            None => assert!(
                !text.contains("limit of its task"),
                "{task}: a source without a limit is not refused for one: {status} {text}"
            ),
        }
    }
}

/// Record `id`, a session Agent Harbor ran in a task of its own, whose sibling
/// in that task records `config`.
async fn recorded_session(harness: &Harness, id: &str, config: &Value) {
    let tenant = ah_local_db::TenantContext::default();
    let task = format!("task-of-{id}");
    ah_local_db::TaskStore::for_database(harness.db.as_ref(), &tenant)
        .create(&ah_local_db::CreateTaskParams {
            id: Some(ah_local_db::TaskId(task.clone())),
            prompt: "a task".to_string(),
            workspace_path: Some("/home/u/project".to_string()),
            created_by_user_id: None,
        })
        .await
        .expect("the task");
    for (session, config) in [
        (id.to_string(), &json!({})),
        (format!("sibling-of-{id}"), config),
    ] {
        ah_local_db::test_insert_minimal_session_row(
            harness.db.pool(),
            &session,
            ah_local_db::DEFAULT_TENANT_ID,
        )
        .await
        .expect("the recorded session");
        sqlx::query("UPDATE sessions SET task_id = ?, runtime_config = ? WHERE id = ?")
            .bind(&task)
            .bind(config.to_string())
            .bind(&session)
            .execute(harness.db.pool())
            .await
            .expect("put the session in the task");
    }
}

/// Import a fork of the recorded session `parent` as `ah session import
/// --upload` registers one; returns its session id, once the server holds its
/// link to `parent`.
async fn import_fork(harness: &Harness, parent: &str) -> String {
    let native = format!("native bytes of a fork of {parent}\n");
    let body = json!({
        "agent": "claude-code",
        "native_session_id": format!("fork-of-{parent}"),
        "parent_native_session_id": format!("native-{parent}"),
        "parent_relation": "fork",
        "parent_session_id": parent,
        "cwd": "/home/u/project",
        "converter_version": 1,
        "native_len": native.len(),
        "native_sha256": hex::encode(Sha256::digest(native.as_bytes())),
        "device_id": ah_device_id::DeviceId::random().as_str(),
    });
    let owner = Auth::ApiKey(OWNER_KEY);
    let (status, response) = harness.post("/api/v1/sessions/import", &owner, &body).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    let fork = response["session_id"].as_str().expect("session_id").to_string();
    let (parents,): (Option<String>,) =
        sqlx::query_as("SELECT parent_session_ids FROM sessions WHERE id = ?")
            .bind(&fork)
            .fetch_one(harness.db.pool())
            .await
            .expect("the imported fork");
    assert_eq!(
        ah_local_db::SpawnParentage::decode(parents.as_deref()).ids(),
        [parent],
        "the import links the fork to its recorded parent"
    );
    fork
}

/// Register a continuation of `source` that ran on a person's machine, as `ah
/// session resume <id> --agent` does; returns its session id.
async fn register_continuation(harness: &Harness, source: &str) -> String {
    let (status, response) = harness
        .post(
            &format!("/api/v1/sessions/{source}/continuations"),
            &Auth::ApiKey(OWNER_KEY),
            &continuation_body(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{response}");
    response["session_id"].as_str().expect("session_id").to_string()
}

/// Launch a continuation of `source` on an enrolled executor that takes it.
async fn continue_on_executor(harness: &Harness, source: &str) -> (StatusCode, String) {
    let (status, response) = harness
        .post(
            &format!("/api/v1/sessions/{source}/continuations/launch"),
            &Auth::ApiKey(OWNER_KEY),
            &json!({"executor": "import-executor", "agent": "claude-code", "prompt": "go on"}),
        )
        .await;
    (status, response.to_string())
}

/// A single-user hub with an executor that resumes archived sessions.
async fn hub_with_executor() -> Harness {
    let harness = spawn_server_placing(DeploymentMode::SingleUser, true).await;
    enroll_executor(&harness.db, "import-executor", false).await;
    harness
}

fn hidden_path() -> Value {
    json!({"sandbox": {"mode": "static", "blacklist-paths": ["/srv/hidden"]}})
}

/// An imported fork records no limit itself; its continuation is refused each
/// limit of the task of the session it was forked from.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_continuation_of_an_imported_fork_is_refused_its_parents_limits() {
    let harness = hub_with_executor().await;
    for (parent, config, limit) in [
        ("hiding", hidden_path(), "sandbox.blacklist-paths"),
        ("listed", json!({"allowed_tools": ["Read"]}), "allowedTools"),
    ] {
        recorded_session(&harness, parent, &config).await;
        let fork = import_fork(&harness, parent).await;
        let (status, text) = continue_on_executor(&harness, &fork).await;
        assert!(
            status == StatusCode::BAD_REQUEST
                && text.contains(limit)
                && text.contains("limit of its task"),
            "a fork of {parent} is not refused {limit}: {status} {text}"
        );
    }
}

/// A limit counts from any session above the imported one: here its parent
/// has none and was spawned by a session whose task has one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_continuation_of_an_imported_fork_is_refused_a_limit_further_above() {
    let harness = hub_with_executor().await;
    recorded_session(&harness, "above", &hidden_path()).await;
    recorded_session(&harness, "between", &json!({})).await;
    sqlx::query("UPDATE sessions SET parent_session_ids = ? WHERE id = ?")
        .bind(json!(["above"]).to_string())
        .bind("between")
        .execute(harness.db.pool())
        .await
        .expect("link the parent to its own");
    let fork = import_fork(&harness, "between").await;
    let (status, text) = continue_on_executor(&harness, &fork).await;
    assert!(
        status == StatusCode::BAD_REQUEST && text.contains("sandbox.blacklist-paths"),
        "the limit further above is lost unsaid: {status} {text}"
    );
}

/// A continuation of an imported fork that ran already is a session of its
/// own; continuing that one is held to the same limits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_continuation_of_a_continued_imported_fork_is_refused_its_parents_limits() {
    let harness = hub_with_executor().await;
    recorded_session(&harness, "hiding", &hidden_path()).await;
    let fork = import_fork(&harness, "hiding").await;
    let continued = register_continuation(&harness, &fork).await;
    let (status, text) = continue_on_executor(&harness, &continued).await;
    assert!(
        status == StatusCode::BAD_REQUEST && text.contains("sandbox.blacklist-paths"),
        "the limit behind the continued fork is lost unsaid: {status} {text}"
    );
}

/// An imported fork of a session without limits is placed as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_continuation_of_an_imported_fork_without_limits_above_is_placed() {
    let harness = hub_with_executor().await;
    recorded_session(&harness, "plain", &json!({})).await;
    let fork = import_fork(&harness, "plain").await;
    let (status, text) = continue_on_executor(&harness, &fork).await;
    assert_eq!(
        status,
        StatusCode::ACCEPTED,
        "a fork without limits above it was not placed: {text}"
    );
}

/// What a parent held that the server cannot read any more is not known: the
/// continuation is refused, whether the parent's row is gone or its sandbox
/// cannot be read.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_continuation_of_an_imported_fork_is_refused_when_its_parent_cannot_be_read() {
    let harness = hub_with_executor().await;
    recorded_session(&harness, "gone", &json!({})).await;
    recorded_session(&harness, "garbled", &json!({"sandbox": 7})).await;
    let forks = [
        (
            "gone",
            import_fork(&harness, "gone").await,
            "which was deleted",
        ),
        (
            "garbled",
            import_fork(&harness, "garbled").await,
            "cannot be read",
        ),
    ];
    let deleted = sqlx::query("DELETE FROM sessions WHERE id = ?")
        .bind("gone")
        .execute(harness.db.pool())
        .await
        .expect("delete the parent");
    assert_eq!(deleted.rows_affected(), 1, "the parent was stored");
    for (parent, fork, words) in forks {
        let (status, text) = continue_on_executor(&harness, &fork).await;
        assert!(
            status == StatusCode::BAD_REQUEST && text.contains(words),
            "the {parent} parent counts as one without limits: {status} {text}"
        );
    }
}

/// A continuation that ran on a person's machine is registered without a task
/// and without a limit. Continuing it on an executor is refused the limit of
/// the task of the session it continues, as continuing that session is.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_continuation_of_a_registered_continuation_is_refused_its_sources_limits() {
    let harness = hub_with_executor().await;
    recorded_session(&harness, "hiding", &hidden_path()).await;
    let continued = register_continuation(&harness, "hiding").await;
    let again = register_continuation(&harness, &continued).await;
    for source in [continued, again] {
        let (status, text) = continue_on_executor(&harness, &source).await;
        assert!(
            status == StatusCode::BAD_REQUEST
                && text.contains("sandbox.blacklist-paths")
                && text.contains("limit of its task"),
            "the limit of the continued session is lost unsaid: {status} {text}"
        );
    }
}

/// A registered continuation of a session without limits is placed as before,
/// also once the session it continues was deleted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_continuation_of_a_registered_continuation_without_limits_is_placed() {
    let harness = hub_with_executor().await;
    recorded_session(&harness, "plain", &json!({})).await;
    let continued = register_continuation(&harness, "plain").await;
    for state in ["stored", "deleted"] {
        let (status, text) = continue_on_executor(&harness, &continued).await;
        assert_eq!(
            status,
            StatusCode::ACCEPTED,
            "a continuation without limits behind it was not placed, its source {state}: {text}"
        );
        sqlx::query("DELETE FROM sessions WHERE id = ?")
            .bind("plain")
            .execute(harness.db.pool())
            .await
            .expect("delete the continued session");
    }
}

/// A person's branch of `session`, from a snapshot the server does not hold:
/// what the branch is refused for comes before its snapshot is looked up.
async fn branch(harness: &Harness, session: &str) -> (StatusCode, String) {
    let (status, response) = harness
        .post(
            &format!("/api/v1/sessions/{session}/branch"),
            &Auth::ApiKey(OWNER_KEY),
            &json!({"snapshotId": "no-such-snapshot", "injectedMessage": "go on"}),
        )
        .await;
    (status, response.to_string())
}

/// A branch of a registered continuation is refused the limit of the task of
/// the session it continues. One without such a limit gets as far as its
/// snapshot.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_branch_of_a_registered_continuation_is_refused_its_sources_limits() {
    let harness = spawn_server(DeploymentMode::SingleUser).await;
    recorded_session(&harness, "hiding", &hidden_path()).await;
    recorded_session(&harness, "plain", &json!({})).await;
    let continued = register_continuation(&harness, "hiding").await;
    let (status, text) = branch(&harness, &continued).await;
    assert!(
        status == StatusCode::BAD_REQUEST
            && text.contains("sandbox.blacklist-paths")
            && text.contains("limit of its task"),
        "a branch loses the limit of the continued session: {status} {text}"
    );
    let continued = register_continuation(&harness, "plain").await;
    let (status, text) = branch(&harness, &continued).await;
    assert!(
        !status.is_success() && !text.contains("limit of its task"),
        "a branch without a limit behind it is refused for one: {status} {text}"
    );
}

/// A branch of an imported fork is refused the limit of the task of the
/// session it was forked from.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_branch_of_an_imported_fork_is_refused_its_parents_limits() {
    let harness = spawn_server(DeploymentMode::SingleUser).await;
    recorded_session(&harness, "hiding", &hidden_path()).await;
    let fork = import_fork(&harness, "hiding").await;
    let (status, text) = branch(&harness, &fork).await;
    assert!(
        status == StatusCode::BAD_REQUEST && text.contains("sandbox.blacklist-paths"),
        "a branch of an imported fork loses the limit above it: {status} {text}"
    );
}

/// An executor isn't told to limit the network of a session, so the
/// continuation of a session with a third-party Extension is not placed on one
/// (`specs/Extensions.md` § "Network egress for third-party Extensions"): not
/// when its task has it, not when a role of the task has, not when the prompt it
/// inherits has, and not when nobody can tell: neither from a request that is
/// lost, nor for an Extension that is gone and that a session without network had,
/// nor for one of the prompt that no request and no configuration names. The same
/// continuations with first-party Extensions are placed, and so is one whose
/// source had ours, which are gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_continuation_with_a_third_party_extension_is_not_placed_on_an_executor() {
    let store = TempDir::new().expect("the Extension store");
    for name in ["own", "vendor"] {
        let dir = store.path().join("extensions").join(name);
        std::fs::create_dir_all(&dir).expect("the Extension's directory");
        std::fs::write(
            dir.join("extension.toml"),
            format!(
                "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"{name}\"\n\n\
                 [[skills]]\npath = \"SKILL.md\"\n"
            ),
        )
        .expect("the manifest");
        std::fs::write(dir.join("SKILL.md"), "a skill").expect("the skill");
    }
    ah_extensions::provenance::ExtensionProvenance::known_publisher(
        ah_extensions::provenance::InstallSource::Marketplace,
        "fixtures",
        ah_extensions::load_extension(store.path().join("extensions/own"))
            .expect("a fixture Extension")
            .version_identity()
            .to_string(),
    )
    .write_to_store_dir(&store.path().join("extensions/own"))
    .expect("record a signed install");
    ah_extensions::provenance::ExtensionProvenance::local_unsigned()
        .write_to_store_dir(&store.path().join("extensions/vendor"))
        .expect("record an unsigned install");
    // SAFETY: nextest runs each test in a process of its own, and the server,
    // the only other reader, starts below.
    unsafe {
        std::env::set_var("AH_HOME", store.path());
    }

    let harness = spawn_server_placing(DeploymentMode::SingleUser, true).await;
    let owner = Auth::ApiKey(OWNER_KEY);
    enroll_executor(&harness.db, "third-party-executor", true).await;
    const VENDOR: Option<&str> = Some("[\"vendor\"] are third-party");
    // (case, the stored request, the Extension in the source's prompt, why not)
    for (name, stored, prompted, refused) in [
        ("task", json!({"with": ["vendor"]}), None, VENDOR),
        (
            "role",
            json!({"with": ["own"], "roles": {"reviewer": {"with": ["vendor"]}}}),
            None,
            VENDOR,
        ),
        ("gone", json!({"with": ["not-installed"]}), None, None),
        (
            "gone-without-network",
            json!({"with": ["not-installed"]}),
            None,
            Some("{\"not-installed\"} are not installed on this server"),
        ),
        (
            "unreadable",
            json!({"unreadable": "lost"}),
            None,
            Some("the stored request cannot be read"),
        ),
        ("own", json!({"with": ["own"]}), None, None),
        ("prompt", Value::Null, Some("vendor"), VENDOR),
        (
            "nobody-names",
            Value::Null,
            Some("own"),
            Some("[\"own\"] are third-party"),
        ),
        ("own-prompt", json!({"with": ["own"]}), Some("own"), None),
    ] {
        let (source, _) = import(&harness, &owner, &format!("native-{name}"), true).await;
        sqlx::query("UPDATE sessions SET runtime_config = ? WHERE id = ?")
            .bind(
                json!({
                    "extensions_request": stored,
                    "sandbox": (name == "gone-without-network").then(|| json!({"allow-network": false})),
                })
                .to_string(),
            )
            .bind(&source)
            .execute(harness.db.pool())
            .await
            .expect("give the source its task's request");
        if let Some(extension) = prompted {
            let mut snapshot: Value =
                serde_json::from_str(&recorded_snapshot_json("a prompt")).expect("the snapshot");
            // Of the task's own set: nobody limits that on an executor either.
            let version =
                json!({ "name": extension, "version": "1.0.0", "content_hash": "blake3:0" });
            snapshot["task_extensions"] = json!([version]);
            ah_local_db::PromptSnapshotStore::for_database(harness.db.as_ref())
                .record(&ah_local_db::StoredPromptSnapshot {
                    session_id: source.clone(),
                    org_id: ah_local_db::DEFAULT_TENANT_ID.to_string(),
                    role: "implementation".to_string(),
                    system_sha256: ah_prompt_assembly::sha256_hex("a prompt"),
                    snapshot: snapshot.to_string(),
                    created_at: chrono::Utc::now().timestamp_millis(),
                })
                .await
                .expect("record the source's prompt");
        }
        let continuation = uuid::Uuid::new_v4().to_string();
        let (status, response) = harness
            .post(
                &format!("/api/v1/sessions/{source}/continuations/launch"),
                &owner,
                &json!({"executor": "third-party-executor", "agent": "claude-code",
                        "prompt": "go on", "continuation_id": continuation}),
            )
            .await;
        let placed: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM hosted_executor_assignments WHERE session_id = ?",
        )
        .bind(&continuation)
        .fetch_one(harness.db.pool())
        .await
        .expect("count the placements");
        match refused {
            Some(why) => {
                assert_eq!(
                    status,
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "{name}: {response}"
                );
                let detail = response["detail"].as_str().unwrap_or_default();
                assert!(detail.contains(why), "{name}: {response}");
                assert_eq!(placed, 0, "{name}: nothing is placed");
            }
            None => {
                assert_eq!(status, StatusCode::ACCEPTED, "{name}: {response}");
                assert_eq!(placed, 1, "{name}: the continuation is placed");
            }
        }
    }
}
