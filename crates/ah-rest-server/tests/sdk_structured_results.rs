// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Structured results — `Task-Orchestration-SDK.md` §"Structured results", M15.
//!
//! A sub-session's useful output is rarely its transcript, and a Manager that
//! parses free text eventually mis-parses it — silently, and in the direction
//! that lets the loop proceed. These tests pin the mechanism that replaces the
//! parse: a session declares what it produced, the server validates it against
//! the shape the spawner declared, and a Manager READS the value instead of
//! recovering it from prose.
//!
//! Three properties carry the milestone and each has its own test here:
//!
//! 1. The `422` reaches the session **while it is still running**, so the agent
//!    repairs in the context that produced the output. A design that spawns a
//!    fresh repair session is different and worse — it has to reconstruct why
//!    the shape was wrong — so the test asserts both the live status and that no
//!    second session appeared.
//! 2. An exhausted repair budget terminates the session `failed` with reason
//!    `output_schema_unsatisfied`. NEVER `succeeded` with an absent result: a
//!    Manager reading `result == null` on a `succeeded` session cannot tell
//!    "produced nothing" from "produced garbage".
//! 3. `ask` with a schema validates before returning, and a provider that cannot
//!    comply comes back as a result carrying `error` — so a three-of-four
//!    fan-out is still a success that names the one that could not.
//!
//! No provider is reached: the fan-out is a scripted [`StubAskService`], per the
//! campaign test policy (M14).

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, OutputConfig, RepoConfig, RepoMode, RuntimeConfig,
    RuntimeType, SessionEvent, SessionStatus,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig,
    ask_service::StubAskService,
    dependencies::DefaultServerDependencies,
    models::SessionStore,
    output_schema::{FAILURE_REASON_LABEL, OUTPUT_SCHEMA_UNSATISFIED},
    sdk_auth::SdkTokenIssuer,
    state::AppState,
};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

struct RunningServer {
    base_url: String,
    sdk_issuer: Arc<SdkTokenIssuer>,
    session_store: Arc<dyn SessionStore>,
    handle: JoinHandle<()>,
}

impl RunningServer {
    fn api_url(&self, path: &str) -> String {
        format!("{}/api/v1{path}", self.base_url)
    }

    fn mint_sdk_token(&self, task_id: &str) -> String {
        self.sdk_issuer.mint_manager_token(task_id).expect("mint SDK token")
    }

    /// Put a session into `running`, as its executor would.
    ///
    /// The read-only test server runs no executor, so a spawned sub-session
    /// would otherwise sit at `queued` forever — and "the 422 reached a session
    /// that was still running" is the assertion this milestone turns on, so it
    /// must be literally true rather than approximated by "not yet terminal".
    async fn mark_running(&self, session_id: &str) {
        self.session_store
            .add_session_event(
                session_id,
                SessionEvent::status(
                    SessionStatus::Running,
                    chrono::Utc::now().timestamp_millis() as u64,
                ),
            )
            .await
            .expect("mark session running");
    }

    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

async fn start_server(
    temp: &Path,
    install: impl FnOnce(&mut AppState),
) -> anyhow::Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        api_key: None,
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone()).await?;
    let (mut state, _abort_handles) = deps.into_state_with_abort_handles();
    install(&mut state);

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
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy at {healthz}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    Ok(RunningServer {
        base_url,
        sdk_issuer,
        session_store,
        handle,
    })
}

async fn create_task(server: &RunningServer, workspace: &Path) -> anyhow::Result<String> {
    std::fs::create_dir_all(workspace)?;
    let request = CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "a campaign whose sub-sessions declare their output".to_string(),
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
    };
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let created: CreateTaskResponse = client.create_task(&request).await?;
    Ok(created.task_id)
}

/// The shape a reviewer's verdict must have — the M15 case in miniature.
fn verdict_schema() -> Value {
    json!({
        "type": "object",
        "required": ["verdict", "findings"],
        "properties": {
            "verdict": { "enum": ["clean", "findings"] },
            "findings": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["severity", "summary"],
                    "properties": {
                        "severity": { "enum": ["must-fix", "should-fix", "nit"] },
                        "summary": { "type": "string", "minLength": 1 }
                    }
                }
            }
        }
    })
}

