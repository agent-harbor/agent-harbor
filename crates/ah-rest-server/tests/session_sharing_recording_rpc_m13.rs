// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Sharing M13 — follower recording RPCs (moment index,
//! seek-at-moment, history range).
//!
//! These tests stand up a real REST server with a `recordings_dir`, create a
//! real session, write a known `recording.ahr` for it, and exercise the three
//! follower RPCs through the real handlers + real AHR read/replay. Each test
//! builds an independent oracle by replaying the same AHR through the public
//! `ah_recorder` `TerminalState` API (the leader's local path) and asserts the
//! RPC answers match it.

use std::{collections::HashMap, fs, path::Path, time::Duration};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_recorder::format::{
    EVENT_TAG_TOOL_EXECUTION, RecAgentEvent, RecData, RecResize, RecSnapshot, Record,
};
use ah_recorder::writer::{AhrWriter, WriterConfig};
use ah_recorder::{AhrEvent, AhrReader, InMemoryLineIndex, TerminalState};
use ah_rest_api_contract::{
    CreateSnapshotRequest, CreateTaskRequest, OutputConfig, RecordingHistoryQuery,
    RecordingSeekRequest, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    encode_fs_snapshot_moment_label,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    DeploymentMode, Server, ServerConfig, dependencies::DefaultServerDependencies,
    grantee_resolver::StubGranteeResolver, handlers::recording_rpc::render_moment_index_from_file,
    state::AppState,
};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use chrono::Utc;
use jsonwebtoken::{EncodingKey, Header, encode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::task::JoinHandle;

// ── Redaction milestone S3: external-share redaction of the follower recording
// RPCs (`recording/moments`, `recording/seek`), and the owner-only boundary that
// keeps `recording/history` unreachable by an external `st` token. ──────────────

/// Two recognizable secrets in the shapes the content-redaction filter catches.
const AWS_KEY: &str = "AKIAIOSFODNN7EXAMPLE";
const GITHUB_TOKEN: &str = "ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

/// Test secret for JWT signing (must match the server's configured secret).
const TEST_JWT_SECRET: &str = "test-secret-key-for-jwt-signing-do-not-use-in-production";

/// Distinct, valid-UUID tenants (TenantId::new rejects non-UUID strings, so the
/// owner/non-owner isolation exercised below is genuine).
const TENANT_A: &str = "123e4567-e89b-12d3-a456-426614174000";
const TENANT_B: &str = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";

/// JWT claims matching `auth::Claims` on the wire.
#[derive(Debug, Serialize, Deserialize)]
struct Claims {
    sub: String,
    exp: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    iss: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    aud: Option<String>,
    org_id: Option<String>,
    project_id: Option<String>,
    roles: Vec<String>,
}

fn create_jwt_token(org_id: &str) -> String {
    let claims = Claims {
        sub: "test-user".to_string(),
        exp: (Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
        iss: None,
        aud: None,
        org_id: Some(org_id.to_string()),
        project_id: None,
        // Exercise order-independent projection of the signed role set through
        // the real multi-tenant middleware: `user` must not mask `operator`.
        roles: vec!["user".to_string(), "operator".to_string()],
    };
    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(TEST_JWT_SECRET.as_bytes()),
    )
    .expect("encode JWT")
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

async fn create_server(temp: &Path) -> anyhow::Result<RunningServer> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        enable_cors: true,
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await?;
    let (state, _abort) = deps.into_state_with_abort_handles();
    start_server(state).await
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

/// A scripted terminal snapshot in the fixture recording.
struct FixtureSnapshot {
    ts_ns: u64,
    snapshot_id: u64,
    anchor_byte: u64,
    label: &'static str,
}

/// Write a known `recording.ahr` for `session_id` under the server's
/// `recordings_dir` and return the byte chunks written (for range assertions).
fn write_fixture_recording(recordings_dir: &Path, session_id: &str) -> Vec<(u64, Vec<u8>)> {
    let dir = recordings_dir.join(session_id);
    fs::create_dir_all(&dir).expect("create session recording dir");
    let path = dir.join("recording.ahr");

    let chunks: Vec<(u64, &[u8])> = vec![
        (0, b"line one\r\n"),    // 10 bytes -> cumulative 10
        (10, b"line two\r\n"),   // 10 bytes -> cumulative 20
        (20, b"line three\r\n"), // 12 bytes -> cumulative 32
    ];
    let snapshots = [
        FixtureSnapshot {
            ts_ns: 3,
            snapshot_id: 101,
            anchor_byte: 10,
            label: "after-one",
        },
        FixtureSnapshot {
            ts_ns: 5,
            snapshot_id: 102,
            anchor_byte: 20,
            label: "after-two",
        },
        FixtureSnapshot {
            ts_ns: 7,
            snapshot_id: 103,
            anchor_byte: 32,
            label: "after-three",
        },
    ];

    let mut writer = AhrWriter::create(&path, WriterConfig::default()).expect("create AHR writer");
    // Every AHR recording opens with a Resize establishing terminal size.
    writer
        .append_record(Record::Resize(RecResize::new(1, 80, 24)))
        .expect("write resize");
    // Interleave data then a snapshot after each chunk.
    let mut ts = 2u64;
    for ((off, bytes), snap) in chunks.iter().zip(snapshots.iter()) {
        writer
            .append_record(Record::Data(RecData::new(ts, *off, bytes.to_vec())))
            .expect("write data");
        ts += 1;
        writer
            .append_record(Record::Snapshot(RecSnapshot::new_without_events(
                snap.ts_ns,
                snap.snapshot_id,
                snap.anchor_byte,
                snap.label.to_string(),
            )))
            .expect("write snapshot");
        ts += 1;
    }
    writer.finalize().expect("finalize AHR");

    chunks.into_iter().map(|(off, bytes)| (off, bytes.to_vec())).collect()
}

/// Write the cross-class ordering that exposed the replay defect: PTY output
/// and another agent event reach disk before correlation appends a snapshot
/// whose anchor belongs inside that already-written data record.
fn write_late_interior_snapshot_recording(recordings_dir: &Path, session_id: &str) {
    let dir = recordings_dir.join(session_id);
    fs::create_dir_all(&dir).expect("create session recording dir");
    let path = dir.join("recording.ahr");
    let mut stream = b"before\r\n".to_vec();
    stream.extend_from_slice(b"after\r\n");

    let mut writer = AhrWriter::create(&path, WriterConfig::default()).expect("create AHR writer");
    writer
        .append_record(Record::Resize(RecResize::new(1, 80, 24)))
        .expect("write resize");
    writer
        .append_record(Record::Data(RecData::new(2, 0, stream)))
        .expect("write combined PTY data");
    writer
        .append_record(Record::AgentEvent(RecAgentEvent::new(
            3,
            7,
            EVENT_TAG_TOOL_EXECUTION,
            b"later-event".to_vec(),
        )))
        .expect("write physically earlier agent event");
    writer
        .append_record(Record::Snapshot(RecSnapshot::new(
            4,
            901,
            b"before\r\n".len() as u64,
            Some(0),
            8,
            "late-interior".to_string(),
        )))
        .expect("write late interior snapshot");
    writer
        .append_record(Record::AgentEvent(RecAgentEvent::new(
            4,
            8,
            EVENT_TAG_TOOL_EXECUTION,
            b"correlated-event".to_vec(),
        )))
        .expect("write correlated agent event");
    writer.finalize().expect("finalize AHR");
}

/// Read the fixture AHR back into events for building local oracles.
fn read_recording_events(recordings_dir: &Path, session_id: &str) -> Vec<AhrEvent> {
    let path = recordings_dir.join(session_id).join("recording.ahr");
    let mut reader = AhrReader::new(&path).expect("open recording for oracle");
    reader.read_all_events().expect("read recording for oracle")
}

/// Build the leader's local snapshot-moments (line/column/label) for the same
/// AHR — what `all_snapshots()` would produce after replay.
fn local_snapshot_lines(events: &[AhrEvent]) -> Vec<(usize, usize, Option<String>)> {
    let (cols, rows) = initial_dims(events);
    let mut terminal =
        TerminalState::new_with_scrollback(rows, cols, ah_recorder::LIVE_SCROLLBACK_LINES);
    let mut out = Vec::new();
    for event in events {
        match event {
            AhrEvent::Data { data, .. } => terminal.process_data(data),
            AhrEvent::Resize { cols, rows, .. } => terminal.resize(*cols, *rows),
            AhrEvent::Snapshot(snapshot) => {
                let full = terminal.record_snapshot(snapshot.clone());
                out.push((
                    full.line.as_usize(),
                    full.column.as_usize(),
                    full.label.clone(),
                ));
            }
            AhrEvent::AgentEvent { .. } => {}
        }
    }
    out
}

/// Render the local terminal grid after replaying events up to and including
/// the snapshot at ordinal `stop_snapshot` (0-based).
fn local_grid_up_to_snapshot(events: &[AhrEvent], stop_snapshot: usize) -> Vec<String> {
    let (cols, rows) = initial_dims(events);
    let mut terminal =
        TerminalState::new_with_scrollback(rows, cols, ah_recorder::LIVE_SCROLLBACK_LINES);
    let mut seen = 0usize;
    for event in events {
        match event {
            AhrEvent::Data { data, .. } => terminal.process_data(data),
            AhrEvent::Resize { cols, rows, .. } => terminal.resize(*cols, *rows),
            AhrEvent::Snapshot(snapshot) => {
                terminal.record_snapshot(snapshot.clone());
                if seen == stop_snapshot {
                    break;
                }
                seen += 1;
            }
            AhrEvent::AgentEvent { .. } => {}
        }
    }
    let total = terminal.total_output_lines_in_memory();
    (0..total).map(|line| terminal.line_content(InMemoryLineIndex(line))).collect()
}

fn initial_dims(events: &[AhrEvent]) -> (u16, u16) {
    let mut cols = 80u16;
    let mut rows = 24u16;
    for event in events {
        if let AhrEvent::Resize {
            cols: c, rows: r, ..
        } = event
        {
            cols = *c;
            rows = *r;
        }
    }
    (cols, rows)
}

async fn create_recorded_session(
    client: &RestClient,
    recordings_dir: &Path,
    workspace: &Path,
    prompt: &str,
) -> anyhow::Result<(String, Vec<(u64, Vec<u8>)>)> {
    let task = client.create_task(&sample_task_request(workspace, prompt)).await?;
    let session_id = task.session_ids.first().expect("session id").clone();
    let chunks = write_fixture_recording(recordings_dir, &session_id);
    Ok((session_id, chunks))
}

#[tokio::test]
async fn test_recording_moment_index_lists_terminal_snapshots() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    let recordings_dir = temp.path().join("recordings");

    let server = create_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let (session_id, _chunks) =
        create_recorded_session(&client, &recordings_dir, &workspace, "M13 moment index").await?;

    let index = client.get_recording_moments(&session_id).await?;
    assert_eq!(index.session_id, session_id);
    assert_eq!(index.initial_cols, 80);
    assert_eq!(index.initial_rows, 24);
    assert_eq!(index.total_bytes, 32, "10 + 10 + 12 PTY bytes");
    assert_eq!(index.moments.len(), 3, "three terminal snapshots recorded");

    // The RPC's moment ids/labels/anchors come straight from the AHR snapshots.
    let ids: Vec<&str> = index.moments.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["101", "102", "103"]);
    let labels: Vec<Option<&str>> = index.moments.iter().map(|m| m.label.as_deref()).collect();
    assert_eq!(
        labels,
        vec![Some("after-one"), Some("after-two"), Some("after-three")]
    );
    let anchors: Vec<u64> = index.moments.iter().map(|m| m.anchor_byte).collect();
    assert_eq!(anchors, vec![10, 20, 32]);
    let ordinals: Vec<usize> = index.moments.iter().map(|m| m.index).collect();
    assert_eq!(ordinals, vec![0, 1, 2]);

    // The scrollback line / column must match a local `all_snapshots()` replay
    // of the same AHR.
    let events = read_recording_events(&recordings_dir, &session_id);
    let oracle = local_snapshot_lines(&events);
    assert_eq!(oracle.len(), index.moments.len());
    for (moment, (line, column, label)) in index.moments.iter().zip(oracle.iter()) {
        assert_eq!(
            moment.terminal_line, *line,
            "moment {} terminal_line must match local record_snapshot()",
            moment.id
        );
        assert_eq!(
            moment.column, *column,
            "moment {} column must match",
            moment.id
        );
        assert_eq!(moment.label.as_deref(), label.as_deref());
    }

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn test_recording_seek_at_moment_renders_terminal_state() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    let recordings_dir = temp.path().join("recordings");

    let server = create_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let (session_id, _chunks) =
        create_recorded_session(&client, &recordings_dir, &workspace, "M13 seek").await?;

    // Seek to the middle moment ("after-two", index 1) by id.
    let seek = client
        .seek_recording(
            &session_id,
            &RecordingSeekRequest {
                moment_id: Some("102".to_string()),
                include_grid: Some(true),
                include_events: Some(true),
                ..Default::default()
            },
        )
        .await?;

    assert_eq!(seek.session_id, session_id);
    assert_eq!(seek.anchor_byte, 20, "after-two anchor byte");
    let moment = seek.moment.as_ref().expect("resolved moment");
    assert_eq!(moment.id, "102");
    assert_eq!(moment.index, 1);
    assert_eq!(seek.cols, 80);
    assert_eq!(seek.rows, 24);

    // The returned grid must render identically to a local replay up to that
    // moment's anchor.
    let events = read_recording_events(&recordings_dir, &session_id);
    let oracle_grid = local_grid_up_to_snapshot(&events, 1);
    let grid = seek.grid.as_ref().expect("grid requested");
    assert_eq!(grid, &oracle_grid, "seek grid must match local replay");
    // Below the scrollback cap the grid starts at absolute line 0, so a
    // moment's `terminal_line` indexes it directly.
    assert_eq!(seek.first_line_index, 0, "grid[0] is absolute line 0");
    assert!(
        moment.terminal_line < grid.len(),
        "the moment's terminal_line {} is a grid line: {grid:?}",
        moment.terminal_line
    );

    // The grid must show the first two lines and NOT the third.
    let joined = grid.join("\n");
    assert!(joined.contains("line one"), "grid: {joined:?}");
    assert!(joined.contains("line two"), "grid: {joined:?}");
    assert!(
        !joined.contains("line three"),
        "seek at moment two must not include content after it: {joined:?}"
    );

    // The event range needed to render it must be the Resize + the first two
    // Data records (chronologically, up to and including the target snapshot).
    let events_out = seek.events.as_ref().expect("events requested");
    let data_events: Vec<&ah_rest_api_contract::RecordingHistoryEvent> =
        events_out.iter().filter(|e| e.kind == "data").collect();
    assert_eq!(data_events.len(), 2, "two data records precede after-two");
    assert_eq!(data_events[0].start_byte_off, Some(0));
    assert_eq!(data_events[1].start_byte_off, Some(10));
    assert!(
        events_out.iter().any(|e| e.kind == "resize"),
        "the opening resize must be included so the follower can size its grid"
    );

    server.stop().await;
    Ok(())
}

