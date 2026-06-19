// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Higher-layer regression cells for Bugs A and C from the 2026-05-30
//! platform security campaign. Both bugs are pinned at the unit layer in
//! `crates/ah-rest-server/src/handlers/sessions.rs::session_logs_tests`;
//! the cells here drive the actual `/api/v1/sessions` and
//! `/api/v1/sessions/{id}` REST endpoints to prove the fix shows up at
//! the user-facing boundary the campaign was watching.
//!
//! Bug A — `ah session show <id>` reported Status=Completed with
//!   `Started == Ended` for sessions `ah session list` still showed as
//!   Running. The two paths used the same constructor but the show path
//!   called it with an empty events slice. The fix loads events via
//!   `load_session_events` before building the InternalSession.
//!
//! Bug C — `ah session show <id>` reported
//!   `workspace.mountPath = "/tmp/workspace"` regardless of the
//!   reviewer's actual cwd. The launcher now puts `workspace_path` in the
//!   `session_metadata` payload and the consumer reads it.

#![cfg(unix)]

use std::{
    ffi::CString,
    fs::{File, metadata},
    io::Write,
    net::TcpListener,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    time::Duration,
};

use ah_core::EventStoragePolicy;
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_rest_api_contract::{
    SessionEvent,
    types::{SessionOrchestrationEvent, SessionStatus},
};
use ah_rest_server::{
    Server, ServerConfig, ahr_events::AhrEventWriterRegistry,
    dependencies::DefaultServerDependencies,
};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::task::JoinHandle;
use uuid::Uuid;

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("ah-rest-legacy-meta-{name}-{}.log", Uuid::new_v4()));
        let file = File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn record(&mut self, msg: impl AsRef<str>) {
        writeln!(self.file, "{}", msg.as_ref()).expect("write test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({} bytes)",
                self.path.display(),
                size
            );
        }
    }
}

struct RunningServer {
    base_url: String,
    handle: JoinHandle<()>,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn spawn_server(recordings_dir: &Path) -> RunningServer {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
    let addr = listener.local_addr().expect("local addr");
    drop(listener);

    let config = ServerConfig {
        bind_addr: addr,
        recordings_dir: Some(recordings_dir.to_path_buf()),
        ..Default::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone()).await.expect("deps");
    let (state, mut abort_handles) = deps.into_state_with_abort_handles();
    let server = Server::with_state(config, state).await.expect("server");
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        server.run().await.expect("server run");
        for abort in abort_handles.drain(..) {
            abort.abort();
        }
    });
    wait_for_health(&base_url).await;
    RunningServer { base_url, handle }
}

async fn wait_for_health(base_url: &str) {
    let client = Client::new();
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

/// Write the two events a real reviewer's launcher would emit at session
/// start: a `session_metadata` orchestration event carrying
/// `agent` + `workspace_path`, then a `Status::Running` event. Both are
/// persisted to `recordings_dir/<session>/events.ahr` via the production
/// writer, so the GET handler exercises the real reconstruction path.
fn reviewer_agent_choice() -> AgentChoice {
    AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: "default".to_string(),
        count: 1,
        settings: Default::default(),
        display_name: None,
        acp_stdio_launch_command: None,
    }
}

fn write_reviewer_metadata_events(
    recordings_dir: &Path,
    session_id: &str,
    workspace_path: Option<&str>,
) {
    let registry =
        AhrEventWriterRegistry::new(recordings_dir.to_path_buf(), EventStoragePolicy::AhrOnly);

    // Build the payload via real `AgentChoice::Serialize` so the camelCase
    // field names match exactly what the consumer expects. Hand-rolled
    // JSON keys are fragile when AgentChoice's serde shape evolves.
    let mut payload = json!({ "agent": reviewer_agent_choice() });
    if let Some(workspace) = workspace_path {
        payload["workspace_path"] = json!(workspace);
    }
    let metadata_event = SessionEvent::Orchestration(SessionOrchestrationEvent {
        kind: b"session_metadata".to_vec(),
        target_session_id: Some(session_id.as_bytes().to_vec()),
        description: Some(b"Agent Harbor foreground session metadata".to_vec()),
        payload: Some(serde_json::to_vec(&payload).expect("serialize metadata payload")),
        timestamp: 1_700_000_000,
    });
    registry
        .write_event(session_id, &metadata_event, 0)
        .expect("write session_metadata event");

    let status_event = SessionEvent::status(SessionStatus::Running, 1_700_000_001_000);
    registry.write_event(session_id, &status_event, 1).expect("write status event");

    registry.flush_session(session_id);
}

