// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for the Scheduled Tasks REST surface
//! (Milestone S.2).  Boots a real `ah-rest-server` against a
//! per-test SQLite tempfile (NOT `:memory:`) and exercises:
//!
//!   * `scheduled_task_crud_round_trip` — POST → GET → PATCH →
//!     DELETE; soft-delete leaves the row visible to GET with
//!     `status = Disabled`; default LIST hides it; the
//!     `?include_disabled=true` filter surfaces it.
//!   * `tenant_isolation_on_rest` — tenant A's tasks are invisible to
//!     tenant B.  Mirrors the store-layer pattern from the F.2 CRUD
//!     test because single-user-mode REST cannot impersonate a
//!     second tenant.
//!   * `validation_errors_returned_as_400` — empty body, missing
//!     required field, unknown enum variant all surface as 4xx; GET /
//!     PATCH / DELETE on an unknown id surface 404.
//!   * `duplicate_name_returns_409` — POST with a colliding
//!     `(org_id, name)` pair surfaces 409.
//!   * `patch_status_to_paused_persists` — flipping status via PATCH
//!     lands in the DB.
//!   * `patch_with_no_fields_is_noop` — empty PATCH body returns 200
//!     with the current row unchanged.
//!   * `list_paused_filter_works` — `?paused=true` returns only
//!     paused rows.
//!   * `cross_tenant_get_returns_404` — explicit existence-leak test
//!     via the store layer.

use std::sync::atomic::{AtomicU64, Ordering};

use ah_delegated_agent_session::AUDIT_LOG_REAP_TASK_ID;
use ah_domain_types::scheduled_task::{
    ConcurrencyPolicy, HistoryRetention, MisfirePolicy, ScheduleSpec, ScheduleTrigger,
    ScheduledTask, ScheduledTaskSpec, ScheduledTaskStatus,
};
use ah_local_db::{DEFAULT_TENANT_ID, ScheduledTasksStore};
use ah_rest_server::Server;
use ah_rest_server::config::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use chrono::Utc;
use serde_json::{Value, json};

