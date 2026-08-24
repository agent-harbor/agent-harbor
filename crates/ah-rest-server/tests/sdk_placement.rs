// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Work declares what it needs; the server places it — M19,
//! `Task-Orchestration-SDK.md` §"Requirements, not resources".
//!
//! Every placement case here is a PAIR, and the second half is the milestone.
//! "A node requiring `os.windows` lands on the Windows executor" alone would
//! pass in a tree that ignored `requires` entirely and placed everything on the
//! first host it found. What distinguishes a real matcher from that is the
//! other half: the same node on a fleet with no Windows executor FAILS, naming
//! `os.windows`. That failure is what today's silent mis-placement looks like
//! once it is fixed, so it is asserted rather than assumed.
//!
//! No provider, executor or agent is reached (campaign test policy, M14). The
//! server is `DefaultServerDependencies::new_read_only`; the `executor_features`
//! table is seeded directly, which is the same thing an enrolled executor's
//! `Hello` writes, and sessions are driven by pushing status EVENTS.

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::ExecutorFeaturesStore;
use ah_rest_api_contract::{
    CreateTaskRequest, CreateTaskResponse, OutputConfig, RepoConfig, RepoMode, RuntimeConfig,
    RuntimeType,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, sdk_auth::SdkTokenIssuer,
};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

struct RunningServer {
    base_url: String,
    sdk_issuer: Arc<SdkTokenIssuer>,
    handle: JoinHandle<()>,
}

impl RunningServer {
    fn api_url(&self, path: &str) -> String {
        format!("{}/api/v1{path}", self.base_url)
    }

    fn manager_token(&self, task_id: &str) -> String {
        self.sdk_issuer.mint_manager_token(task_id).expect("mint manager token")
    }
}

async fn stop(server: RunningServer) {
    server.handle.abort();
    let _ = server.handle.await;
}

fn feature(name: &str, attrs: &[(&str, Value)]) -> FeatureDescriptor {
    FeatureDescriptor {
        name: FeatureName::new(name).expect("canonical feature name"),
        version: "1.0.0".to_string(),
        attributes: attrs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(),
        scope: FeatureScope::SystemWide,
        health: FeatureHealth::Available,
    }
}

/// Start a server whose `executor_features` table advertises `fleet`.
///
/// Seeding the table directly is what an enrolled executor's `Hello` does
/// (`access_point.rs` calls the same `replace_features`), so this is the real
/// data source the matcher queries rather than a stub in front of it.
async fn start_server(
    temp: &Path,
    fleet: &[(&str, Vec<FeatureDescriptor>)],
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
    let (state, _abort_handles) = deps.into_state_with_abort_handles();

    {
        let store = ExecutorFeaturesStore::new(state.db.pool());
        for (executor_id, features) in fleet {
            store.replace_features(executor_id, features).await?;
        }
    }

    let sdk_issuer = Arc::clone(&state.sdk_tokens);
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
        handle,
    })
}

fn agent(software: AgentSoftware, model: &str, tier: Option<&str>) -> AgentChoice {
    AgentChoice {
        agent: AgentSoftwareBuild {
            software,
            version: "latest".to_string(),
        },
        model: model.to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: None,
        acp_stdio_launch_command: None,
        tier: tier.map(str::to_string),
    }
}

async fn create_task(
    server: &RunningServer,
    workspace: &Path,
    agents: Vec<AgentChoice>,
    fleet_requires: Value,
) -> anyhow::Result<String> {
    std::fs::create_dir_all(workspace)?;
    let requires = serde_json::from_value(fleet_requires)?;
    let request = CreateTaskRequest {
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "work that declares what it needs".to_string(),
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
        agents,
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extras: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        requires,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
    };
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let created: CreateTaskResponse = client.create_task(&request).await?;
    Ok(created.task_id)
}

async fn spawn(
    http: &Client,
    server: &RunningServer,
    token: &str,
    task_id: &str,
    body: Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let response = http
        .post(server.api_url(&format!("/tasks/{task_id}/sub-sessions")))
        .header("Authorization", format!("AhSdkToken {token}"))
        .json(&body)
        .send()
        .await?;
    let status = response.status();
    let text = response.text().await?;
    Ok((
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    ))
}

async fn put_graph(
    http: &Client,
    server: &RunningServer,
    token: &str,
    task_id: &str,
    graph: Value,
) -> anyhow::Result<(StatusCode, Value)> {
    let response = http
        .put(server.api_url(&format!("/tasks/{task_id}/graph")))
        .header("Authorization", format!("AhSdkToken {token}"))
        .header("If-Match", "*")
        .json(&graph)
        .send()
        .await?;
    let status = response.status();
    let text = response.text().await?;
    Ok((
        status,
        serde_json::from_str(&text).unwrap_or(Value::String(text)),
    ))
}

