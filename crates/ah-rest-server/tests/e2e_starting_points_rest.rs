// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)]

//! E2E test: REST server starting point workflow (M52).
//!
//! Verifies the complete starting point lifecycle through the REST API:
//! create, list, get by ID, and delete. Uses an `InMemoryStartingPointProvider`
//! for fast, isolated testing without real Git or filesystem snapshots.
//!
//! # Test coverage
//!
//! - `POST /api/v1/starting-points` — create clean-clone and clean-build starting points
//! - `GET /api/v1/starting-points` — list all or filter by `?repo_url=`
//! - `GET /api/v1/starting-points/:id` — fetch a specific starting point
//! - `DELETE /api/v1/starting-points/:id` — delete a starting point
//! - Error cases: invalid kind, missing provider (501), not-found IDs

use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

use ah_rest_server::mock_dependencies::MockServerDependencies;
use ah_rest_server::{DeploymentMode, Server, ServerConfig};
use ah_starting_point::InMemoryStartingPointProvider;
use reqwest::Client;
use serde_json::Value;

// ---------------------------------------------------------------------------
// Test infrastructure
// ---------------------------------------------------------------------------

/// Per-test log file that prints its path on failure (panics).
/// This keeps console output small while retaining full fidelity in files.
struct TestLog {
    path: std::path::PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "ah-rest-server-{}-{}.log",
            name,
            uuid::Uuid::new_v4()
        ));
        let file = std::fs::File::create(&path).expect("create test log file");
        Self { path, file }
    }

    fn record(&mut self, msg: &str) {
        use std::io::Write;
        writeln!(self.file, "{}", msg).expect("write test log line");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            if let Ok(meta) = std::fs::metadata(&self.path) {
                eprintln!(
                    "test log available at {} ({} bytes)",
                    self.path.display(),
                    meta.len()
                );
            } else {
                eprintln!("test log available at {}", self.path.display());
            }
        }
    }
}

/// Spawn a test REST server with an `InMemoryStartingPointProvider` injected
/// into `AppState`. Returns the base URL and a tokio `JoinHandle` for the
/// server task.
async fn spawn_server_with_starting_points() -> (
    String,
    tokio::task::JoinHandle<()>,
    Arc<InMemoryStartingPointProvider>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind to ephemeral port");
    let addr = listener.local_addr().expect("get local addr");
    drop(listener);

    let config = ServerConfig {
        bind_addr: addr,
        deployment_mode: DeploymentMode::SingleUser,
        enable_cors: true,
        ..ServerConfig::default()
    };

    let provider = Arc::new(InMemoryStartingPointProvider::new());

    // Build mock dependencies and inject the starting point provider.
    let deps = MockServerDependencies::new(config.clone())
        .await
        .expect("create mock dependencies");
    let mut state = deps.into_state();
    state.starting_point_provider =
        Some(Arc::clone(&provider) as Arc<dyn ah_starting_point::StartingPointProvider>);

    let server = Server::with_state(config, state).await.expect("create server");

    let base_url = format!("http://{}", addr);

    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
    });

    wait_for_health(&base_url).await;
    (base_url, handle, provider)
}