static DB_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Return the list `items` excluding the built-in system-managed task.
///
/// The REST server seeds a `system.audit_log_reap.daily` scheduled task
/// under the default tenant at startup (Scheduled-Tasks spec F.13;
/// `ensure_audit_log_reap_seeded`, idempotent via the fixed id
/// `system-audit-log-reap-daily`). These tests assert on the user-created
/// rows under the default tenant, so the system row must be filtered out
/// before counting or indexing — otherwise every default-tenant list is
/// off by one.
fn user_items(body: &Value) -> Vec<&Value> {
    body["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter(|item| item["id"].as_str() != Some(AUDIT_LOG_REAP_TASK_ID))
        .collect()
}

fn fresh_db_path() -> String {
    let pid = std::process::id();
    let n = DB_COUNTER.fetch_add(1, Ordering::SeqCst);
    let p = std::env::temp_dir().join(format!("ah_scheduled_tasks_rest_{pid}_{n}.sqlite"));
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

/// Minimum-viable POST body for a scheduled task.  The test mutates
/// `name` etc. as needed; this centralizes the shape so individual
/// tests stay focused on the assertion under test.
fn sample_body(name: &str) -> Value {
    json!({
        "name": name,
        "description": "an example scheduled task",
        "schedule": {
            "trigger": { "kind": "cron", "expression": "0 9 * * *" },
            "timezone": "UTC",
            "jitter_secs": 60,
        },
        "target": {
            "kind": "task",
            "task_payload_json": { "prompt": "scan things", "workspace_id": "ws-1" }
        },
        "concurrency_policy": "Forbid",
        "misfire_policy": { "kind": "run_once" },
        "history_retention": { "max_runs": 100, "max_age_days": 30 }
    })
}

// ---------------------------------------------------------------------------
// 1. scheduled_task_crud_round_trip (S.2 verification entry 1)
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn scheduled_task_crud_round_trip() {
    let h = boot_server().await;
    let http = reqwest::Client::new();
    let base = format!("http://{}/api/v1/scheduled-tasks", h.addr);

    // POST → 201 + body shape.
    let body = sample_body("daily-scan");
    let resp = http.post(&base).json(&body).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
    let created: Value = resp.json().await.unwrap();
    let id = created["id"].as_str().expect("id").to_string();
    assert!(!id.is_empty());
    assert_eq!(created["name"].as_str(), Some("daily-scan"));
    assert_eq!(created["status"].as_str(), Some("Enabled"));
    assert_eq!(created["consecutive_failure_count"].as_u64(), Some(0));
    // An enabled task is created with its first fire (issue
    // `2026-10-11-rest-created-scheduled-tasks-never-fire`: it was stored
    // with none, so the runner never fired it).
    let next_fire_at = created["next_fire_at"].as_str().expect("the first fire");
    assert!(next_fire_at > created["created_at"].as_str().unwrap());
    assert!(created["last_fire_at"].is_null());
    assert!(created["last_run_state"].is_null());
    assert_eq!(created["org_id"].as_str(), Some(DEFAULT_TENANT_ID));

    // Server allocated id, created_at, updated_at — clients didn't
    // supply them.  Verify they exist and are non-null.
    assert!(created["created_at"].is_string());
    assert!(created["updated_at"].is_string());

    // GET by id → 200 + byte-equal shape.
    let resp = http.get(format!("{base}/{id}")).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let fetched: Value = resp.json().await.unwrap();
    assert_eq!(fetched, created);

    // PATCH a subset of fields → 200; untouched fields preserved.
    let patch = json!({
        "description": "updated description",
        "concurrency_policy": "Replace",
    });
    let resp = http.patch(format!("{base}/{id}")).json(&patch).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let patched: Value = resp.json().await.unwrap();
    assert_eq!(patched["description"].as_str(), Some("updated description"));
    assert_eq!(patched["concurrency_policy"].as_str(), Some("Replace"));
    // Untouched fields preserved.
    assert_eq!(patched["name"].as_str(), Some("daily-scan"));
    assert_eq!(patched["schedule"], created["schedule"]);
    assert_eq!(patched["target"], created["target"]);
    assert_eq!(patched["misfire_policy"], created["misfire_policy"]);
    assert_eq!(patched["history_retention"], created["history_retention"]);
    // updated_at advanced.
    assert_ne!(patched["updated_at"], created["updated_at"]);

    // LIST: default hides nothing yet (the row is Enabled).
    let resp = http.get(&base).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    let items = user_items(&body);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"].as_str(), Some(id.as_str()));

    // DELETE → 204 (soft delete).
    let resp = http.delete(format!("{base}/{id}")).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::NO_CONTENT);

    // GET still finds the row; status now Disabled.
    let resp = http.get(format!("{base}/{id}")).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let after_delete: Value = resp.json().await.unwrap();
    assert_eq!(after_delete["status"].as_str(), Some("Disabled"));

    // Default LIST hides Disabled rows.
    let resp = http.get(&base).send().await.unwrap();
    let body: Value = resp.json().await.unwrap();
    assert_eq!(user_items(&body).len(), 0);

    // ?include_disabled=true surfaces it.
    let resp = http.get(format!("{base}?include_disabled=true")).send().await.unwrap();
    let body: Value = resp.json().await.unwrap();
    let items = user_items(&body);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"].as_str(), Some(id.as_str()));
    assert_eq!(items[0]["status"].as_str(), Some("Disabled"));

    // Sanity: keep the harness alive until here so the server doesn't
    // race the assertions.
    let _ = &h._config;
}

// ---------------------------------------------------------------------------
// 2. tenant_isolation_on_rest (S.2 verification entry 2)
//
// Same approach as `delegated_agents_crud::tenant_isolation_on_rest`: the
// single-user-mode REST server cannot impersonate a second tenant via
// HTTP, so we exercise the gate at the store layer (the same code path
// the REST handler runs after tenant extraction), then verify the HTTP
// list under the default tenant surfaces only the default-tenant row.
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn tenant_isolation_on_rest() {
    let h = boot_server().await;
    let store = ScheduledTasksStore::new(&h.pool);

    const TENANT_A: &str = "00000000-0000-0000-0000-00000000000a";
    const TENANT_B: &str = "00000000-0000-0000-0000-00000000000b";

    // Two rows: one in tenant A, one in tenant B.
    let now = Utc::now();
    let make_task = |tenant: &str, name: &str| ScheduledTask {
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
            task_payload_json: json!({ "prompt": "x" }),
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
    };
    let task_a = make_task(TENANT_A, "task-a");
    let task_b = make_task(TENANT_B, "task-b");
    store.create_task(&task_a).await.expect("create A");
    store.create_task(&task_b).await.expect("create B");

    // Store-level: tenant A only sees its own row, tenant B only sees
    // its own.
    let listed_a = store.list_tasks(TENANT_A, false).await.expect("list A");
    assert_eq!(listed_a.len(), 1);
    assert_eq!(listed_a[0].id, task_a.id);
    let listed_b = store.list_tasks(TENANT_B, false).await.expect("list B");
    assert_eq!(listed_b.len(), 1);
    assert_eq!(listed_b[0].id, task_b.id);

    // Cross-tenant GET → None.  The REST handler relies on this to
    // translate into 404.
    assert!(store.get_task(TENANT_B, &task_a.id).await.unwrap().is_none());
    assert!(store.get_task(TENANT_A, &task_b.id).await.unwrap().is_none());

    // Seed one extra row in the default tenant so the HTTP list has
    // exactly one item the REST client sees.
    store
        .create_task(&make_task(DEFAULT_TENANT_ID, "default-row"))
        .await
        .expect("create default");

    let http = reqwest::Client::new();
    let resp = http
        .get(format!("http://{}/api/v1/scheduled-tasks", h.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    let items = user_items(&body);
    assert_eq!(
        items.len(),
        1,
        "HTTP list under default tenant must NOT surface tenant-A / -B rows; got {items:?}",
    );
    assert_eq!(items[0]["name"].as_str(), Some("default-row"));
    assert_eq!(items[0]["org_id"].as_str(), Some(DEFAULT_TENANT_ID));
}

// ---------------------------------------------------------------------------
// 3. validation_errors_returned_as_400 (S.2 verification entry 3)
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn validation_errors_returned_as_400() {
    let h = boot_server().await;
    let http = reqwest::Client::new();
    let base = format!("http://{}/api/v1/scheduled-tasks", h.addr);

    // 1) Empty body → 4xx (axum's Json extractor returns 415 / 422 by
    //    default; the spec calls for 4xx, not the exact code).
    let resp = http.post(&base).body("").send().await.unwrap();
    assert!(
        resp.status().is_client_error(),
        "empty body should be 4xx; got {}",
        resp.status()
    );

    // 2) Missing required field (`schedule`).
    let resp = http
        .post(&base)
        .json(&json!({
            "name": "x",
            "target": { "kind": "task", "task_payload_json": {} }
        }))
        .send()
        .await
        .unwrap();
    assert!(
        resp.status().is_client_error(),
        "missing schedule should be 4xx; got {}",
        resp.status()
    );

    // 3) Unknown enum variant on trigger.kind.
    let resp = http
        .post(&base)
        .json(&json!({
            "name": "x",
            "schedule": { "trigger": { "kind": "not_a_real_kind", "expression": "0 * * * *" } },
            "target": { "kind": "task", "task_payload_json": {} }
        }))
        .send()
        .await
        .unwrap();
    assert!(
        resp.status().is_client_error(),
        "unknown trigger.kind should be 4xx; got {}",
        resp.status()
    );

    // 4) Unknown enum variant on concurrency_policy.
    let resp = http
        .post(&base)
        .json(&json!({
            "name": "x",
            "schedule": { "trigger": { "kind": "cron", "expression": "0 * * * *" } },
            "target": { "kind": "task", "task_payload_json": {} },
            "concurrency_policy": "NotAPolicy"
        }))
        .send()
        .await
        .unwrap();
    assert!(
        resp.status().is_client_error(),
        "unknown concurrency_policy should be 4xx; got {}",
        resp.status()
    );

    // 5) Unknown enum variant on misfire_policy.kind.
    let resp = http
        .post(&base)
        .json(&json!({
            "name": "x",
            "schedule": { "trigger": { "kind": "cron", "expression": "0 * * * *" } },
            "target": { "kind": "task", "task_payload_json": {} },
            "misfire_policy": { "kind": "not_a_real_misfire" }
        }))
        .send()
        .await
        .unwrap();
    assert!(
        resp.status().is_client_error(),
        "unknown misfire_policy.kind should be 4xx; got {}",
        resp.status()
    );

    // 6) GET / PATCH / DELETE on unknown id → 404.
    let resp = http.get(format!("{base}/does-not-exist")).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);

    let resp = http
        .patch(format!("{base}/does-not-exist"))
        .json(&json!({ "name": "y" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);

    let resp = http.delete(format!("{base}/does-not-exist")).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);
}

// ---------------------------------------------------------------------------
// 4. duplicate_name_returns_409 (supplementary)
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn duplicate_name_returns_409() {
    let h = boot_server().await;
    let http = reqwest::Client::new();
    let base = format!("http://{}/api/v1/scheduled-tasks", h.addr);

    let body = sample_body("collide");
    let resp = http.post(&base).json(&body).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::CREATED);

    let resp = http.post(&base).json(&body).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::CONFLICT);
    let payload: Value = resp.json().await.unwrap();
    assert_eq!(
        payload["error"].as_str(),
        Some("scheduled_task_duplicate_name")
    );
}

// ---------------------------------------------------------------------------
// 5. patch_status_to_paused_persists (supplementary)
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn patch_status_to_paused_persists() {
    let h = boot_server().await;
    let http = reqwest::Client::new();
    let base = format!("http://{}/api/v1/scheduled-tasks", h.addr);

    // Create.
    let resp = http.post(&base).json(&sample_body("pause-me")).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::CREATED);
    let created: Value = resp.json().await.unwrap();
    let id = created["id"].as_str().unwrap().to_string();

    // PATCH status → Paused.
    let resp = http
        .patch(format!("{base}/{id}"))
        .json(&json!({ "status": "Paused" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let patched: Value = resp.json().await.unwrap();
    assert_eq!(patched["status"].as_str(), Some("Paused"));

    // Confirm via the store the persisted row is Paused.
    let store = ScheduledTasksStore::new(&h.pool);
    let from_db = store.get_task(DEFAULT_TENANT_ID, &id).await.unwrap().expect("row");
    assert_eq!(from_db.status, ScheduledTaskStatus::Paused);
}

// ---------------------------------------------------------------------------
// 6. patch_with_no_fields_is_noop (supplementary)
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn patch_with_no_fields_is_noop() {
    let h = boot_server().await;
    let http = reqwest::Client::new();
    let base = format!("http://{}/api/v1/scheduled-tasks", h.addr);

    let resp = http.post(&base).json(&sample_body("noop")).send().await.unwrap();
    let created: Value = resp.json().await.unwrap();
    let id = created["id"].as_str().unwrap().to_string();

    // Empty PATCH body → 200 + row data preserved.
    let resp = http.patch(format!("{base}/{id}")).json(&json!({})).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let after: Value = resp.json().await.unwrap();
    // The row carries the same name + status + schedule etc.  The
    // updated_at field may advance (we refresh it unconditionally);
    // that's intentional so the WebUI can observe "yes, the row was
    // touched" even on a noop PATCH.
    assert_eq!(after["name"], created["name"]);
    assert_eq!(after["description"], created["description"]);
    assert_eq!(after["status"], created["status"]);
    assert_eq!(after["schedule"], created["schedule"]);
    assert_eq!(after["target"], created["target"]);
    assert_eq!(after["concurrency_policy"], created["concurrency_policy"]);
    assert_eq!(after["misfire_policy"], created["misfire_policy"]);
    assert_eq!(after["history_retention"], created["history_retention"]);
}

// ---------------------------------------------------------------------------
// 7. list_paused_filter_works (supplementary)
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn list_paused_filter_works() {
    let h = boot_server().await;
    let http = reqwest::Client::new();
    let base = format!("http://{}/api/v1/scheduled-tasks", h.addr);

    // Create one enabled and one paused row.
    let resp_enabled = http.post(&base).json(&sample_body("enabled-row")).send().await.unwrap();
    assert_eq!(resp_enabled.status(), reqwest::StatusCode::CREATED);

    let mut paused_body = sample_body("paused-row");
    paused_body["status"] = json!("Paused");
    let resp_paused = http.post(&base).json(&paused_body).send().await.unwrap();
    assert_eq!(resp_paused.status(), reqwest::StatusCode::CREATED);

    // ?paused=true → only the paused row.
    let resp = http.get(format!("{base}?paused=true")).send().await.unwrap();
    let body: Value = resp.json().await.unwrap();
    let items = user_items(&body);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["name"].as_str(), Some("paused-row"));

    // ?paused=false → only the non-paused row (the system audit-log-reap
    // task is also non-paused, so filter it out before counting).
    let resp = http.get(format!("{base}?paused=false")).send().await.unwrap();
    let body: Value = resp.json().await.unwrap();
    let items = user_items(&body);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["name"].as_str(), Some("enabled-row"));

    // No filter → both user rows.
    let resp = http.get(&base).send().await.unwrap();
    let body: Value = resp.json().await.unwrap();
    assert_eq!(user_items(&body).len(), 2);
}

// ---------------------------------------------------------------------------
// 8. cross_tenant_get_returns_404 (supplementary)
//
// Explicit existence-leak guard: a GET / PATCH / DELETE on an id that
// belongs to another tenant must surface 404, never 403.  The REST
// surface in single-user mode can't impersonate a second tenant, so we
// confirm the property via the store-level `get_task` (the same call
// the REST handler makes after tenant extraction).
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn cross_tenant_get_returns_404() {
    let h = boot_server().await;
    let store = ScheduledTasksStore::new(&h.pool);

    const TENANT_A: &str = "00000000-0000-0000-0000-00000000000a";

    let now = Utc::now();
    let task_a = ScheduledTask {
        id: uuid::Uuid::now_v7().to_string(),
        org_id: TENANT_A.to_string(),
        name: "secret-task".to_string(),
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
            task_payload_json: json!({ "prompt": "x" }),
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
    };
    store.create_task(&task_a).await.expect("create");

    // Cross-tenant lookup from the default tenant → None.
    assert!(
        store.get_task(DEFAULT_TENANT_ID, &task_a.id).await.unwrap().is_none(),
        "default tenant must not see tenant A's scheduled task",
    );

    // Confirm via HTTP that the same id surfaces 404 under the default
    // tenant.
    let http = reqwest::Client::new();
    let resp = http
        .get(format!(
            "http://{}/api/v1/scheduled-tasks/{}",
            h.addr, task_a.id
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);
}

// ---------------------------------------------------------------------------
// 9. patch_clears_description_via_null
//
// Verifies the `Option<Option<T>>` tristate semantics: an explicit
// `null` in the PATCH body clears the stored value, distinct from an
// omitted field.
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "multi_thread")]
async fn patch_clears_description_via_null() {
    let h = boot_server().await;
    let http = reqwest::Client::new();
    let base = format!("http://{}/api/v1/scheduled-tasks", h.addr);

    let resp = http.post(&base).json(&sample_body("clear-me")).send().await.unwrap();
    let created: Value = resp.json().await.unwrap();
    let id = created["id"].as_str().unwrap().to_string();
    assert!(created["description"].is_string());

    // Explicit null → cleared.
    let resp = http
        .patch(format!("{base}/{id}"))
        .json(&json!({ "description": null }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let after: Value = resp.json().await.unwrap();
    assert!(after["description"].is_null());

    // Omit → stays cleared.
    let resp = http
        .patch(format!("{base}/{id}"))
        .json(&json!({ "name": "renamed" }))
        .send()
        .await
        .unwrap();
    let after: Value = resp.json().await.unwrap();
    assert!(after["description"].is_null());
    assert_eq!(after["name"].as_str(), Some("renamed"));
}