/// A follower must see a snapshot at its PTY anchor, even when correlation
/// appended it after a later data record and agent event. The explicit grid and
/// byte assertions are independent of the shared replay implementation.
#[tokio::test]
async fn test_recording_rpc_replays_late_snapshot_at_interior_anchor() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    let recordings_dir = temp.path().join("recordings");

    let server = create_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = client.create_task(&sample_task_request(&workspace, "M13 late anchor")).await?;
    let session_id = task.session_ids.first().expect("session id").clone();
    write_late_interior_snapshot_recording(&recordings_dir, &session_id);

    let index = client.get_recording_moments(&session_id).await?;
    assert_eq!(index.total_bytes, b"before\r\nafter\r\n".len() as u64);
    assert_eq!(index.moments.len(), 1);
    let moment = &index.moments[0];
    assert_eq!(moment.id, "901");
    assert_eq!(moment.label.as_deref(), Some("late-interior"));
    assert_eq!(moment.anchor_byte, b"before\r\n".len() as u64);
    assert_eq!(moment.terminal_line, 1);
    assert_eq!(moment.column, 0);

    let seek = client
        .seek_recording(
            &session_id,
            &RecordingSeekRequest {
                moment_id: Some(moment.id.clone()),
                include_grid: Some(true),
                include_events: Some(true),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(seek.anchor_byte, b"before\r\n".len() as u64);
    let grid = seek.grid.as_ref().expect("grid requested").join("\n");
    assert!(grid.contains("before"), "seek grid: {grid:?}");
    assert!(
        !grid.contains("after"),
        "post-anchor PTY bytes leaked into seek grid: {grid:?}"
    );

    let replay_events = seek.events.as_ref().expect("events requested");
    let data_events = replay_events.iter().filter(|event| event.kind == "data").collect::<Vec<_>>();
    assert_eq!(data_events.len(), 1);
    assert_eq!(data_events[0].start_byte_off, Some(0));
    assert_eq!(
        B64.decode(data_events[0].data_base64.as_ref().expect("data payload"))?,
        b"before\r\n"
    );

    server.stop().await;
    Ok(())
}

/// REST rendering must fail closed on malformed PTY coordinates rather than
/// returning a plausible but mispositioned terminal timeline.
#[test]
fn test_recording_renderer_propagates_replay_validation_errors() {
    let malformed_cases = [
        (
            "gap",
            vec![Record::Data(RecData::new(1, 1, b"x".to_vec()))],
            "gap",
        ),
        (
            "overlap",
            vec![
                Record::Data(RecData::new(1, 0, b"ab".to_vec())),
                Record::Data(RecData::new(2, 1, b"c".to_vec())),
            ],
            "overlap",
        ),
        (
            "beyond",
            vec![
                Record::Data(RecData::new(1, 0, b"abc".to_vec())),
                Record::Snapshot(RecSnapshot::new_without_events(
                    2,
                    1,
                    4,
                    "beyond".to_string(),
                )),
            ],
            "beyond stream length 3",
        ),
    ];

    for (case, records, expected) in malformed_cases {
        let temp = tempfile::tempdir().expect("temporary recording directory");
        let path = temp.path().join(format!("{case}.ahr"));
        let mut writer =
            AhrWriter::create(&path, WriterConfig::default()).expect("create malformed AHR");
        for record in records {
            writer.append_record(record).expect("write malformed record");
        }
        writer.finalize().expect("finalize malformed AHR");

        let error = render_moment_index_from_file(&path, "malformed-session")
            .expect_err("malformed replay must fail");
        assert!(
            error.to_string().contains(expected),
            "{case} diagnostic did not contain {expected:?}: {error}"
        );
    }
}

#[tokio::test]
async fn test_recording_history_range_returns_ahr_events() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    let recordings_dir = temp.path().join("recordings");

    let server = create_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let (session_id, chunks) =
        create_recorded_session(&client, &recordings_dir, &workspace, "M13 history").await?;

    // Bounded byte range [10, 20): exactly the second Data record.
    let history = client
        .get_recording_history(
            &session_id,
            Some(&RecordingHistoryQuery {
                from: Some(10),
                to: Some(20),
                ..Default::default()
            }),
        )
        .await?;
    assert_eq!(history.session_id, session_id);
    assert_eq!(history.from_byte, 10);
    assert_eq!(history.to_byte, 20);
    assert_eq!(history.events.len(), 1, "only the [10,20) Data record");
    let event = &history.events[0];
    assert_eq!(event.kind, "data");
    assert_eq!(event.start_byte_off, Some(10));
    let decoded = B64.decode(event.data_base64.as_ref().expect("data payload"))?;
    assert_eq!(decoded, chunks[1].1, "payload must be 'line two\\r\\n'");

    // Full unbounded range returns all three Data records plus the Resize, in
    // recording order.
    let full = client
        .get_recording_history(&session_id, Some(&RecordingHistoryQuery::default()))
        .await?;
    assert_eq!(full.from_byte, 0);
    assert_eq!(full.to_byte, 32);
    let kinds: Vec<&str> = full.events.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(
        kinds,
        vec!["resize", "data", "data", "data"],
        "events returned in chronological order"
    );
    let data_offsets: Vec<Option<u64>> = full
        .events
        .iter()
        .filter(|e| e.kind == "data")
        .map(|e| e.start_byte_off)
        .collect();
    assert_eq!(data_offsets, vec![Some(0), Some(10), Some(20)]);

    // A range that starts past the last byte returns nothing.
    let empty = client
        .get_recording_history(
            &session_id,
            Some(&RecordingHistoryQuery {
                from: Some(100),
                to: Some(200),
                ..Default::default()
            }),
        )
        .await?;
    assert!(empty.events.is_empty(), "range past EOF is empty");

    server.stop().await;
    Ok(())
}

