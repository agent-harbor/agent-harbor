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
//!
//! Spend-Circuit-Breakers M5 round E2 — a budget approval stored in whole
//! seconds (before round E) as the last `session_events` row of a session
//! whose recording holds events of its own: `/events/history` orders it by
//! its own store's next event, not by the first recording-only event.

#![cfg(unix)]

use std::{
    ffi::CString,
    fs::{File, metadata},
    io::Write,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    time::Duration,
};

use ah_core::EventStoragePolicy;
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{
    CreateTaskParams, Database, PoolConfig, SessionEventStore, SessionRecord,
    SessionStore as DbSessionStore, TaskId, TaskStore, TenantContext, UpdateTaskParams,
};
use ah_recorder::{
    format::{EVENT_TAG_SESSION_INFO, EVENT_TAG_TOOL_EXECUTION, RecAgentEvent, Record},
    writer::{AhrWriter, WriterConfig},
};
use ah_rest_api_contract::{
    SessionEvent,
    types::{SessionLogLevel, SessionOrchestrationEvent, SessionStatus},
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
        let workspace_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .expect("ah-rest-server crate must be inside the workspace");
        let log_dir = workspace_root
            .join("target")
            .join("test-logs")
            .join("ah-rest-server")
            .join("rest-sessions-legacy-metadata");
        std::fs::create_dir_all(&log_dir).expect("create test log directory");
        let path = log_dir.join(format!("{name}-{}.log", Uuid::new_v4()));
        assert!(path.is_absolute(), "test log path must be absolute");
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
    db_path: PathBuf,
    handle: JoinHandle<()>,
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

async fn spawn_server(recordings_dir: &Path) -> RunningServer {
    let db_path = recordings_dir
        .parent()
        .expect("recordings dir has temp parent")
        .join("rest.sqlite");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("ephemeral bind address"),
        database_path: db_path.to_string_lossy().to_string(),
        recordings_dir: Some(recordings_dir.to_path_buf()),
        ..Default::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config.clone()).await.expect("deps");
    let (state, mut abort_handles) = deps.into_state_with_abort_handles();
    // The recordings written before the server started get their summary rows
    // from the start-up backfill, in the background; the lists below read the
    // rows only, so wait for it as a caller of a server that was just started
    // over existing recordings must (agent-harbor#673).
    ah_rest_server::recording_summaries::catch_up(&state)
        .await
        .expect("recording summaries of the recordings written before the server started");
    let server = Server::with_state(config, state).await.expect("server");
    let bound = server.bind().await.expect("bind server");
    let addr = bound.local_addr();
    let base_url = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        bound.serve().await.expect("server run");
        for abort in abort_handles.drain(..) {
            abort.abort();
        }
    });
    wait_for_health(&base_url).await;
    RunningServer {
        base_url,
        db_path,
        handle,
    }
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
        tier: None,
    }
}

fn write_reviewer_metadata_events(
    recordings_dir: &Path,
    session_id: &str,
    workspace_path: Option<&str>,
) {
    write_agent_metadata_events(
        recordings_dir,
        session_id,
        workspace_path,
        &reviewer_agent_choice(),
    );
}

fn write_agent_metadata_events(
    recordings_dir: &Path,
    session_id: &str,
    workspace_path: Option<&str>,
    agent: &AgentChoice,
) {
    let registry =
        AhrEventWriterRegistry::new(recordings_dir.to_path_buf(), EventStoragePolicy::AhrOnly);

    // Build the payload via real `AgentChoice::Serialize` so the camelCase
    // field names match exactly what the consumer expects. Hand-rolled
    // JSON keys are fragile when AgentChoice's serde shape evolves.
    let mut payload = json!({ "agent": agent });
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

fn write_noisy_reviewer_metadata_events(
    recordings_dir: &Path,
    session_id: &str,
    workspace_path: &str,
    status_timestamp: u64,
) {
    let events_path = ah_rest_server::ahr_events::events_ahr_path(recordings_dir, session_id);
    let mut writer = AhrWriter::create(
        &events_path,
        WriterConfig::default().with_max_block_size(512 * 1024),
    )
    .expect("create noisy AHR writer");

    let mut noisy_payload = vec![b' '; 8 * 1024];
    noisy_payload.push(b'x');
    for index in 0..20u32 {
        writer
            .append_record(Record::AgentEvent(RecAgentEvent::new(
                1_700_000_000_000_000_000 + u64::from(index),
                index,
                EVENT_TAG_TOOL_EXECUTION,
                noisy_payload.clone(),
            )))
            .expect("write noisy tool event");
    }

    let payload = json!({
        "agent": reviewer_agent_choice(),
        "workspace_path": workspace_path,
    });
    let metadata_event = SessionEvent::Orchestration(SessionOrchestrationEvent {
        kind: b"session_metadata".to_vec(),
        target_session_id: Some(session_id.as_bytes().to_vec()),
        description: Some(b"Agent Harbor foreground session metadata".to_vec()),
        payload: Some(serde_json::to_vec(&payload).expect("serialize metadata payload")),
        timestamp: status_timestamp.saturating_sub(1),
    });
    writer
        .append_record(Record::AgentEvent(RecAgentEvent::new(
            1_700_000_001_000_000_000,
            21,
            EVENT_TAG_SESSION_INFO,
            serde_json::to_vec(&metadata_event).expect("serialize metadata event"),
        )))
        .expect("write metadata event");

    let status_event = SessionEvent::status(SessionStatus::Running, status_timestamp);
    writer
        .append_record(Record::AgentEvent(RecAgentEvent::new(
            1_700_000_002_000_000_000,
            22,
            EVENT_TAG_SESSION_INFO,
            serde_json::to_vec(&status_event).expect("serialize status event"),
        )))
        .expect("write status event");

    writer.finalize().expect("finalize noisy AHR writer");
}

fn write_heavy_session_info_events(
    recordings_dir: &Path,
    session_id: &str,
    event_count: u32,
    payload_size: usize,
) {
    let events_path = ah_rest_server::ahr_events::events_ahr_path(recordings_dir, session_id);
    let mut writer = AhrWriter::create(
        &events_path,
        WriterConfig::default().with_max_block_size(4 * 1024 * 1024),
    )
    .expect("create heavy AHR writer");
    let message = "x".repeat(payload_size);

    for index in 0..event_count {
        let event = SessionEvent::log(
            SessionLogLevel::Info,
            message.clone(),
            None,
            1_700_000_000_000 + u64::from(index),
        );
        writer
            .append_record(Record::AgentEvent(RecAgentEvent::new(
                1_700_000_000_000_000_000 + u64::from(index),
                index,
                EVENT_TAG_SESSION_INFO,
                serde_json::to_vec(&event).expect("serialize heavy session-info event"),
            )))
            .expect("write heavy session-info event");
    }

    writer.finalize().expect("finalize heavy AHR writer");
}

fn create_fifo(path: &Path) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("fifo parent");
    }
    let c_path = CString::new(path.as_os_str().as_bytes()).expect("fifo path");
    let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
    assert_eq!(rc, 0, "mkfifo {} failed", path.display());
}