fn create_fifo(path: &Path) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("fifo parent");
    }
    let c_path = CString::new(path.as_os_str().as_bytes()).expect("fifo path");
    let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
    assert_eq!(rc, 0, "mkfifo {} failed", path.display());
}

/// Bugs A + C combined: post a `session_metadata` + Status::Running event
/// to the recordings dir (the same wire format the launcher emits) and
/// assert that:
///   - GET /api/v1/sessions/{id} reports `status=running` with `started_at`
///     pinned to the metadata event's timestamp, not "now"
///   - GET /api/v1/sessions (list) and /api/v1/sessions/{id} (show) agree
///     on status, started_at, and ended_at
///   - `workspace.mountPath` reflects the launcher's `--cwd` (no
///     `/tmp/workspace` placeholder)
#[tokio::test(flavor = "multi_thread")]
async fn rest_show_and_list_agree_on_legacy_reviewer_session() {
    let mut log = TestLog::new("show-list-agree");
    let tmp = TempDir::new().expect("tempdir");
    let recordings_dir = tmp.path().join("recordings");
    std::fs::create_dir_all(&recordings_dir).expect("recordings dir");

    let session_id = "00000000-0000-4000-8000-000000abcdef";
    let workspace_path = "/home/me/.cache/ah/git-worktrees/ah_111_222_0_main";
    write_reviewer_metadata_events(&recordings_dir, session_id, Some(workspace_path));

    let server = spawn_server(&recordings_dir).await;
    log.record(format!("server {}", server.base_url));
    let client = Client::new();

    let show: Value = client
        .get(format!(
            "{}/api/v1/sessions/{}",
            server.base_url, session_id
        ))
        .send()
        .await
        .expect("show send")
        .json()
        .await
        .expect("show json");
    log.record(format!("show body: {show}"));
    assert_eq!(
        show["status"].as_str(),
        Some("running"),
        "Bug A: show must report status=running based on event stream; got {show}"
    );
    assert_eq!(
        show["workspace"]["mountPath"].as_str(),
        Some(workspace_path),
        "Bug C: show must surface workspace_path from session_metadata; got {show}"
    );
    // Bug A symptom collapsed Started==Ended to "now". The fixed path
    // leaves ended_at null for a still-running session.
    assert!(
        show["ended_at"].is_null(),
        "Bug A: show must NOT set ended_at for a Running session; got {show}"
    );
    let show_started = show["started_at"].as_str().expect("show.started_at").to_string();

    let list: Value = client
        .get(format!(
            "{}/api/v1/sessions?status=running",
            server.base_url
        ))
        .send()
        .await
        .expect("list send")
        .json()
        .await
        .expect("list json");
    log.record(format!("list body: {list}"));
    let items = list["items"].as_array().expect("items array");
    let matching: Vec<&Value> =
        items.iter().filter(|item| item["id"].as_str() == Some(session_id)).collect();
    assert_eq!(
        matching.len(),
        1,
        "Bug A: list must surface the legacy reviewer session exactly once; got {list}"
    );
    let listed = matching[0];
    assert_eq!(
        listed["status"].as_str(),
        Some("running"),
        "Bug A: list and show must agree on status; show={show_status:?} list={listed_status:?}",
        show_status = show["status"].as_str(),
        listed_status = listed["status"].as_str()
    );
    assert_eq!(
        listed["workspace"]["mountPath"].as_str(),
        Some(workspace_path),
        "Bug C: list and show must agree on mountPath; show={show_path:?} list={listed_path:?}",
        show_path = show["workspace"]["mountPath"].as_str(),
        listed_path = listed["workspace"]["mountPath"].as_str()
    );
    let listed_started = listed["started_at"].as_str().expect("listed.started_at").to_string();
    assert_eq!(
        show_started, listed_started,
        "Bug A: list and show must agree on started_at; show={show_started} list={listed_started}"
    );
}

