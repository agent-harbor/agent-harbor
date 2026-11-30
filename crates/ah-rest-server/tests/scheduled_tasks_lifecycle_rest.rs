// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the Scheduled Tasks lifecycle controls
//! introduced in Milestone S.6 -- pause / resume / trigger + run
//! cancel REST endpoints.
//!
//! Boots a real `ah-rest-server` against a per-test SQLite tempfile
//! (NOT `:memory:`) and exercises the endpoints end-to-end via
//! reqwest.  Each test seeds rows directly through the
//! [`ScheduledTasksStore`] so the assertions stay focused on the
//! handler behaviour rather than the orthogonal POST-/-PATCH paths.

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
use serde_json::{Value, json};

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_st_lifecycle_rest_{pid}_{n}.sqlite"));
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

/// Build a minimal in-store `ScheduledTask` whose `next_fire_at` is
/// pinned a few seconds in the future.  Tests mutate the row in-place
/// via the store before exercising the REST endpoints.
fn make_task(
    tenant: &str,
    name: &str,
    status: ScheduledTaskStatus,
    concurrency: ConcurrencyPolicy,
) -> ScheduledTask {
    let now = Utc::now();
    ScheduledTask {
        id: uuid::Uuid::now_v7().to_string(),
        org_id: tenant.to_string(),
        name: name.to_string(),
        description: None,
        status,
        paused_until: None,
        schedule: ScheduleSpec {
            // Top-of-hour cron, UTC, no jitter -- gives a deterministic
            // next_fire_at the `resume` test can assert against.
            trigger: ScheduleTrigger::Cron {
                expression: "0 * * * *".into(),
            },
            timezone: "UTC".into(),
            jitter_secs: 0,
            natural_language_hint: None,
        },
        target: ScheduledTaskSpec::Task {
            task_payload_json: json!({ "prompt": "stored prompt" }),
        },
        concurrency_policy: concurrency,
        misfire_policy: MisfirePolicy::RunOnce,
        history_retention: HistoryRetention::default(),
        next_fire_at: Some(now + ChronoDuration::seconds(60)),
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

/// Build an in-flight run row in the supplied `state` (one of
/// `Pending` / `Provisioning` / `Running`).
fn make_in_flight_run(task: &ScheduledTask, state: RunState) -> ScheduledTaskRun {
    assert!(state.is_in_flight(), "make_in_flight_run wants in-flight");
    let now = Utc::now();
    ScheduledTaskRun {
        id: uuid::Uuid::now_v7().to_string(),
        scheduled_task_id: task.id.clone(),
        org_id: task.org_id.clone(),
        fire_at: now,
        started_at: Some(now),
        ended_at: None,
        state,
        target_session_id: None,
        target_task_id: Some(format!("downstream-task-{}", task.id)),
        error: None,
        skipped_reason: None,
        failure_reason: None,
        metadata_json: None,
        created_at: now,
    }
}

// ---------------------------------------------------------------------
// pause_halts_subsequent_fires (Spec verification point 2)
// ---------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn pause_halts_subsequent_fires() {
    let h = boot_server().await;
    let store = ScheduledTasksStore::new(&h.pool);
    let task = make_task(
        DEFAULT_TENANT_ID,
        "pause-halt",
        ScheduledTaskStatus::Enabled,
        ConcurrencyPolicy::Allow,
    );
    store.create_task(&task).await.unwrap();

    let http = reqwest::Client::new();
    let url = format!("http://{}/api/v1/scheduled-tasks/{}/pause", h.addr, task.id);
    let resp = http.post(&url).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["status"].as_str(), Some("Paused"));
    assert_eq!(body["id"].as_str(), Some(task.id.as_str()));

    // Verify the row is now invisible to `due_now` even though
    // next_fire_at is still <= now once we shift now past it.  The
    // Runner only fires rows in status = Enabled.
    let now_plus = Utc::now() + ChronoDuration::seconds(120);
    let due = store.due_now(now_plus).await.unwrap();
    assert!(
        due.iter().all(|t| t.id != task.id),
        "paused row leaked into due_now"
    );

    let _ = &h._config;
}

