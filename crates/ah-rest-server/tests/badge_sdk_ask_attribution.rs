// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Public-Telemetry-Badges **M1** verification: a deep-research ask made
//! through `POST /api/v1/ask` (the SDK's `ask()`) is attributed to the
//! session whose launch its SDK token was minted for
//! (`specs/Public-Telemetry-Badges.md` § "Deep research briefs";
//! `specs/Task-Orchestration-SDK.md` § "Authentication and scope", "The
//! session claim").
//!
//! The production path end to end: a real in-process REST server over a real
//! SQLite database, the real `DatabaseSessionStore` writing a real
//! `events.ahr` per session, tasks and sessions created over REST, and SDK
//! tokens minted and verified by the server's own `SdkTokenIssuer` (HS256).
//!
//! One substitution, justified: the ask engine is the crate's
//! `StubAskService`. The real engine drives provider browsers and agent CLIs
//! with live accounts, which a test cannot reach; the stub returns a fixed
//! answer, which is exactly what these tests need to know the brief text and
//! so check it never reaches a recorded frame. Everything this milestone
//! adds — the claim, its verification, the tenant/task re-check and the event
//! recording — runs unmodified.
//!
//! Each test writes its full log to a per-test file under
//! `target/test-logs/`, whose path is printed only when an assertion fails.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, DeepResearchProvider, OutputConfig, RepoConfig, RepoMode, RuntimeConfig,
    RuntimeType, SessionEvent,
};
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig,
    ahr_events::{events_ahr_path, reconstruct_session_events},
    ask_service::StubAskService,
    dependencies::DefaultServerDependencies,
    models::SessionStore,
    sdk_auth::SdkTokenIssuer,
};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use reqwest::{Client, StatusCode};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::task::JoinHandle;

#[path = "common/failure_log.rs"]
mod failure_log;
use failure_log::FailureLog;

/// The answer the stub engine returns: the brief. It must never appear in
/// any recorded frame or in the database.
const BRIEF: &str = "PRIVATE-BRIEF: the acme roadmap ships the widget in Q3";

/// The SDK signing secret every server here uses, so a test can also sign a
/// token in the pre-claim shape.
const SDK_SECRET: &[u8] = b"badge-sdk-ask-attribution-test-secret-32b";

const JWT_SECRET: &str = "badge-sdk-ask-attribution-jwt-secret";
const TENANT_A: &str = "123e4567-e89b-12d3-a456-426614174000";
const TENANT_B: &str = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";

struct RunningServer {
    base_url: String,
    sdk_issuer: Arc<SdkTokenIssuer>,
    session_store: Arc<dyn SessionStore>,
    recordings: std::path::PathBuf,
    database: std::path::PathBuf,
    handle: JoinHandle<()>,
}

impl RunningServer {
    fn api_url(&self, path: &str) -> String {
        format!("{}/api/v1{path}", self.base_url)
    }

    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

/// Start a server whose ask engine answers [`BRIEF`] and whose events are
/// written in full to both SQLite and `events.ahr` (`Hybrid`).
async fn start_server(temp: &Path, multi_tenant: bool) -> anyhow::Result<RunningServer> {
    let recordings = temp.join("recordings");
    let database = temp.join("rest.sqlite");
    let mut config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: database.to_string_lossy().to_string(),
        recordings_dir: Some(recordings.clone()),
        event_storage_policy: ah_core::EventStoragePolicy::Hybrid,
        enable_cors: true,
        ..ServerConfig::default()
    };
    if multi_tenant {
        config.deployment_mode = DeploymentMode::MultiTenant;
        config.jwt_secret = Some(JWT_SECRET.to_string());
    }
    let deps = DefaultServerDependencies::new_read_only(config.clone()).await?;
    let (mut state, _abort_handles) = deps.into_state_with_abort_handles();
    state.ask_service = StubAskService::answering(BRIEF);
    state.sdk_tokens = Arc::new(SdkTokenIssuer::with_secret(SDK_SECRET.to_vec()));

    let sdk_issuer = Arc::clone(&state.sdk_tokens);
    let session_store = Arc::clone(&state.session_store);
    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let base_url = format!("http://{}", bound.local_addr());
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });

    let http = Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = http.get(&healthz).send().await {
            if response.status().is_success() {
                break;
            }
        }
        anyhow::ensure!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy at {healthz}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    Ok(RunningServer {
        base_url,
        sdk_issuer,
        session_store,
        recordings,
        database,
        handle,
    })
}

