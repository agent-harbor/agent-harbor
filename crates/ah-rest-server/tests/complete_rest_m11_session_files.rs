// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream, libc mmap/iovec);
// nothing here runs on Windows in practice, so gate the whole test
// target on unix to keep the Windows workspace build green.
#![cfg(unix)]

use ah_process_output::ReliableOutput;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, metadata},
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    CreateAgentHarborFsBranchRequest, CreateSnapshotRequest, CreateTaskRequest,
    ListSessionFilesQuery, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionFileQuery,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, state::AppState,
};
use reqwest::StatusCode;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    task::JoinHandle,
};
use uuid::Uuid;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!("ah-rest-m11-{name}-{}.log", Uuid::new_v4()));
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

async fn start_server(state: AppState) -> anyhow::Result<RunningServer> {
    let mut config = state.config.clone();
    config.bind_addr = "127.0.0.1:0".parse()?;
    config.enable_cors = true;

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

async fn wait_for_health(base_url: &str) {
    let client = reqwest::Client::new();
    let healthz = format!("{base_url}/api/v1/healthz");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);

    loop {
        if let Ok(response) = client.get(&healthz).send().await {
            if response.status().is_success() {
                return;
            }
        }

        assert!(
            tokio::time::Instant::now() < deadline,
            "server did not become healthy at {healthz}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn raw_http_get_status(base_url: &str, path: &str) -> anyhow::Result<StatusCode> {
    let authority = base_url
        .strip_prefix("http://")
        .ok_or_else(|| anyhow::anyhow!("test server URL is not http: {base_url}"))?;
    let mut stream = TcpStream::connect(authority).await?;
    let request = format!("GET {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await?;

    let mut response = Vec::new();
    stream.read_to_end(&mut response).await?;
    let response = String::from_utf8_lossy(&response);
    let status = response
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .ok_or_else(|| anyhow::anyhow!("raw response did not include a status line"))?
        .parse::<u16>()?;

    Ok(StatusCode::from_u16(status)?)
}

fn session_content_path(session_id: &str, raw_path: &str) -> String {
    format!("/api/v1/sessions/{session_id}/files/content/{raw_path}")
}

fn sample_task_request(workspace: &Path, prompt: &str) -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: prompt.to_string(),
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
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "latest".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("Claude Sonnet".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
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
        task_context_files: None,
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

async fn create_m11_server(temp: &Path) -> anyhow::Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await?;
    let (state, abort_handles) = deps.into_state_with_abort_handles();
    assert!(
        abort_handles.is_empty(),
        "M11 tests use read-only dependencies and should not start task execution"
    );
    start_server(state).await
}

fn run_git(workspace: &Path, args: &[&str]) -> anyhow::Result<()> {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(workspace)
        .reliable_output()?;
    if output.status.success() {
        return Ok(());
    }

    anyhow::bail!(
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr).trim()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn test_git_worktree_session_file_content_rejects_symlink_escape() -> anyhow::Result<()> {
    use std::os::unix::fs::symlink;

    let mut log = TestLog::new("git-worktree-symlink-escape");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    fs::write(workspace.join("tracked.txt"), "base\n")?;
    run_git(&workspace, &["init", "-q"])?;
    run_git(&workspace, &["config", "user.email", "test@example.com"])?;
    run_git(&workspace, &["config", "user.name", "Test User"])?;
    run_git(&workspace, &["add", "tracked.txt"])?;
    run_git(&workspace, &["commit", "-qm", "base"])?;

    let outside_secret = temp.path().join("outside-secret.txt");
    fs::write(&outside_secret, "outside secret must not be exposed\n")?;

    let server = create_m11_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = client
        .create_task(&sample_task_request(
            &workspace,
            "git worktree symlink escape regression",
        ))
        .await?;
    let session_id = task.session_ids.first().expect("session id").clone();
    // The symlink must be a session change, after its launch baseline.
    symlink(&outside_secret, workspace.join("leak.txt"))?;
    log.record(format!(
        "session {} workspace {} outside {}",
        session_id,
        workspace.display(),
        outside_secret.display()
    ));

    let http = reqwest::Client::new();
    let response = http
        .get(format!(
            "{}/api/v1/sessions/{}/files/content/leak.txt",
            server.base_url, session_id
        ))
        .send()
        .await?;
    let status = response.status();
    let body = response.bytes().await?;

    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "symlink session file reads must be rejected before following the link"
    );
    assert!(
        !body.windows(b"outside secret".len()).any(|window| window == b"outside secret"),
        "rejection body must not include bytes from the symlink target"
    );

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn test_session_file_browsing_range_and_path_safety() -> anyhow::Result<()> {
    let mut log = TestLog::new("session-file-browsing");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    fs::write(workspace.join("notes.txt"), "base\n")?;
    fs::write(workspace.join("delete-me.txt"), "gone\n")?;

    let server = create_m11_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = client
        .create_task(&sample_task_request(
            &workspace,
            "complete REST M11 session files",
        ))
        .await?;
    let session_id = task.session_ids.first().expect("session id").clone();

    let base = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(session_id.clone()),
            branch_id: None,
            name: Some("m11-base".to_string()),
        })
        .await?;
    let branch = client
        .create_agentharborfs_branch(&CreateAgentHarborFsBranchRequest {
            from_snapshot: base.id.clone(),
            name: Some("m11-head".to_string()),
            session_id: Some(session_id.clone()),
        })
        .await?;

    fs::write(workspace.join("notes.txt"), "base\nhead\n")?;
    fs::write(workspace.join("added.txt"), "alpha\nbeta\n")?;
    fs::write(workspace.join("blob.bin"), [0, 159, 146, 150, 255, 10])?;
    fs::remove_file(workspace.join("delete-me.txt"))?;
    let head = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(session_id.clone()),
            branch_id: Some(branch.id.clone()),
            name: Some("m11-head-snapshot".to_string()),
        })
        .await?;
    fs::write(
        workspace.join("notes.txt"),
        "LIVE WORKSPACE MUST NOT LEAK\n",
    )?;
    log.record(format!(
        "session {} base {} branch {} head {}",
        session_id, base.id, branch.id, head.id
    ));

    let first_page = client
        .list_session_files(
            &session_id,
            Some(&ListSessionFilesQuery {
                page: Some(1),
                per_page: Some(2),
                ..ListSessionFilesQuery::default()
            }),
        )
        .await?;
    assert_eq!(first_page.total, 4);
    assert_eq!(first_page.items.len(), 2);
    assert_eq!(first_page.next_page, Some(2));
    assert_eq!(first_page.base_snapshot.id, base.id);
    assert_eq!(first_page.snapshot.id, head.id);

    let added_only = client
        .list_session_files(
            &session_id,
            Some(&ListSessionFilesQuery {
                status: Some("added".to_string()),
                ..ListSessionFilesQuery::default()
            }),
        )
        .await?;
    assert_eq!(
        added_only.items.iter().map(|file| file.path.as_str()).collect::<HashSet<_>>(),
        HashSet::from(["added.txt", "blob.bin"])
    );

    let notes = client.get_session_file_metadata(&session_id, "notes.txt", None).await?;
    assert_eq!(notes.status, "modified");
    assert_eq!(notes.size_bytes, Some(10));
    assert!(!notes.binary);
    assert!(notes.content_type.as_deref().unwrap_or_default().starts_with("text/plain"));

    let blob = client.get_session_file_metadata(&session_id, "blob.bin", None).await?;
    assert_eq!(blob.status, "added");
    assert_eq!(blob.size_bytes, Some(6));
    assert!(blob.binary);
    assert_eq!(
        blob.content_type.as_deref(),
        Some("application/octet-stream")
    );

    let notes_range = client
        .read_session_file_with_range(&session_id, "notes.txt", Some("bytes=5-8"), None)
        .await?;
    assert_eq!(notes_range.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(notes_range.bytes.as_slice(), b"head");
    assert_eq!(notes_range.content_range.as_deref(), Some("bytes 5-8/10"));
    assert_eq!(notes_range.content_length, Some(4));
    assert_eq!(notes_range.accept_ranges.as_deref(), Some("bytes"));
    assert_eq!(notes_range.session_id.as_deref(), Some(session_id.as_str()));
    assert_eq!(notes_range.snapshot_id.as_deref(), Some(head.id.as_str()));
    assert_ne!(
        String::from_utf8_lossy(&notes_range.bytes),
        "LIVE WORKSPACE MUST NOT LEAK"
    );

    let base_notes = client
        .read_session_file_with_range(
            &session_id,
            "notes.txt",
            None,
            Some(&SessionFileQuery {
                snapshot_id: Some(base.id.clone()),
            }),
        )
        .await?;
    assert_eq!(base_notes.status, StatusCode::OK);
    assert_eq!(base_notes.bytes.as_slice(), b"base\n");
    assert_eq!(base_notes.snapshot_id.as_deref(), Some(base.id.as_str()));

    let unsatisfiable = client
        .read_session_file_with_range(&session_id, "notes.txt", Some("bytes=99-100"), None)
        .await?;
    assert_eq!(unsatisfiable.status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert!(unsatisfiable.bytes.is_empty());
    assert_eq!(unsatisfiable.content_range.as_deref(), Some("bytes */10"));

    let http = reqwest::Client::new();
    let missing_content = http
        .get(format!(
            "{}/api/v1/sessions/{}/files/content/missing.txt",
            server.base_url, session_id
        ))
        .send()
        .await?;
    assert_eq!(missing_content.status(), StatusCode::NOT_FOUND);
    let missing_metadata = http
        .get(format!(
            "{}/api/v1/sessions/{}/files/missing.txt",
            server.base_url, session_id
        ))
        .send()
        .await?;
    assert_eq!(missing_metadata.status(), StatusCode::NOT_FOUND);

    for unsafe_path in ["%2e%2e/notes.txt", "%2Fetc%2Fpasswd", "dir%5Cnotes.txt"] {
        let status = raw_http_get_status(
            &server.base_url,
            &session_content_path(&session_id, unsafe_path),
        )
        .await?;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "unsafe path {unsafe_path} should be rejected"
        );
    }

    let notes_diff = client.diff_session_file(&session_id, "notes.txt", None).await?;
    assert_eq!(notes_diff.status, "modified");
    assert!(!notes_diff.binary);
    assert!(notes_diff.diff.contains("+head"));
    assert!(!notes_diff.diff.contains("LIVE WORKSPACE"));
    assert!(!notes_diff.diff.contains("blob.bin"));

    let blob_diff = client.diff_session_file(&session_id, "blob.bin", None).await?;
    assert_eq!(blob_diff.status, "added");
    assert!(blob_diff.binary);
    assert!(
        blob_diff.diff.contains("Binary files /dev/null and b/blob.bin differ"),
        "binary diff should preserve git binary marker: {}",
        blob_diff.diff
    );

    let missing_diff = http
        .get(format!(
            "{}/api/v1/sessions/{}/diff/missing.txt",
            server.base_url, session_id
        ))
        .send()
        .await?;
    assert_eq!(missing_diff.status(), StatusCode::NOT_FOUND);

    server.stop().await;
    Ok(())
}

/// Real Git repositories and REST handlers: a committed member-repository edit
/// must remain a session change, and a later session must start from a new base.
#[tokio::test]
async fn test_session_files_include_member_commits_without_prior_session_changes()
-> anyhow::Result<()> {
    let mut log = TestLog::new("member-commits-session-baseline");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    let member = workspace.join("member");
    fs::create_dir_all(&member)?;
    for repo in [&workspace, &member] {
        run_git(repo, &["init", "-q"])?;
        run_git(repo, &["config", "user.email", "test@example.com"])?;
        run_git(repo, &["config", "user.name", "Test User"])?;
        fs::write(repo.join("tracked.txt"), "base\n")?;
        run_git(repo, &["add", "tracked.txt"])?;
        run_git(repo, &["commit", "-qm", "base"])?;
    }
    let server = create_m11_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let first = client.create_task(&sample_task_request(&workspace, "first session")).await?;
    let first = first.session_ids.first().unwrap();
    fs::write(member.join("first.txt"), "first session committed this\n")?;
    run_git(&member, &["add", "first.txt"])?;
    run_git(&member, &["commit", "-qm", "first session"])?;
    let http = reqwest::Client::new();
    let files: serde_json::Value = http
        .get(format!("{}/api/v1/sessions/{first}/files", server.base_url))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("first: {files}"));
    assert_eq!(files["total"], 1);
    assert_eq!(files["items"][0]["path"], "member/first.txt");
    assert_eq!(files["items"][0]["status"], "added");
    let diff = client.diff_session_file(first, "member/first.txt", None).await?;
    assert!(diff.diff.contains("+first session committed this"));
    assert!(!diff.diff.contains("Subproject commit"));

    http.post(format!("{}/api/v1/sessions/{first}/stop", server.base_url))
        .send()
        .await?
        .error_for_status()?;
    let second = client.create_task(&sample_task_request(&workspace, "second session")).await?;
    let second = second.session_ids.first().unwrap();
    fs::write(member.join("second.txt"), "second session\n")?;
    let files: serde_json::Value = http
        .get(format!(
            "{}/api/v1/sessions/{second}/files",
            server.base_url
        ))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    log.record(format!("second: {files}"));
    assert_eq!(files["total"], 1);
    assert_eq!(files["items"][0]["path"], "member/second.txt");
    let first_after: serde_json::Value = http
        .get(format!("{}/api/v1/sessions/{first}/files", server.base_url))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(
        first_after["total"], 1,
        "a terminal session must not absorb later writes"
    );
    assert_eq!(first_after["items"][0]["path"], "member/first.txt");
    fs::write(
        member.join("first.txt"),
        "overwritten after first session\n",
    )?;
    let content = http
        .get(format!(
            "{}/api/v1/sessions/{first}/files/content/member/first.txt",
            server.base_url
        ))
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    assert_eq!(content, "first session committed this\n");

    server.stop().await;
    Ok(())
}

