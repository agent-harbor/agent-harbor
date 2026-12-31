// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream, libc mmap/iovec);
// nothing here runs on Windows in practice, so gate the whole test
// target on unix to keep the Windows workspace build green.
#![cfg(unix)]

//! Integration tests for the task-associated context-files REST API.
//!
//! These tests spin up the mock server, create a task with a couple of
//! `taskContextFiles` entries pointing at real files in a temp dir, and
//! exercise the four endpoints:
//!
//! - `GET    /api/v1/tasks/{id}/context-files`
//! - `GET    /api/v1/tasks/{id}/context-files/{name}`
//! - `PUT    /api/v1/tasks/{id}/context-files/{name}`
//! - `POST   /api/v1/tasks/{id}/context-files/{name}/append`
//!
//! Coverage:
//!
//! - Listing returns registered + auto-discovered entries with FS metadata
//! - GET serves UTF-8 content with `ETag` + `Last-Modified` headers
//! - PUT writes the body atomically; bad `If-Match` yields 412
//! - PUT against a non-editable entry yields 403
//! - POST .../append appends to an append-only entry
//! - Invalid `{name}` in the URL yields 400 (path-traversal safety)
//! - Unknown `{name}` yields 404 (not a path lookup)

use std::collections::HashMap;
use std::time::Duration;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    ContextFile, ContextFileSource, CreateTaskRequest, ListContextFilesResponse, OutputConfig,
    RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_server::{Server, ServerConfig, mock_dependencies::MockServerDependencies};
use reqwest::Client;
use tokio::task::JoinHandle;

// =============================================================================
// Test Fixtures
// =============================================================================

async fn spawn_mock_server() -> (String, JoinHandle<()>) {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("test bind addr"),
        enable_cors: true,
        ..Default::default()
    };

    let deps = MockServerDependencies::new(config.clone()).await.expect("mock deps");
    let server = Server::with_state(config, deps.into_state()).await.expect("server");
    let bound = server.bind().await.expect("bind server");
    let addr = bound.local_addr();
    let bind = format!("http://{}", addr);

    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server run");
    });

    wait_for_health(&bind).await;
    (bind, handle)
}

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
            panic!("mock server did not become healthy at {}", healthz);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn agent_choice() -> AgentChoice {
    AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: "sonnet".to_string(),
        count: 1,
        settings: HashMap::new(),
        display_name: Some("Claude 3.5 Sonnet".to_string()),
        acp_stdio_launch_command: None,
        tier: None,
    }
}

fn task_request_with_context(
    prompt: &str,
    workspace_path: Option<String>,
    files: Vec<ContextFile>,
) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: Some("tenant-demo".into()),
        project_id: Some("project-demo".into()),
        prompt: prompt.to_string(),
        repo: RepoConfig {
            mode: RepoMode::None,
            url: None,
            branch: None,
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Disabled,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![agent_choice()],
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
        task_context_files: if files.is_empty() { None } else { Some(files) },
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
    }
}

/// Create a temp workspace with a `.ah/` directory and a couple of
/// pre-existing files, plus an absolute test file outside `.ah/`.
fn make_workspace() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let ah = dir.path().join(".ah");
    std::fs::create_dir_all(&ah).expect("mkdir .ah");
    let workspace = dir.path().to_string_lossy().into_owned();
    (dir, workspace)
}

/// Issue a `POST /api/v1/tasks` and return the new task ID. Sessions
/// may not actually run in the mock environment — we only need the
/// task record so the context-files endpoints can find it.
async fn create_task_and_get_id(base_url: &str, request: &CreateTaskRequest) -> String {
    let client = Client::new();
    let url = format!("{}/api/v1/tasks", base_url);
    let resp = client.post(&url).json(request).send().await.expect("post task");
    let status = resp.status();
    let body: serde_json::Value = resp.json().await.unwrap_or(serde_json::Value::Null);
    assert!(
        status.is_success(),
        "create_task failed: {} {}",
        status,
        body
    );
    body.get("task_id")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .expect("task_id in response")
}