/// The operator-facing placement record. Real REST auth, NOT an SDK token.
async fn placements(
    http: &Client,
    server: &RunningServer,
    task_id: &str,
) -> anyhow::Result<Vec<Value>> {
    let response = http.get(server.api_url(&format!("/tasks/{task_id}/placements"))).send().await?;
    let status = response.status();
    let text = response.text().await?;
    anyhow::ensure!(
        status == StatusCode::OK,
        "placements read failed {status}: {text}"
    );
    let body: Value = serde_json::from_str(&text)?;
    Ok(body["placements"].as_array().cloned().unwrap_or_default())
}

fn windows_fleet() -> Vec<(&'static str, Vec<FeatureDescriptor>)> {
    vec![
        ("linux-executor", vec![feature("os.linux", &[])]),
        ("windows-executor", vec![feature("os.windows", &[])]),
    ]
}

fn linux_only_fleet() -> Vec<(&'static str, Vec<FeatureDescriptor>)> {
    vec![("linux-executor", vec![feature("os.linux", &[])])]
}

fn node(id: &str, requires: Value) -> Value {
    json!({
        "id": id,
        "role": "implementation",
        "prompt": "build and sign the MSI",
        "requires": requires,
    })
}

// ---------------------------------------------------------------------------
// The pair: a requirement lands, and the same requirement refuses
// ---------------------------------------------------------------------------

/// A node requiring `os.windows` LANDS on the Windows executor.
///
/// Half of the milestone. On its own it would also pass in a tree that ignored
/// `requires` and placed everything on whatever host sorted first — which is
/// why the fleet here has TWO executors and the Linux one sorts BEFORE the
/// Windows one (`linux-executor` < `windows-executor`, and the matcher breaks
/// score ties by `executor_id` ascending). A tree that ignored the requirement
/// would return `linux-executor`.
#[tokio::test]
async fn a_node_requiring_os_windows_lands_on_the_windows_executor() {
    let temp = tempfile::tempdir().expect("temp dir");
    let server = start_server(temp.path(), &windows_fleet()).await.expect("server");
    let workspace = temp.path().join("ws");
    let task_id = create_task(
        &server,
        &workspace,
        vec![agent(AgentSoftware::Claude, "sonnet", None)],
        json!([]),
    )
    .await
    .expect("create task");

    let http = Client::new();
    let token = server.manager_token(&task_id);
    let (status, body) = put_graph(
        &http,
        &server,
        &token,
        &task_id,
        json!({ "nodes": [node("build-installer", json!([{ "feature": "os.windows" }]))] }),
    )
    .await
    .expect("put graph");
    assert_eq!(status, StatusCode::OK, "graph rejected: {body}");

    let records = placements(&http, &server, &task_id).await.expect("placements");
    let placed: Vec<_> =
        records.iter().filter(|r| r["nodeId"] == json!("build-installer")).collect();
    assert_eq!(
        placed.len(),
        1,
        "the node should have been admitted exactly once: {records:#?}"
    );
    assert_eq!(
        placed[0]["executorId"],
        json!("windows-executor"),
        "a node requiring os.windows must land on the Windows executor, not on the \
         alphabetically-first one: {:#?}",
        placed[0]
    );

    stop(server).await;
}