// ---------------------------------------------------------------------
// resume_does_not_catchup_pause_window (Spec verification point 2)
// ---------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn resume_does_not_catchup_pause_window() {
    let h = boot_server().await;
    let store = ScheduledTasksStore::new(&h.pool);

    // Seed a Paused row whose previous next_fire_at is far in the
    // past (simulating a long pause window).  Resume must compute
    // next_fire_at from `now`, NOT from the stale stored value.
    let mut task = make_task(
        DEFAULT_TENANT_ID,
        "resume-no-catchup",
        ScheduledTaskStatus::Paused,
        ConcurrencyPolicy::Allow,
    );
    let stale_fire = Utc::now() - ChronoDuration::days(7);
    task.next_fire_at = Some(stale_fire);
    store.create_task(&task).await.unwrap();

    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/scheduled-tasks/{}/resume",
        h.addr, task.id
    );
    let before_resume = Utc::now();
    let resp = http.post(&url).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["status"].as_str(), Some("Enabled"));
    assert!(body["paused_until"].is_null());

    // next_fire_at must be strictly AFTER `before_resume` (the next
    // top-of-hour after now), not the stale 7-days-ago timestamp.
    let next_str = body["next_fire_at"].as_str().expect("next_fire_at populated");
    let next: chrono::DateTime<chrono::Utc> = chrono::DateTime::parse_from_rfc3339(next_str)
        .expect("rfc3339")
        .with_timezone(&chrono::Utc);
    assert!(
        next > before_resume,
        "resume's next_fire_at ({next}) should be > now ({before_resume}); the stale stored value ({stale_fire}) leaked through",
    );

    let _ = &h._config;
}