/// Real REST, SQLite and Git; emulate a crash/reaper terminal row by removing
/// finalization from its otherwise valid manifest. No lifecycle adapter is mocked.
#[tokio::test]
async fn test_terminal_session_without_end_snapshot_returns_error() -> anyhow::Result<()> {
    let mut log = TestLog::new("terminal-missing-end");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    run_git(&workspace, &["init", "-q"])?;
    let server = create_m11_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = client.create_task(&sample_task_request(&workspace, "missing end")).await?;
    let session = &task.session_ids[0];
    let http = reqwest::Client::new();
    http.post(format!(
        "{}/api/v1/sessions/{session}/stop",
        server.base_url
    ))
    .send()
    .await?
    .error_for_status()?;
    // Fault injection at the host database, modelling a terminal row whose
    // capture never finalized. Workspace edits are tested separately below.
    let db = ah_local_db::Database::open_sqlite_path(
        &temp.path().join("rest.sqlite"),
        &Default::default(),
    )
    .await?;
    let saved: String = sqlx::query_scalar("SELECT git_inspection FROM sessions WHERE id = ?")
        .bind(session)
        .fetch_one(db.pool())
        .await?;
    let mut saved: serde_json::Value = serde_json::from_str(&saved)?;
    saved["finalized"] = false.into();
    for repo in saved["repositories"].as_array_mut().unwrap() {
        repo["end"] = serde_json::Value::Null;
    }
    sqlx::query("UPDATE sessions SET git_inspection = ? WHERE id = ?")
        .bind(serde_json::to_string(&saved)?)
        .bind(session)
        .execute(db.pool())
        .await?;
    for endpoint in ["files", "diff"] {
        let response = http
            .get(format!(
                "{}/api/v1/sessions/{session}/{endpoint}",
                server.base_url
            ))
            .send()
            .await?;
        let status = response.status();
        let body = response.text().await?;
        log.record(format!("{endpoint}: {status} {body}"));
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(body.contains("ending snapshot"), "{body}");
    }
    server.stop().await;
    Ok(())
}

