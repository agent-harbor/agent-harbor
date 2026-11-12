// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Phase S.8 verification: `ah task --schedule ...` + `ah scheduled-task
//! ...` integration tests against an in-process REST stub.
//!
//! These tests boot a tiny axum router that mirrors the two
//! verification points from §S.8 of the milestone plan:
//!
//!   * `cli_schedule_creates_scheduled_task` -- POST /api/v1/scheduled-tasks
//!     is the only mutation; the stub asserts the body shape.
//!   * `cli_scheduled_task_runs_lists_history` -- GET
//!     /api/v1/scheduled-tasks/{id}/runs returns the persistent run
//!     history; `ah scheduled-task runs <id> --limit N` echoes it.

use ah_process_output::ReliableOutput;
use std::{
    path::PathBuf,
    process::Command,
    sync::{Arc, Mutex},
};

use anyhow::Result;
use axum::{
    Json, Router,
    extract::{Path as AxumPath, Query, State},
    http::StatusCode,
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{net::TcpListener, task::JoinHandle};
use uuid::Uuid;

#[derive(Clone, Default)]
struct Capture {
    create_calls: Arc<Mutex<Vec<Value>>>,
    runs_calls: Arc<Mutex<Vec<(String, RunsQuery)>>>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[allow(dead_code)]
struct RunsQuery {
    #[serde(default)]
    limit: Option<u32>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    since: Option<String>,
}

struct RunningServer {
    base_url: String,
    handle: JoinHandle<()>,
    capture: Capture,
}

impl RunningServer {
    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

async fn start_stub() -> Result<RunningServer> {
    let capture = Capture::default();
    let app = Router::new()
        .route(
            "/api/v1/scheduled-tasks",
            post(create_scheduled_task).get(list_scheduled_tasks),
        )
        .route(
            "/api/v1/scheduled-tasks/:id/runs",
            get(list_scheduled_task_runs),
        )
        .with_state(capture.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base_url = format!("http://{}", listener.local_addr()?);
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.expect("mock scheduled-task server");
    });
    Ok(RunningServer {
        base_url,
        handle,
        capture,
    })
}

async fn create_scheduled_task(
    State(capture): State<Capture>,
    Json(payload): Json<Value>,
) -> (StatusCode, Json<Value>) {
    capture.create_calls.lock().expect("mu").push(payload.clone());
    let body = json!({
        "id": format!("stk-{}", Uuid::new_v4()),
        "org_id": "00000000-0000-0000-0000-000000000001",
        "name": payload.get("name").cloned().unwrap_or(Value::Null),
        "schedule": payload.get("schedule").cloned().unwrap_or(Value::Null),
        "target": payload.get("target").cloned().unwrap_or(Value::Null),
        "concurrency_policy": payload.get("concurrency_policy").cloned().unwrap_or(Value::Null),
        "misfire_policy": payload.get("misfire_policy").cloned().unwrap_or(Value::Null),
        "history_retention": {},
        "status": "Enabled",
        "next_fire_at": null,
        "last_fire_at": null,
        "last_run_state": null,
        "consecutive_failure_count": 0,
        "timeout_secs": payload.get("timeout_secs").cloned().unwrap_or(Value::Null),
        "notify_on_failure": payload.get("notify_on_failure").cloned().unwrap_or(Value::Bool(false)),
        "created_at": "2026-06-11T00:00:00Z",
        "updated_at": "2026-06-11T00:00:00Z",
    });
    (StatusCode::CREATED, Json(body))
}

async fn list_scheduled_tasks(State(_capture): State<Capture>) -> Json<Value> {
    Json(json!({ "items": [] }))
}

async fn list_scheduled_task_runs(
    State(capture): State<Capture>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<RunsQuery>,
) -> Json<Value> {
    capture.runs_calls.lock().expect("mu").push((id.clone(), q.clone()));
    // Build a synthetic history honoring the `limit` filter.
    let total = q.limit.unwrap_or(50).min(3);
    let mut items: Vec<Value> = Vec::with_capacity(total as usize);
    for i in 0..total {
        items.push(json!({
            "id": format!("stkrun-{i}"),
            "scheduled_task_id": id,
            "org_id": "00000000-0000-0000-0000-000000000001",
            "fire_at": "2026-06-11T01:00:00Z",
            "started_at": "2026-06-11T01:00:01Z",
            "ended_at": "2026-06-11T01:01:00Z",
            "state": if i == 0 { "Succeeded" } else { "Failed" },
            "target_session_id": null,
            "target_task_id": format!("task-{i}"),
            "error": null,
            "skipped_reason": null,
            "failure_reason": null,
            "metadata_json": null,
            "created_at": "2026-06-11T01:01:00Z",
        }));
    }
    Json(json!({ "items": items }))
}

fn ah_home() -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("ah-cli-scheduled-task-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&p).expect("mkdtemp");
    p
}

fn run_ah(ah_home: &std::path::Path, args: &[&str]) -> Result<(bool, String, String)> {
    let output = Command::new(assert_cmd::cargo::cargo_bin("ah"))
        .args(args)
        .env("AH_HOME", ah_home)
        .env("HOME", ah_home)
        .env_remove("AH_REMOTE_SERVER")
        .env_remove("AH_REST_BASE_URL")
        .reliable_output()?;
    Ok((
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).to_string(),
        String::from_utf8_lossy(&output.stderr).to_string(),
    ))
}

#[tokio::test(flavor = "multi_thread")]
async fn cli_schedule_creates_scheduled_task() {
    let server = start_stub().await.expect("start stub");
    let home = ah_home();
    let (ok, stdout, stderr) = run_ah(
        &home,
        &[
            "task",
            "create",
            "hourly-marketing",
            "--prompt",
            "Review tweets and reply per AGENTS.md",
            "--schedule",
            "0 * * * *",
            "--schedule-timezone",
            "UTC",
            "--schedule-jitter",
            "60",
            "--schedule-concurrency",
            "forbid",
            "--schedule-misfire",
            "runonce",
            "--schedule-timeout-secs",
            "3600",
            "--schedule-notify-on-failure",
            "--remote-server",
            &server.base_url,
        ],
    )
    .expect("run ah");
    assert!(
        ok,
        "ah task --schedule failed.\nstdout: {stdout}\nstderr: {stderr}"
    );
    let parsed: Value =
        serde_json::from_str(&stdout).unwrap_or_else(|_| panic!("invalid JSON: {stdout}"));
    assert_eq!(parsed["name"], "hourly-marketing");
    assert_eq!(parsed["concurrency_policy"], "Forbid");
    assert_eq!(parsed["timeout_secs"], 3600);
    assert_eq!(parsed["notify_on_failure"], true);

    let calls = server.capture.create_calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "exactly one POST expected");
    let body = &calls[0];
    assert_eq!(body["name"], "hourly-marketing");
    assert_eq!(body["schedule"]["trigger"]["kind"], "cron");
    assert_eq!(body["schedule"]["trigger"]["expression"], "0 * * * *");
    assert_eq!(body["schedule"]["timezone"], "UTC");
    assert_eq!(body["schedule"]["jitter_secs"], 60);
    assert_eq!(body["target"]["kind"], "task");
    assert_eq!(
        body["target"]["task_payload_json"]["prompt"],
        "Review tweets and reply per AGENTS.md"
    );
    assert_eq!(body["concurrency_policy"], "Forbid");
    assert_eq!(body["misfire_policy"]["kind"], "run_once");
    assert_eq!(body["timeout_secs"], 3600);
    assert_eq!(body["notify_on_failure"], true);

    server.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn cli_scheduled_task_runs_lists_history() {
    let server = start_stub().await.expect("start stub");
    let home = ah_home();
    let task_id = "stk-abc-123";
    let (ok, stdout, stderr) = run_ah(
        &home,
        &[
            "scheduled-task",
            "runs",
            task_id,
            "--limit",
            "2",
            "--remote-server",
            &server.base_url,
        ],
    )
    .expect("run ah");
    assert!(
        ok,
        "ah scheduled-task runs failed.\nstdout: {stdout}\nstderr: {stderr}"
    );
    let parsed: Value =
        serde_json::from_str(&stdout).unwrap_or_else(|_| panic!("invalid JSON: {stdout}"));
    let items = parsed["items"].as_array().expect("items array");
    assert_eq!(items.len(), 2, "expected limit=2 to cap items");
    assert_eq!(items[0]["state"], "Succeeded");
    assert_eq!(items[1]["state"], "Failed");

    let runs_calls = server.capture.runs_calls.lock().unwrap().clone();
    assert_eq!(runs_calls.len(), 1);
    assert_eq!(runs_calls[0].0, task_id);
    assert_eq!(runs_calls[0].1.limit, Some(2));

    server.stop().await;
}