#[tokio::test]
async fn test_recording_rpcs_404_when_recording_not_held_locally() -> anyhow::Result<()> {
    // Structuring for the M15 executor-delegation branch: a session with no
    // locally-held recording currently 404s rather than lying with an empty
    // answer. When M15 lands, this becomes the delegation path.
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;

    let server = create_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = client.create_task(&sample_task_request(&workspace, "M13 not held")).await?;
    let session_id = task.session_ids.first().expect("session id").clone();

    // No recording.ahr was written for this session. Every follower RPC must
    // return a 404 (NotHeld seam) rather than fabricating an empty answer.
    let moments_err = client
        .get_recording_moments(&session_id)
        .await
        .expect_err("moment index must not fabricate an answer for a not-held recording");
    assert_not_held_404(&moments_err, "moments");

    let seek_err = client
        .seek_recording(&session_id, &RecordingSeekRequest::default())
        .await
        .expect_err("seek must not fabricate an answer for a not-held recording");
    assert_not_held_404(&seek_err, "seek");

    let history_err = client
        .get_recording_history(&session_id, None)
        .await
        .expect_err("history must not fabricate an answer for a not-held recording");
    assert_not_held_404(&history_err, "history");

    server.stop().await;
    Ok(())
}

/// Write a `recording.ahr` whose single terminal moment is correlated with the
/// AgentHarborFS filesystem-snapshot `fs_snapshot_id` (Session-Sharing M16 — the
/// in-VM `PassthroughRecorder` encodes the AgentHarborFS snapshot id into the moment
/// label). Returns the human label the recorder attached to the moment.
fn write_fs_correlated_recording(
    recordings_dir: &Path,
    session_id: &str,
    fs_snapshot_id: &str,
) -> String {
    let dir = recordings_dir.join(session_id);
    fs::create_dir_all(&dir).expect("create session recording dir");
    let path = dir.join("recording.ahr");
    let human = "shim-file-write:/workspace/out.txt:12";
    let label = encode_fs_snapshot_moment_label(fs_snapshot_id, Some(human));

    let mut writer = AhrWriter::create(&path, WriterConfig::default()).expect("create AHR writer");
    writer
        .append_record(Record::Resize(RecResize::new(1, 80, 24)))
        .expect("write resize");
    writer
        .append_record(Record::Data(RecData::new(
            2,
            0,
            b"building project\r\n".to_vec(),
        )))
        .expect("write data");
    // One correlated terminal moment anchored after the 18 emitted PTY bytes —
    // exactly what the in-VM recorder now writes when an AgentHarborFS snapshot fires.
    writer
        .append_record(Record::Snapshot(RecSnapshot::new_without_events(
            9, 1, 18, label,
        )))
        .expect("write correlated snapshot");
    writer.finalize().expect("finalize AHR");
    human.to_string()
}

