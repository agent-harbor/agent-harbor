// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! REST-surface tests for the read-only run-history endpoints
//! introduced in Milestone S.5.
//!
//! Boots a real `ah-rest-server` against a per-test SQLite tempfile
//! (NOT `:memory:`), seeds a few `ScheduledTask` + `ScheduledTaskRun`
//! rows via the store, and exercises:
//!
//!   * `list_runs_endpoint_returns_history`
//!   * `get_run_endpoint_returns_single_run`
//!   * `runs_endpoints_404_on_unknown_id`
//!   * `runs_endpoints_tenant_isolation`

use std::sync::atomic::{AtomicU64, Ordering};

use ah_domain_types::scheduled_task::{
    ConcurrencyPolicy, HistoryRetention, MisfirePolicy, RunState, ScheduleSpec, ScheduleTrigger,
    ScheduledTask, ScheduledTaskRun, ScheduledTaskSpec, ScheduledTaskStatus,
};
use ah_local_db::{DEFAULT_TENANT_ID, ScheduledTasksStore};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use chrono::{Duration as ChronoDuration, Utc};
use serde_json::Value;

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_scheduled_task_runs_rest_{pid}_{n}.sqlite"));
    let _ = std::fs::remove_file(&p);
    format!("sqlite:{}", p.display())
}

struct BootHarness {
    addr: String,
    serve: tokio::task::JoinHandle<()>,
    pool: sqlx::AnyPool,
    _config: ServerConfig,
}

impl Drop for BootHarness {
    fn drop(&mut self) {
        self.serve.abort();
    }
}

async fn boot_server() -> BootHarness {
    let _ = tracing_subscriber::fmt::try_init();
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        database_path: fresh_db_path(),
        ..ServerConfig::default()
    };
    let state = DefaultServerDependencies::new(config.clone()).await.expect("deps").into_state();
    let pool = state.db.pool().clone();
    let server = Server::with_state(config.clone(), state).await.expect("server");
    let bound = server.bind().await.expect("bind");
    let addr = bound.local_addr().to_string();
    let serve = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    BootHarness {
        addr,
        serve,
        pool,
        _config: config,
    }
}

fn make_task(tenant: &str, name: &str) -> ScheduledTask {
    let now = Utc::now();
    ScheduledTask {
        id: uuid::Uuid::now_v7().to_string(),
        org_id: tenant.to_string(),
        name: name.to_string(),
        description: None,
        status: ScheduledTaskStatus::Enabled,
        paused_until: None,
        schedule: ScheduleSpec {
            trigger: ScheduleTrigger::Cron {
                expression: "0 * * * *".into(),
            },
            timezone: "UTC".into(),
            jitter_secs: 0,
            natural_language_hint: None,
        },
        target: ScheduledTaskSpec::Task {
            task_payload_json: serde_json::json!({ "prompt": "x" }),
        },
        concurrency_policy: ConcurrencyPolicy::Allow,
        misfire_policy: MisfirePolicy::RunOnce,
        history_retention: HistoryRetention::default(),
        next_fire_at: None,
        last_fire_at: None,
        last_run_state: None,
        consecutive_failure_count: 0,
        timeout_secs: None,
        notify_on_failure: false,
        created_at: now,
        updated_at: now,
        workspace_uid: None,
        repository_id: None,
        owner: None,
        retired_at: None,
    }
}

fn make_run(task: &ScheduledTask, offset_secs: i64, state: RunState) -> ScheduledTaskRun {
    let when = Utc::now() + ChronoDuration::seconds(offset_secs);
    ScheduledTaskRun {
        id: uuid::Uuid::now_v7().to_string(),
        scheduled_task_id: task.id.clone(),
        org_id: task.org_id.clone(),
        fire_at: when,
        started_at: Some(when),
        ended_at: if state.is_terminal() {
            Some(when)
        } else {
            None
        },
        state,
        target_session_id: None,
        target_task_id: Some(format!("downstream-{offset_secs}")),
        error: None,
        skipped_reason: if matches!(state, RunState::Skipped) {
            Some("ConcurrencyForbid".to_string())
        } else {
            None
        },
        failure_reason: None,
        metadata_json: None,
        created_at: when,
    }
}

// ---------------------------------------------------------------------------
// list_runs_endpoint_returns_history
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn list_runs_endpoint_returns_history() {
    let h = boot_server().await;
    let store = ScheduledTasksStore::new(&h.pool);

    let task = make_task(DEFAULT_TENANT_ID, "list-runs-history");
    store.create_task(&task).await.expect("create task");

    // Seed 3 terminal runs at different fire_at offsets.
    let run_a = make_run(&task, 0, RunState::Succeeded);
    let run_b = make_run(&task, 1, RunState::Failed);
    let run_c = make_run(&task, 2, RunState::Skipped);
    store.create_run(&run_a).await.unwrap();
    store.create_run(&run_b).await.unwrap();
    store.create_run(&run_c).await.unwrap();

    let http = reqwest::Client::new();
    let base = format!("http://{}/api/v1/scheduled-tasks/{}/runs", h.addr, task.id);

    // Default list returns all 3 newest-first.
    let resp = http.get(&base).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    let items = body["items"].as_array().expect("items");
    assert_eq!(items.len(), 3);
    // Newest-first ordering: run_c (offset 2) > run_b > run_a.
    assert_eq!(items[0]["id"].as_str(), Some(run_c.id.as_str()));
    assert_eq!(items[1]["id"].as_str(), Some(run_b.id.as_str()));
    assert_eq!(items[2]["id"].as_str(), Some(run_a.id.as_str()));
    // Skipped row carries the structured skipped_reason.
    assert_eq!(
        items[0]["skipped_reason"].as_str(),
        Some("ConcurrencyForbid"),
    );

    // ?state=Failed returns only the Failed row.
    let resp = http.get(format!("{base}?state=Failed")).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    let items = body["items"].as_array().expect("items");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"].as_str(), Some(run_b.id.as_str()));

    // ?limit=1 returns the newest only.
    let resp = http.get(format!("{base}?limit=1")).send().await.unwrap();
    let body: Value = resp.json().await.unwrap();
    let items = body["items"].as_array().expect("items");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"].as_str(), Some(run_c.id.as_str()));

    // Unknown state filter → 400.
    let resp = http.get(format!("{base}?state=NotAState")).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::BAD_REQUEST);

    let _ = &h._config;
}