async fn spawn_sub_session(
    http: &Client,
    server: &RunningServer,
    token: &str,
    task_id: &str,
    body: Value,
) -> anyhow::Result<Value> {
    let response = http
        .post(server.api_url(&format!("/tasks/{task_id}/sub-sessions")))
        .header("Authorization", format!("AhSdkToken {token}"))
        .json(&body)
        .send()
        .await?;
    let status = response.status();
    let text = response.text().await?;
    anyhow::ensure!(
        status == StatusCode::CREATED,
        "spawn failed with {status}: {text}"
    );
    Ok(serde_json::from_str(&text)?)
}

async fn submit_result(
    http: &Client,
    server: &RunningServer,
    token: &str,
    session_id: &str,
    body: Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let response = http
        .post(server.api_url(&format!("/sessions/{session_id}/result")))
        .header("Authorization", format!("AhSdkToken {token}"))
        .json(&body)
        .send()
        .await?;
    let status = response.status();
    let text = response.text().await?;
    let parsed = serde_json::from_str(&text).unwrap_or(Value::String(text));
    Ok((status, parsed))
}

async fn task_sessions(
    http: &Client,
    server: &RunningServer,
    task_id: &str,
) -> anyhow::Result<Vec<Value>> {
    let body: Value = http
        .get(server.api_url(&format!("/tasks/{task_id}/sessions")))
        .send()
        .await?
        .json()
        .await?;
    Ok(body["sessions"].as_array().cloned().unwrap_or_default())
}

fn session_by_id<'a>(sessions: &'a [Value], session_id: &str) -> &'a Value {
    sessions
        .iter()
        .find(|session| session["id"].as_str() == Some(session_id))
        .unwrap_or_else(|| panic!("session {session_id} is missing from the task's session list"))
}

async fn ask(
    http: &Client,
    server: &RunningServer,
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
    let text = response.text().await?;
    let parsed = serde_json::from_str(&text).unwrap_or(Value::String(text));
    Ok((status, parsed))
}

// ---------------------------------------------------------------------------
// submitResult
// ---------------------------------------------------------------------------

/// The repair round-trip: refused with paths, corrected, accepted — all inside
/// ONE session that never stopped running.
///
/// The `422`-then-`200` half is the ordinary part. What this test exists for is
/// the other two assertions: the session was `running` when the rejection
/// arrived, and the task's session COUNT did not move across the exchange. A
/// repair implemented by spawning a fresh session would satisfy the status codes
/// and fail both of those, which is exactly the silent design regression this
/// keeps out.
#[tokio::test]
async fn a_rejected_result_is_repaired_inside_the_still_running_session() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path(), |_| {}).await?;
    let http = Client::new();
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let token = server.mint_sdk_token(&task_id);

    let child = spawn_sub_session(
        &http,
        &server,
        &token,
        &task_id,
        json!({
            "role": "reviewer",
            "prompt": "review the bundle and report your verdict",
            "outputSchema": verdict_schema(),
        }),
    )
    .await?;
    let session_id = child["id"].as_str().expect("sub-session id").to_string();
    server.mark_running(&session_id).await;

    let sessions_before = task_sessions(&http, &server, &task_id).await?.len();

    // The shape a reviewer that "just wrote prose" would produce: the fields the
    // Manager reads are simply not there.
    let (status, rejected) = submit_result(
        &http,
        &server,
        &token,
        &session_id,
        json!({ "notes": "looks fine to me" }),
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "a non-conforming result must be refused: {rejected}"
    );
    assert_eq!(rejected["accepted"], json!(false));
    let errors = rejected["errors"].as_array().expect("per-path errors");
    assert!(
        !errors.is_empty(),
        "a 422 must name what failed: {rejected}"
    );
    assert!(
        errors.iter().all(|error| error["path"].is_string()
            && !error["message"].as_str().unwrap_or_default().is_empty()),
        "every error carries a path and a message: {rejected}"
    );
    let rendered = rejected.to_string();
    assert!(
        rendered.contains("verdict") && rendered.contains("findings"),
        "the errors must name the missing fields: {rejected}"
    );
    assert_eq!(
        rejected["attemptsRemaining"],
        json!(1),
        "the default budget is two, so one rejection leaves one: {rejected}"
    );

    // THE assertion: the session that produced the bad output is the one that
    // got the rejection, and it is still running.
    let sessions = task_sessions(&http, &server, &task_id).await?;
    assert_eq!(
        sessions.len(),
        sessions_before,
        "a repair must happen inside the failing session, not in a fresh one"
    );
    let live = session_by_id(&sessions, &session_id);
    assert_eq!(
        live["status"].as_str(),
        Some("running"),
        "the 422 must reach a session that is STILL RUNNING: {live}"
    );
    assert!(
        live.get("result").is_none() || live["result"].is_null(),
        "a refused result must not be readable: {live}"
    );

    // The same session repairs its own output.
    let corrected = json!({
        "verdict": "findings",
        "findings": [{ "severity": "must-fix", "summary": "the gate counts an absent verdict as clean" }]
    });
    let (status, accepted) =
        submit_result(&http, &server, &token, &session_id, corrected.clone()).await?;
    assert_eq!(status, StatusCode::OK, "the corrected result: {accepted}");
    assert_eq!(accepted["accepted"], json!(true));

    let sessions = task_sessions(&http, &server, &task_id).await?;
    assert_eq!(
        sessions.len(),
        sessions_before,
        "the repair spawned no session at any point"
    );
    let repaired = session_by_id(&sessions, &session_id);
    assert_eq!(
        repaired["result"], corrected,
        "SessionInfo.result carries the VALIDATED value: {repaired}"
    );
    assert_eq!(
        repaired["status"].as_str(),
        Some("running"),
        "a satisfied schema does not end the session: {repaired}"
    );

    server.stop().await;
    Ok(())
}