// ---------------------------------------------------------------------
// trigger_fires_immediately_respects_concurrency (Spec verification point 3)
// ---------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn trigger_fires_immediately_respects_concurrency() {
    let h = boot_server().await;
    let store = ScheduledTasksStore::new(&h.pool);
    let http = reqwest::Client::new();

    // Subcase 1: Allow -- triggers a new run unconditionally.
    let task_allow = make_task(
        DEFAULT_TENANT_ID,
        "trigger-allow",
        ScheduledTaskStatus::Enabled,
        ConcurrencyPolicy::Allow,
    );
    store.create_task(&task_allow).await.unwrap();
    let url = format!(
        "http://{}/api/v1/scheduled-tasks/{}/trigger",
        h.addr, task_allow.id
    );
    let resp = http.post(&url).json(&json!({})).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    let run_id = body["run"]["id"].as_str().expect("run id").to_string();
    assert_eq!(body["run"]["state"].as_str(), Some("Pending"));
    assert_eq!(
        body["run"]["scheduled_task_id"].as_str(),
        Some(task_allow.id.as_str()),
    );
    // Verify the row landed in the DB.
    let fetched = store.get_run(DEFAULT_TENANT_ID, &run_id).await.unwrap().unwrap();
    assert_eq!(fetched.state, RunState::Pending);

    // Subcase 2: Forbid + in-flight -- 409 + Skipped row.
    let task_forbid = make_task(
        DEFAULT_TENANT_ID,
        "trigger-forbid",
        ScheduledTaskStatus::Enabled,
        ConcurrencyPolicy::Forbid,
    );
    store.create_task(&task_forbid).await.unwrap();
    let in_flight = make_in_flight_run(&task_forbid, RunState::Running);
    store.create_run(&in_flight).await.unwrap();
    let url = format!(
        "http://{}/api/v1/scheduled-tasks/{}/trigger",
        h.addr, task_forbid.id
    );
    let resp = http.post(&url).json(&json!({})).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::CONFLICT);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["kind"].as_str(), Some("concurrency_forbid"));
    let skipped_id = body["run"]["id"].as_str().expect("run id").to_string();
    let skipped_row = store.get_run(DEFAULT_TENANT_ID, &skipped_id).await.unwrap().unwrap();
    assert_eq!(skipped_row.state, RunState::Skipped);
    assert_eq!(
        skipped_row.skipped_reason.as_deref(),
        Some("ConcurrencyForbid")
    );

    // Subcase 3: Replace + in-flight -- 200, in-flight flipped to
    // Replaced + new Pending dispatched.
    let task_replace = make_task(
        DEFAULT_TENANT_ID,
        "trigger-replace",
        ScheduledTaskStatus::Enabled,
        ConcurrencyPolicy::Replace,
    );
    store.create_task(&task_replace).await.unwrap();
    let in_flight = make_in_flight_run(&task_replace, RunState::Running);
    let old_run_id = in_flight.id.clone();
    store.create_run(&in_flight).await.unwrap();
    let url = format!(
        "http://{}/api/v1/scheduled-tasks/{}/trigger",
        h.addr, task_replace.id
    );
    let resp = http.post(&url).json(&json!({})).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["replaced_count"].as_u64(), Some(1));
    assert_eq!(
        body["replaced_run_ids"][0].as_str(),
        Some(old_run_id.as_str())
    );
    let new_run_id = body["run"]["id"].as_str().unwrap().to_string();
    // Old row is now Replaced.
    let old = store.get_run(DEFAULT_TENANT_ID, &old_run_id).await.unwrap().unwrap();
    assert_eq!(old.state, RunState::Replaced);
    assert_eq!(old.skipped_reason.as_deref(), Some("ConcurrencyReplace"));
    // New row exists and is Pending.
    let new = store.get_run(DEFAULT_TENANT_ID, &new_run_id).await.unwrap().unwrap();
    assert_eq!(new.state, RunState::Pending);

    let _ = &h._config;
}

// ---------------------------------------------------------------------
// trigger_override_prompt_overrides_task_spec_prompt
// ---------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn trigger_override_prompt_overrides_task_spec_prompt() {
    let h = boot_server().await;
    let store = ScheduledTasksStore::new(&h.pool);
    let task = make_task(
        DEFAULT_TENANT_ID,
        "trigger-override",
        ScheduledTaskStatus::Enabled,
        ConcurrencyPolicy::Allow,
    );
    store.create_task(&task).await.unwrap();

    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/scheduled-tasks/{}/trigger",
        h.addr, task.id
    );
    let resp = http
        .post(&url)
        .json(&json!({
            "override_prompt": "X",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    let run_id = body["run"]["id"].as_str().unwrap().to_string();

    // The run row's metadata_json carries the override pointer.
    let meta = body["run"]["metadata_json"].as_object().expect("metadata");
    let extras_id = meta["override_prompt_id"].as_str().expect("override id");

    // The extras row carries the override prompt verbatim.
    let extras = store
        .get_run_extras(DEFAULT_TENANT_ID, &run_id)
        .await
        .unwrap()
        .expect("extras row");
    assert_eq!(extras.id, extras_id);
    assert_eq!(extras.override_prompt.as_deref(), Some("X"));

    // The stored task spec is unchanged -- the override does NOT leak
    // into the task_payload_json.prompt field.
    let stored = store.get_task(DEFAULT_TENANT_ID, &task.id).await.unwrap().unwrap();
    let stored_prompt = match &stored.target {
        ScheduledTaskSpec::Task { task_payload_json } => {
            task_payload_json["prompt"].as_str().unwrap().to_string()
        }
        _ => unreachable!(),
    };
    assert_eq!(stored_prompt, "stored prompt");

    let _ = &h._config;
}

// ---------------------------------------------------------------------
// cancel_inflight_run
// ---------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn cancel_inflight_run() {
    let h = boot_server().await;
    let store = ScheduledTasksStore::new(&h.pool);

    let task = make_task(
        DEFAULT_TENANT_ID,
        "cancel-inflight",
        ScheduledTaskStatus::Enabled,
        ConcurrencyPolicy::Allow,
    );
    store.create_task(&task).await.unwrap();
    let run = make_in_flight_run(&task, RunState::Running);
    let run_id = run.id.clone();
    store.create_run(&run).await.unwrap();

    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/scheduled-tasks/{}/runs/{}/cancel",
        h.addr, task.id, run_id
    );

    // First cancel: row transitions to Cancelled.
    let resp = http.post(&url).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["state"].as_str(), Some("Cancelled"));
    assert!(body["ended_at"].is_string());
    let fetched = store.get_run(DEFAULT_TENANT_ID, &run_id).await.unwrap().unwrap();
    assert_eq!(fetched.state, RunState::Cancelled);

    // Second cancel: idempotent -- returns 200 with unchanged row.
    let resp = http.post(&url).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body2: Value = resp.json().await.unwrap();
    assert_eq!(body2["state"].as_str(), Some("Cancelled"));
    // ended_at preserved (not refreshed).
    assert_eq!(body2["ended_at"], body["ended_at"]);

    let _ = &h._config;
}