// ---------------------------------------------------------------------------
// get_run_endpoint_returns_single_run
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn get_run_endpoint_returns_single_run() {
    let h = boot_server().await;
    let store = ScheduledTasksStore::new(&h.pool);

    let task = make_task(DEFAULT_TENANT_ID, "get-single-run");
    store.create_task(&task).await.unwrap();
    let run = make_run(&task, 0, RunState::Succeeded);
    store.create_run(&run).await.unwrap();

    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/scheduled-tasks/{}/runs/{}",
        h.addr, task.id, run.id
    );
    let resp = http.get(&url).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["id"].as_str(), Some(run.id.as_str()));
    assert_eq!(body["scheduled_task_id"].as_str(), Some(task.id.as_str()),);
    assert_eq!(body["state"].as_str(), Some("Succeeded"));

    let _ = &h._config;
}

// ---------------------------------------------------------------------------
// runs_endpoints_404_on_unknown_id
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn runs_endpoints_404_on_unknown_id() {
    let h = boot_server().await;
    let http = reqwest::Client::new();

    // Unknown parent task id → 404.
    let url = format!(
        "http://{}/api/v1/scheduled-tasks/does-not-exist/runs",
        h.addr
    );
    let resp = http.get(&url).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);

    // Existing parent, unknown run id → 404 with the right error tag.
    let store = ScheduledTasksStore::new(&h.pool);
    let task = make_task(DEFAULT_TENANT_ID, "exists-but-no-run");
    store.create_task(&task).await.unwrap();
    let url = format!(
        "http://{}/api/v1/scheduled-tasks/{}/runs/missing-run",
        h.addr, task.id
    );
    let resp = http.get(&url).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["error"].as_str(), Some("scheduled_task_run_not_found"));

    // Run belonging to a different parent task within same tenant → 404.
    let task_b = make_task(DEFAULT_TENANT_ID, "other-task");
    store.create_task(&task_b).await.unwrap();
    let run_b = make_run(&task_b, 0, RunState::Succeeded);
    store.create_run(&run_b).await.unwrap();
    let url = format!(
        "http://{}/api/v1/scheduled-tasks/{}/runs/{}",
        h.addr, task.id, run_b.id
    );
    let resp = http.get(&url).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);

    let _ = &h._config;
}

// ---------------------------------------------------------------------------
// runs_endpoints_tenant_isolation
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn runs_endpoints_tenant_isolation() {
    let h = boot_server().await;
    let store = ScheduledTasksStore::new(&h.pool);

    const TENANT_OTHER: &str = "00000000-0000-0000-0000-00000000abcd";

    // Tenant OTHER has a task + runs.  Tenant DEFAULT (the REST
    // surface's only authentication context in single-user mode)
    // must not be able to see them.
    let task_other = make_task(TENANT_OTHER, "other-tenant-task");
    store.create_task(&task_other).await.unwrap();
    let run_other = make_run(&task_other, 0, RunState::Succeeded);
    store.create_run(&run_other).await.unwrap();

    let http = reqwest::Client::new();
    // GET /runs under DEFAULT tenant for the OTHER tenant's task id
    // surfaces 404 (NOT 200 with an empty list -- the parent task is
    // invisible).
    let url = format!(
        "http://{}/api/v1/scheduled-tasks/{}/runs",
        h.addr, task_other.id
    );
    let resp = http.get(&url).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);

    // GET /runs/{run_id} on the OTHER tenant's run id surfaces 404.
    let url = format!(
        "http://{}/api/v1/scheduled-tasks/{}/runs/{}",
        h.addr, task_other.id, run_other.id
    );
    let resp = http.get(&url).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);

    // Sanity: a fresh task + run under DEFAULT is reachable.
    let task_default = make_task(DEFAULT_TENANT_ID, "default-tenant-task");
    store.create_task(&task_default).await.unwrap();
    let run_default = make_run(&task_default, 0, RunState::Succeeded);
    store.create_run(&run_default).await.unwrap();
    let url = format!(
        "http://{}/api/v1/scheduled-tasks/{}/runs",
        h.addr, task_default.id
    );
    let resp = http.get(&url).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["items"].as_array().unwrap().len(), 1);

    let _ = &h._config;
}