fn test_session_record(
    session_id: &str,
    project_id: &str,
    status: &str,
    started_at_ms: i64,
) -> SessionRecord {
    let started_at = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(started_at_ms)
        .expect("started timestamp")
        .to_rfc3339();
    SessionRecord {
        id: session_id.to_string(),
        task_id: None,
        role: None,
        project_id: Some(project_id.to_string()),
        repo_id: None,
        workspace_id: None,
        agent_id: None,
        runtime_id: None,
        multiplexer_kind: None,
        mux_session: None,
        mux_window: None,
        pane_left: None,
        pane_right: None,
        pid_agent: None,
        status: status.to_string(),
        log_path: None,
        workspace_path: Some("/home/me/agent-harbor".to_string()),
        started_at,
        ended_at: None,
        agent_config: Some(serde_json::to_string(&reviewer_agent_choice()).unwrap()),
        runtime_config: None,
        parent_session_ids: None,
        continues_from: None,
        forked_from_session_id: None,
        forked_from_moment_id: None,
        forked_from_snapshot_id: None,
        agentharborfs_branch_id: None,
        base_snapshot_id: None,
        head_snapshot_id: None,
        starting_point_selection_kind: None,
        starting_point_artifact_identity: None,
        starting_point_fallback_reason: None,
        associated_account: None,
        associated_provider: None,
        account_lineage: Vec::new(),
        effective_allowed_providers: None,
        effective_allowed_accounts: None,
        history_exposed_repositories: Vec::new(),
        priority: Default::default(),
        origin_front_end: Default::default(),
        workspace_facts: None,
        governing_data_sources: Vec::new(),
    }
}

