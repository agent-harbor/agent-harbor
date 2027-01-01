// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `POST /api/v1/tasks` and `POST /api/v1/sessions` refuse a request that asks for
//! secret shielding, itself, through an override or through the execution profile
//! it names, before anything is stored: the session would not get it
//! (`specs/Outbound-Secret-Shielding.md` § "Launches that are refused"). The
//! controls are the same requests without it, and with the mode `off`.
//!
//! No mocks: the real server, configuration and handlers over HTTP; the server is
//! the read-only dependency set, which starts no task execution.

use ah_local_db::{
    ConfigFragmentsStore, ContractInsertOutcome, DEFAULT_TENANT_ID, ExecutionContracts,
    FragmentScope, NewConfigFragment, NewContract,
};
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, dependencies::DefaultServerDependencies, state::AppState,
};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tokio::{net::TcpListener, task::JoinHandle};

struct Harness {
    base_url: String,
    handle: JoinHandle<()>,
    state: AppState,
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
    let config = ServerConfig {
        bind_addr: addr,
        database_path: tmp.path().join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(tmp.path().join("recordings")),
        deployment_mode: DeploymentMode::SingleUser,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone()).await.expect("deps");
    let (state, _abort_handles) = deps.into_state_with_abort_handles();
    let server = Server::with_state(config, state.clone()).await.expect("server");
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
        handle,
        state,
        _tmp: tmp,
    }
}

async fn post(harness: &Harness, route: &str, body: &Value) -> (StatusCode, String) {
    let post = Client::new().post(format!("{}{route}", harness.base_url)).json(body);
    answer_to(post).await
}

/// `POST /api/v1/tasks` under the idempotency key `key`.
async fn post_task_as(harness: &Harness, key: &str, task: &Value) -> (StatusCode, String) {
    let post = Client::new().post(format!("{}/api/v1/tasks", harness.base_url)).json(task);
    answer_to(post.header("Idempotency-Key", key)).await
}

async fn answer_to(request: reqwest::RequestBuilder) -> (StatusCode, String) {
    let response = request.send().await.expect("post");
    let status = response.status();
    (status, response.text().await.unwrap_or_default())
}

/// A task request with `more` in it.
fn task_with(more: Value) -> Value {
    let mut task = json!({
        "prompt": "a task",
        "repo": { "mode": "none" },
        "runtime": { "type": "local" },
        "agents": [{ "agent": { "software": "claude", "version": "latest" }, "model": "sonnet" }],
        "output": { "format": "text", "flavor": "native" },
    });
    for (key, value) in more.as_object().expect("an object") {
        task[key] = value.clone();
    }
    task
}

/// What asks for shielding, each alone, and what asks for none.
fn asking() -> [Value; 4] {
    [
        json!({ "mode": "strict" }),
        json!({ "mode": "on" }),
        json!({ "patterns": true }),
        json!({ "secrets": [{ "from-files": [".env"] }] }),
    ]
}

async fn tasks(harness: &Harness) -> i64 {
    let row: (i64,) = sqlx::query_as("SELECT COUNT(*) FROM tasks")
        .fetch_one(harness.state.db.pool())
        .await
        .expect("count");
    row.0
}

