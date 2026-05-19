// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{
    fs::{File, metadata},
    io::Write,
    path::PathBuf,
    time::Duration,
};

use ah_local_db::{CreateTaskParams, TaskId, TaskStore, TenantContext, TenantId};
use ah_rest_server::{Server, ServerConfig, dependencies::DefaultServerDependencies};
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use uuid::Uuid;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "ah-rest-manager-thinking-{name}-{}.log",
            Uuid::new_v4()
        ));
        let file = File::create(&path).expect("create log file");
        Self { path, file }
    }

    fn record(&mut self, msg: impl AsRef<str>) {
        writeln!(self.file, "{}", msg.as_ref()).expect("write log line");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({} bytes)", self.path.display(), size);
        }
    }
}

struct RunningServer {
    base_url: String,
    handle: JoinHandle<()>,
}

impl RunningServer {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

#[tokio::test]
async fn manager_thinking_spawn_report_get_persists_context_and_memory() -> anyhow::Result<()> {
    let mut log = TestLog::new("lifecycle");
    let workspace = tempfile::tempdir()?;
    let task_id = format!("task-{}", Uuid::new_v4());
    let server =
        start_server_with_task(&task_id, workspace.path().to_string_lossy().as_ref()).await?;
    let client = reqwest::Client::new();

    let spawned: Value = client
        .post(format!(
            "{}/api/v1/manager/thinking-assistants",
            server.base_url
        ))
        .json(&json!({
            "callId": "call-1",
            "taskId": task_id,
            "source": "webUi",
            "objective": "Find the highest risk blocker for the current task",
            "deadlineMs": 10_000,
            "reportCadenceMs": 10_000,
            "contextFileName": "manager-thinking",
            "memoryFilename": "voice-notes.md",
            "toolPermissions": ["read"],
            "resourcePermissions": ["ah://tasks/read"]
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("spawned={spawned}"));
    assert_eq!(spawned["readOnly"], true);
    assert_eq!(spawned["status"], "running");
    assert!(
        spawned["contextResourceUris"].as_array().unwrap().contains(&json!(format!(
            "ah://tasks/{task_id}/context-files/manager-thinking"
        )))
    );
    assert!(
        spawned["contextResourceUris"].as_array().unwrap().contains(&json!(format!(
            "ah://tasks/{task_id}/memory/voice-notes.md"
        )))
    );
    let assistant_id = spawned["assistantId"].as_str().expect("assistant id");

    let reported: Value = client
        .post(format!(
            "{}/api/v1/manager/thinking-assistants/{assistant_id}/reports",
            server.base_url
        ))
        .json(&json!({
            "status": "running",
            "summary": "Found one likely blocker and one follow-up.",
            "rankedFindings": ["Dependency lockfile needs review"],
            "blockers": [],
            "nextActions": ["Inspect the failing package update"],
            "contextUpdate": "Track lockfile review before intervening."
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("reported={reported}"));
    assert_eq!(reported["reports"][0]["status"], "running");
    assert!(
        reported["reports"][0]["persistedResourceUris"]
            .as_array()
            .unwrap()
            .contains(&json!(format!(
                "ah://tasks/{task_id}/context-files/manager-thinking"
            )))
    );
    assert!(
        reported["reports"][0]["persistedResourceUris"]
            .as_array()
            .unwrap()
            .contains(&json!(format!(
                "ah://tasks/{task_id}/memory/voice-notes.md"
            )))
    );

    let fetched: Value = client
        .get(format!(
            "{}/api/v1/manager/thinking-assistants/{assistant_id}",
            server.base_url
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("fetched={fetched}"));
    assert_eq!(fetched["reports"].as_array().unwrap().len(), 1);
    assert_eq!(fetched["stale"], false);
    assert_eq!(fetched["expired"], false);

    let context_log = std::fs::read_to_string(workspace.path().join(".ah/manager-thinking.md"))?;
    assert!(context_log.contains("Track lockfile review before intervening."));
    let memory_log = std::fs::read_to_string(workspace.path().join(".ah/memory/voice-notes.md"))?;
    assert!(memory_log.contains("Dependency lockfile needs review"));

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn manager_thinking_blocked_and_completed_reports_update_status() -> anyhow::Result<()> {
    let mut log = TestLog::new("status");
    let workspace = tempfile::tempdir()?;
    let task_id = format!("task-{}", Uuid::new_v4());
    let server =
        start_server_with_task(&task_id, workspace.path().to_string_lossy().as_ref()).await?;
    let client = reqwest::Client::new();
    let assistant_id = spawn_basic_assistant(&client, &server.base_url, &task_id).await?;

    let blocked: Value = client
        .post(format!(
            "{}/api/v1/manager/thinking-assistants/{assistant_id}/reports",
            server.base_url
        ))
        .json(&json!({
            "status": "blocked",
            "summary": "Need user decision before proceeding.",
            "rankedFindings": ["Two equally plausible remediation paths"],
            "blockers": ["Awaiting user choice"],
            "nextActions": ["Ask manager for preference"]
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("blocked={blocked}"));
    assert_eq!(blocked["status"], "blocked");

    let completed: Value = client
        .post(format!(
            "{}/api/v1/manager/thinking-assistants/{assistant_id}/reports",
            server.base_url
        ))
        .json(&json!({
            "status": "completed",
            "summary": "Call-end summary: no intervention needed.",
            "rankedFindings": ["User picked the low-risk path"],
            "blockers": [],
            "nextActions": []
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("completed={completed}"));
    assert_eq!(completed["status"], "completed");
    assert_eq!(completed["reports"].as_array().unwrap().len(), 2);
    assert_eq!(
        completed["reports"][1]["summary"],
        "Call-end summary: no intervention needed."
    );

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn manager_thinking_interventions_gate_consent_and_audit_attempts() -> anyhow::Result<()> {
    let mut log = TestLog::new("interventions");
    let workspace = tempfile::tempdir()?;
    let task_id = format!("task-{}", Uuid::new_v4());
    let server =
        start_server_with_task(&task_id, workspace.path().to_string_lossy().as_ref()).await?;
    let client = reqwest::Client::new();

    let spawned: Value = client
        .post(format!(
            "{}/api/v1/manager/thinking-assistants",
            server.base_url
        ))
        .json(&json!({
            "callId": "call-intervention",
            "taskId": task_id,
            "objective": "Evaluate whether a prompt injection is safe",
            "deadlineMs": 10_000,
            "reportCadenceMs": 10_000,
            "standingAuthorizations": ["annotate"]
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let assistant_id = spawned["assistantId"].as_str().expect("assistant id");

    let denied = client
        .post(format!(
            "{}/api/v1/manager/thinking-assistants/{assistant_id}/interventions",
            server.base_url
        ))
        .json(&json!({
            "action": "injectMessage",
            "targetUri": "ah://sessions/session-1",
            "rationale": "Try to unblock the worker",
            "riskLevel": "medium",
            "requiresConsent": true,
            "consentGranted": false,
            "dryRun": false
        }))
        .send()
        .await?;
    log.record(format!("denied status={}", denied.status()));
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);

    let consented: Value = client
        .post(format!(
            "{}/api/v1/manager/thinking-assistants/{assistant_id}/interventions",
            server.base_url
        ))
        .json(&json!({
            "action": "injectMessage",
            "targetUri": "ah://sessions/session-1",
            "rationale": "User explicitly approved a nudge",
            "riskLevel": "medium",
            "requiresConsent": true,
            "consentGranted": true,
            "dryRun": false
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("consented={consented}"));
    assert_eq!(consented["intervention"]["allowed"], true);
    assert_eq!(consented["intervention"]["applied"], false);
    assert_eq!(
        consented["intervention"]["consentBasis"],
        "explicit-consent"
    );

    let standing: Value = client
        .post(format!(
            "{}/api/v1/manager/thinking-assistants/{assistant_id}/interventions",
            server.base_url
        ))
        .json(&json!({
            "action": "annotate",
            "targetUri": "ah://tasks/task-1/context-files/notes",
            "rationale": "Standing authorization permits annotation records",
            "riskLevel": "low",
            "requiresConsent": true,
            "consentGranted": false,
            "dryRun": false
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("standing={standing}"));
    assert_eq!(standing["intervention"]["allowed"], true);
    assert_eq!(standing["intervention"]["applied"], false);
    assert_eq!(
        standing["intervention"]["consentBasis"],
        "standing-authorization"
    );

    let fetched: Value = client
        .get(format!(
            "{}/api/v1/manager/thinking-assistants/{assistant_id}",
            server.base_url
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("audit={fetched}"));
    let audit = fetched["interventions"].as_array().unwrap();
    assert_eq!(audit.len(), 3);
    assert_eq!(audit[0]["allowed"], false);
    assert_eq!(
        audit[0]["denialReason"],
        "intervention requires consent and no matching consent was granted"
    );
    assert_eq!(audit[1]["allowed"], true);
    assert_eq!(audit[2]["consentBasis"], "standing-authorization");

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn manager_thinking_stale_and_expired_get_does_not_block() -> anyhow::Result<()> {
    let mut log = TestLog::new("stale");
    let workspace = tempfile::tempdir()?;
    let task_id = format!("task-{}", Uuid::new_v4());
    let server =
        start_server_with_task(&task_id, workspace.path().to_string_lossy().as_ref()).await?;
    let client = reqwest::Client::new();

    let spawned: Value = client
        .post(format!(
            "{}/api/v1/manager/thinking-assistants",
            server.base_url
        ))
        .json(&json!({
            "callId": "call-timeout",
            "taskId": task_id,
            "objective": "Report quickly or become stale",
            "deadlineMs": 1,
            "reportCadenceMs": 1
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let assistant_id = spawned["assistantId"].as_str().expect("assistant id");
    tokio::time::sleep(Duration::from_millis(5)).await;

    let fetched: Value = client
        .get(format!(
            "{}/api/v1/manager/thinking-assistants/{assistant_id}",
            server.base_url
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("stale={fetched}"));
    assert_eq!(fetched["stale"], true);
    assert_eq!(fetched["expired"], true);
    assert_eq!(fetched["status"], "running");

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn manager_thinking_spawn_rejects_invalid_bounds_and_resource_names() -> anyhow::Result<()> {
    let mut log = TestLog::new("invalid-spawn");
    let workspace = tempfile::tempdir()?;
    let task_id = format!("task-{}", Uuid::new_v4());
    let server =
        start_server_with_task(&task_id, workspace.path().to_string_lossy().as_ref()).await?;
    let client = reqwest::Client::new();

    for body in [
        json!({
            "callId": "call-invalid",
            "taskId": task_id,
            "objective": "",
        }),
        json!({
            "callId": "call-invalid",
            "taskId": task_id,
            "objective": "x".repeat(2049),
        }),
        json!({
            "callId": "call-invalid",
            "taskId": task_id,
            "objective": "Invalid deadline",
            "deadlineMs": 0,
        }),
        json!({
            "callId": "call-invalid",
            "taskId": task_id,
            "objective": "Invalid cadence",
            "reportCadenceMs": 0,
        }),
        json!({
            "callId": "call-invalid",
            "taskId": task_id,
            "objective": "Invalid context path",
            "contextFileName": "../escape",
        }),
        json!({
            "callId": "call-invalid",
            "taskId": task_id,
            "objective": "Invalid memory path",
            "memoryFilename": "../escape.md",
        }),
    ] {
        let response = client
            .post(format!(
                "{}/api/v1/manager/thinking-assistants",
                server.base_url
            ))
            .json(&body)
            .send()
            .await?;
        log.record(format!("invalid status={} body={body}", response.status()));
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }

    server.stop().await;
    Ok(())
}

async fn spawn_basic_assistant(
    client: &reqwest::Client,
    base_url: &str,
    task_id: &str,
) -> anyhow::Result<String> {
    let spawned: Value = client
        .post(format!("{base_url}/api/v1/manager/thinking-assistants"))
        .json(&json!({
            "callId": "call-status",
            "taskId": task_id,
            "objective": "Track blocker status",
            "deadlineMs": 10_000,
            "reportCadenceMs": 10_000
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(spawned["assistantId"].as_str().expect("assistant id").to_string())
}

async fn start_server_with_task(
    task_id: &str,
    workspace_path: &str,
) -> anyhow::Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        enable_cors: true,
        ..Default::default()
    };
    let deps = DefaultServerDependencies::new(config.clone()).await?;
    let state = deps.into_state();
    seed_task(&state, task_id, workspace_path).await?;
    let server = Server::with_state(config, state).await?;
    let bound = server.bind().await?;
    let addr = bound.local_addr();
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server should run");
    });
    wait_for_health(&base_url).await;
    Ok(RunningServer { base_url, handle })
}

async fn seed_task(
    state: &ah_rest_server::state::AppState,
    task_id: &str,
    workspace_path: &str,
) -> anyhow::Result<()> {
    let tenant_ctx = TenantContext::new(
        TenantId::new("00000000-0000-0000-0000-000000000000").expect("default tenant"),
    );
    let store = TaskStore::new(state.db.pool(), &tenant_ctx);
    store
        .create(&CreateTaskParams {
            id: Some(TaskId::from_string(task_id)),
            prompt: "manager thinking test task".to_string(),
            workspace_path: Some(workspace_path.to_string()),
        })
        .await?;
    Ok(())
}

async fn wait_for_health(base_url: &str) {
    let client = reqwest::Client::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(response) = client.get(format!("{base_url}/api/v1/healthz")).send().await {
            if response.status().is_success() {
                return;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}