fn task_request(workspace: &Path, org_id: Option<&str>) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: org_id.map(str::to_string),
        project_id: None,
        prompt: "research the design space".to_string(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: Some(workspace.to_string_lossy().to_string()),
        working_copy_mode: Some("in_place".to_string()),
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("Claude Sonnet".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

/// The REST JWT a multi-tenant server accepts for `org_id`.
fn tenant_jwt(org_id: &str) -> String {
    #[derive(Serialize)]
    struct Claims<'a> {
        sub: &'a str,
        exp: usize,
        org_id: &'a str,
        project_id: Option<String>,
        roles: Vec<String>,
    }
    encode(
        &Header::default(),
        &Claims {
            sub: "badge-test-user",
            exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
            org_id,
            project_id: None,
            roles: vec!["operator".to_string()],
        },
        &EncodingKey::from_secret(JWT_SECRET.as_bytes()),
    )
    .expect("encode JWT")
}

/// Create a task over REST (bearer `jwt` on a multi-tenant server) and
/// return its id and its first session's id.
async fn create_task(
    http: &Client,
    server: &RunningServer,
    log: &mut FailureLog,
    workspace: &Path,
    tenant: Option<&str>,
) -> anyhow::Result<(String, String)> {
    std::fs::create_dir_all(workspace)?;
    let mut request = http.post(server.api_url("/tasks")).json(&task_request(workspace, tenant));
    if let Some(org_id) = tenant {
        request = request.header("Authorization", format!("Bearer {}", tenant_jwt(org_id)));
    }
    let response = request.send().await?;
    let status = response.status();
    let body: Value = response.json().await?;
    log.record(format_args!("create task ({tenant:?}): {status} {body}"));
    anyhow::ensure!(
        status == StatusCode::CREATED,
        "task creation failed: {body}"
    );
    let task_id = body["task_id"].as_str().expect("task id").to_string();
    let session_id = body["session_ids"][0].as_str().expect("a session id").to_string();
    Ok((task_id, session_id))
}

async fn ask(
    http: &Client,
    server: &RunningServer,
    log: &mut FailureLog,
    token: &str,
    body: Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let response = http
        .post(server.api_url("/ask"))
        .header("Authorization", format!("AhSdkToken {token}"))
        .json(&body)
        .send()
        .await?;
    let status = response.status();
    let body: Value = response.json().await?;
    log.record(format_args!("ask: {status} {body}"));
    Ok((status, body))
}

/// The `SessionDeepResearchCompleted` events of `session_id`, from its
/// `events.ahr` and from the durable log; asserts the two agree.
async fn deep_research_events(
    server: &RunningServer,
    log: &mut FailureLog,
    session_id: &str,
) -> anyhow::Result<Vec<SessionEvent>> {
    let is_brief =
        |event: &SessionEvent| matches!(event, SessionEvent::SessionDeepResearchCompleted(_));
    let ahr = events_ahr_path(&server.recordings, session_id);
    let from_ahr: Vec<SessionEvent> = if ahr.exists() {
        reconstruct_session_events(&ahr)?.into_iter().filter(is_brief).collect()
    } else {
        Vec::new()
    };
    let durable: Vec<SessionEvent> = server
        .session_store
        .get_session_events(session_id)
        .await?
        .into_iter()
        .filter(is_brief)
        .collect();
    log.record(format_args!(
        "session {session_id}: events.ahr {from_ahr:?}; durable {durable:?}"
    ));
    anyhow::ensure!(
        serde_json::to_value(&from_ahr)? == serde_json::to_value(&durable)?,
        "events.ahr and the durable log disagree for {session_id}"
    );
    Ok(from_ahr)
}

/// The brief text appears nowhere on disk the server wrote: the database
/// directory is walked whole, so SQLite's `-wal` / `-shm` sidecars (where a
/// fresh write lives before a checkpoint) are read as well as the recordings.
fn assert_brief_nowhere_on_disk(server: &RunningServer) {
    let needle = b"PRIVATE-BRIEF";
    let root = server.database.parent().expect("the database has a directory");
    let files = walk(root);
    assert!(
        files.contains(&server.database),
        "the walk must cover the database file itself"
    );
    assert!(
        files.iter().any(|path| path.starts_with(&server.recordings)),
        "the walk must cover the recordings"
    );
    for path in files {
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        assert!(
            !bytes.windows(needle.len()).any(|window| window == needle),
            "the brief text reached {}",
            path.display()
        );
    }
}

fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk(&path));
        } else {
            out.push(path);
        }
    }
    out
}