/// The agent the server projects for a session whose `agent_config` it cannot
/// read: Claude with the built-in Claude model name.
///
/// The model comes from `model_defaults::provider_model("claude")`, not a
/// literal (`specs/Model-Selection.md` §"What remains of `model_defaults`"), so
/// a literal here goes stale whenever the built-in name moves.
fn persisted_default_agent_choice() -> AgentChoice {
    AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: ah_domain_types::model_defaults::provider_model("claude"),
        count: 1,
        settings: Default::default(),
        display_name: None,
        acp_stdio_launch_command: None,
        tier: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn rest_list_uses_batched_agent_config_provenance_for_recording_reconciliation() {
    let mut log = TestLog::new("list-batched-agent-config-provenance");
    let tmp = TempDir::new().expect("tempdir");
    let recordings_dir = tmp.path().join("recordings");
    std::fs::create_dir_all(&recordings_dir).expect("recordings dir");

    let persisted_default_id = "00000000-0000-4000-8000-000000a6e001";
    let legacy_task_launch_id = "00000000-0000-4000-8000-000000a6e002";
    let legacy_missing_id = "00000000-0000-4000-8000-000000a6e003";
    let malformed_id = "00000000-0000-4000-8000-000000a6e004";
    let mut runtime_agent = reviewer_agent_choice();
    runtime_agent.agent.software = AgentSoftware::Codex;
    for session_id in [
        persisted_default_id,
        legacy_task_launch_id,
        legacy_missing_id,
        malformed_id,
    ] {
        write_agent_metadata_events(
            &recordings_dir,
            session_id,
            Some("/home/me/agent-harbor"),
            &runtime_agent,
        );
    }

    let server = spawn_server(&recordings_dir).await;
    let db_url = format!("sqlite:{}", server.db_path.display());
    let db = Database::open(&db_url, &PoolConfig::default()).await.expect("open server db");
    let tenant = TenantContext::default();
    let store = DbSessionStore::new(db.pool(), &tenant);

    let explicit_default = persisted_default_agent_choice();
    let mut persisted_record = test_session_record(
        persisted_default_id,
        "agent-authority-project",
        "queued",
        1_700_000_000_000,
    );
    persisted_record.agent_config = Some(
        serde_json::to_string(&explicit_default).expect("serialize explicit default agent choice"),
    );
    store.insert(&persisted_record).await.expect("insert persisted default session");

    let mut legacy_task_launch_record = test_session_record(
        legacy_task_launch_id,
        "agent-authority-project",
        "queued",
        1_700_000_000_001,
    );
    legacy_task_launch_record.agent_config = Some(
        json!({
            "delivery": "branch",
            "notifications": false,
            "fleet": null,
            "labels": [],
        })
        .to_string(),
    );
    store
        .insert(&legacy_task_launch_record)
        .await
        .expect("insert historical task-launch metadata session");

    let mut legacy_missing_record = test_session_record(
        legacy_missing_id,
        "agent-authority-project",
        "queued",
        1_700_000_000_002,
    );
    legacy_missing_record.agent_config = None;
    store
        .insert(&legacy_missing_record)
        .await
        .expect("insert legacy missing-agent session");

    let mut malformed_record = test_session_record(
        malformed_id,
        "agent-authority-project",
        "queued",
        1_700_000_000_003,
    );
    malformed_record.agent_config = Some(
        json!({
            "delivery": "branch",
            "notifications": false,
            "fleet": null,
            "labels": [],
            "unexpected": "must not authorize recording fallback",
        })
        .to_string(),
    );
    store.insert(&malformed_record).await.expect("insert malformed-agent session");

    let client = Client::new();
    let mut items = Vec::new();
    for page in 1..=2 {
        let response = client
            .get(format!(
                "{}/api/v1/sessions?page={page}&perPage=2",
                server.base_url
            ))
            .send()
            .await
            .expect("list send");
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "one malformed row must not make the production list route fail"
        );
        let page_body: Value = response.json().await.expect("list json");
        log.record(format!("list page {page}: {page_body}"));
        assert_eq!(
            page_body["total"].as_u64(),
            Some(4),
            "page {page}: {page_body}"
        );
        assert_eq!(
            page_body["items"].as_array().map(Vec::len),
            Some(2),
            "page {page}: {page_body}"
        );
        if page == 1 {
            assert!(
                page_body["nextPage"].as_str().is_some(),
                "first page must advertise the second page: {page_body}"
            );
        } else {
            assert!(
                page_body.get("nextPage").is_none(),
                "last page must omit nextPage: {page_body}"
            );
        }
        items.extend(page_body["items"].as_array().expect("items array").iter().cloned());
    }
    assert_eq!(
        items
            .iter()
            .filter_map(|item| item["id"].as_str())
            .collect::<std::collections::HashSet<_>>(),
        std::collections::HashSet::from([
            persisted_default_id,
            legacy_task_launch_id,
            legacy_missing_id,
            malformed_id,
        ]),
        "pagination must retain every persisted row exactly once"
    );

    let listed_agent = |session_id: &str| {
        let item = items
            .iter()
            .find(|item| item["id"].as_str() == Some(session_id))
            .unwrap_or_else(|| panic!("session {session_id} missing from paginated list"));
        serde_json::from_value::<AgentChoice>(item["agent"].clone())
            .unwrap_or_else(|error| panic!("invalid agent for {session_id}: {error}; item={item}"))
    };

    assert_eq!(
        listed_agent(persisted_default_id),
        explicit_default,
        "a valid persisted default-valued choice must remain authoritative on the list path"
    );
    assert_eq!(
        listed_agent(legacy_task_launch_id),
        runtime_agent,
        "the exact historical task-launch shape may recover recorder metadata on the list path"
    );
    assert_eq!(
        listed_agent(legacy_missing_id),
        runtime_agent,
        "a legacy NULL agent_config must recover recorder metadata on the list path"
    );
    assert_eq!(
        listed_agent(malformed_id),
        persisted_default_agent_choice(),
        "a malformed non-null config must retain the conservative persisted projection"
    );

    for (session_id, expected_agent) in [
        (persisted_default_id, explicit_default),
        (legacy_task_launch_id, runtime_agent.clone()),
        (legacy_missing_id, runtime_agent.clone()),
        (malformed_id, persisted_default_agent_choice()),
    ] {
        let response = client
            .get(format!("{}/api/v1/sessions/{session_id}", server.base_url))
            .send()
            .await
            .expect("show send");
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "show must remain available for session {session_id}"
        );
        let show: Value = response.json().await.expect("show json");
        log.record(format!("show {session_id}: {show}"));
        let shown_agent = serde_json::from_value::<AgentChoice>(show["agent"].clone())
            .unwrap_or_else(|error| panic!("invalid shown agent for {session_id}: {error}"));
        assert_eq!(
            shown_agent, expected_agent,
            "show and list must apply the same provenance rule for {session_id}"
        );
    }

    for (agent_filter, expected_ids) in [
        (
            "codex",
            std::collections::HashSet::from([legacy_task_launch_id, legacy_missing_id]),
        ),
        (
            "claude",
            std::collections::HashSet::from([persisted_default_id, malformed_id]),
        ),
    ] {
        let response = client
            .get(format!(
                "{}/api/v1/sessions?agent={agent_filter}&perPage=1",
                server.base_url
            ))
            .send()
            .await
            .expect("filtered list send");
        assert_eq!(response.status(), StatusCode::OK);
        let first_page: Value = response.json().await.expect("filtered list json");
        log.record(format!("{agent_filter} filter page 1: {first_page}"));
        assert_eq!(
            first_page["total"].as_u64(),
            Some(expected_ids.len() as u64),
            "agent-filter total must be computed after provenance reconciliation: {first_page}"
        );
        assert_eq!(
            first_page["items"].as_array().map(Vec::len),
            Some(1),
            "agent-filter page size must remain bounded: {first_page}"
        );
        let next_page = first_page["nextPage"]
            .as_str()
            .expect("two filtered rows must produce a next page");
        assert!(
            next_page.contains(&format!("agent={agent_filter}")),
            "next-page URL must retain the agent filter: {next_page}"
        );
        let second_page: Value = client
            .get(format!("{}{}", server.base_url, next_page))
            .send()
            .await
            .expect("filtered second-page send")
            .error_for_status()
            .expect("filtered second-page status")
            .json()
            .await
            .expect("filtered second-page json");
        log.record(format!("{agent_filter} filter page 2: {second_page}"));
        assert_eq!(
            second_page["total"].as_u64(),
            Some(expected_ids.len() as u64)
        );
        assert!(
            second_page.get("nextPage").is_none(),
            "last filtered page must omit nextPage: {second_page}"
        );

        let actual_ids = first_page["items"]
            .as_array()
            .expect("first filtered items")
            .iter()
            .chain(second_page["items"].as_array().expect("second filtered items"))
            .filter_map(|item| item["id"].as_str())
            .collect::<std::collections::HashSet<_>>();
        assert_eq!(
            actual_ids, expected_ids,
            "agent filtering must use the reconciled authoritative identity"
        );
    }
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