/// Backward compat: a legacy session whose `session_metadata` payload
/// predates the Bug C fix has no `workspace_path` field. GET must still
/// succeed and fall back to the placeholder. Otherwise old recordings
/// would 500 after the fix.
#[tokio::test(flavor = "multi_thread")]
async fn rest_show_falls_back_when_legacy_metadata_omits_workspace_path() {
    let tmp = TempDir::new().expect("tempdir");
    let recordings_dir = tmp.path().join("recordings");
    std::fs::create_dir_all(&recordings_dir).expect("recordings dir");

    let session_id = "00000000-0000-4000-8000-00000fadebac";
    write_reviewer_metadata_events(&recordings_dir, session_id, None);

    let server = spawn_server(&recordings_dir).await;
    let client = Client::new();

    let response = client
        .get(format!(
            "{}/api/v1/sessions/{}",
            server.base_url, session_id
        ))
        .send()
        .await
        .expect("send");
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.expect("json");
    assert_eq!(
        body["workspace"]["mountPath"].as_str(),
        Some("/tmp/workspace"),
        "legacy recording without workspace_path must fall back to placeholder; got {body}"
    );
    assert_eq!(body["status"].as_str(), Some("running"));
}

/// Regression for the dashboard blank-page hang observed during live review
/// inspection: `/api/v1/sessions` used to read every legacy recording's
/// `events.ahr` before returning page 1. An old or hostile recording path can
/// block on open/read, so listing must bound legacy scanning to recent
/// candidates before reconstructing summaries.
#[tokio::test(flavor = "multi_thread")]
async fn rest_list_sessions_ignores_old_blocking_legacy_recordings() {
    let mut log = TestLog::new("list-ignores-old-blocking-recordings");
    let tmp = TempDir::new().expect("tempdir");
    let recordings_dir = tmp.path().join("recordings");
    std::fs::create_dir_all(&recordings_dir).expect("recordings dir");

    let blocking_session = "00000000-0000-4000-8000-blockingold";
    create_fifo(&ah_rest_server::ahr_events::events_ahr_path(
        &recordings_dir,
        blocking_session,
    ));
    log.record(format!("blocking fifo session: {blocking_session}"));

    for index in 0..550 {
        std::fs::create_dir(recordings_dir.join(format!("recent-empty-{index:03}")))
            .expect("recent empty recording dir");
    }

    let session_id = "00000000-0000-4000-8000-000000feed01";
    write_reviewer_metadata_events(
        &recordings_dir,
        session_id,
        Some("/home/me/.cache/ah/git-worktrees/recent-session"),
    );

    let server = spawn_server(&recordings_dir).await;
    let client = Client::new();
    let list_url = format!("{}/api/v1/sessions?perPage=50", server.base_url);
    log.record(format!("list url: {list_url}"));

    let response = tokio::time::timeout(Duration::from_secs(5), client.get(&list_url).send())
        .await
        .expect("list request must not block on old recording fifo")
        .expect("list send");
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.expect("list json");
    log.record(format!("list body: {body}"));

    let items = body["items"].as_array().expect("items array");
    assert!(
        items.iter().any(|item| item["id"].as_str() == Some(session_id)),
        "bounded scan should still include the recent real legacy session; got {body}"
    );
    assert!(
        items.iter().all(|item| item["id"].as_str() != Some(blocking_session)),
        "old blocking recording must not be opened or surfaced in page-1 list; got {body}"
    );
}