#[tokio::test]
async fn sdk_deep_research_ask_is_attributed_to_the_token_s_session() -> anyhow::Result<()> {
    let mut log = FailureLog::new("ah-rest-server", "badge-sdk-ask-attributed");
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path(), false).await?;
    let http = Client::new();
    let (task_id, session_id) =
        create_task(&http, &server, &mut log, &temp.path().join("ws"), None).await?;

    // The token a session's launch is given (the production minters call
    // this for the executor's anchor session and a placed manager harness).
    let token = server.sdk_issuer.mint_session_launch_token(&task_id, None, &session_id)?;
    let (status, body) = ask(
        &http,
        &server,
        &mut log,
        &token,
        json!({"prompt": "Survey the field", "service": "chatgpt", "modality": "deep-research"}),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["results"][0]["content"], BRIEF,
        "the caller still gets the brief"
    );

    let events = deep_research_events(&server, &mut log, &session_id).await?;
    assert_eq!(events.len(), 1, "exactly one brief event: {events:?}");
    let SessionEvent::SessionDeepResearchCompleted(event) = &events[0] else {
        unreachable!("filtered above");
    };
    assert_eq!(event.session_id, session_id.as_bytes());
    assert_eq!(event.provider, DeepResearchProvider::ChatgptPro);
    assert_eq!(
        event.brief_id,
        ah_badge_attribution::research::brief_id(BRIEF).as_bytes(),
        "brief_id is SHA256(\"ah-badge-brief-v1:\" || brief), as `ah ask` computes it"
    );
    let encoded = serde_json::to_string(&events)?;
    assert!(
        !encoded.contains("PRIVATE-BRIEF"),
        "the frame carries the brief: {encoded}"
    );
    assert_brief_nowhere_on_disk(&server);

    // No other session of the task got one (the ask's own booking session
    // included).
    for other in server
        .session_store
        .list_sessions_for_tenant(
            &ah_rest_api_contract::FilterQuery {
                task_id: Some(task_id.clone()),
                ..Default::default()
            },
            ah_local_db::DEFAULT_TENANT_ID,
            false,
        )
        .await?
        .into_iter()
        .filter(|session| session.id != session_id)
    {
        assert!(
            deep_research_events(&server, &mut log, &other.id).await?.is_empty(),
            "session {} got a brief it did not make",
            other.id
        );
    }

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn a_token_without_the_claim_and_a_non_deep_research_ask_record_nothing() -> anyhow::Result<()>
{
    let mut log = FailureLog::new("ah-rest-server", "badge-sdk-ask-unattributed");
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path(), false).await?;
    let http = Client::new();
    let (task_id, session_id) =
        create_task(&http, &server, &mut log, &temp.path().join("ws"), None).await?;

    // The token `ah exec`'s workflow loop gets (`POST /tasks/{id}/sdk-token`):
    // no session claim, so a deep-research ask records nothing.
    let minted: Value = http
        .post(server.api_url(&format!("/tasks/{task_id}/sdk-token")))
        .json(&json!({}))
        .send()
        .await?
        .json()
        .await?;
    let unclaimed = minted["token"].as_str().expect("a minted token").to_string();
    let (status, body) = ask(
        &http,
        &server,
        &mut log,
        &unclaimed,
        json!({"prompt": "Survey the field", "service": "gemini"}),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    // A session-claimed token, but the ask is not deep research.
    let claimed = server.sdk_issuer.mint_session_launch_token(&task_id, None, &session_id)?;
    for modality in ["instant", "deep-think"] {
        let (status, body) = ask(
            &http,
            &server,
            &mut log,
            &claimed,
            json!({"prompt": "Quick question", "service": "chatgpt", "modality": modality}),
        )
        .await?;
        assert_eq!(status, StatusCode::OK, "{modality}: {body}");
    }

    assert!(
        deep_research_events(&server, &mut log, &session_id).await?.is_empty(),
        "nothing may be attributed"
    );
    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn a_claim_naming_another_task_s_session_records_nothing_and_the_ask_succeeds()
-> anyhow::Result<()> {
    let mut log = FailureLog::new("ah-rest-server", "badge-sdk-ask-other-task");
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path(), false).await?;
    let http = Client::new();
    let (task_a, session_a) =
        create_task(&http, &server, &mut log, &temp.path().join("a"), None).await?;
    let (_task_b, session_b) =
        create_task(&http, &server, &mut log, &temp.path().join("b"), None).await?;

    // A validly signed token of task A whose claim names task B's session.
    let token = server.sdk_issuer.mint_session_launch_token(&task_a, None, &session_b)?;
    let (status, body) = ask(
        &http,
        &server,
        &mut log,
        &token,
        json!({"prompt": "Survey the field", "service": "claude"}),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "the ask still succeeds: {body}");
    assert_eq!(body["results"][0]["content"], BRIEF);

    for session in [&session_a, &session_b] {
        assert!(
            deep_research_events(&server, &mut log, session).await?.is_empty(),
            "session {session} must get nothing"
        );
    }
    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn a_claim_naming_another_tenant_s_session_records_nothing_and_the_ask_succeeds()
-> anyhow::Result<()> {
    let mut log = FailureLog::new("ah-rest-server", "badge-sdk-ask-other-tenant");
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path(), true).await?;
    let http = Client::new();
    let (task_a, session_a) = create_task(
        &http,
        &server,
        &mut log,
        &temp.path().join("a"),
        Some(TENANT_A),
    )
    .await?;
    let (_task_b, session_b) = create_task(
        &http,
        &server,
        &mut log,
        &temp.path().join("b"),
        Some(TENANT_B),
    )
    .await?;

    // Control: the same tenant's own session is attributed, so the refusal
    // below is the tenant check and not a multi-tenant server recording
    // nothing at all.
    let own = server
        .sdk_issuer
        .mint_session_launch_token(&task_a, Some(TENANT_A), &session_a)?;
    let (status, body) = ask(
        &http,
        &server,
        &mut log,
        &own,
        json!({"prompt": "Survey the field", "service": "perplexity"}),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    let attributed = deep_research_events(&server, &mut log, &session_a).await?;
    assert_eq!(attributed.len(), 1, "control: {attributed:?}");

    // Tenant A's token claiming tenant B's session.
    let foreign =
        server
            .sdk_issuer
            .mint_session_launch_token(&task_a, Some(TENANT_A), &session_b)?;
    let (status, body) = ask(
        &http,
        &server,
        &mut log,
        &foreign,
        json!({"prompt": "Survey the field again", "service": "perplexity"}),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "the ask still succeeds: {body}");
    assert!(
        deep_research_events(&server, &mut log, &session_b).await?.is_empty(),
        "another tenant's session must get nothing"
    );
    assert_eq!(
        deep_research_events(&server, &mut log, &session_a).await?.len(),
        1,
        "and the claim is not redirected to the caller's own session"
    );
    server.stop().await;
    Ok(())
}

/// The claims of an SDK token as they were before the session claim existed.
#[derive(Serialize)]
struct PreClaimSdkToken<'a> {
    sub: String,
    exp: usize,
    scope: &'a str,
    #[serde(rename = "taskId")]
    task_id: &'a str,
    role: &'a str,
}