// ---------------------------------------------------------------------
// Supplementary: pause_is_idempotent
// ---------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn pause_is_idempotent() {
    let h = boot_server().await;
    let store = ScheduledTasksStore::new(&h.pool);
    let task = make_task(
        DEFAULT_TENANT_ID,
        "pause-idempotent",
        ScheduledTaskStatus::Paused,
        ConcurrencyPolicy::Allow,
    );
    store.create_task(&task).await.unwrap();

    let http = reqwest::Client::new();
    let url = format!("http://{}/api/v1/scheduled-tasks/{}/pause", h.addr, task.id);
    let resp = http.post(&url).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["status"].as_str(), Some("Paused"));

    // updated_at should be the stored value (no churn on idempotent
    // pause).
    let fetched = store.get_task(DEFAULT_TENANT_ID, &task.id).await.unwrap().unwrap();
    assert_eq!(fetched.status, ScheduledTaskStatus::Paused);
    assert_eq!(fetched.updated_at, task.updated_at);

    let _ = &h._config;
}

// ---------------------------------------------------------------------
// Supplementary: resume_already_enabled_is_idempotent
// ---------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn resume_already_enabled_is_idempotent() {
    let h = boot_server().await;
    let store = ScheduledTasksStore::new(&h.pool);
    let task = make_task(
        DEFAULT_TENANT_ID,
        "resume-idempotent",
        ScheduledTaskStatus::Enabled,
        ConcurrencyPolicy::Allow,
    );
    store.create_task(&task).await.unwrap();
    let original_updated_at = task.updated_at;

    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/scheduled-tasks/{}/resume",
        h.addr, task.id
    );
    let resp = http.post(&url).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["status"].as_str(), Some("Enabled"));

    // updated_at should be the stored value (no churn).
    let fetched = store.get_task(DEFAULT_TENANT_ID, &task.id).await.unwrap().unwrap();
    assert_eq!(fetched.updated_at, original_updated_at);

    let _ = &h._config;
}