/// A repair budget that runs out FAILS the session, naming why.
///
/// The distinction this pins is the one M16's failure semantics later depend on:
/// never `succeeded` with an absent result. Both halves are asserted, because
/// "status is not succeeded" and "status is failed with this reason" are
/// different claims and a future implementation could satisfy only the first.
#[tokio::test]
async fn exhausted_repair_attempts_fail_the_session_rather_than_succeeding_empty()
-> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path(), |_| {}).await?;
    let http = Client::new();
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let token = server.mint_sdk_token(&task_id);

    let child = spawn_sub_session(
        &http,
        &server,
        &token,
        &task_id,
        json!({
            "role": "reviewer",
            "prompt": "review the bundle and report your verdict",
            "outputSchema": verdict_schema(),
            "outputRepairAttempts": 2,
        }),
    )
    .await?;
    let session_id = child["id"].as_str().expect("sub-session id").to_string();
    server.mark_running(&session_id).await;

    let garbage = json!({ "verdict": "definitely not one of the allowed values" });

    let (status, first) =
        submit_result(&http, &server, &token, &session_id, garbage.clone()).await?;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(first["attemptsRemaining"], json!(1));
    assert_eq!(
        session_by_id(&task_sessions(&http, &server, &task_id).await?, &session_id)["status"]
            .as_str(),
        Some("running"),
        "the budget is not spent yet, so the session keeps running"
    );

    let (status, second) =
        submit_result(&http, &server, &token, &session_id, garbage.clone()).await?;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        second["attemptsRemaining"],
        json!(0),
        "the budget is spent: {second}"
    );

    let sessions = task_sessions(&http, &server, &task_id).await?;
    let dead = session_by_id(&sessions, &session_id);
    assert_eq!(
        dead["status"].as_str(),
        Some("failed"),
        "an unsatisfied schema is a FAILURE: {dead}"
    );
    assert_ne!(
        dead["status"].as_str(),
        Some("completed"),
        "never succeeded-with-nothing: {dead}"
    );
    assert!(
        dead.get("result").is_none() || dead["result"].is_null(),
        "a failed session's result is null: {dead}"
    );
    assert_eq!(
        dead["labels"][FAILURE_REASON_LABEL].as_str(),
        Some(OUTPUT_SCHEMA_UNSATISFIED),
        "the failure names its reason: {dead}"
    );

    // And the verdict is final. A session that could submit a conforming body
    // AFTER it was failed would clear its own failure reason and turn "never
    // satisfied its schema" back into a clean record — the exact distinction
    // M16's failure semantics rest on.
    let (status, late) = submit_result(
        &http,
        &server,
        &token,
        &session_id,
        json!({ "verdict": "clean", "findings": [] }),
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a finished session must not still be writing results: {late}"
    );
    let sessions = task_sessions(&http, &server, &task_id).await?;
    let still_dead = session_by_id(&sessions, &session_id);
    assert_eq!(
        still_dead["status"].as_str(),
        Some("failed"),
        "{still_dead}"
    );
    assert_eq!(
        still_dead["labels"][FAILURE_REASON_LABEL].as_str(),
        Some(OUTPUT_SCHEMA_UNSATISFIED),
        "the reason must survive a late submission: {still_dead}"
    );

    server.stop().await;
    Ok(())
}