/// Session-Sharing M16: seeking a terminal moment resolves the correlated
/// AgentHarborFS filesystem snapshot, and the follower can browse the tree /
/// diff at that moment via the existing `/snapshots` + `/diff` endpoints.
///
/// Fully real: a genuine AgentHarborFS snapshot is created for the session (so it has
/// a real provider id), the recording's terminal moment is labeled with that id
/// exactly as the in-VM recorder now does, and the assertions run against the
/// real M13 moment-index / seek RPCs plus the real snapshot browse + diff
/// handlers — no id is fabricated.
#[tokio::test]
async fn test_moment_correlates_with_filesystem_snapshot() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    fs::write(workspace.join("out.txt"), "initial\n")?;
    let recordings_dir = temp.path().join("recordings");

    let server = create_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let task = client
        .create_task(&sample_task_request(&workspace, "M16 fs correlation"))
        .await?;
    let session_id = task.session_ids.first().expect("session id").clone();

    // A REAL AgentHarborFS filesystem snapshot for the session → a real provider id.
    let fs_snapshot = client
        .create_snapshot(&CreateSnapshotRequest {
            workspace_path: None,
            session_id: Some(session_id.clone()),
            branch_id: None,
            name: Some("m16-moment".to_string()),
        })
        .await?;
    assert!(!fs_snapshot.id.is_empty(), "real fs snapshot id");

    // The recording's terminal moment carries that AgentHarborFS snapshot id, exactly
    // as the in-VM recorder now writes it.
    let human = write_fs_correlated_recording(&recordings_dir, &session_id, &fs_snapshot.id);

    // (1) The M13 moment index surfaces the correlated fs_snapshot_id.
    let index = client.get_recording_moments(&session_id).await?;
    assert_eq!(index.moments.len(), 1, "one correlated moment");
    let moment = &index.moments[0];
    assert_eq!(
        moment.fs_snapshot_id.as_deref(),
        Some(fs_snapshot.id.as_str()),
        "the moment index carries the correlated AgentHarborFS snapshot id"
    );
    assert_eq!(
        moment.label.as_deref(),
        Some(human.as_str()),
        "the human-readable remainder of the label survives correlation"
    );
    assert_eq!(moment.anchor_byte, 18);

    // (2) Seeking that moment resolves the correlated AgentHarborFS snapshot — the
    //     seek response's moment carries the same fs_snapshot_id.
    let seek = client
        .seek_recording(
            &session_id,
            &RecordingSeekRequest {
                moment_id: Some(moment.id.clone()),
                include_grid: Some(true),
                ..Default::default()
            },
        )
        .await?;
    let seeked = seek.moment.expect("seek resolves the moment");
    let resolved_fs_id = seeked
        .fs_snapshot_id
        .clone()
        .expect("seeking a correlated moment resolves an AgentHarborFS snapshot");
    assert_eq!(
        resolved_fs_id, fs_snapshot.id,
        "the seek resolves the correlated AgentHarborFS snapshot"
    );

    // (3) The follower can browse the tree at that moment: the resolved id is a
    //     real, fetchable AgentHarborFS snapshot.
    let browsed = client.get_snapshot(&resolved_fs_id).await?;
    assert_eq!(
        browsed.id, resolved_fs_id,
        "browse targets the correlated snapshot"
    );

    // (4) The follower can diff at that moment: the diff call targets the
    //     resolved snapshot id (the `{id}` / `to` side of the comparison).
    let diff = client.diff_snapshots(&resolved_fs_id, &resolved_fs_id).await?;
    assert_eq!(
        diff.to.id, resolved_fs_id,
        "diff targets the correlated snapshot"
    );

    server.stop().await;
    Ok(())
}

