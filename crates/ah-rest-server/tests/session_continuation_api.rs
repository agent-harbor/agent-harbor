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
    spawn_server_placing(mode, false).await
}

/// [`spawn_server`], optionally placing sessions on enrolled executors
/// (`platform.byo_executor_enabled`), which `continuations/launch` requires.
async fn spawn_server_placing(mode: DeploymentMode, byo_executor_enabled: bool) -> Harness {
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
    let mut config = config;
    config.platform.byo_executor_enabled = byo_executor_enabled;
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