/// The SAME node on a fleet with no Windows executor FAILS, naming `os.windows`.
///
/// The other half, and the one that distinguishes a matcher from a coincidence.
/// This is what the tree's silent mis-placement looks like once it is fixed:
/// before M19 the Windows build simply ran on Linux and its failure was
/// reported as a code defect.
#[tokio::test]
async fn a_node_requiring_os_windows_fails_placement_naming_it_when_the_fleet_has_none() {
    let temp = tempfile::tempdir().expect("temp dir");
    let server = start_server(temp.path(), &linux_only_fleet()).await.expect("server");
    let workspace = temp.path().join("ws");
    let task_id = create_task(
        &server,
        &workspace,
        vec![agent(AgentSoftware::Claude, "sonnet", None)],
        json!([]),
    )
    .await
    .expect("create task");

    let http = Client::new();
    let token = server.manager_token(&task_id);
    let (status, body) = put_graph(
        &http,
        &server,
        &token,
        &task_id,
        json!({ "nodes": [node("build-installer", json!([{ "feature": "os.windows" }]))] }),
    )
    .await
    .expect("put graph");
    assert_eq!(status, StatusCode::OK, "graph rejected: {body}");

    let node_state = body["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .find(|n| n["id"] == json!("build-installer"))
        .cloned()
        .expect("the node is in the document");
    assert_eq!(
        node_state["status"],
        json!("failed"),
        "an unplaceable node must not be reported as running somewhere: {node_state:#?}"
    );
    let unmet = node_state["unmet"].as_array().cloned().unwrap_or_default();
    assert!(
        unmet.iter().any(|reason| reason["name"] == json!("os.windows")),
        "the Manager must be told WHICH feature was missing, as data: {node_state:#?}"
    );

    // And nothing ran: a session that was never placed was never created.
    let records = placements(&http, &server, &task_id).await.expect("placements");
    assert!(
        !records.iter().any(|r| r["nodeId"] == json!("build-installer")),
        "an unplaceable node must not have produced a placed session: {records:#?}"
    );

    stop(server).await;
}

// ---------------------------------------------------------------------------
// SECURITY: `requires` selects among the envelope; it cannot extend it
// ---------------------------------------------------------------------------

/// A node cannot reach a capability outside the fleet the task was created with.
///
/// The fleet DOES contain an executor advertising `desktop.automation` — so the
/// requirement is satisfiable in the deployment. It is not satisfiable inside
/// this task's envelope, because the task was created requiring `os.linux` and
/// the only host with `desktop.automation` is the Windows one. The conjunction
/// is what refuses, and refusing here is the whole reason per-node selection is
/// safe: `requires` picks AMONG what the user provisioned and can never add to
/// it.
#[tokio::test]
async fn a_node_cannot_reach_a_capability_outside_the_fleet_the_task_was_created_with() {
    let temp = tempfile::tempdir().expect("temp dir");
    let server = start_server(
        temp.path(),
        &[
            ("linux-executor", vec![feature("os.linux", &[])]),
            (
                "windows-executor",
                vec![
                    feature("os.windows", &[]),
                    feature("desktop.automation", &[("os", json!("windows"))]),
                ],
            ),
        ],
    )
    .await
    .expect("server");
    let workspace = temp.path().join("ws");
    // The USER provisioned a Linux-only envelope for this task.
    let task_id = create_task(
        &server,
        &workspace,
        vec![agent(AgentSoftware::Claude, "sonnet", None)],
        json!([{ "feature": "os.linux" }]),
    )
    .await
    .expect("create task");

    let http = Client::new();
    let token = server.manager_token(&task_id);
    let (status, body) = spawn(
        &http,
        &server,
        &token,
        &task_id,
        json!({
            "role": "implementation",
            "prompt": "drive the desktop",
            "requires": [{ "feature": "desktop.automation" }],
        }),
    )
    .await
    .expect("spawn");

    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a requirement outside the task's envelope must be refused, not provisioned: {body}"
    );
    assert_eq!(body["error"], json!("no_matching_executor"));
    let unmet = body["unmet"].as_array().cloned().unwrap_or_default();
    assert!(
        !unmet.is_empty(),
        "the refusal must name what could not be met: {body}"
    );

    // The proof that this is the ENVELOPE refusing and not the feature being
    // absent: dropping the extra requirement places the very same spawn.
    let (control_status, control_body) = spawn(
        &http,
        &server,
        &token,
        &task_id,
        json!({ "role": "implementation", "prompt": "work inside the envelope" }),
    )
    .await
    .expect("control spawn");
    assert_eq!(
        control_status,
        StatusCode::CREATED,
        "the control spawn inside the envelope must succeed: {control_body}"
    );
    let records = placements(&http, &server, &task_id).await.expect("placements");
    assert_eq!(records.len(), 1, "only the control spawn was placed");
    assert_eq!(
        records[0]["executorId"],
        json!("linux-executor"),
        "the envelope confined the control spawn to the Linux executor: {records:#?}"
    );

    stop(server).await;
}

// ---------------------------------------------------------------------------
// SECURITY: an unknown tier is refused, never resolved to "the best"
// ---------------------------------------------------------------------------

