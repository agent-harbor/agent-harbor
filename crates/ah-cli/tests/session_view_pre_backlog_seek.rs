// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Production-path proof that the follower viewer's pre-backlog seek (Session-
//! Sharing **M14** deliverable #2) actually fires end to end.
//!
//! Unlike the model-level M14 tests (which set `earliest_buffered_byte`
//! directly), this test derives the floor the way the shipping binary does:
//!
//! 1. **Real passthrough advertises a floor.** A real `ah-recorder` session hub
//!    (`serve_follower`) whose `SessionBacklog` has *evicted* its earliest frames
//!    advertises a non-zero `ServerToFollower::BacklogFloor` on attach. A REAL
//!    follower (`ah_cli::show_execution::run_follower_with_options`) attaches and
//!    forwards the advertised floor over the same `backlog_floor_tx` seam the
//!    `ah session view` launch path wires — proving the follower observes a
//!    non-zero `earliest_buffered_byte` without any hardcoding.
//!
//! 2. **The seek fires against a real server.** A real in-process rest-server
//!    serves a real `recording.ahr` (moments at byte anchors 10, 20, 32). The
//!    follower viewer model, sourcing its moments from the M13 moment-index RPC
//!    and using the floor from step 1, scrubs to a moment older than the floor —
//!    which raises a `pending_seek` — and the production composing function
//!    `ah_tui::agent_session_loop::dispatch_recording_seek` performs the real M13
//!    seek RPC and renders the returned historical grid (not a buffer clamp).
//!
//! @tag session-sharing cli

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_cli::show_execution::{
    FollowerOptions, FollowerStdio, PredictionMode, PredictionTransport, run_follower_with_options,
};
use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_passthrough_protocol::ServerToFollower;
use ah_recorder::TerminalState;
use ah_recorder::format::{RecData, RecResize, RecSnapshot, Record};
use ah_recorder::passthrough_recorder::{SessionBacklog, SessionHub, serve_follower};
use ah_recorder::writer::{AhrWriter, WriterConfig};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, state::AppState,
};
use ah_tui::settings::Settings;
use ah_tui::theme::Theme;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::moment_source::RpcMomentSource;
use ah_tui::view_model::session_viewer_model::{
    SessionViewerMode, SessionViewerMsg, SessionViewerViewModel,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tokio::io::duplex;
use tokio::sync::{broadcast, mpsc};

// ===========================================================================
// Real in-process rest-server serving a real `recording.ahr`
// (mirrors crates/ah-tui/tests/session_follow_scrubbing.rs).
// ===========================================================================

async fn start_server(state: AppState) -> anyhow::Result<(String, tokio::task::JoinHandle<()>)> {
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
    Ok((base_url, handle))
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

async fn create_server(temp: &Path) -> anyhow::Result<(String, tokio::task::JoinHandle<()>)> {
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

/// Write a `recording.ahr` with three lines, each followed by a snapshot moment
/// at cumulative byte anchors 10, 20, 32 — the same fixture the M13 moment-index
/// RPC serves. Anchors are in the recording's PTY `Data` coordinate (cumulative
/// `RecData` bytes), which is exactly the coordinate the passthrough backlog's
/// advertised floor lives in.
fn write_fixture_recording(recordings_dir: &Path, session_id: &str) {
    let dir = recordings_dir.join(session_id);
    std::fs::create_dir_all(&dir).expect("create session recording dir");
    let path = dir.join("recording.ahr");

    let chunks: Vec<(u64, &[u8])> = vec![
        (0, b"line one\r\n"),    // -> cumulative 10
        (10, b"line two\r\n"),   // -> cumulative 20
        (20, b"line three\r\n"), // -> cumulative 32
    ];
    let snapshots = [(3u64, 101u64, 10u64), (5, 102, 20), (7, 103, 32)];

    let mut writer = AhrWriter::create(&path, WriterConfig::default()).expect("create AHR writer");
    writer
        .append_record(Record::Resize(RecResize::new(1, 80, 24)))
        .expect("write resize");
    let mut ts = 2u64;
    for ((off, bytes), (snap_ts, snap_id, anchor)) in chunks.iter().zip(snapshots.iter()) {
        writer
            .append_record(Record::Data(RecData::new(ts, *off, bytes.to_vec())))
            .expect("write data");
        ts += 1;
        writer
            .append_record(Record::Snapshot(RecSnapshot::new_without_events(
                *snap_ts,
                *snap_id,
                *anchor,
                format!("moment-{anchor}"),
            )))
            .expect("write snapshot");
        ts += 1;
    }
    writer.finalize().expect("finalize AHR");
}

async fn create_recorded_session(
    client: &RestClient,
    recordings_dir: &Path,
    workspace: &Path,
    prompt: &str,
) -> anyhow::Result<String> {
    let task = client.create_task(&sample_task_request(workspace, prompt)).await?;
    let session_id = task.session_ids.first().expect("session id").clone();
    write_fixture_recording(recordings_dir, &session_id);
    Ok(session_id)
}

// ===========================================================================
// Follower viewer model construction (mirrors the follower launch path).
// ===========================================================================

fn autocomplete_deps() -> Arc<AutocompleteDependencies> {
    use ah_core::WorkspaceFilesEnumerator;
    use ah_workflows::{WorkflowConfig, WorkflowProcessor, WorkspaceWorkflowsEnumerator};

    let workspace_files: Arc<dyn WorkspaceFilesEnumerator> =
        Arc::new(ah_repo::VcsRepo::new(std::path::PathBuf::from(".")).unwrap());
    let workspace_workflows: Arc<dyn WorkspaceWorkflowsEnumerator> =
        Arc::new(WorkflowProcessor::new(WorkflowConfig::default()));
    let workspace_terms: Arc<dyn ah_core::WorkspaceTermsEnumerator> = Arc::new(
        ah_core::DefaultWorkspaceTermsEnumerator::new(Arc::clone(&workspace_files)),
    );
    Arc::new(AutocompleteDependencies {
        workspace_files,
        workspace_workflows,
        workspace_terms,
        settings: Settings::default(),
    })
}

fn press_prev(vm: &mut SessionViewerViewModel) {
    let key = KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT | KeyModifiers::CONTROL);
    let _ = vm.update(SessionViewerMsg::Key(key));
}

/// Drive a real passthrough hub whose backlog has evicted its earliest frames,
/// attach a real follower, and return the `BacklogFloor` the follower observed.
/// The two evicted `PtyData` frames carried 10 + 15 raw PTY bytes, so the
/// advertised floor is exactly 25 (the recording-byte offset of the earliest
/// surviving byte).
async fn floor_from_real_passthrough() -> u64 {
    let (btx, _seed) = broadcast::channel::<Vec<u8>>(64);
    // `max_frames = 1` forces every push to evict all older frames, so only the
    // last frame survives and the floor is the sum of the evicted raw counts.
    let backlog = Arc::new(Mutex::new(SessionBacklog::new(1, usize::MAX)));
    {
        let mut bg = backlog.lock().expect("lock backlog");
        bg.push(
            ServerToFollower::PtyData(vec![b'a'; 10]).to_length_prefixed_bytes(),
            10,
        ); // absolute [0, 10)
        bg.push(
            ServerToFollower::PtyData(vec![b'b'; 15]).to_length_prefixed_bytes(),
            15,
        ); // absolute [10, 25)
        bg.push(
            ServerToFollower::PtyData(vec![b'c'; 100]).to_length_prefixed_bytes(),
            100,
        ); // absolute [25, 125) — the only survivor
    }
    let (inject_tx, _inject_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let (resize_tx, _resize_rx) = mpsc::unbounded_channel::<(u16, u16)>();
    let hub = Arc::new(SessionHub {
        tx: btx.clone(),
        backlog,
        inject_tx,
        resize_tx,
        send_timeout_ms: 1000,
    });

    let (server_side, client_side) = duplex(64 * 1024);
    let server_task = tokio::spawn(serve_follower(server_side, hub));

    // A real follower attaches and forwards the advertised floor over the same
    // `backlog_floor_tx` seam the `ah session view` launch path wires.
    let (floor_tx, floor_rx) = crossbeam_channel::unbounded::<u64>();
    let (_test_stdin, follower_stdin) = duplex(1024);
    let (follower_stdout, _test_stdout) = duplex(64 * 1024);
    let stdio = FollowerStdio {
        stdin: follower_stdin,
        stdout: follower_stdout,
    };
    let follower_task = tokio::spawn(run_follower_with_options(
        client_side,
        stdio,
        FollowerOptions {
            prediction_mode: PredictionMode::Never,
            prediction_transport: PredictionTransport::Local,
            backlog_floor_tx: Some(floor_tx),
            ..FollowerOptions::default()
        },
    ));

    let floor = tokio::task::spawn_blocking(move || floor_rx.recv_timeout(Duration::from_secs(5)))
        .await
        .expect("join floor recv")
        .expect("follower forwarded a BacklogFloor");

    follower_task.abort();
    server_task.abort();
    floor
}

// ===========================================================================
// Test
// ===========================================================================

/// The pre-backlog seek fires in the production path: a real passthrough
/// advertises a non-zero floor which a real follower forwards, and scrubbing to
/// a moment older than that floor drives the real `dispatch_recording_seek`
/// against a real rest-server, rendering historical content.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pre_backlog_seek_fires_in_production_path() -> anyhow::Result<()> {
    // --- Step 1: a real passthrough advertises the floor, forwarded by a real
    //     follower (proving the follower's `earliest_buffered_byte` > 0). ---
    let floor = floor_from_real_passthrough().await;
    assert_eq!(
        floor, 25,
        "the follower observed the recorder-advertised non-zero backlog floor"
    );

    // --- Step 2: scrub to a moment older than the floor and let the production
    //     `dispatch_recording_seek` fire against a real rest-server. ---
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace)?;
    let recordings_dir = temp.path().join("recordings");

    let (base_url, server_handle) = create_server(temp.path()).await?;
    let client = RestClient::from_url(&base_url, AuthConfig::default())?;
    let session_id =
        create_recorded_session(&client, &recordings_dir, &workspace, "M14 prod seek").await?;

    // Source the follower's scrubbing moments from the real M13 moment-index RPC.
    let index = client.get_recording_moments(&session_id).await?;
    let rpc_anchors: Vec<u64> = index.moments.iter().map(|m| m.anchor_byte).collect();
    assert_eq!(rpc_anchors, vec![10, 20, 32], "three recorded moments");

    // The model + the pre-backlog seek dispatch are !Send and rt.block_on the
    // seek RPC, so drive them on a blocking thread exactly like the loop's
    // `spawn_blocking` body does in production.
    let rendered = tokio::task::spawn_blocking(move || -> Option<String> {
        let deps = autocomplete_deps();
        let task_entry = SessionViewerViewModel::build_task_entry_view_model(
            &deps,
            "sv-follower",
            None,
            &Theme::default(),
        );
        // A passthrough follower carries no local `Snapshot` frames — its grid is
        // empty and its moments must come from the RPC index.
        let grid = Rc::new(RefCell::new(TerminalState::new_with_scrollback(
            24, 80, 100_000,
        )));
        let mut vm = SessionViewerViewModel::new(
            task_entry,
            grid.clone(),
            80,
            24,
            deps,
            SessionViewerMode::LiveRecording,
            Theme::default(),
        );
        vm.hide_task_entry();
        vm.set_moment_source(Box::new(
            RpcMomentSource::from_response(&index).with_live(grid),
        ));
        // The floor was derived from the real passthrough, not hardcoded.
        vm.set_earliest_buffered_byte(floor);
        assert!(
            vm.is_rpc_moment_source(),
            "follower uses the RPC moment source"
        );

        // First scrub → latest moment (anchor 32) is inside the buffered window
        // (>= 25): a local scroll, NO seek.
        press_prev(&mut vm);
        assert_eq!(vm.current_snapshot_index, Some(2));
        assert!(
            vm.take_pending_seek().is_none(),
            "an in-buffer moment must not raise a pre-backlog seek"
        );

        // Second scrub → moment at anchor 20 predates the floor (25): a
        // pre-backlog seek is raised instead of clamping.
        press_prev(&mut vm);
        assert_eq!(vm.current_snapshot_index, Some(1));
        let moment = vm
            .take_pending_seek()
            .expect("scrubbing before the buffered window must raise a seek");
        assert_eq!(moment.anchor_byte, 20);

        // Drive the REAL production composing function: it performs the M13 seek
        // RPC against the live server and feeds the rendered grid back.
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("seek runtime");
        let fired = ah_tui::agent_session_loop::dispatch_recording_seek(
            &mut vm,
            &moment,
            &client,
            &rt,
            Some(session_id.as_str()),
        );
        assert!(
            fired,
            "dispatch_recording_seek performed the RPC and rendered"
        );

        vm.scrub_grid().map(|g| g.join("\n"))
    })
    .await
    .expect("join seek-driving thread");

    let joined = rendered.expect("the seek populated the scrub grid from the server");
    assert!(joined.contains("line one"), "grid: {joined:?}");
    assert!(joined.contains("line two"), "grid: {joined:?}");
    assert!(
        !joined.contains("line three"),
        "a seek at moment two must not include later content: {joined:?}"
    );

    server_handle.abort();
    let _ = server_handle.await;
    Ok(())
}