const REFUSAL: &str = "nothing was started";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_task_that_asks_for_shielding_is_refused_and_not_stored() {
    let harness = spawn_server().await;
    for shielding in asking() {
        let own = task_with(json!({ "secretShielding": shielding }));
        let override_ = json!({ "overrides": { "secret-shielding": shielding } });
        for task in [own, task_with(json!({ "executionProfile": override_ }))] {
            let (status, text) = post(&harness, "/api/v1/tasks", &task).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{shielding}: {text}");
            assert!(text.contains(REFUSAL), "{shielding}: {text}");
        }
    }
    assert_eq!(tasks(&harness).await, 0, "a refused task was stored");
    // Nobody who asks for nothing notices anything.
    for more in [
        json!({}),
        json!({ "secretShielding": {} }),
        json!({ "secretShielding": { "mode": "off" } }),
    ] {
        let (status, text) = post(&harness, "/api/v1/tasks", &task_with(more.clone())).await;
        assert_eq!(status, StatusCode::CREATED, "{more}: {text}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_that_asks_for_shielding_is_refused() {
    let harness = spawn_server().await;
    let session = |shielding: &Value| json!({ "prompt": "hi", "secretShielding": shielding });
    for shielding in asking() {
        let (status, text) = post(&harness, "/api/v1/sessions", &session(&shielding)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{shielding}: {text}");
        assert!(text.contains(REFUSAL), "{shielding}: {text}");
    }
    let without = json!({ "prompt": "hi" });
    for asks_nothing in [
        without,
        session(&json!({})),
        session(&json!({ "mode": "off" })),
    ] {
        let (status, text) = post(&harness, "/api/v1/sessions", &asks_nothing).await;
        assert!(!text.contains(REFUSAL), "{asks_nothing}: {status} {text}");
    }
}

/// The profile stands in the organization's settings; the request only names it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_profile_that_asks_for_shielding_is_not_admitted() {
    let harness = spawn_server().await;
    let task = task_with(json!({ "executionProfile": { "profile": "web" } }));
    for (mode, refused) in [("strict", true), ("on", true), ("off", false)] {
        let profile = json!({ "secret-shielding": { "mode": mode } });
        ConfigFragmentsStore::new(harness.state.db.pool())
            .upsert_fragment(
                DEFAULT_TENANT_ID,
                &NewConfigFragment {
                    scope: FragmentScope::Org,
                    scope_key: String::new(),
                    fragment_name: "profiles".to_string(),
                    document: json!({ "execution-profiles": { "web": profile } }),
                    enforced: Vec::new(),
                    updated_by: None,
                },
            )
            .await
            .expect("the organization's profile");
        let before = tasks(&harness).await;
        let (status, text) = post(&harness, "/api/v1/tasks", &task).await;
        assert_eq!(status != StatusCode::CREATED, refused, "{mode}: {text}");
        assert_eq!(text.contains(REFUSAL), refused, "{mode}: {text}");
        let stored = tasks(&harness).await - before;
        assert_eq!(stored == 0, refused, "{mode}: stored {stored}");
    }
}

/// Store the contract of the launch `of` again under the key `key`, for a task that
/// does not exist, with `shielding` as what it asks of the shield: the launch
/// stopped after its contract was stored and before its task was. Returns the id of
/// that task.
async fn store_a_contract_without_a_task(
    harness: &Harness,
    of: &str,
    key: &str,
    shielding: Option<&Value>,
) -> String {
    let mut tx = harness.state.db.begin_tenant_tx(DEFAULT_TENANT_ID).await.expect("tx");
    let stored = ExecutionContracts::by_idempotency_key(tx.as_mut(), DEFAULT_TENANT_ID, of)
        .await
        .expect("read")
        .expect("the premise: the launch stored its contract");
    // Read and insert apart: a transaction that has read can't write once the server
    // has written beside it.
    tx.commit().await.expect("commit");
    let mut contract: Value = serde_json::from_str(&stored.document).expect("a contract");
    if let Some(shielding) = shielding {
        contract["fields"]["secret-shielding"] = shielding.clone();
    }
    let document = ah_domain_types::canonical_json::canonicalize(&contract).expect("canonical");
    let digest = ah_domain_types::canonical_json::sha256_address(document.as_bytes());
    let task_id = uuid::Uuid::new_v4().to_string();
    let new = NewContract {
        contract_id: &format!("ctr_{key}"),
        team_key: &stored.team_key,
        digest: &digest,
        document: &document,
        origins: &stored.origins,
        caller_kind: &stored.caller_kind,
        caller_ref: stored.caller_ref.as_deref(),
        task_id: Some(&task_id),
        session_id: None,
        parent_contract_id: None,
        idempotency_key: Some(key),
        request_digest: stored.request_digest.as_deref(),
        principal: stored.principal.as_deref(),
        scope_workspace: stored.scope_workspace.as_deref(),
        binding: None,
    };
    let mut tx = harness.state.db.begin_tenant_tx(DEFAULT_TENANT_ID).await.expect("tx");
    let outcome = ExecutionContracts::insert(tx.as_mut(), DEFAULT_TENANT_ID, &new)
        .await
        .expect("insert");
    assert!(
        matches!(outcome, ContractInsertOutcome::Inserted(_)),
        "the premise: {outcome:?}"
    );
    tx.commit().await.expect("commit");
    task_id
}

/// A retry creates its task under the contract stored for its key, so that
/// contract is asked as well as the request, which says nothing of the shield.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_retry_under_a_contract_that_asks_for_shielding_is_refused() {
    let harness = spawn_server().await;
    let task = task_with(json!({}));
    let (status, text) = post_task_as(&harness, "first", &task).await;
    assert_eq!(status, StatusCode::CREATED, "the premise: {text}");
    let before = tasks(&harness).await;
    for (number, shielding) in asking().iter().enumerate() {
        let key = format!("asks-{number}");
        store_a_contract_without_a_task(&harness, "first", &key, Some(shielding)).await;
        let (status, text) = post_task_as(&harness, &key, &task).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{shielding}: {text}");
        assert!(text.contains(REFUSAL), "{shielding}: {text}");
        assert_eq!(tasks(&harness).await, before, "{shielding}: stored");
    }
    // The control: a contract that asks for nothing is finished.
    let off = json!({ "mode": "off" });
    for (created, (key, shielding)) in (1..).zip([("nothing", None), ("off", Some(&off))]) {
        let task_id = store_a_contract_without_a_task(&harness, "first", key, shielding).await;
        let (status, text) = post_task_as(&harness, key, &task).await;
        assert_eq!(status, StatusCode::CREATED, "{key}: {text}");
        assert!(text.contains(&task_id), "{key}: {text}");
        assert_eq!(tasks(&harness).await, before + created, "{key}: not stored");
    }
}