// ---------------------------------------------------------------------
// Supplementary: pause_does_not_cancel_inflight_runs
// ---------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn pause_does_not_cancel_inflight_runs() {
    let h = boot_server().await;
    let store = ScheduledTasksStore::new(&h.pool);
    let task = make_task(
        DEFAULT_TENANT_ID,
        "pause-keeps-inflight",
        ScheduledTaskStatus::Enabled,
        ConcurrencyPolicy::Allow,
    );
    store.create_task(&task).await.unwrap();
    // No downstream task: the server's runner tracks every running run whose
    // downstream task it can name, and a downstream task that does not exist
    // fails the run (`scheduled_launch::task_outcome`). The fixture's task id
    // names no task, so a runner pass between this insert and the assertion
    // would fail the run for a reason that has nothing to do with the pause
    // (it did whenever the server started quickly enough for the runner's
    // first pass to come after the insert).
    let in_flight = ScheduledTaskRun {
        target_task_id: None,
        ..make_in_flight_run(&task, RunState::Running)
    };
    store.create_run(&in_flight).await.unwrap();

    let http = reqwest::Client::new();
    let url = format!("http://{}/api/v1/scheduled-tasks/{}/pause", h.addr, task.id);
    let resp = http.post(&url).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);

    let fetched = store.get_run(DEFAULT_TENANT_ID, &in_flight.id).await.unwrap().unwrap();
    assert_eq!(fetched.state, RunState::Running);
    assert!(
        fetched.ended_at.is_none(),
        "pause cancelled an in-flight run"
    );

    let _ = &h._config;
}

// ---------------------------------------------------------------------
// Supplementary: trigger_unknown_id_returns_404
// ---------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn trigger_unknown_id_returns_404() {
    let h = boot_server().await;
    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/scheduled-tasks/{}/trigger",
        h.addr, "does-not-exist"
    );
    let resp = http.post(&url).json(&json!({})).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);

    let _ = &h._config;
}

// ---------------------------------------------------------------------
// Supplementary: cancel_unknown_run_id_returns_404
// ---------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn cancel_unknown_run_id_returns_404() {
    let h = boot_server().await;
    let store = ScheduledTasksStore::new(&h.pool);
    let task = make_task(
        DEFAULT_TENANT_ID,
        "cancel-unknown-run",
        ScheduledTaskStatus::Enabled,
        ConcurrencyPolicy::Allow,
    );
    store.create_task(&task).await.unwrap();

    let http = reqwest::Client::new();

    // Unknown parent task id -> 404.
    let url = format!(
        "http://{}/api/v1/scheduled-tasks/{}/runs/{}/cancel",
        h.addr, "no-such-task", "no-such-run"
    );
    let resp = http.post(&url).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);

    // Existing parent, unknown run -> 404.
    let url = format!(
        "http://{}/api/v1/scheduled-tasks/{}/runs/{}/cancel",
        h.addr, task.id, "no-such-run"
    );
    let resp = http.post(&url).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);

    let _ = &h._config;
}

// ---------------------------------------------------------------------
// Supplementary: cancel_terminal_run_returns_200_unchanged
// ---------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn cancel_terminal_run_returns_200_unchanged() {
    let h = boot_server().await;
    let store = ScheduledTasksStore::new(&h.pool);
    let task = make_task(
        DEFAULT_TENANT_ID,
        "cancel-terminal",
        ScheduledTaskStatus::Enabled,
        ConcurrencyPolicy::Allow,
    );
    store.create_task(&task).await.unwrap();
    // Seed a Succeeded row directly so cancel can no-op.
    let now = Utc::now();
    let succeeded = ScheduledTaskRun {
        id: uuid::Uuid::now_v7().to_string(),
        scheduled_task_id: task.id.clone(),
        org_id: task.org_id.clone(),
        fire_at: now,
        started_at: Some(now),
        ended_at: Some(now),
        state: RunState::Succeeded,
        target_session_id: None,
        target_task_id: Some("downstream-done".to_string()),
        error: None,
        skipped_reason: None,
        failure_reason: None,
        metadata_json: None,
        created_at: now,
    };
    store.create_run(&succeeded).await.unwrap();

    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/scheduled-tasks/{}/runs/{}/cancel",
        h.addr, task.id, succeeded.id
    );
    let resp = http.post(&url).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["state"].as_str(), Some("Succeeded"));

    // Store still shows Succeeded.
    let fetched = store.get_run(DEFAULT_TENANT_ID, &succeeded.id).await.unwrap().unwrap();
    assert_eq!(fetched.state, RunState::Succeeded);

    let _ = &h._config;
}