/// Agent-selected shell commands must stay inert across live HTTP inspection
/// and terminal settlement. The marker would be created by either Git filter.
#[tokio::test]
async fn test_session_inspection_never_executes_repository_filters() -> anyhow::Result<()> {
    let mut log = TestLog::new("repository-filter-security");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    run_git(&workspace, &["init", "-q"])?;
    let server = create_m11_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = client.create_task(&sample_task_request(&workspace, "unsafe filter")).await?;
    let session = &task.session_ids[0];
    run_git(
        &workspace,
        &["config", "filter.attack.clean", "touch executed-clean; cat"],
    )?;
    run_git(
        &workspace,
        &[
            "config",
            "filter.process.process",
            "touch executed-process; exit 1",
        ],
    )?;
    fs::write(
        workspace.join(".gitattributes"),
        "*.clean filter=attack\n*.process filter=process\n",
    )?;
    fs::write(workspace.join("file.clean"), "clean bytes\n")?;
    fs::write(workspace.join("file.process"), "process bytes\n")?;
    let http = reqwest::Client::new();
    for endpoint in ["files", "diff"] {
        let response = http
            .get(format!(
                "{}/api/v1/sessions/{session}/{endpoint}",
                server.base_url
            ))
            .send()
            .await?;
        log.record(format!("{endpoint}: {}", response.status()));
        response.error_for_status()?;
    }
    http.post(format!(
        "{}/api/v1/sessions/{session}/stop",
        server.base_url
    ))
    .send()
    .await?
    .error_for_status()?;
    assert!(!workspace.join("executed-clean").exists());
    assert!(!workspace.join("executed-process").exists());
    server.stop().await;
    Ok(())
}