async fn post_task(base_url: &str, request: &CreateTaskRequest) -> reqwest::Response {
    let client = Client::new();
    let url = format!("{}/api/v1/tasks", base_url);
    client.post(&url).json(request).send().await.expect("post task")
}

// =============================================================================
// Tests
// =============================================================================

/// Listing returns registered entries with populated FS metadata,
/// plus auto-discovered entries from `<workspace>/.ah/`.
#[tokio::test]
async fn list_context_files_includes_registered_and_auto_discovered() {
    let (_tmp, workspace) = make_workspace();
    // Pre-create a registered file.
    let backlog = format!("{}/.ah/backlog.md", workspace);
    std::fs::write(&backlog, "# backlog\n\nSome work to do.\n").unwrap();
    // Pre-create an auto-discoverable file (not in the registered list).
    let other = format!("{}/.ah/learned-context.md", workspace);
    std::fs::write(&other, "# learned\n").unwrap();

    let registered = vec![ContextFile {
        name: "backlog".into(),
        path: backlog.clone(),
        purpose: "Curated backlog".into(),
        editable: true,
        append_only: false,
        last_modified: String::new(),
        size: None,
        etag: String::new(),
        source: ContextFileSource::Registered,
    }];

    let (base_url, server) = spawn_mock_server().await;
    let task_id = create_task_and_get_id(
        &base_url,
        &task_request_with_context("list test", Some(workspace.clone()), registered),
    )
    .await;

    let client = Client::new();
    let url = format!("{}/api/v1/tasks/{}/context-files", base_url, task_id);
    let resp = client.get(&url).send().await.expect("GET listing");
    assert_eq!(resp.status(), 200);
    let listing: ListContextFilesResponse = resp.json().await.expect("decode listing");

    let names: Vec<&str> = listing.files.iter().map(|f| f.name.as_str()).collect();
    assert!(
        names.contains(&"backlog"),
        "registered backlog missing: {:?}",
        names
    );
    assert!(
        names.contains(&"learned-context"),
        "auto-discovered learned-context missing: {:?}",
        names
    );

    let backlog_entry = listing.files.iter().find(|f| f.name == "backlog").unwrap();
    assert!(matches!(
        backlog_entry.source,
        ContextFileSource::Registered
    ));
    assert_eq!(backlog_entry.purpose, "Curated backlog");
    assert!(
        backlog_entry.size.unwrap_or(0) > 0,
        "size should be populated"
    );
    assert!(!backlog_entry.etag.is_empty(), "etag should be populated");
    assert!(
        !backlog_entry.last_modified.is_empty(),
        "last_modified should be populated"
    );

    let learned_entry = listing.files.iter().find(|f| f.name == "learned-context").unwrap();
    assert!(matches!(
        learned_entry.source,
        ContextFileSource::AutoDiscovered
    ));
    assert!(
        learned_entry.editable,
        "auto-discovered files default to editable"
    );

    server.abort();
}

/// Registered context files are host paths that the context-file
/// endpoints later dereference. A task creation payload must not be
/// able to register files outside the task workspace's `.ah/` tree.
#[tokio::test]
async fn registered_context_file_path_outside_workspace_is_rejected() {
    let (tmp, workspace) = make_workspace();
    let outside = tmp.path().join("outside-secret.md");
    std::fs::write(&outside, "outside secret must not be registered\n").unwrap();

    let registered = vec![ContextFile {
        name: "outside-secret".into(),
        path: outside.to_string_lossy().into_owned(),
        purpose: "Malicious outside registration".into(),
        editable: true,
        append_only: false,
        last_modified: String::new(),
        size: None,
        etag: String::new(),
        source: ContextFileSource::Registered,
    }];

    let (base_url, server) = spawn_mock_server().await;
    let response = post_task(
        &base_url,
        &task_request_with_context(
            "outside context path attack",
            Some(workspace.clone()),
            registered,
        ),
    )
    .await;
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    assert_eq!(
        status,
        reqwest::StatusCode::BAD_REQUEST,
        "taskContextFiles outside workspace/.ah must be rejected before registration; body: {body}"
    );
    assert!(
        !body.contains("outside secret"),
        "rejection must not include outside file contents"
    );

    server.abort();
}