#[tokio::test]
async fn a_token_minted_before_the_claim_existed_still_verifies_and_asks() -> anyhow::Result<()> {
    let mut log = FailureLog::new("ah-rest-server", "badge-sdk-ask-old-token");
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path(), false).await?;
    let http = Client::new();
    let (task_id, session_id) =
        create_task(&http, &server, &mut log, &temp.path().join("ws"), None).await?;

    let old = encode(
        &Header::new(Algorithm::HS256),
        &PreClaimSdkToken {
            sub: format!("manager:{task_id}"),
            exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
            scope: "sdk",
            task_id: &task_id,
            role: "manager",
        },
        &EncodingKey::from_secret(SDK_SECRET),
    )?;
    let claims = server.sdk_issuer.validate(&old)?;
    assert_eq!(claims.task_id, task_id);
    assert_eq!(claims.session_id, None, "an old token has no session claim");

    let (status, body) = ask(
        &http,
        &server,
        &mut log,
        &old,
        json!({"prompt": "Survey the field", "service": "chatgpt"}),
    )
    .await?;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(deep_research_events(&server, &mut log, &session_id).await?.is_empty());
    server.stop().await;
    Ok(())
}

#[test]
fn the_session_claim_is_signed_like_every_other_claim() {
    use base64::Engine as _;
    let issuer = SdkTokenIssuer::with_secret(SDK_SECRET.to_vec());
    let token = issuer
        .mint_session_launch_token("task-1", Some(TENANT_A), "session-1")
        .expect("mint");
    let claims = issuer.validate(&token).expect("verifies");
    assert_eq!(claims.session_id.as_deref(), Some("session-1"));
    assert_eq!(claims.task_id, "task-1");
    assert_eq!(claims.role, "manager");

    // Rewrite the payload's session claim without re-signing: refused.
    let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let parts: Vec<&str> = token.split('.').collect();
    assert_eq!(parts.len(), 3);
    let payload = String::from_utf8(engine.decode(parts[1]).expect("payload")).expect("utf8");
    assert!(payload.contains("\"sessionId\":\"session-1\""), "{payload}");
    let forged_payload = engine.encode(payload.replace("session-1", "session-2"));
    let forged = format!("{}.{forged_payload}.{}", parts[0], parts[2]);
    assert!(
        issuer.validate(&forged).is_err(),
        "a rewritten claim must not verify"
    );

    // Every other minter leaves the claim off.
    let manager = issuer.mint_manager_token_for_tenant("task-1", Some(TENANT_A)).expect("mint");
    assert_eq!(
        issuer.validate(&manager).expect("verifies").session_id,
        None
    );
    let operation = issuer
        .mint_operation_token("task-1", "manager", Some(TENANT_A), "op-1")
        .expect("mint");
    assert_eq!(
        issuer.validate(&operation).expect("verifies").session_id,
        None
    );
    assert!(issuer.mint_session_launch_token("task-1", None, " ").is_err());
}