/// A session spawned WITHOUT a schema still has somewhere to put its answer.
///
/// The point of the milestone is that a Manager reads a field rather than
/// parsing prose. That holds even when nobody declared a shape — there is just
/// nothing to validate against.
#[tokio::test]
async fn a_session_without_a_declared_schema_still_records_its_result() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path(), |_| {}).await?;
    let http = Client::new();
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let token = server.mint_sdk_token(&task_id);

    let child = spawn_sub_session(
        &http,
        &server,
        &token,
        &task_id,
        json!({ "role": "research", "prompt": "find the prior art" }),
    )
    .await?;
    let session_id = child["id"].as_str().expect("sub-session id").to_string();
    server.mark_running(&session_id).await;

    let answer = json!({ "claims": ["one", "two"] });
    let (status, body) = submit_result(&http, &server, &token, &session_id, answer.clone()).await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    let sessions = task_sessions(&http, &server, &task_id).await?;
    assert_eq!(session_by_id(&sessions, &session_id)["result"], answer);

    server.stop().await;
    Ok(())
}

/// A schema the server cannot compile is refused at DECLARATION time.
#[tokio::test]
async fn an_uncompilable_output_schema_is_refused_at_spawn() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path(), |_| {}).await?;
    let http = Client::new();
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let token = server.mint_sdk_token(&task_id);

    let response = http
        .post(server.api_url(&format!("/tasks/{task_id}/sub-sessions")))
        .header("Authorization", format!("AhSdkToken {token}"))
        .json(&json!({
            "role": "reviewer",
            "prompt": "review",
            "outputSchema": { "type": "a-type-that-does-not-exist" },
        }))
        .send()
        .await?;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    server.stop().await;
    Ok(())
}

// ---------------------------------------------------------------------------
// ask with a schema
// ---------------------------------------------------------------------------

fn triage_schema() -> Value {
    json!({
        "type": "object",
        "required": ["category", "confidence"],
        "properties": {
            "category": { "enum": ["flake", "regression", "infra"] },
            "confidence": { "type": "number", "minimum": 0, "maximum": 1 }
        }
    })
}

/// Three scripted providers, one per outcome the milestone names, in ONE
/// fan-out: in-shape, out-of-shape-then-repaired, and never-in-shape.
///
/// Running them together rather than in three tests is deliberate — it is what
/// proves the fan-out contract holds under mixed outcomes. Two providers
/// answering in shape while a third cannot is a SUCCESS that names the third,
/// not a thrown call, and only a mixed fan-out can show that.
///
/// The script is keyed by PROVIDER, never by arrival order: a repair re-asks one
/// provider while its siblings are already finished, so an ordinal script would
/// answer whichever request happened to land next
/// (`E2E-Orchestration-SDK-Testing-Design.md` §"The determinism rule").
#[tokio::test]
async fn ask_with_a_schema_validates_repairs_and_reports_the_provider_that_cannot()
-> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let engine = StubAskService::scripted(vec![
        // In shape on the first turn.
        (
            "in-shape",
            vec![r#"{"category": "flake", "confidence": 0.9}"#],
        ),
        // Out of shape, then repaired once the errors come back.
        (
            "repairs",
            vec![
                r#"Sure! I'd say {"category": "cosmic-ray", "confidence": 4} — hope that helps."#,
                "```json\n{\"category\": \"regression\", \"confidence\": 0.4}\n```",
            ],
        ),
        // Never in shape: the last scripted turn repeats, so this provider
        // cannot comply however many times it is asked.
        ("never", vec!["I don't do JSON, sorry."]),
    ]);
    let installed = Arc::clone(&engine);
    let server = start_server(temp.path(), move |state| {
        state.ask_service = installed;
    })
    .await?;
    let http = Client::new();
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let token = server.mint_sdk_token(&task_id);

    let (status, body) = ask(
        &http,
        &server,
        &token,
        json!({
            "prompt": "Classify this failure.",
            "schema": triage_schema(),
        }),
    )
    .await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "a provider that cannot satisfy the schema is a RESULT, not a thrown call: {body}"
    );

    let results = body["results"].as_array().expect("fan-out results");
    let by_provider = |name: &str| {
        results
            .iter()
            .find(|result| result["provider"].as_str() == Some(name))
            .unwrap_or_else(|| panic!("no result for {name}: {body}"))
    };

    let in_shape = by_provider("in-shape");
    assert!(in_shape["error"].is_null(), "{in_shape}");
    assert_eq!(in_shape["value"]["category"], json!("flake"));
    assert_eq!(in_shape["value"]["confidence"], json!(0.9));

    let repaired = by_provider("repairs");
    assert!(
        repaired["error"].is_null(),
        "a provider that repaired its answer is not an error: {repaired}"
    );
    assert_eq!(
        repaired["value"]["category"],
        json!("regression"),
        "the REPAIRED answer is the one returned: {repaired}"
    );

    let never = by_provider("never");
    assert!(
        never["error"].as_str().is_some_and(|error| !error.is_empty()),
        "a provider that cannot satisfy the schema carries `error`: {never}"
    );
    assert!(never["value"].is_null(), "and carries no value: {never}");

    // The repair fed the validator's own words back, rather than a summary: a
    // model told "that was wrong" cannot act; a model told which path and why
    // can. Same shape as M9's voice-lint repair.
    let prompts = engine.prompts().await;
    let repair_prompt = prompts
        .iter()
        .find(|prompt| prompt.contains("did not satisfy") && prompt.contains("cosmic-ray"))
        .unwrap_or_else(|| panic!("no repair prompt quoted the bad answer: {prompts:#?}"));
    assert!(
        repair_prompt.contains("/category") && repair_prompt.contains("/confidence"),
        "the repair names every failing path: {repair_prompt}"
    );

    // The provider that could not comply was re-asked its OWN budget of times
    // and then reported — not silently dropped, and not retried forever.
    let never_repairs = prompts
        .iter()
        .filter(|prompt| prompt.contains("did not satisfy") && prompt.contains("I don't do JSON"))
        .count();
    assert_eq!(
        never_repairs, 2,
        "the default repair budget is two: {prompts:#?}"
    );

    server.stop().await;
    Ok(())
}