/// Spin up the real REST server in **MultiTenant** mode (so owner vs. non-owner
/// tenant isolation is genuine, like the S1 honesty guard) with a real on-disk
/// `recordings_dir`, a JWT secret, and an owner stub grantee resolver (so the
/// owning tenant may mint a share).
async fn create_multitenant_server(
    temp: &Path,
) -> anyhow::Result<(RunningServer, Arc<dyn ah_rest_server::models::SessionStore>)> {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse()?,
        database_path: temp.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.join("recordings")),
        enable_cors: true,
        deployment_mode: DeploymentMode::MultiTenant,
        jwt_secret: Some(TEST_JWT_SECRET.to_string()),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await?;
    let (mut state, _abort) = deps.into_state_with_abort_handles();
    // The owning tenant must be able to mint an external share; the default
    // resolver is independent from the middleware's canonical org-role gate, so
    // inject the owner stub to authorize the share scope requested below.
    state.grantee_resolver = Arc::new(StubGranteeResolver::owner());
    // Hand back the session store so the test can seed a tenant-owned session
    // directly (the read-only MultiTenant deps have no task controller, so the
    // HTTP task-create path is not exercised here).
    let store = state.session_store.clone();
    let server = start_server(state).await?;
    Ok((server, store))
}

/// Write a `recording.ahr` whose PTY stream carries a secret in the rendered
/// grid (an AWS key) AND whose single terminal moment carries a secret in its
/// label (a GitHub token). This lets a test prove the grid + moment-label scrub.
fn write_secret_recording(recordings_dir: &Path, session_id: &str) {
    let dir = recordings_dir.join(session_id);
    fs::create_dir_all(&dir).expect("create session recording dir");
    let path = dir.join("recording.ahr");

    let benign: &[u8] = b"benign build finished in 3s\r\n";
    let secret_line = format!("aws {AWS_KEY} key\r\n").into_bytes();
    let anchor = (benign.len() + secret_line.len()) as u64;

    let mut writer = AhrWriter::create(&path, WriterConfig::default()).expect("create AHR writer");
    writer
        .append_record(Record::Resize(RecResize::new(1, 80, 24)))
        .expect("write resize");
    writer
        .append_record(Record::Data(RecData::new(2, 0, benign.to_vec())))
        .expect("write benign data");
    writer
        .append_record(Record::Data(RecData::new(
            3,
            benign.len() as u64,
            secret_line,
        )))
        .expect("write secret data");
    // The moment label carries a secret (a GitHub token) so the moment-label
    // scrub is exercised too.
    writer
        .append_record(Record::Snapshot(RecSnapshot::new_without_events(
            9,
            1,
            anchor,
            GITHUB_TOKEN.to_string(),
        )))
        .expect("write secret-labeled snapshot");
    writer.finalize().expect("finalize AHR");
}