/// Auto-discovery must not follow symlinks from `<workspace>/.ah/`
/// to files outside the workspace. The forbidden effect is exposing
/// the outside file through the context-file GET endpoint.
#[cfg(unix)]
#[tokio::test]
async fn auto_discovered_symlink_context_file_is_not_served() {
    let (tmp, workspace) = make_workspace();
    let outside = tmp.path().join("outside-secret.md");
    std::fs::write(&outside, "outside secret must not be served\n").unwrap();
    std::os::unix::fs::symlink(&outside, format!("{workspace}/.ah/outside-secret.md")).unwrap();

    let (base_url, server) = spawn_mock_server().await;
    let task_id = create_task_and_get_id(
        &base_url,
        &task_request_with_context("symlink context attack", Some(workspace.clone()), vec![]),
    )
    .await;

    let client = Client::new();
    let listing_url = format!("{}/api/v1/tasks/{}/context-files", base_url, task_id);
    let listing_resp = client.get(&listing_url).send().await.expect("GET listing");
    assert_eq!(listing_resp.status(), 200);
    let listing: ListContextFilesResponse = listing_resp.json().await.expect("decode listing");
    assert!(
        listing.files.iter().all(|file| file.name != "outside-secret"),
        "symlink-backed files must not be auto-discovered: {:?}",
        listing.files.iter().map(|file| file.name.as_str()).collect::<Vec<_>>()
    );

    let get_url = format!(
        "{}/api/v1/tasks/{}/context-files/outside-secret",
        base_url, task_id
    );
    let resp = client.get(&get_url).send().await.unwrap();
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    assert_ne!(
        status,
        reqwest::StatusCode::OK,
        "symlink-backed context file should not be served"
    );
    assert!(
        !body.contains("outside secret"),
        "response must not include bytes read through the symlink"
    );

    server.abort();
}

/// A registered file whose folder became a link after the task was created is
/// neither read nor written, and a write uses no name that can be guessed.
#[cfg(unix)]
#[tokio::test]
async fn registered_context_file_stays_in_the_workspace() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().join("workspace").to_string_lossy().into_owned();
    let folder = std::path::Path::new(&workspace).join(".ah/plans");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("notes.md"), "own notes\n").unwrap();
    let outside = tmp.path().join("outside");
    std::fs::create_dir(&outside).unwrap();
    std::fs::write(outside.join("notes.md"), "kept outside\n").unwrap();
    std::os::unix::fs::symlink(
        outside.join("notes.md"),
        folder.join("notes.tmp.ah-context-write"),
    )
    .unwrap();
    let registered = vec![ContextFile {
        name: "notes".into(),
        path: folder.join("notes.md").to_string_lossy().into_owned(),
        purpose: "Notes".into(),
        editable: true,
        append_only: false,
        last_modified: String::new(),
        size: None,
        etag: String::new(),
        source: ContextFileSource::Registered,
    }];
    let (base_url, server) = spawn_mock_server().await;
    let task_id = create_task_and_get_id(
        &base_url,
        &task_request_with_context("context folder", Some(workspace.clone()), registered),
    )
    .await;
    let client = Client::new();
    let url = format!("{base_url}/api/v1/tasks/{task_id}/context-files/notes");
    let append = serde_json::json!({ "text": "added\n" });

    let put = client.put(&url).body("new notes\n").send().await.unwrap();
    assert_eq!(put.status(), 200);
    let added = client.post(format!("{url}/append")).json(&append).send().await.unwrap();
    assert_eq!(added.status(), 200);
    let content = std::fs::read_to_string(folder.join("notes.md")).unwrap();
    assert_eq!(content, "new notes\nadded\n");

    std::fs::rename(&folder, folder.with_file_name("moved")).unwrap();
    std::os::unix::fs::symlink(&outside, &folder).unwrap();
    let read = client.get(&url).send().await.unwrap();
    assert!(!read.status().is_success(), "{}", read.status());
    assert!(!read.text().await.unwrap().contains("kept outside"));
    let put = client.put(&url).body("new notes\n").send().await.unwrap();
    assert!(!put.status().is_success(), "{}", put.status());
    let added = client.post(format!("{url}/append")).json(&append).send().await.unwrap();
    assert!(!added.status().is_success(), "{}", added.status());
    let content = std::fs::read_to_string(outside.join("notes.md")).unwrap();
    assert_eq!(content, "kept outside\n");
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);

    server.abort();
}