/// An unknown tier is REFUSED rather than falling back to the most capable agent.
///
/// A fallback to "best" would be a privilege escalation with a friendly name: a
/// prompt-injected Manager would only have to misspell a tier to be handed the
/// task's most expensive model. The control in the same test — a tier the task
/// DOES declare — proves the refusal is about the name and not about tiers
/// being broken.
#[tokio::test]
async fn an_unknown_tier_is_refused_rather_than_falling_back_to_the_most_capable_agent() {
    let temp = tempfile::tempdir().expect("temp dir");
    let server = start_server(temp.path(), &linux_only_fleet()).await.expect("server");
    let workspace = temp.path().join("ws");
    let task_id = create_task(
        &server,
        &workspace,
        vec![
            agent(AgentSoftware::Claude, "haiku", Some("cheap")),
            agent(AgentSoftware::Codex, "gpt-5", Some("heavy")),
        ],
        json!([]),
    )
    .await
    .expect("create task");

    let http = Client::new();
    let token = server.manager_token(&task_id);
    let (status, body) = spawn(
        &http,
        &server,
        &token,
        &task_id,
        json!({ "role": "reviewer", "prompt": "review", "tier": "ultra" }),
    )
    .await
    .expect("spawn");
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "an unknown tier must be refused: {body}"
    );

    // CONTROL: the declared tier resolves, and to the agent the USER named —
    // without which the refusal above could pass simply because tiers never
    // work at all.
    let (ok_status, ok_body) = spawn(
        &http,
        &server,
        &token,
        &task_id,
        json!({ "role": "reviewer", "prompt": "review", "tier": "heavy" }),
    )
    .await
    .expect("spawn heavy");
    assert_eq!(ok_status, StatusCode::CREATED, "control spawn: {ok_body}");

    let records = placements(&http, &server, &task_id).await.expect("placements");
    assert_eq!(
        records.len(),
        1,
        "the refused tier must not have produced a session: {records:#?}"
    );
    assert_eq!(records[0]["tier"], json!("heavy"));
    assert_eq!(
        records[0]["model"],
        json!("gpt-5"),
        "`heavy` resolves to the agent the user mapped it to: {records:#?}"
    );

    stop(server).await;
}

/// A task declaring a SINGLE agent resolves EVERY tier to it.
///
/// This is what keeps every task written before M19 working unchanged. The
/// indirection is still there — the request names a tier, and the response
/// still refuses to say which agent it got — but the answer is the task's one
/// agent rather than a refusal.
#[tokio::test]
async fn a_task_declaring_a_single_agent_resolves_every_tier_to_it() {
    let temp = tempfile::tempdir().expect("temp dir");
    let server = start_server(temp.path(), &linux_only_fleet()).await.expect("server");
    let workspace = temp.path().join("ws");
    let task_id = create_task(
        &server,
        &workspace,
        vec![agent(AgentSoftware::Claude, "sonnet", None)],
        json!([]),
    )
    .await
    .expect("create task");

    let http = Client::new();
    let token = server.manager_token(&task_id);
    for tier in ["heavy", "cheap", "something-nobody-declared"] {
        let (status, body) = spawn(
            &http,
            &server,
            &token,
            &task_id,
            json!({ "role": "reviewer", "prompt": "review", "tier": tier }),
        )
        .await
        .expect("spawn");
        assert_eq!(
            status,
            StatusCode::CREATED,
            "tier '{tier}' on a task that declares none must resolve to its agent: {body}"
        );
    }

    let records = placements(&http, &server, &task_id).await.expect("placements");
    assert_eq!(records.len(), 3);
    for record in &records {
        assert_eq!(
            record["model"],
            json!("sonnet"),
            "every tier resolved to the task's one agent: {record:#?}"
        );
    }

    stop(server).await;
}

// ---------------------------------------------------------------------------
// No SDK response discloses the executor or the model
// ---------------------------------------------------------------------------