/// The API must name an omitted repository, even though its end capture cannot
/// be recovered after settlement. Uses real Git deletion and terminal capture.
#[tokio::test]
async fn test_session_files_report_repository_capture_failure() -> anyhow::Result<()> {
    let mut log = TestLog::new("repository-capture-failure");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    let member = workspace.join("removed");
    fs::create_dir_all(&member)?;
    run_git(&member, &["init", "-q"])?;
    let server = create_m11_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = client
        .create_task(&sample_task_request(&workspace, "removed repository"))
        .await?;
    let session = &task.session_ids[0];
    fs::remove_dir_all(member)?;
    let http = reqwest::Client::new();
    http.post(format!(
        "{}/api/v1/sessions/{session}/stop",
        server.base_url
    ))
    .send()
    .await?
    .error_for_status()?;
    for endpoint in ["files", "diff"] {
        let response = http
            .get(format!(
                "{}/api/v1/sessions/{session}/{endpoint}",
                server.base_url
            ))
            .send()
            .await?;
        let status = response.status();
        let body = response.text().await?;
        log.record(format!("{endpoint}: {status} {body}"));
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(body.contains("removed: capture failed at end"), "{body}");
    }
    server.stop().await;
    Ok(())
}

/// Real HTTP, SQLite and Git. Agent edits target only workspace/Git state;
/// the test reads the host row solely to construct the adversarial payload.
#[tokio::test]
async fn test_session_inspection_rejects_agent_forgery() -> anyhow::Result<()> {
    use sha2::{Digest, Sha256};
    let mut log = TestLog::new("agent-inspection-forgery");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    run_git(&workspace, &["init", "-q"])?;
    let server = create_m11_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = client.create_task(&sample_task_request(&workspace, "host state")).await?;
    let session = &task.session_ids[0];
    fs::write(workspace.join("evidence"), "cannot be hidden\n")?;
    let http = reqwest::Client::new();
    http.post(format!(
        "{}/api/v1/sessions/{session}/stop",
        server.base_url
    ))
    .send()
    .await?
    .error_for_status()?;
    let db = ah_local_db::Database::open_sqlite_path(
        &temp.path().join("rest.sqlite"),
        &Default::default(),
    )
    .await?;
    let saved: String = sqlx::query_scalar("SELECT git_inspection FROM sessions WHERE id = ?")
        .bind(session)
        .fetch_one(db.pool())
        .await?;
    let mut forged: serde_json::Value = serde_json::from_str(&saved)?;
    for repo in forged["repositories"].as_array_mut().unwrap() {
        repo["end"] = repo["start"].clone();
        repo["capture_error"] = serde_json::Value::Null;
    }
    forged["finalized"] = true.into();
    let legacy = workspace.join(".ah/session-git");
    fs::create_dir_all(&legacy)?;
    fs::write(
        legacy.join(format!("{:x}.json", Sha256::digest(session.as_bytes()))),
        serde_json::to_vec(&forged)?,
    )?;
    fs::write(workspace.join("evidence"), "later replacement\n")?;
    fs::write(workspace.join(".git/info/attributes"), "* -diff\n")?;
    let response = http
        .get(format!(
            "{}/api/v1/sessions/{session}/files",
            server.base_url
        ))
        .send()
        .await?
        .error_for_status()?;
    let files: serde_json::Value = response.json().await?;
    log.record(format!("files after forgery: {files}"));
    assert_eq!(files["total"], 1);
    assert_eq!(files["items"][0]["path"], "evidence");
    let diff = client.diff_session_file(session, "evidence", None).await?;
    assert!(diff.diff.contains("+cannot be hidden"));
    assert!(!diff.diff.contains("later replacement"));
    let end_ref = ah_local_db::session_git_state::endpoint_ref(
        &std::fs::canonicalize(&workspace)?,
        session,
        std::path::Path::new(forged["repositories"][0]["path"].as_str().unwrap_or_default()),
        "end",
    );
    let start: &str = forged["repositories"][0]["start"].as_str().unwrap();
    run_git(&workspace, &["update-ref", &end_ref, start])?;
    for endpoint in ["files", "diff"] {
        let response = http
            .get(format!(
                "{}/api/v1/sessions/{session}/{endpoint}",
                server.base_url
            ))
            .send()
            .await?;
        let status = response.status();
        let body = response.text().await?;
        log.record(format!("{endpoint} after ref forgery: {status} {body}"));
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert!(body.contains("inspection"));
    }
    server.stop().await;
    Ok(())
}