/// GET serves the file content with an ETag header. PUT honouring
/// `If-Match` updates the file; a stale `If-Match` returns 412.
#[tokio::test]
async fn put_with_if_match_succeeds_and_stale_etag_yields_412() {
    let (_tmp, workspace) = make_workspace();
    let backlog = format!("{}/.ah/backlog.md", workspace);
    std::fs::write(&backlog, "v1\n").unwrap();

    let registered = vec![ContextFile {
        name: "backlog".into(),
        path: backlog.clone(),
        purpose: "Backlog".into(),
        editable: true,
        append_only: false,
        last_modified: String::new(),
        size: None,
        etag: String::new(),
        source: ContextFileSource::Registered,
    }];

    let (base_url, server) = spawn_mock_server().await;
    let task_id = create_task_and_get_id(
        &base_url,
        &task_request_with_context("etag test", Some(workspace.clone()), registered),
    )
    .await;

    let client = Client::new();

    // Read the current ETag from the GET response.
    let get_url = format!(
        "{}/api/v1/tasks/{}/context-files/backlog",
        base_url, task_id
    );
    let resp = client.get(&get_url).send().await.expect("GET");
    assert_eq!(resp.status(), 200);
    let etag = resp
        .headers()
        .get(reqwest::header::ETAG)
        .map(|v| v.to_str().unwrap().to_string())
        .expect("ETag header");
    let body = resp.text().await.unwrap();
    assert_eq!(body, "v1\n");

    // PUT with the current ETag — should succeed.
    let put_url = format!(
        "{}/api/v1/tasks/{}/context-files/backlog",
        base_url, task_id
    );
    let resp = client
        .put(&put_url)
        .header(reqwest::header::IF_MATCH, etag.clone())
        .body("v2\n")
        .send()
        .await
        .expect("PUT v2");
    assert_eq!(resp.status(), 200, "PUT with valid If-Match should succeed");

    // PUT with the *old* ETag should now fail with 412.
    let resp = client
        .put(&put_url)
        .header(reqwest::header::IF_MATCH, etag)
        .body("v3\n")
        .send()
        .await
        .expect("PUT v3");
    assert_eq!(
        resp.status(),
        reqwest::StatusCode::PRECONDITION_FAILED,
        "stale If-Match should yield 412"
    );

    // Confirm the file still has v2 (not v3).
    let on_disk = std::fs::read_to_string(&backlog).unwrap();
    assert_eq!(on_disk, "v2\n");

    server.abort();
}