#[tokio::test(flavor = "multi_thread")]
async fn rest_show_and_list_reconcile_stale_sql_session_with_running_recording() {
    let mut log = TestLog::new("reconcile-stale-sql-running-recording");
    let tmp = TempDir::new().expect("tempdir");
    let recordings_dir = tmp.path().join("recordings");
    std::fs::create_dir_all(&recordings_dir).expect("recordings dir");

    let session_id = "00000000-0000-4000-8000-000000beef10";
    write_reviewer_metadata_events(&recordings_dir, session_id, Some("/home/me/agent-harbor"));

    let server = spawn_server(&recordings_dir).await;
    let db_url = format!("sqlite:{}", server.db_path.display());
    let db = Database::open(&db_url, &PoolConfig::default()).await.expect("open server db");
    let tenant = TenantContext::default();
    let started_at = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(1_700_000_000_000)
        .expect("started timestamp")
        .to_rfc3339();
    let ended_at = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(1_700_000_000_500)
        .expect("ended timestamp")
        .to_rfc3339();
    DbSessionStore::new(db.pool(), &tenant)
        .insert(&SessionRecord {
            id: session_id.to_string(),
            task_id: None,
            role: None,
            project_id: None,
            repo_id: None,
            workspace_id: None,
            agent_id: None,
            runtime_id: None,
            multiplexer_kind: None,
            mux_session: None,
            mux_window: None,
            pane_left: None,
            pane_right: None,
            pid_agent: None,
            status: "completed".to_string(),
            log_path: None,
            workspace_path: Some("/home/me/agent-harbor".to_string()),
            started_at,
            ended_at: Some(ended_at),
            agent_config: Some(serde_json::to_string(&reviewer_agent_choice()).unwrap()),
            runtime_config: None,
            parent_session_ids: None,
            continues_from: None,
            forked_from_session_id: None,
            forked_from_moment_id: None,
            forked_from_snapshot_id: None,
            agentharborfs_branch_id: None,
            base_snapshot_id: None,
            head_snapshot_id: None,
            starting_point_selection_kind: None,
            starting_point_artifact_identity: None,
            starting_point_fallback_reason: None,
            associated_account: None,
            associated_provider: None,
            account_lineage: Vec::new(),
            effective_allowed_providers: None,
            effective_allowed_accounts: None,
            history_exposed_repositories: Vec::new(),
            priority: Default::default(),
            origin_front_end: Default::default(),
            workspace_facts: None,
            governing_data_sources: Vec::new(),
        })
        .await
        .expect("insert stale SQL session row");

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
        "show must reconcile a stale completed SQL row with the live recording stream; got {show}"
    );
    assert!(
        show["ended_at"].is_null(),
        "running recording must clear stale SQL ended_at; got {show}"
    );

    let list: Value = client
        .get(format!("{}/api/v1/sessions?perPage=0", server.base_url))
        .send()
        .await
        .expect("list send")
        .json()
        .await
        .expect("list json");
    log.record(format!("unfiltered list body: {list}"));
    let matching: Vec<&Value> = list["items"]
        .as_array()
        .expect("items array")
        .iter()
        .filter(|item| item["id"].as_str() == Some(session_id))
        .collect();
    assert_eq!(
        matching.len(),
        1,
        "unfiltered list must keep one reconciled copy, not a stale DB row plus AHR duplicate; got {list}"
    );
    assert_eq!(
        matching[0]["status"].as_str(),
        Some("running"),
        "unfiltered list must expose the reconciled running state; got {list}"
    );

    let completed: Value = client
        .get(format!(
            "{}/api/v1/sessions?status=completed&perPage=0",
            server.base_url
        ))
        .send()
        .await
        .expect("completed list send")
        .json()
        .await
        .expect("completed list json");
    log.record(format!("completed list body: {completed}"));
    assert!(
        completed["items"]
            .as_array()
            .expect("completed items array")
            .iter()
            .all(|item| item["id"].as_str() != Some(session_id)),
        "completed filter must not retain a row whose recording has returned to running; got {completed}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn rest_task_detail_and_sessions_reconcile_stale_sql_session_with_running_recording() {
    let mut log = TestLog::new("task-reconcile-stale-sql-running-recording");
    let tmp = TempDir::new().expect("tempdir");
    let recordings_dir = tmp.path().join("recordings");
    std::fs::create_dir_all(&recordings_dir).expect("recordings dir");
    let workspace = tmp.path().join("workspace");
    std::fs::create_dir_all(&workspace).expect("workspace dir");
    let workspace_path = workspace.to_string_lossy().to_string();

    let task_id = "00000000-0000-4000-8000-00000077feed";
    let session_id = "00000000-0000-4000-8000-00000077beef";
    write_reviewer_metadata_events(&recordings_dir, session_id, Some(&workspace_path));

    let server = spawn_server(&recordings_dir).await;
    let db_url = format!("sqlite:{}", server.db_path.display());
    let db = Database::open(&db_url, &PoolConfig::default()).await.expect("open server db");
    let tenant = TenantContext::default();
    let task_store = TaskStore::new(db.pool(), &tenant);
    task_store
        .create(&CreateTaskParams {
            id: Some(TaskId(task_id.to_string())),
            prompt: "stale task row should follow live recording".to_string(),
            workspace_path: Some(workspace_path.clone()),
            created_by_user_id: None,
        })
        .await
        .expect("insert task row");
    task_store
        .update(
            &TaskId(task_id.to_string()),
            &UpdateTaskParams {
                status: Some("completed".to_string()),
                workspace_path: None,
            },
        )
        .await
        .expect("mark task completed");

    let started_at = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(1_700_000_000_000)
        .expect("started timestamp")
        .to_rfc3339();
    let ended_at = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(1_700_000_000_500)
        .expect("ended timestamp")
        .to_rfc3339();
    DbSessionStore::new(db.pool(), &tenant)
        .insert(&SessionRecord {
            id: session_id.to_string(),
            task_id: Some(task_id.to_string()),
            role: None,
            project_id: None,
            repo_id: None,
            workspace_id: None,
            agent_id: None,
            runtime_id: None,
            multiplexer_kind: None,
            mux_session: None,
            mux_window: None,
            pane_left: None,
            pane_right: None,
            pid_agent: None,
            status: "completed".to_string(),
            log_path: None,
            workspace_path: Some(workspace_path),
            started_at,
            ended_at: Some(ended_at),
            agent_config: Some(serde_json::to_string(&reviewer_agent_choice()).unwrap()),
            runtime_config: None,
            parent_session_ids: None,
            continues_from: None,
            forked_from_session_id: None,
            forked_from_moment_id: None,
            forked_from_snapshot_id: None,
            agentharborfs_branch_id: None,
            base_snapshot_id: None,
            head_snapshot_id: None,
            starting_point_selection_kind: None,
            starting_point_artifact_identity: None,
            starting_point_fallback_reason: None,
            associated_account: None,
            associated_provider: None,
            account_lineage: Vec::new(),
            effective_allowed_providers: None,
            effective_allowed_accounts: None,
            history_exposed_repositories: Vec::new(),
            priority: Default::default(),
            origin_front_end: Default::default(),
            workspace_facts: None,
            governing_data_sources: Vec::new(),
        })
        .await
        .expect("insert stale SQL session row");

    let client = Client::new();
    let task: Value = client
        .get(format!("{}/api/v1/tasks/{}", server.base_url, task_id))
        .send()
        .await
        .expect("task detail send")
        .json()
        .await
        .expect("task detail json");
    log.record(format!("task detail body: {task}"));
    assert_eq!(
        task["status"].as_str(),
        Some("running"),
        "task detail must promote a stale completed task while a child recording is running; got {task}"
    );
    assert_eq!(
        task["session_count"].as_i64(),
        Some(1),
        "task detail must count the linked stale SQL session once; got {task}"
    );

    let task_sessions: Value = client
        .get(format!(
            "{}/api/v1/tasks/{}/sessions",
            server.base_url, task_id
        ))
        .send()
        .await
        .expect("task sessions send")
        .json()
        .await
        .expect("task sessions json");
    log.record(format!("task sessions body: {task_sessions}"));
    let sessions = task_sessions["sessions"].as_array().expect("sessions array");
    assert_eq!(
        sessions.len(),
        1,
        "task sessions must return the linked session exactly once; got {task_sessions}"
    );
    assert_eq!(sessions[0]["id"].as_str(), Some(session_id));
    assert_eq!(
        sessions[0]["status"].as_str(),
        Some("running"),
        "task session listing must expose the reconciled running status; got {task_sessions}"
    );
    assert!(
        sessions[0]["ended_at"].is_null(),
        "running task session listing must clear stale SQL ended_at; got {task_sessions}"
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

/// Regression for the live daemon readiness path used by `ah session`: a
/// workstation can contain many legacy recordings with large non-session
/// events. Listing a one-row page must summarize only lifecycle metadata
/// instead of deserializing every tool/log payload before responding.
#[tokio::test(flavor = "multi_thread")]
async fn rest_list_sessions_per_page_one_skips_noisy_non_session_legacy_events() {
    let mut log = TestLog::new("list-per-page-one-skips-noisy-events");
    let tmp = TempDir::new().expect("tempdir");
    let recordings_dir = tmp.path().join("recordings");
    std::fs::create_dir_all(&recordings_dir).expect("recordings dir");

    for index in 0..120u32 {
        let session_id = format!("00000000-0000-4000-8000-noisy{index:06}");
        write_noisy_reviewer_metadata_events(
            &recordings_dir,
            &session_id,
            &format!("/tmp/workspace-{index}"),
            1_700_000_000_000 + u64::from(index),
        );
    }

    let newest_session = "00000000-0000-4000-8000-noisy000119";
    let server = spawn_server(&recordings_dir).await;
    let client = Client::new();
    let list_url = format!("{}/api/v1/sessions?perPage=1", server.base_url);
    log.record(format!("list url: {list_url}"));

    let response = tokio::time::timeout(Duration::from_secs(3), client.get(&list_url).send())
        .await
        .expect("perPage=1 list request must not replay noisy non-session payloads")
        .expect("list send");
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.expect("list json");
    log.record(format!("list body: {body}"));

    let items = body["items"].as_array().expect("items array");
    assert_eq!(
        items.len(),
        1,
        "perPage=1 must return exactly one item; got {body}"
    );
    assert_eq!(
        items[0]["id"].as_str(),
        Some(newest_session),
        "one-row page should return the newest reconstructed legacy recording; got {body}"
    );
}

/// Regression for a production daemon startup failure mode: once historical
/// sessions are present in SQLite, `/api/v1/sessions?perPage=1` must not replay
/// every persisted row's AHR file before returning the first page. The WebUI and
/// `ah session` readiness probes both depend on this path.
#[tokio::test(flavor = "multi_thread")]
async fn rest_list_sessions_per_page_one_skips_off_page_persisted_recordings() {
    let mut log = TestLog::new("list-per-page-one-skips-off-page-persisted-recordings");
    let tmp = TempDir::new().expect("tempdir");
    let recordings_dir = tmp.path().join("recordings");
    std::fs::create_dir_all(&recordings_dir).expect("recordings dir");

    let server = spawn_server(&recordings_dir).await;
    let db_url = format!("sqlite:{}", server.db_path.display());
    let db = Database::open(&db_url, &PoolConfig::default()).await.expect("open server db");
    let tenant = TenantContext::default();
    let session_store = DbSessionStore::new(db.pool(), &tenant);
    let project_id = "project-heavy-recording-list";
    let visible_session = "00000000-0000-4000-8000-visible00001";

    session_store
        .insert(&test_session_record(
            visible_session,
            project_id,
            "running",
            1_700_010_000_000,
        ))
        .await
        .expect("insert visible session row");

    for index in 0..48u32 {
        let session_id = format!("00000000-0000-4000-8000-heavy{index:06}");
        session_store
            .insert(&test_session_record(
                &session_id,
                project_id,
                "running",
                1_700_000_000_000 + i64::from(index),
            ))
            .await
            .expect("insert heavy session row");
        write_heavy_session_info_events(&recordings_dir, &session_id, 16, 64 * 1024);
    }

    let client = Client::new();
    let list_url = format!(
        "{}/api/v1/sessions?project_id={project_id}&perPage=1",
        server.base_url
    );
    log.record(format!("list url: {list_url}"));

    let response = tokio::time::timeout(Duration::from_secs(2), client.get(&list_url).send())
        .await
        .expect("perPage=1 list request must not replay off-page persisted recordings")
        .expect("list send");
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = response.json().await.expect("list json");
    log.record(format!("list body: {body}"));

    let items = body["items"].as_array().expect("items array");
    assert_eq!(
        items.len(),
        1,
        "perPage=1 must return exactly one persisted session; got {body}"
    );
    assert_eq!(
        items[0]["id"].as_str(),
        Some(visible_session),
        "first page should return the newest persisted session without walking older recordings; got {body}"
    );
}

/// The label a history test identifies a served event by: its `type`, and
/// its `status` or `message` when it has one.
fn history_label(event: &Value) -> String {
    let detail = event["status"]
        .as_str()
        .or_else(|| event["message"].as_str())
        .unwrap_or_default();
    format!("{}:{detail}", event["type"].as_str().unwrap_or_default())
}

/// M5 round E2 (`specs/Spend-Circuit-Breakers.md`
/// § "`SessionStatus::PausedByBudget`": a seconds-era approval is ordered by
/// the next stored event of its own store). The session's `session_events`
/// rows are a status, a trip and an approval stored in whole seconds by a
/// build older than round E, and the `paused_by_budget` status between them;
/// the approval is the last row (the dormant resume path stores no
/// `SessionResumed`). Its recording holds two log lines of its own: one in
/// the approval's second before the trip, one in the next second. Paged with
/// every page size, `/events/history` serves the approval after the trip it
/// released, at the end of its second, and every event exactly once. Keyed
/// by the first recording-only event, the approval sorted before the trip.
#[tokio::test(flavor = "multi_thread")]
async fn history_orders_a_seconds_era_approval_by_its_own_stores_next_event() {
    let mut log = TestLog::new("seconds-era-approval-own-store-next-event");
    let tmp = TempDir::new().expect("tempdir");
    let recordings_dir = tmp.path().join("recordings");
    std::fs::create_dir_all(&recordings_dir).expect("recordings dir");
    let session_id = "00000000-0000-4000-8000-000000e2a001";

    let early_output = "agent output in the approval's second";
    let late_output = "agent output in the next second";
    let registry =
        AhrEventWriterRegistry::new(recordings_dir.to_path_buf(), EventStoragePolicy::AhrOnly);
    for (index, (message, timestamp)) in [
        (early_output, 1_794_968_486_200_u64),
        (late_output, 1_794_968_487_100),
    ]
    .into_iter()
    .enumerate()
    {
        let event = SessionEvent::log(SessionLogLevel::Info, message.to_string(), None, timestamp);
        registry
            .write_event(session_id, &event, index as u32)
            .expect("write recording event");
    }
    registry.flush_session(session_id);

    let server = spawn_server(&recordings_dir).await;
    let db_url = format!("sqlite:{}", server.db_path.display());
    let db = Database::open(&db_url, &PoolConfig::default()).await.expect("open server db");
    DbSessionStore::new(db.pool(), &TenantContext::default())
        .insert(&test_session_record(
            session_id,
            "seconds-era-approval",
            "running",
            1_794_968_485_000,
        ))
        .await
        .expect("insert session row");

    let mut trip = ah_rest_api_contract::SessionBudgetCircuitBreakerTrippedEvent::new(
        "campaign",
        "per_campaign",
        "usd",
        10_000_000,
        10_040_000,
        100,
        1_794_968_486_500,
    );
    trip.timestamp = 1_794_968_486;
    let approval = SessionEvent::BudgetOverrideApproved(
        ah_rest_api_contract::SessionBudgetOverrideApprovedEvent {
            override_id: b"ovr-1".to_vec(),
            scope: b"campaign".to_vec(),
            window: b"per_campaign".to_vec(),
            unit: b"usd".to_vec(),
            delta: 2_540_000,
            new_limit: 12_540_000,
            approved_by: b"zahary".to_vec(),
            reason: Vec::new(),
            timestamp: 1_794_968_486,
        },
    );
    let rows = [
        (
            "status",
            SessionEvent::status(SessionStatus::Running, 1_794_968_485_100),
        ),
        (
            "budget_circuit_breaker_tripped",
            SessionEvent::BudgetCircuitBreakerTripped(trip),
        ),
        (
            "status",
            SessionEvent::status(SessionStatus::PausedByBudget, 1_794_968_486_520),
        ),
        ("budget_override_approved", approval),
    ];
    let store = SessionEventStore::new(db.pool());
    for (kind, event) in rows {
        let payload = serde_json::to_string(&event).expect("serialize session event");
        store
            .append(session_id, kind, Some(&payload))
            .await
            .expect("append session event");
    }

    let expected = vec![
        "status:running".to_string(),
        format!("log:{early_output}"),
        "budget_circuit_breaker_tripped:".to_string(),
        "status:paused_by_budget".to_string(),
        "budget_override_approved:".to_string(),
        format!("log:{late_output}"),
    ];
    let client = Client::new();
    for limit in 1..=expected.len() + 1 {
        let mut seen: Vec<String> = Vec::new();
        let mut before: Option<u64> = None;
        for _ in 0..=expected.len() {
            let mut url = format!(
                "{}/api/v1/sessions/{session_id}/events/history?limit={limit}",
                server.base_url
            );
            if let Some(before) = before {
                url.push_str(&format!("&before={before}"));
            }
            let response = client.get(&url).send().await.expect("history send");
            assert_eq!(response.status(), StatusCode::OK, "{url}");
            let body: Value = response.json().await.expect("history json");
            log.record(format!("{url}: {body}"));
            let page = body["events"].as_array().expect("events array");
            assert!(
                !page.is_empty(),
                "limit {limit}: an empty page before {before:?}: {body}"
            );
            // Each page is newest first; `seen` is kept oldest first.
            let mut older_first: Vec<String> = page.iter().rev().map(history_label).collect();
            older_first.append(&mut seen);
            seen = older_first;
            if body["has_more"] != Value::Bool(true) {
                before = None;
                break;
            }
            before = Some(body["oldest_timestamp"].as_u64().expect("oldest_timestamp"));
        }
        assert!(before.is_none(), "limit {limit}: the history did not end");
        assert_eq!(
            seen, expected,
            "limit {limit}: every event exactly once, the approval after the trip it released"
        );
    }
}

/// An event without a time of its own (`timestamp: 0`) says nothing about
/// when its session started or was last updated. The live usage feed writes
/// one: its usage gap marker (`source: gap`, LLM-Request-Capture.md
/// LRC-AREQ1) is built from defaults. Read as a time it is 1970-01-01, and a
/// session's start is its earliest event's, so a session holding one was
/// shown with `createdAt` and `started_at` 1970-01-01 by its daemon, the
/// hub it registered with, and the fleet's harvest, which took it for 57
/// years stale while it waited on a question (needs-input false-negative
/// sweep, 2026-12-08). The show and the list of active sessions keep the
/// session's real start, and the show its latest event's time.
#[tokio::test(flavor = "multi_thread")]
async fn an_event_without_a_time_moves_neither_the_sessions_start_nor_its_update() {
    let mut log = TestLog::new("event-without-a-time");
    let tmp = TempDir::new().expect("tempdir");
    let recordings_dir = tmp.path().join("recordings");
    std::fs::create_dir_all(&recordings_dir).expect("recordings dir");
    let session_id = "00000000-0000-4000-8000-0000000c0de0";
    let started_ms: u64 = 1_796_000_000_000;
    let latest_ms = started_ms + 60_000;

    let registry = AhrEventWriterRegistry::new(recordings_dir.clone(), EventStoragePolicy::AhrOnly);
    let metadata = SessionEvent::Orchestration(SessionOrchestrationEvent {
        kind: b"session_metadata".to_vec(),
        target_session_id: Some(session_id.as_bytes().to_vec()),
        description: None,
        payload: Some(
            serde_json::to_vec(&json!({ "agent": reviewer_agent_choice() }))
                .expect("serialize metadata payload"),
        ),
        timestamp: started_ms,
    });
    // The gap marker as the live usage feed builds it (`offer_remote`).
    let gap_marker = SessionEvent::LlmUsage(ah_rest_api_contract::SessionLlmUsageEvent {
        source: ah_rest_api_contract::LLM_USAGE_SOURCE_GAP.as_bytes().to_vec(),
        session_id: Some(session_id.as_bytes().to_vec()),
        ..Default::default()
    });
    let events = [
        metadata,
        SessionEvent::status(SessionStatus::Running, started_ms + 1_000),
        gap_marker,
        SessionEvent::log(
            SessionLogLevel::Info,
            "still working".into(),
            None,
            latest_ms,
        ),
    ];
    for (idx, event) in events.iter().enumerate() {
        registry.write_event(session_id, event, idx as u32).expect("write event");
    }
    registry.flush_session(session_id);

    let server = spawn_server(&recordings_dir).await;
    let client = Client::new();
    let get = |path: String| {
        let request = client.get(format!("{}{path}", server.base_url));
        async move {
            request
                .send()
                .await
                .expect("request")
                .error_for_status()
                .expect("status")
                .json::<Value>()
                .await
                .expect("JSON")
        }
    };
    let show = get(format!("/api/v1/sessions/{session_id}")).await;
    let list = get("/api/v1/sessions?status=running".to_string()).await;
    let listed = list["items"]
        .as_array()
        .expect("items array")
        .iter()
        .find(|item| item["id"] == session_id)
        .unwrap_or_else(|| panic!("the session is listed: {list}"))
        .clone();
    log.record(format!("show={show}\nlisted={listed}"));
    let millis = |session: &Value, field: &str| {
        let text = session[field].as_str().unwrap_or_else(|| panic!("{field} in {session}"));
        chrono::DateTime::parse_from_rfc3339(text)
            .unwrap_or_else(|error| panic!("{field} {text:?}: {error}"))
            .timestamp_millis() as u64
    };
    for (view, session) in [("show", &show), ("list", &listed)] {
        for field in ["createdAt", "started_at"] {
            assert_eq!(
                millis(session, field),
                started_ms,
                "{view}: {field} is the session's first event's time, not the gap marker's \
                 missing one; {session}"
            );
        }
    }
    // At least the latest event's time: when the recording last grew (the
    // time its records were written) can be later.
    assert!(
        millis(&show, "updatedAt") >= latest_ms,
        "show: updatedAt is not before the latest event's time; {show}"
    );
}

/// A session's `updatedAt` is when its recording last grew, the same in the
/// show and in the list of active sessions, whatever its last records are
/// (Session-Analytics.md: "activity advances `updatedAt`"). The list's
/// summary folds only the session-info records, so a session whose last
/// records were tool calls, logs or usage listed the time of its last status
/// instead: hours or days old while it worked or waited on a question, and
/// taken for stale by the fleet's harvest (needs-input false-negative sweep,
/// 2026-12-08).
#[tokio::test(flavor = "multi_thread")]
async fn the_list_and_the_show_agree_that_a_session_was_updated_when_its_recording_grew() {
    let mut log = TestLog::new("updated-when-recording-grew");
    let tmp = TempDir::new().expect("tempdir");
    let recordings_dir = tmp.path().join("recordings");
    std::fs::create_dir_all(&recordings_dir).expect("recordings dir");
    let session_id = "00000000-0000-4000-8000-0000000c0de1";
    let registry = AhrEventWriterRegistry::new(recordings_dir.clone(), EventStoragePolicy::AhrOnly);
    let now_ms = || chrono::Utc::now().timestamp_millis() as u64;
    // Its last status, an hour ago.
    let status_at = now_ms() - 3_600_000;
    registry
        .write_event(
            session_id,
            &SessionEvent::status(SessionStatus::Running, status_at),
            0,
        )
        .expect("write status");
    registry.flush_session(session_id);
    // Then only records the list's summary does not fold: a log line and a
    // usage record, written now.
    let before = now_ms();
    registry
        .write_event(
            session_id,
            &SessionEvent::log(SessionLogLevel::Info, "working".into(), None, now_ms()),
            1,
        )
        .expect("write log");
    let usage = SessionEvent::LlmUsage(ah_rest_api_contract::SessionLlmUsageEvent {
        request_id: b"req-1".to_vec(),
        session_id: Some(session_id.as_bytes().to_vec()),
        timestamp: now_ms() / 1000,
        ..Default::default()
    });
    registry.write_event(session_id, &usage, 2).expect("write usage");
    registry.flush_session(session_id);
    let after = now_ms();

    let server = spawn_server(&recordings_dir).await;
    let client = Client::new();
    let get = |path: String| {
        let request = client.get(format!("{}{path}", server.base_url));
        async move {
            request
                .send()
                .await
                .expect("request")
                .error_for_status()
                .expect("status")
                .json::<Value>()
                .await
                .expect("JSON")
        }
    };
    let show = get(format!("/api/v1/sessions/{session_id}")).await;
    let list = get("/api/v1/sessions?status=running".to_string()).await;
    let listed = list["items"]
        .as_array()
        .expect("items array")
        .iter()
        .find(|item| item["id"] == session_id)
        .unwrap_or_else(|| panic!("the session is listed: {list}"))
        .clone();
    log.record(format!(
        "show={show}\nlisted={listed}\nwindow={before}..={after}"
    ));
    let updated = |session: &Value| {
        let text = session["updatedAt"]
            .as_str()
            .unwrap_or_else(|| panic!("updatedAt in {session}"));
        chrono::DateTime::parse_from_rfc3339(text)
            .unwrap_or_else(|error| panic!("updatedAt {text:?}: {error}"))
            .timestamp_millis() as u64
    };
    let (shown, listed_at) = (updated(&show), updated(&listed));
    // To the second: a time on the wire may carry seconds only.
    let in_window = |at: u64| at + 1_000 >= before && at <= after + 1_000;
    assert!(
        in_window(listed_at),
        "list: updatedAt {listed_at} is when the recording last grew ({before}..={after}), \
         not its last status ({status_at}); {listed}"
    );
    assert!(
        in_window(shown),
        "show: updatedAt {shown} in {before}..={after}; {show}"
    );
    assert_eq!(listed_at, shown, "the list and the show agree");
}