fn seek_body() -> Value {
    json!({ "momentId": "1", "includeGrid": true, "includeEvents": true })
}

async fn get_text(
    client: &reqwest::Client,
    url: &str,
    bearer: Option<&str>,
) -> (reqwest::StatusCode, String) {
    let mut req = client.get(url);
    if let Some(b) = bearer {
        req = req.header("Authorization", format!("Bearer {b}"));
    }
    let resp = req.send().await.expect("GET request");
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    (status, body)
}

async fn post_text(
    client: &reqwest::Client,
    url: &str,
    bearer: Option<&str>,
    body: &Value,
) -> (reqwest::StatusCode, String) {
    let mut req = client.post(url).json(body);
    if let Some(b) = bearer {
        req = req.header("Authorization", format!("Bearer {b}"));
    }
    let resp = req.send().await.expect("POST request");
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    (status, text)
}

async fn mint_external_share(
    client: &reqwest::Client,
    base: &str,
    token_a: &str,
    session_id: &str,
) -> Value {
    let resp = client
        .post(format!("{base}/api/v1/sessions/{session_id}/shares"))
        .header("Authorization", format!("Bearer {token_a}"))
        .json(&json!({ "mode": "view", "scope": "anyone_with_link" }))
        .send()
        .await
        .expect("mint request");
    assert_eq!(
        resp.status(),
        reqwest::StatusCode::CREATED,
        "the owning tenant must be able to mint an external share"
    );
    resp.json().await.expect("mint json")
}