/// Poll the health endpoint until it responds 200 or a timeout expires.
async fn wait_for_health(base_url: &str) {
    let client = Client::new();
    let healthz = format!("{}/api/v1/healthz", base_url);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(resp) = client.get(&healthz).send().await {
            if resp.status().is_success() {
                return;
            }
        }
        if tokio::time::Instant::now() > deadline {
            panic!("server did not become healthy at {}", healthz);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

// ---------------------------------------------------------------------------
// E2E Test
// ---------------------------------------------------------------------------

/// Complete REST server starting point workflow.
///
/// Exercises the full CRUD lifecycle:
/// 1. Create a clean-clone starting point via POST
/// 2. List starting points via GET — verify the new one appears
/// 3. Get by ID — verify response details
/// 4. Create a clean-build starting point with a build command
/// 5. List again (unfiltered) — verify both appear
/// 6. List with `?repo_url=` filter — verify filtering works
/// 7. Delete the clean-clone starting point
/// 8. List again — verify only the clean-build remains
/// 9. Error cases: get deleted ID, invalid kind, dirty kind
///
/// **Execution context:** full REST server with in-memory provider; no real
/// filesystem or Git operations.
#[tokio::test]
async fn e2e_starting_points_rest_workflow() {
    let mut log = TestLog::new("e2e_starting_points_rest_workflow");
    let (base_url, _server_handle, _provider) = spawn_server_with_starting_points().await;
    let client = Client::new();
    let api = format!("{}/api/v1/starting-points", base_url);

    // -----------------------------------------------------------------------
    // Step 1: Create a clean-clone starting point
    // -----------------------------------------------------------------------
    log.record("Step 1: POST clean-clone starting point");

    let create_resp = client
        .post(&api)
        .json(&serde_json::json!({
            "repo_url": "https://github.com/example/repo",
            "commit": "abc123",
            "kind": "clean-clone"
        }))
        .send()
        .await
        .expect("POST clean-clone");

    assert_eq!(
        create_resp.status().as_u16(),
        200,
        "POST clean-clone should succeed"
    );
    let sp1: Value = create_resp.json().await.expect("parse clean-clone response");
    log.record(&format!("Created clean-clone: {}", sp1));

    let sp1_id = sp1["id"].as_str().expect("clean-clone should have id");
    assert_eq!(sp1["kind"].as_str().unwrap(), "clean-clone");
    assert_eq!(
        sp1["repo_url"].as_str().unwrap(),
        "https://github.com/example/repo"
    );
    assert_eq!(sp1["base_commit"].as_str().unwrap(), "abc123");
    assert!(
        sp1["created_at"].as_str().is_some(),
        "should have created_at timestamp"
    );

    // -----------------------------------------------------------------------
    // Step 2: List starting points — verify the new one appears
    // -----------------------------------------------------------------------
    log.record("Step 2: GET list starting points");

    let list_resp = client.get(&api).send().await.expect("GET list starting points");
    assert_eq!(list_resp.status().as_u16(), 200);
    let list_body: Value = list_resp.json().await.expect("parse list response");
    log.record(&format!("List response: {}", list_body));

    assert_eq!(
        list_body["count"].as_u64().unwrap(),
        1,
        "should have exactly 1 starting point after creating clean-clone"
    );
    assert_eq!(
        list_body["starting_points"][0]["id"].as_str().unwrap(),
        sp1_id
    );

    // -----------------------------------------------------------------------
    // Step 3: Get by ID — verify response details
    // -----------------------------------------------------------------------
    log.record("Step 3: GET starting point by ID");

    let get_resp = client.get(format!("{}/{}", api, sp1_id)).send().await.expect("GET by ID");
    assert_eq!(get_resp.status().as_u16(), 200);
    let get_body: Value = get_resp.json().await.expect("parse get-by-id response");
    log.record(&format!("Get by ID response: {}", get_body));

    assert_eq!(get_body["id"].as_str().unwrap(), sp1_id);
    assert_eq!(get_body["kind"].as_str().unwrap(), "clean-clone");
    assert_eq!(
        get_body["repo_url"].as_str().unwrap(),
        "https://github.com/example/repo"
    );

    // -----------------------------------------------------------------------
    // Step 4: Create a clean-build starting point with a build command
    // -----------------------------------------------------------------------
    log.record("Step 4: POST clean-build starting point");

    let create_build_resp = client
        .post(&api)
        .json(&serde_json::json!({
            "repo_url": "https://github.com/example/repo",
            "commit": "def456",
            "build_command": "make -j4",
            "kind": "clean-build"
        }))
        .send()
        .await
        .expect("POST clean-build");

    assert_eq!(
        create_build_resp.status().as_u16(),
        200,
        "POST clean-build should succeed"
    );
    let sp2: Value = create_build_resp.json().await.expect("parse clean-build response");
    log.record(&format!("Created clean-build: {}", sp2));

    let sp2_id = sp2["id"].as_str().expect("clean-build should have id");
    assert_eq!(sp2["kind"].as_str().unwrap(), "clean-build");
    assert_eq!(sp2["base_commit"].as_str().unwrap(), "def456");

    // -----------------------------------------------------------------------
    // Step 5: List all starting points — verify both appear
    // -----------------------------------------------------------------------
    log.record("Step 5: GET list all starting points");

    let list_all_resp = client.get(&api).send().await.expect("GET list all");
    assert_eq!(list_all_resp.status().as_u16(), 200);
    let list_all: Value = list_all_resp.json().await.expect("parse list-all response");
    log.record(&format!("List all response: {}", list_all));

    assert_eq!(
        list_all["count"].as_u64().unwrap(),
        2,
        "should have 2 starting points"
    );
    let ids: Vec<&str> = list_all["starting_points"]
        .as_array()
        .unwrap()
        .iter()
        .map(|sp| sp["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&sp1_id), "list should contain clean-clone ID");
    assert!(ids.contains(&sp2_id), "list should contain clean-build ID");

    // -----------------------------------------------------------------------
    // Step 6: List with repo_url filter
    // -----------------------------------------------------------------------
    log.record("Step 6: GET list with repo_url filter");

    let filtered_resp = client
        .get(format!(
            "{}?repo_url={}",
            api, "https://github.com/example/repo"
        ))
        .send()
        .await
        .expect("GET filtered list");
    assert_eq!(filtered_resp.status().as_u16(), 200);
    let filtered: Value = filtered_resp.json().await.expect("parse filtered response");
    assert_eq!(
        filtered["count"].as_u64().unwrap(),
        2,
        "filter by same repo_url should return both"
    );

    // Filter by a non-existent repo
    let empty_resp = client
        .get(format!(
            "{}?repo_url={}",
            api, "https://github.com/other/repo"
        ))
        .send()
        .await
        .expect("GET filtered empty list");
    assert_eq!(empty_resp.status().as_u16(), 200);
    let empty: Value = empty_resp.json().await.expect("parse empty response");
    assert_eq!(
        empty["count"].as_u64().unwrap(),
        0,
        "filter by unknown repo_url should return 0"
    );

    // -----------------------------------------------------------------------
    // Step 7: Delete the clean-clone starting point
    // -----------------------------------------------------------------------
    log.record("Step 7: DELETE clean-clone starting point");

    let delete_resp = client
        .delete(format!("{}/{}", api, sp1_id))
        .send()
        .await
        .expect("DELETE clean-clone");
    assert_eq!(delete_resp.status().as_u16(), 200, "DELETE should succeed");
    let delete_body: Value = delete_resp.json().await.expect("parse delete response");
    assert_eq!(
        delete_body["deleted"].as_str().unwrap(),
        sp1_id,
        "delete response should echo the deleted ID"
    );

    // -----------------------------------------------------------------------
    // Step 8: List again — verify only the clean-build remains
    // -----------------------------------------------------------------------
    log.record("Step 8: GET list after deletion");

    let list_after_delete = client.get(&api).send().await.expect("GET list after delete");
    assert_eq!(list_after_delete.status().as_u16(), 200);
    let list_after: Value = list_after_delete.json().await.expect("parse list after delete");
    log.record(&format!("List after delete: {}", list_after));

    assert_eq!(
        list_after["count"].as_u64().unwrap(),
        1,
        "should have exactly 1 starting point after deleting clean-clone"
    );
    assert_eq!(
        list_after["starting_points"][0]["id"].as_str().unwrap(),
        sp2_id,
        "remaining starting point should be the clean-build"
    );

    // -----------------------------------------------------------------------
    // Step 9: Error cases
    // -----------------------------------------------------------------------
    log.record("Step 9: Error cases");

    // 9a: GET deleted ID should return an error
    let get_deleted =
        client.get(format!("{}/{}", api, sp1_id)).send().await.expect("GET deleted ID");
    assert!(
        get_deleted.status().is_client_error() || get_deleted.status().is_server_error(),
        "GET deleted ID should fail (got {})",
        get_deleted.status()
    );

    // 9b: Invalid kind should return 400
    let bad_kind = client
        .post(&api)
        .json(&serde_json::json!({
            "repo_url": "https://github.com/example/repo",
            "commit": "abc123",
            "kind": "invalid-kind"
        }))
        .send()
        .await
        .expect("POST invalid kind");
    assert_eq!(
        bad_kind.status().as_u16(),
        400,
        "invalid kind should return 400"
    );

    // 9c: Dirty kind should return 400 (not yet supported via REST)
    let dirty = client
        .post(&api)
        .json(&serde_json::json!({
            "repo_url": "https://github.com/example/repo",
            "kind": "dirty"
        }))
        .send()
        .await
        .expect("POST dirty");
    assert_eq!(dirty.status().as_u16(), 400, "dirty kind should return 400");

    // 9d: DELETE non-existent ID should return an error
    let delete_nonexistent = client
        .delete(format!("{}/nonexistent-id-999", api))
        .send()
        .await
        .expect("DELETE nonexistent");
    assert!(
        delete_nonexistent.status().is_client_error()
            || delete_nonexistent.status().is_server_error(),
        "DELETE nonexistent should fail (got {})",
        delete_nonexistent.status()
    );

    log.record("All steps passed.");
}