/// Clickable-Identifiers.md § WebUI: "if it is an unmodified file, its content is
/// fetched and shown read-only"; § Transport: `/files/content/*path` resolves against
/// the executor's workspace. A file the session did not change opens by path, with
/// the `unchanged` status, while a link out of the workspace, a `..` path and a
/// missing file are still refused
/// (issues/2026-11-05-session-file-content-refuses-unchanged-files.org).
#[tokio::test]
async fn test_git_worktree_session_file_serves_unchanged_file() -> anyhow::Result<()> {
    use std::os::unix::fs::symlink;

    let mut log = TestLog::new("git-worktree-unchanged-file");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    let outside_secret = temp.path().join("outside-secret.txt");
    fs::write(&outside_secret, "outside secret must not be exposed\n")?;
    fs::write(workspace.join("tracked.txt"), "base\n")?;
    // A committed symlink that leaves the workspace: unchanged by the session,
    // so only the containment check stands between a click and its target.
    symlink(&outside_secret, workspace.join("link-out.txt"))?;
    run_git(&workspace, &["init", "-q"])?;
    run_git(&workspace, &["config", "user.email", "test@example.com"])?;
    run_git(&workspace, &["config", "user.name", "Test User"])?;
    run_git(&workspace, &["add", "tracked.txt", "link-out.txt"])?;
    run_git(&workspace, &["commit", "-qm", "base"])?;

    let server = create_m11_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = client
        .create_task(&sample_task_request(
            &workspace,
            "git worktree unchanged file regression",
        ))
        .await?;
    let session_id = task.session_ids.first().expect("session id").clone();
    log.record(format!(
        "session {} workspace {}",
        session_id,
        workspace.display()
    ));

    let metadata = client.get_session_file_metadata(&session_id, "tracked.txt", None).await?;
    assert_eq!(metadata.status, "unchanged");
    assert_eq!(metadata.size_bytes, Some(5));
    assert_eq!(metadata.lines_added, 0);
    assert_eq!(metadata.lines_removed, 0);

    let content = client
        .read_session_file_with_range(&session_id, "tracked.txt", None, None)
        .await?;
    assert_eq!(content.status, StatusCode::OK);
    assert_eq!(content.bytes.as_slice(), b"base\n");

    let http = reqwest::Client::new();
    let link = http
        .get(format!(
            "{}/api/v1/sessions/{}/files/content/link-out.txt",
            server.base_url, session_id
        ))
        .send()
        .await?;
    assert_eq!(
        link.status(),
        StatusCode::BAD_REQUEST,
        "a symlink out of the workspace is refused"
    );
    let body = link.bytes().await?;
    assert!(
        !body.windows(b"outside secret".len()).any(|window| window == b"outside secret"),
        "the refusal must not carry bytes of the symlink's target"
    );

    let dotdot = raw_http_get_status(
        &server.base_url,
        &session_content_path(&session_id, "%2e%2e/outside-secret.txt"),
    )
    .await?;
    assert_eq!(dotdot, StatusCode::BAD_REQUEST, "a `..` path is refused");

    let missing = http
        .get(format!(
            "{}/api/v1/sessions/{}/files/content/missing.txt",
            server.base_url, session_id
        ))
        .send()
        .await?;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    server.stop().await;
    Ok(())
}

