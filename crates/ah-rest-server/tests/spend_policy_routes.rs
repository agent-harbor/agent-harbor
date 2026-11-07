// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hierarchical spend policy over HTTP: `PUT` and `GET /api/v1/spend/policies`,
//! and the task-creation gate for misspelled spend keys
//! (`specs/Spend-Circuit-Breakers.md` §"Declarative Budget Configuration" and
//! §"Layered Precedence and Monotonic Tightening").
//!
//! No mocks: the real server, the real SQLite database (the fragment store is
//! written through `ah_local_db` on the same file the server reads), and the real
//! handlers. Local requests carry the owner role, so the admin gate is exercised
//! on the same path a real deployment uses.

use std::path::Path;

use ah_local_db::{ConfigFragmentsStore, Database, FragmentScope, NewConfigFragment, PoolConfig};
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, dependencies::DefaultServerDependencies,
};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::{net::TcpListener, task::JoinHandle};

struct Harness {
    base_url: String,
    db_path: std::path::PathBuf,
    handle: JoinHandle<()>,
    _tmp: tempfile::TempDir,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn spawn_server() -> Harness {
    let tmp = tempfile::tempdir().expect("tempdir");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let db_path = tmp.path().join("rest.sqlite");
    let config = ServerConfig {
        bind_addr: addr,
        database_path: db_path.to_string_lossy().to_string(),
        recordings_dir: Some(tmp.path().join("recordings")),
        deployment_mode: DeploymentMode::SingleUser,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone()).await.expect("deps");
    let (state, _abort_handles) = deps.into_state_with_abort_handles();
    let server = Server::with_state(config, state).await.expect("server");
    let server = server.bind_with_listener(listener).await.expect("listener");
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        server.serve().await.expect("serve");
    });
    let client = Client::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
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
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    Harness {
        base_url,
        db_path,
        handle,
        _tmp: tmp,
    }
}

async fn put_policy(harness: &Harness, body: &Value) -> (StatusCode, String) {
    let response = Client::new()
        .put(format!("{}/api/v1/spend/policies", harness.base_url))
        .json(body)
        .send()
        .await
        .expect("put");
    let status = response.status();
    (status, response.text().await.unwrap_or_default())
}

async fn get_policy(harness: &Harness, query: &str) -> Value {
    let response = Client::new()
        .get(format!("{}/api/v1/spend/policies{query}", harness.base_url))
        .send()
        .await
        .expect("get");
    assert_eq!(response.status(), StatusCode::OK, "GET must succeed");
    response.json().await.expect("json")
}

fn task_body(workspace: &Path) -> Value {
    json!({
        "prompt": "a task",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "workspace_path": workspace.to_string_lossy(),
        "working_copy_mode": "in_place",
        "agents": [{ "type": "claude", "version": "latest", "count": 1, "settings": { "model": "sonnet" } }],
        "llmProvider": { "apiStyle": "anthropic", "baseUrl": "http://127.0.0.1:9/dead", "apiKey": "k" },
        "output": { "format": "text", "flavor": "native" },
    })
}

/// Write an org `spend` fragment straight into the server's database file, the
/// way a path that does not validate would. The task gate must catch it.
async fn write_org_spend_fragment_directly(db_path: &Path, document: Value) {
    let db = Database::open_sqlite_path(db_path, &PoolConfig::default())
        .await
        .expect("open server database");
    ConfigFragmentsStore::for_database(&db)
        .upsert_fragment(
            ah_local_db::DEFAULT_TENANT_ID,
            &NewConfigFragment {
                scope: FragmentScope::Org,
                scope_key: String::new(),
                fragment_name: "spend".to_string(),
                document,
                enforced: Vec::new(),
                updated_by: None,
            },
        )
        .await
        .expect("write spend fragment");
}