// ---------------------------------------------------------------------
// Supplementary: trigger_labels_pass_through_to_dispatched_task
// ---------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn trigger_labels_pass_through_to_dispatched_task() {
    let h = boot_server().await;
    let store = ScheduledTasksStore::new(&h.pool);
    let task = make_task(
        DEFAULT_TENANT_ID,
        "trigger-labels",
        ScheduledTaskStatus::Enabled,
        ConcurrencyPolicy::Allow,
    );
    store.create_task(&task).await.unwrap();

    let http = reqwest::Client::new();
    let url = format!(
        "http://{}/api/v1/scheduled-tasks/{}/trigger",
        h.addr, task.id
    );
    let resp = http
        .post(&url)
        .json(&json!({
            "labels": ["urgent", "ops-review"],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    let run_id = body["run"]["id"].as_str().unwrap().to_string();

    // The run row's metadata_json echoes the labels for audit.
    let meta = body["run"]["metadata_json"].as_object().expect("metadata");
    let labels = meta["labels"].as_array().expect("labels array");
    let labels: Vec<&str> = labels.iter().filter_map(|v| v.as_str()).collect();
    assert_eq!(labels, vec!["urgent", "ops-review"]);

    // The extras row carries the labels verbatim.
    let extras = store
        .get_run_extras(DEFAULT_TENANT_ID, &run_id)
        .await
        .unwrap()
        .expect("extras row");
    assert_eq!(
        extras.labels,
        vec!["urgent".to_string(), "ops-review".to_string()]
    );

    let _ = &h._config;
}

// ---------------------------------------------------------------------
// Supplementary: pause_sends_wakeup_to_runner
//
// `Server::with_state` overrides `AppState::scheduled_tasks_wakeup_tx`
// with the production Runner's tx half (so the booted server is a
// live, end-to-end scheduling host).  That means a test cannot
// intercept the wake-up directly without disabling the Runner spawn
// itself.  Instead, we verify the lifecycle-handler chain at the
// handler-layer invariant: after the pause endpoint returns 200, the
// task row is observable as `Paused` from the same in-process pool,
// and a subsequent re-poll via `due_now` (the Runner's main-loop SQL)
// drops the row.  This is the observable behaviour that motivates the
// wake-up: the Runner re-polls and the paused row is filtered out.
//
// The handler's call to `state.scheduled_tasks_wakeup_tx.send(())`
// itself is best-effort and silently no-ops in test contexts (the
// boot path may spawn the runner with its own receiver); the
// production wiring is exercised end-to-end by the runner-integration
// tests in `ah-scheduled-tasks-runtime`.
// ---------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn pause_sends_wakeup_to_runner() {
    let h = boot_server().await;
    let store = ScheduledTasksStore::new(&h.pool);
    let task = make_task(
        DEFAULT_TENANT_ID,
        "pause-wakeup",
        ScheduledTaskStatus::Enabled,
        ConcurrencyPolicy::Allow,
    );
    store.create_task(&task).await.unwrap();

    let http = reqwest::Client::new();
    let url = format!("http://{}/api/v1/scheduled-tasks/{}/pause", h.addr, task.id);
    let resp = http.post(&url).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);

    // Observable wake-up consequence: due_now (the Runner's main-loop
    // SQL) now drops the paused row even with a `now` past the
    // previous next_fire_at.  This is the post-condition the Runner
    // would observe after consuming the wake-up.
    let now_plus = Utc::now() + chrono::Duration::seconds(120);
    let due = store.due_now(now_plus).await.unwrap();
    assert!(
        due.iter().all(|t| t.id != task.id),
        "post-pause due_now still surfaced the paused row"
    );

    let _ = &h._config;
}