/// The schema is a parsing contract, not a capability.
///
/// It must not change which providers an ask reaches. Asserted because a schema
/// implemented by "route schema'd asks to the one provider that does structured
/// output" would pass every shape assertion above while silently narrowing the
/// fan-out — and reviewer independence is built on the fan-out's width.
#[tokio::test]
async fn a_schema_does_not_narrow_the_fan_out() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let engine = StubAskService::scripted(vec![
        ("alpha", vec![r#"{"category": "flake", "confidence": 0.1}"#]),
        ("beta", vec![r#"{"category": "infra", "confidence": 0.2}"#]),
        (
            "gamma",
            vec![r#"{"category": "regression", "confidence": 0.3}"#],
        ),
    ]);
    let installed = Arc::clone(&engine);
    let server = start_server(temp.path(), move |state| {
        state.ask_service = installed;
    })
    .await?;
    let http = Client::new();
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let token = server.mint_sdk_token(&task_id);

    let (_, unschemad) = ask(&http, &server, &token, json!({ "prompt": "Classify." })).await?;
    let (_, schemad) = ask(
        &http,
        &server,
        &token,
        json!({ "prompt": "Classify.", "schema": triage_schema() }),
    )
    .await?;

    let providers = |body: &Value| {
        let mut names = body["results"]
            .as_array()
            .expect("results")
            .iter()
            .filter_map(|result| result["provider"].as_str().map(str::to_string))
            .collect::<Vec<_>>();
        names.sort();
        names
    };
    assert_eq!(
        providers(&schemad),
        providers(&unschemad),
        "a schema constrains the ANSWER's shape and nothing else"
    );
    // Without a schema there is nothing to have validated, so `value` is absent
    // rather than null — a null there would read as "validated to nothing".
    assert!(
        unschemad["results"]
            .as_array()
            .expect("results")
            .iter()
            .all(|result| result["value"].is_null()),
        "{unschemad}"
    );

    server.stop().await;
    Ok(())
}

/// An `ask` schema the server cannot compile is refused before any provider is
/// reached — so the caller is not billed for their own mistake.
#[tokio::test]
async fn an_uncompilable_ask_schema_is_refused_before_the_fan_out() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let engine = StubAskService::answering("never asked");
    let installed = Arc::clone(&engine);
    let server = start_server(temp.path(), move |state| {
        state.ask_service = installed;
    })
    .await?;
    let http = Client::new();
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let token = server.mint_sdk_token(&task_id);

    let (status, _) = ask(
        &http,
        &server,
        &token,
        json!({ "prompt": "Classify.", "schema": { "type": "not-a-type" } }),
    )
    .await?;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        engine.prompts().await.is_empty(),
        "no provider may be reached with a schema the server cannot evaluate"
    );

    server.stop().await;
    Ok(())
}

/// `ask` and `submitResult` share ONE validator, so they agree.
///
/// Two validators pinned to different dialects would disagree about the same
/// document: an answer `ask` accepted could be refused verbatim by
/// `submitResult`, and a loop author would have no way to tell which was wrong.
/// The assertion is on the ERRORS, not merely on accept/reject — the same paths
/// in the same vocabulary is what "one validator" means in practice.
#[tokio::test]
async fn ask_and_submit_result_reject_the_same_document_the_same_way() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let bad = r#"{"category": "cosmic-ray", "confidence": 4}"#;
    let engine = StubAskService::scripted(vec![("solo", vec![bad])]);
    let installed = Arc::clone(&engine);
    let server = start_server(temp.path(), move |state| {
        state.ask_service = installed;
    })
    .await?;
    let http = Client::new();
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let token = server.mint_sdk_token(&task_id);

    let (_, asked) = ask(
        &http,
        &server,
        &token,
        json!({
            "prompt": "Classify.",
            "schema": triage_schema(),
            "schemaRepairAttempts": 0,
        }),
    )
    .await?;
    let ask_error = asked["results"][0]["error"]
        .as_str()
        .unwrap_or_else(|| panic!("the provider could not comply: {asked}"))
        .to_string();

    let child = spawn_sub_session(
        &http,
        &server,
        &token,
        &task_id,
        json!({
            "role": "reviewer",
            "prompt": "classify",
            "outputSchema": triage_schema(),
        }),
    )
    .await?;
    let session_id = child["id"].as_str().expect("id").to_string();
    server.mark_running(&session_id).await;
    let (status, rejected) = submit_result(
        &http,
        &server,
        &token,
        &session_id,
        serde_json::from_str(bad)?,
    )
    .await?;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    for error in rejected["errors"].as_array().expect("errors") {
        let path = error["path"].as_str().expect("path");
        let message = error["message"].as_str().expect("message");
        assert!(
            ask_error.contains(path) && ask_error.contains(message),
            "the two surfaces disagree about the same document.\n\
             submitResult said: {path}: {message}\n\
             ask said: {ask_error}"
        );
    }

    server.stop().await;
    Ok(())
}

/// The session claim narrows `submitResult` (`Task-Orchestration-SDK.md`
/// §"submitResult"): a token minted for one session's launch writes that
/// session's result and no other session's of the same task, which keeps its
/// own result. The Manager's token, which names no session, still writes any.
#[tokio::test]
async fn a_token_naming_a_session_submits_only_that_sessions_result() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let server = start_server(temp.path(), |_| {}).await?;
    let http = Client::new();
    let task_id = create_task(&server, &temp.path().join("workspace")).await?;
    let manager = server.mint_sdk_token(&task_id);

    let mut children = Vec::new();
    for prompt in ["the first part", "the second part"] {
        let child = spawn_sub_session(
            &http,
            &server,
            &manager,
            &task_id,
            json!({ "role": "research", "prompt": prompt }),
        )
        .await?;
        let id = child["id"].as_str().expect("sub-session id").to_string();
        server.mark_running(&id).await;
        children.push(id);
    }
    let (own, other) = (&children[0], &children[1]);
    let own_token = server
        .sdk_issuer
        .mint_session_launch_token(&task_id, None, own)
        .expect("mint a session-launch token");

    let (status, body) = submit_result(
        &http,
        &server,
        &own_token,
        other,
        json!({ "claims": ["elsewhere"] }),
    )
    .await?;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let sessions = task_sessions(&http, &server, &task_id).await?;
    assert_eq!(
        session_by_id(&sessions, other)["result"],
        Value::Null,
        "the other session's result is untouched"
    );

    let answer = json!({ "claims": ["mine"] });
    let (status, body) = submit_result(&http, &server, &own_token, own, answer.clone()).await?;
    assert_eq!(status, StatusCode::OK, "{body}");

    let theirs = json!({ "claims": ["theirs"] });
    let (status, body) = submit_result(&http, &server, &manager, other, theirs.clone()).await?;
    assert_eq!(
        status,
        StatusCode::OK,
        "the Manager's token is unchanged: {body}"
    );

    let sessions = task_sessions(&http, &server, &task_id).await?;
    assert_eq!(session_by_id(&sessions, own)["result"], answer);
    assert_eq!(session_by_id(&sessions, other)["result"], theirs);

    server.stop().await;
    Ok(())
}