#[tokio::test]
async fn put_org_policy_is_read_back_with_its_layer() {
    let harness = spawn_server().await;
    let (status, body) = put_policy(
        &harness,
        &json!({
            "scope": "org",
            "enforced": ["spend.monthly_usd"],
            "policy": { "monthly_usd": 1000.0 }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "valid org policy stores: {body}");

    let view = get_policy(&harness, "").await;
    let monthly = &view["effective"]["numeric"]["monthly_usd"];
    assert_eq!(
        monthly["value"],
        json!(1_000_000_000u64),
        "exact microdollars"
    );
    assert_eq!(monthly["set_by"], json!("org-db"));
    assert_eq!(monthly["pinned_by"], json!("org-db"));
}

#[tokio::test]
async fn put_rejects_misspelled_key_fail_closed() {
    let harness = spawn_server().await;
    let (status, body) = put_policy(
        &harness,
        &json!({ "scope": "org", "policy": { "per_campain_usd": 50.0 } }),
    )
    .await;
    // Negative control: the typo is a refusal, not a stored uncapped policy.
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "typo refused: {body}"
    );
    assert!(
        body.contains("per_campain_usd"),
        "error names the key: {body}"
    );
    let view = get_policy(&harness, "").await;
    assert!(
        view["effective"]["numeric"].get("per_campaign_usd").is_none(),
        "nothing was stored: {view}"
    );
}

#[tokio::test]
async fn team_write_above_org_pin_is_refused_and_a_lower_one_tightens() {
    let harness = spawn_server().await;
    let (status, body) = put_policy(
        &harness,
        &json!({
            "scope": "org",
            "enforced": ["spend.monthly_usd"],
            "policy": { "monthly_usd": 1000.0 }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "org pin stores: {body}");

    // The org pin binds the team layer: a higher team cap is refused, not widened.
    let (status, body) = put_policy(
        &harness,
        &json!({ "scope": "team", "team_key": "platform", "policy": { "monthly_usd": 2000.0 } }),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "widening refused: {body}");
    assert!(
        body.contains("monthly_usd"),
        "refusal names the key: {body}"
    );

    // A lower team cap is accepted and tightens the effective value.
    let (status, body) = put_policy(
        &harness,
        &json!({ "scope": "team", "team_key": "platform", "policy": { "monthly_usd": 500.0 } }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "tightening stores: {body}");
    let view = get_policy(&harness, "?team=platform").await;
    let monthly = &view["effective"]["numeric"]["monthly_usd"];
    assert_eq!(monthly["value"], json!(500_000_000u64));
    assert_eq!(monthly["set_by"], json!("team-db"));
    assert_eq!(monthly["pinned_by"], json!("org-db"));
}

#[tokio::test]
async fn team_scope_requires_a_team_key() {
    let harness = spawn_server().await;
    let (status, _) = put_policy(
        &harness,
        &json!({ "scope": "team", "policy": { "monthly_usd": 500.0 } }),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn task_creation_refuses_a_misspelled_stored_spend_key() {
    let harness = spawn_server().await;
    let workspace = harness._tmp.path().join("ws");
    std::fs::create_dir_all(&workspace).expect("workspace");
    write_org_spend_fragment_directly(&harness.db_path, json!({ "spend": { "daily_usdd": 10.0 } }))
        .await;

    let response = Client::new()
        .post(format!("{}/api/v1/tasks", harness.base_url))
        .json(&task_body(&workspace))
        .send()
        .await
        .expect("post task");
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "refused at task creation: {body}"
    );
    assert!(body.contains("daily_usdd"), "refusal names the key: {body}");
}

#[tokio::test]
async fn task_creation_is_not_refused_for_spend_once_the_stored_policy_is_valid() {
    let harness = spawn_server().await;
    let workspace = harness._tmp.path().join("ws");
    std::fs::create_dir_all(&workspace).expect("workspace");
    write_org_spend_fragment_directly(&harness.db_path, json!({ "spend": { "daily_usdd": 10.0 } }))
        .await;
    // The valid write replaces the misspelled fragment.
    let (status, body) = put_policy(
        &harness,
        &json!({ "scope": "org", "policy": { "daily_usd": 10.0 } }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "valid policy replaces it: {body}");

    let response = Client::new()
        .post(format!("{}/api/v1/tasks", harness.base_url))
        .json(&task_body(&workspace))
        .send()
        .await
        .expect("post task");
    let body = response.text().await.unwrap_or_default();
    assert!(
        !body.contains("spend policy configuration refused"),
        "the spend gate does not refuse a valid policy: {body}"
    );
}

/// The layer checker names a typo in each of the three spec'd sections. Pure
/// function over the layer document, so no server is needed.
#[test]
fn layer_check_names_typos_in_departments_and_role_budgets() {
    use ah_rest_server::budget::refuse_misspelled_spend_sections;

    let departments =
        json!({ "spend": { "departments": { "security-research": { "per_campain_usd": 30.0 } } } });
    let err = refuse_misspelled_spend_sections(&departments).expect_err("department typo refused");
    assert!(
        err.contains("per_campain_usd"),
        "names the department key: {err}"
    );

    let role = json!({ "org": { "roles": [ { "id": "implementer", "budget": { "daily_usdd": 80.0 } } ] } });
    let err = refuse_misspelled_spend_sections(&role).expect_err("role-budget typo refused");
    assert!(
        err.contains("daily_usdd"),
        "names the role-budget key: {err}"
    );

    let valid = json!({ "spend": { "daily_usd": 150.0 }, "org": { "roles": [ { "id": "implementer", "budget": { "daily_usd": 80.0 } } ] } });
    refuse_misspelled_spend_sections(&valid).expect("valid sections are accepted");
}

/// A pin declared in a PUT reads back as the pinning layer, and a later PUT that
/// omits `enforced` replaces the fragment's pins, so the pin is cleared. The
/// request's `enforced` list is the fragment's pin list; nothing is carried over.
#[tokio::test]
async fn a_declared_pin_reads_back_and_a_later_put_without_one_clears_it() {
    let harness = spawn_server().await;
    let (status, body) = put_policy(
        &harness,
        &json!({
            "scope": "org",
            "enforced": ["spend.monthly_usd"],
            "policy": { "monthly_usd": 1000.0 }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "pinned org policy stores: {body}");
    let pinned = get_policy(&harness, "").await;
    assert_eq!(
        pinned["effective"]["numeric"]["monthly_usd"]["pinned_by"],
        json!("org-db")
    );

    let (status, body) = put_policy(
        &harness,
        &json!({ "scope": "org", "policy": { "monthly_usd": 1000.0 } }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "unpinned org policy stores: {body}");
    let cleared = get_policy(&harness, "").await;
    let monthly = &cleared["effective"]["numeric"]["monthly_usd"];
    assert_eq!(
        monthly["value"],
        json!(1_000_000_000u64),
        "the value is unchanged"
    );
    assert_eq!(
        monthly["pinned_by"],
        Value::Null,
        "no pin remains after the PUT"
    );
}