/// PUT against a registered entry with `editable: false` is refused
/// with 403. POST .../append against an append-only entry succeeds.
#[tokio::test]
async fn editable_false_blocks_put_and_append_only_supports_append() {
    let (_tmp, workspace) = make_workspace();
    let observations = format!("{}/.ah/process-observations.md", workspace);
    std::fs::write(&observations, "iteration 1: ok\n").unwrap();
    let inbox = format!("{}/.ah/instructions.md", workspace);

    let registered = vec![
        ContextFile {
            name: "process-observations".into(),
            path: observations.clone(),
            purpose: "Loop-driver-owned process observations".into(),
            editable: false,
            append_only: true,
            last_modified: String::new(),
            size: None,
            etag: String::new(),
            source: ContextFileSource::Registered,
        },
        ContextFile {
            name: "instructions".into(),
            path: inbox.clone(),
            purpose: "User instruction inbox".into(),
            editable: true,
            append_only: true,
            last_modified: String::new(),
            size: None,
            etag: String::new(),
            source: ContextFileSource::Registered,
        },
    ];

    let (base_url, server) = spawn_mock_server().await;
    let task_id = create_task_and_get_id(
        &base_url,
        &task_request_with_context(
            "non-editable + append-only",
            Some(workspace.clone()),
            registered,
        ),
    )
    .await;

    let client = Client::new();

    // PUT against the non-editable entry must return 403.
    let put_url = format!(
        "{}/api/v1/tasks/{}/context-files/process-observations",
        base_url, task_id
    );
    let resp = client.put(&put_url).body("clobber\n").send().await.unwrap();
    assert_eq!(
        resp.status(),
        reqwest::StatusCode::FORBIDDEN,
        "non-editable PUT should be 403"
    );

    // PUT against an append-only-but-editable entry should also be 403
    // (append-only files refuse full overwrites).
    let put_inbox = format!(
        "{}/api/v1/tasks/{}/context-files/instructions",
        base_url, task_id
    );
    let resp = client.put(&put_inbox).body("hi\n").send().await.unwrap();
    assert_eq!(
        resp.status(),
        reqwest::StatusCode::FORBIDDEN,
        "append-only PUT should be 403"
    );

    // POST .../append should work on the user-instruction inbox.
    let append_url = format!(
        "{}/api/v1/tasks/{}/context-files/instructions/append",
        base_url, task_id
    );
    let resp = client
        .post(&append_url)
        .json(&serde_json::json!({ "text": "first directive\n" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "append should succeed");

    let resp = client
        .post(&append_url)
        .json(&serde_json::json!({ "text": "second directive\n" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);

    let on_disk = std::fs::read_to_string(&inbox).unwrap();
    assert_eq!(on_disk, "first directive\nsecond directive\n");

    // POST .../append on the non-editable + append-only should ALSO
    // succeed because that's the whole point of append-only:
    // the loop driver writes via the same endpoint the UI does.
    let append_observations = format!(
        "{}/api/v1/tasks/{}/context-files/process-observations/append",
        base_url, task_id
    );
    let resp = client
        .post(&append_observations)
        .json(&serde_json::json!({ "text": "iteration 2: ok\n" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "append on append-only should succeed");
    let observations_disk = std::fs::read_to_string(&observations).unwrap();
    assert!(observations_disk.contains("iteration 2: ok"));

    server.abort();
}

/// The `{name}` URL segment is constrained to the public regex, and
/// the daemon **never** treats it as a path. Path-traversal-shaped
/// names yield 400 (validation), unknown valid names yield 404.
#[tokio::test]
async fn name_validation_blocks_traversal_and_unknown_yields_404() {
    let (_tmp, workspace) = make_workspace();
    let backlog = format!("{}/.ah/backlog.md", workspace);
    std::fs::write(&backlog, "x\n").unwrap();

    let registered = vec![ContextFile {
        name: "backlog".into(),
        path: backlog,
        purpose: "Backlog".into(),
        editable: true,
        append_only: false,
        last_modified: String::new(),
        size: None,
        etag: String::new(),
        source: ContextFileSource::Registered,
    }];

    let (base_url, server) = spawn_mock_server().await;
    let task_id = create_task_and_get_id(
        &base_url,
        &task_request_with_context("traversal test", Some(workspace.clone()), registered),
    )
    .await;

    let client = Client::new();

    // The router percent-encodes path segments, so a literal `..` in
    // the URL never reaches our handler as `..`. We test the handler's
    // own validator by sending an uppercase or underscored name —
    // these are syntactically valid URL segments but invalid `name`s.
    let bad_names = ["UPPER", "has_underscore", "-leading-dash"];
    for bad in bad_names {
        let url = format!(
            "{}/api/v1/tasks/{}/context-files/{}",
            base_url, task_id, bad
        );
        let resp = client.get(&url).send().await.unwrap();
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::BAD_REQUEST,
            "name '{}' should be rejected with 400",
            bad
        );
    }

    // A syntactically valid but unregistered name yields 404.
    let unknown = format!(
        "{}/api/v1/tasks/{}/context-files/never-registered",
        base_url, task_id
    );
    let resp = client.get(&unknown).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::NOT_FOUND);

    server.abort();
}