/// The snapshot branch of the same rule: a file unchanged between the base and the
/// viewed snapshot is served from that snapshot, never from the live workspace.
#[tokio::test]
async fn test_snapshot_session_file_serves_unchanged_file() -> anyhow::Result<()> {
    let mut log = TestLog::new("snapshot-unchanged-file");
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    fs::write(workspace.join("stable.txt"), "stable\n")?;

    let server = create_m11_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = client
        .create_task(&sample_task_request(
            &workspace,
            "snapshot unchanged file regression",
        ))
        .await?;
    let session_id = task.session_ids.first().expect("session id").clone();
    let base = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(session_id.clone()),
            branch_id: None,
            name: Some("unchanged-base".to_string()),
        })
        .await?;
    let branch = client
        .create_agentharborfs_branch(&CreateAgentHarborFsBranchRequest {
            from_snapshot: base.id.clone(),
            name: Some("unchanged-head".to_string()),
            session_id: Some(session_id.clone()),
        })
        .await?;
    fs::write(workspace.join("changed.txt"), "changed\n")?;
    let head = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(session_id.clone()),
            branch_id: Some(branch.id.clone()),
            name: Some("unchanged-head-snapshot".to_string()),
        })
        .await?;
    fs::write(
        workspace.join("stable.txt"),
        "LIVE WORKSPACE MUST NOT LEAK\n",
    )?;
    log.record(format!(
        "session {} base {} head {}",
        session_id, base.id, head.id
    ));

    let metadata = client.get_session_file_metadata(&session_id, "stable.txt", None).await?;
    assert_eq!(metadata.status, "unchanged");
    assert_eq!(metadata.size_bytes, Some(7));

    let content = client
        .read_session_file_with_range(&session_id, "stable.txt", None, None)
        .await?;
    assert_eq!(content.status, StatusCode::OK);
    assert_eq!(content.bytes.as_slice(), b"stable\n");
    assert_eq!(content.snapshot_id.as_deref(), Some(head.id.as_str()));

    let missing = reqwest::Client::new()
        .get(format!(
            "{}/api/v1/sessions/{}/files/content/missing.txt",
            server.base_url, session_id
        ))
        .send()
        .await?;
    assert_eq!(missing.status(), StatusCode::NOT_FOUND);

    server.stop().await;
    Ok(())
}