/// `requires` and `tier` are write-only inputs to placement.
///
/// Three assertions, and each closes a different door: the spawn RESPONSE says
/// nothing about the agent behind the tier; the session LIST the Manager reads
/// on every wake-up says nothing either (a leak there is the same leak one
/// request later); and the record that DOES name the executor and the model is
/// refused to an SDK token while a REST-authenticated caller reads it in full.
#[tokio::test]
async fn no_sdk_response_discloses_the_executor_or_the_model_that_ran_a_node() {
    let temp = tempfile::tempdir().expect("temp dir");
    let server = start_server(temp.path(), &linux_only_fleet()).await.expect("server");
    let workspace = temp.path().join("ws");
    let task_id = create_task(
        &server,
        &workspace,
        vec![
            agent(AgentSoftware::Claude, "haiku", Some("cheap")),
            agent(AgentSoftware::Codex, "gpt-5", Some("heavy")),
        ],
        json!([{ "feature": "os.linux" }]),
    )
    .await
    .expect("create task");

    let http = Client::new();
    let token = server.manager_token(&task_id);
    let (status, spawned) = spawn(
        &http,
        &server,
        &token,
        &task_id,
        json!({ "role": "reviewer", "prompt": "review", "tier": "heavy" }),
    )
    .await
    .expect("spawn");
    assert_eq!(status, StatusCode::CREATED, "{spawned}");
    let session_id = spawned["id"].as_str().expect("session id").to_string();

    let rendered = spawned.to_string();
    assert!(
        spawned.get("agent").is_none() || spawned["agent"].is_null(),
        "the spawn response must not name the agent a tier resolved to: {spawned:#?}"
    );
    for secret in ["gpt-5", "linux-executor", "codex"] {
        assert!(
            !rendered.contains(secret),
            "the spawn response disclosed '{secret}': {spawned:#?}"
        );
    }

    // The Manager re-reads its sessions on every wake-up. A leak there is the
    // same leak, one request later.
    //
    // What is asserted is what M19 controls. The MODEL and the EXECUTOR appear
    // nowhere at all, and the tier-resolved session does not report the agent
    // behind its tier — so the tier MAPPING is unreadable however many tiers
    // the Manager spawns. What this does NOT claim is that the agent SET is
    // secret: the task's own creation sessions have always reported their
    // agent, one row per `agents[]` entry, and that predates M19. Knowing the
    // set without the mapping tells a Manager nothing it can act on, and
    // pretending otherwise would make this test assert a property the tree
    // does not have.
    let listed = http
        .get(server.api_url(&format!("/tasks/{task_id}/sessions")))
        .header("Authorization", format!("AhSdkToken {token}"))
        .send()
        .await
        .expect("list sessions")
        .text()
        .await
        .expect("body");
    for secret in ["gpt-5", "linux-executor"] {
        assert!(
            !listed.contains(secret),
            "readTaskSessions disclosed '{secret}': {listed}"
        );
    }
    let sessions: Value = serde_json::from_str(&listed).expect("sessions json");
    let listed_session = sessions["sessions"]
        .as_array()
        .expect("sessions array")
        .iter()
        .find(|s| s["id"] == json!(session_id))
        .cloned()
        .expect("the spawned session is listed");
    assert!(
        listed_session.get("agent").is_none() || listed_session["agent"].is_null(),
        "the session list must not name the agent a tier resolved to: {listed_session:#?}"
    );

    // The SDK token cannot reach the record at all.
    let refused = http
        .get(server.api_url(&format!("/tasks/{task_id}/placements")))
        .header("Authorization", format!("AhSdkToken {token}"))
        .send()
        .await
        .expect("placements with an SDK token");
    assert_eq!(
        refused.status(),
        StatusCode::FORBIDDEN,
        "an SDK token must not read the placement record"
    );

    // And an operator holding REST auth reads it in full — otherwise "hidden
    // from the client" would be indistinguishable from "never recorded".
    let records = placements(&http, &server, &task_id).await.expect("placements");
    let record = records
        .iter()
        .find(|r| r["sessionId"] == json!(session_id))
        .expect("the session was recorded");
    assert_eq!(record["tier"], json!("heavy"));
    assert_eq!(record["model"], json!("gpt-5"));
    assert_eq!(record["executorId"], json!("linux-executor"));

    stop(server).await;
}

// ---------------------------------------------------------------------------
// The capability flag, which is the only way a client can tell the difference
// ---------------------------------------------------------------------------

/// `GET /sdk` advertises `placement.requirements`, and a client can detect its
/// ABSENCE.
///
/// Not a route — `requires` and `tier` are FIELDS. That is exactly why the flag
/// has to exist: a server predating them ignores an unknown request field
/// rather than refusing it, so a Manager that sent `requires` to one would have
/// its requirement silently dropped and its Windows build would land on Linux.
/// Checking for this string is the only way to tell "constrained" from
/// "ignored", so it is asserted rather than left to survive by luck.
#[tokio::test]
async fn the_sdk_advertises_that_it_honours_placement_requirements() {
    let temp = tempfile::tempdir().expect("temp dir");
    let server = start_server(temp.path(), &linux_only_fleet()).await.expect("server");
    let workspace = temp.path().join("ws");
    let task_id = create_task(
        &server,
        &workspace,
        vec![agent(AgentSoftware::Claude, "sonnet", None)],
        json!([]),
    )
    .await
    .expect("create task");

    let http = Client::new();
    let token = server.manager_token(&task_id);
    let discovered: Value = http
        .get(server.api_url("/sdk"))
        .header("Authorization", format!("AhSdkToken {token}"))
        .send()
        .await
        .expect("discover")
        .json()
        .await
        .expect("json");
    let names: Vec<&str> = discovered["capabilities"]
        .as_array()
        .expect("capabilities")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        names.contains(&"placement.requirements"),
        "a client must be able to detect that this server honours `requires`: {names:?}"
    );

    stop(server).await;
}