/// Redaction milestone **S3**: an external `view` share may seek/replay the
/// recording REDACTED, while the owner sees it raw and `recording/history`
/// stays owner-only.
///
///   - Owner (no `st`, owning-tenant JWT) → `recording/moments` + `recording/seek`
///     return the UNREDACTED grid + moment labels (owner zero-overhead, and proof
///     redaction is external-only).
///   - External (`?st=<token>`, a NON-owning tenant JWT) → the same RPCs are
///     reachable (200) but the grid, moment labels, and seek events are SCRUBBED.
///   - `recording/history` with the external `st` → REFUSED (owner-only). Raw PTY
///     bytes are never externally reachable (keeps the S1 honesty guard valid).
///   - `st`-only with no JWT → rejected by the tenant middleware (401).
#[tokio::test]
async fn test_recording_rpcs_redact_for_external_share_and_history_stays_owner_only()
-> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    fs::create_dir_all(&workspace)?;
    let recordings_dir = temp.path().join("recordings");

    let (server, session_store) = create_multitenant_server(temp.path()).await?;
    let token_a = create_jwt_token(TENANT_A);
    let token_b = create_jwt_token(TENANT_B);

    // Seed a session OWNED by tenant A directly in the store (the read-only
    // MultiTenant deps have no task controller, so this bypasses the HTTP
    // task-create path while giving `require_tenant_session` a real tenant-A row).
    let mut task_request = sample_task_request(&workspace, "S3 recording redaction");
    task_request.org_id = Some(TENANT_A.to_string());
    let session_ids = session_store.create_session(&task_request).await?;
    let session_id = session_ids.first().expect("session id").clone();

    // Plant a secret in the rendered PTY stream (grid) and one in a moment label.
    write_secret_recording(&recordings_dir, &session_id);

    // Mint an EXTERNAL (anyone_with_link) view share as the owner; the preview
    // must report forced redaction.
    let http = reqwest::Client::new();
    let minted = mint_external_share(&http, &server.base_url, &token_a, &session_id).await;
    assert_eq!(
        minted["preview"]["redactionForced"],
        json!(true),
        "an external scope must force redaction; preview={minted}"
    );
    let st = minted["token"].as_str().expect("share token").to_string();

    let moments_url = format!(
        "{}/api/v1/sessions/{}/recording/moments",
        server.base_url, session_id
    );
    let seek_url = format!(
        "{}/api/v1/sessions/{}/recording/seek",
        server.base_url, session_id
    );

    // ── (A) OWNER path: no `st`, owning-tenant JWT → UNREDACTED (zero-overhead) ──
    let (status, owner_moments) = get_text(&http, &moments_url, Some(&token_a)).await;
    assert_eq!(
        status,
        reqwest::StatusCode::OK,
        "owner moments: {owner_moments}"
    );
    assert!(
        owner_moments.contains(GITHUB_TOKEN),
        "owner moment label must be UNREDACTED (proves redaction is external-only): {owner_moments}"
    );

    let (status, owner_seek) = post_text(&http, &seek_url, Some(&token_a), &seek_body()).await;
    assert_eq!(status, reqwest::StatusCode::OK, "owner seek: {owner_seek}");
    assert!(
        owner_seek.contains(AWS_KEY),
        "owner seek grid must be UNREDACTED (owner zero-overhead): {owner_seek}"
    );
    // Owner seek honors `includeEvents: true` and returns the raw PTY byte
    // events UNREDACTED (proves the grid-only gate is external-only, and that the
    // owner path is unchanged). The secret survives verbatim once decoded.
    let owner_seek_json: Value = serde_json::from_str(&owner_seek).expect("owner seek json");
    let owner_events = owner_seek_json["events"]
        .as_array()
        .expect("owner seek must return raw-byte events");
    let owner_event_bytes = owner_events
        .iter()
        .filter_map(|ev| ev["dataBase64"].as_str())
        .flat_map(|b64| B64.decode(b64).unwrap_or_default())
        .collect::<Vec<u8>>();
    let owner_event_text = String::from_utf8_lossy(&owner_event_bytes);
    assert!(
        owner_event_text.contains(AWS_KEY),
        "owner seek events must carry the raw secret UNREDACTED: {owner_event_text}"
    );

    // ── (B) EXTERNAL path: `?st=`, a NON-owning tenant JWT → REDACTED 200 ──
    let ext_moments_url = format!("{moments_url}?st={st}");
    let (status, ext_moments) = get_text(&http, &ext_moments_url, Some(&token_b)).await;
    assert_eq!(
        status,
        reqwest::StatusCode::OK,
        "external `st` must make moments reachable: {ext_moments}"
    );
    assert!(
        !ext_moments.contains(GITHUB_TOKEN),
        "external moment labels must be SCRUBBED: {ext_moments}"
    );
    assert!(
        ext_moments.contains("REDACTED"),
        "external moment label must carry a redaction marker: {ext_moments}"
    );

    let ext_seek_url = format!("{seek_url}?st={st}");
    let (status, ext_seek) = post_text(&http, &ext_seek_url, Some(&token_b), &seek_body()).await;
    assert_eq!(
        status,
        reqwest::StatusCode::OK,
        "external `st` must make seek reachable: {ext_seek}"
    );
    let seek_json: Value = serde_json::from_str(&ext_seek).expect("external seek json");
    let grid = seek_json["grid"]
        .as_array()
        .expect("grid present")
        .iter()
        .map(|l| l.as_str().unwrap_or_default())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !grid.contains(AWS_KEY),
        "external seek grid must SCRUB the AWS key: {grid}"
    );
    assert!(
        grid.contains("benign build finished in 3s"),
        "external seek grid must preserve benign content: {grid}"
    );
    assert!(
        grid.contains("REDACTED"),
        "external seek grid must carry a redaction marker: {grid}"
    );
    // External seek is GRID-ONLY (redaction S3): raw PTY byte events
    // (`data_base64`) are the same owner-only-class data as `recording/history`
    // and base64 bytes cannot be reliably scrubbed, so an external seek must
    // return NO `events` at all — even though the request set
    // `includeEvents: true`, a redacting policy forces `events: null`.
    assert!(
        seek_json["events"].is_null(),
        "external seek must return NO raw-byte events (grid-only); got: {}",
        seek_json["events"]
    );
    assert!(
        !ext_seek.contains(AWS_KEY) && !ext_seek.contains(GITHUB_TOKEN),
        "the external seek body must not leak any secret verbatim: {ext_seek}"
    );

    // ── (C) `recording/history` stays OWNER-ONLY: external `st` is REFUSED ──
    let history_url = format!(
        "{}/api/v1/sessions/{}/recording/history?st={}",
        server.base_url, session_id, st
    );
    let (status, hist_body) = get_text(&http, &history_url, Some(&token_b)).await;
    assert!(
        matches!(status.as_u16(), 401 | 403 | 404),
        "SECURITY: recording/history must refuse an external `st` (owner-only); got {status}: {hist_body}"
    );
    assert!(
        !hist_body.contains(AWS_KEY) && !hist_body.contains(GITHUB_TOKEN),
        "SECURITY: recording/history must never leak a secret to an external caller: {hist_body}"
    );

    // ── (D) `st`-only with NO JWT → rejected by the tenant middleware (401) ──
    let (status, no_jwt_body) = get_text(&http, &ext_moments_url, None).await;
    assert_eq!(
        status,
        reqwest::StatusCode::UNAUTHORIZED,
        "SECURITY: `st`-only (no JWT) must be rejected by the middleware; got {status}: {no_jwt_body}"
    );

    server.stop().await;
    Ok(())
}

/// Assert a follower RPC error is specifically the NotHeld 404 (M15 seam) — a
/// real 404 with a body that names the not-held condition, not a generic error
/// or an empty 200.
fn assert_not_held_404(err: &ah_rest_client::RestClientError, rpc: &str) {
    match err {
        ah_rest_client::RestClientError::ServerError { status, details } => {
            assert_eq!(
                *status,
                reqwest::StatusCode::NOT_FOUND,
                "{rpc} must 404 when the recording is not held, got {status}"
            );
            assert!(
                details.detail.contains("not held"),
                "{rpc} 404 body must name the not-held condition, got: {:?}",
                details.detail
            );
        }
        other => panic!("{rpc} must return a ServerError 404, got: {other:?}"),
    }
}
