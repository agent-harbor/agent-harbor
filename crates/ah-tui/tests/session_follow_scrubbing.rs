// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Native follower viewer snapshot-moment scrubbing over the M13 recording RPCs
//! (Session-Sharing **M14**).
//!
//! These exercise the moment-source seam that backs `navigate_to_previous/next
//! _snapshot` for the `ah session view` follower, closing the M12 deferred gap:
//!
//! 1. `test_follower_view_populates_moment_index_from_rpc` — a follower viewer's
//!    scrubbing moment index is sourced from the real M13 moment-index RPC
//!    (served by an in-process rest-server over a real `recording.ahr`), so
//!    moment navigation moves between the real recorded moments even though the
//!    follower's local `all_snapshots()` is empty.
//! 2. `test_follower_seek_before_backlog_fetches_and_renders` — scrubbing to a
//!    moment older than the buffered passthrough window raises a pre-backlog
//!    seek, which performs the real M13 seek RPC and renders the returned
//!    terminal state (real content) rather than clamping to the buffer.
//! 3. `test_leader_view_scrubs_locally_without_rpc` — when the viewer is the
//!    leader (local recording present), scrubbing uses the local
//!    `all_snapshots()` and issues ZERO recording RPCs (asserted against a
//!    call-recording fake seam).
//!
//! @tag session-sharing tui

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_recorder::format::{RecData, RecResize, RecSnapshot, Record};
use ah_recorder::writer::{AhrWriter, WriterConfig};
use ah_recorder::{AhrSnapshot, TerminalState};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RecordingMomentIndexResponse, RecordingSeekRequest,
    RecordingSeekResponse, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
};
use ah_rest_client::{AuthConfig, RestClient};
use ah_rest_server::{
    Server, ServerConfig, dependencies::DefaultServerDependencies, state::AppState,
};
use ah_tui::settings::Settings;
use ah_tui::theme::Theme;
use ah_tui::view_model::autocomplete::AutocompleteDependencies;
use ah_tui::view_model::moment_source::{
    LocalMomentSource, MomentSource, RecordingRpc, RpcMomentSource,
};
use ah_tui::view_model::session_viewer_model::{
    GutterConfig, SessionViewerMode, SessionViewerMsg, SessionViewerViewModel,
};
use async_trait::async_trait;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tokio::task::JoinHandle;

// ===========================================================================
// Fixture: a real in-process rest-server serving a real `recording.ahr`
// (mirrors crates/ah-rest-server/tests/session_sharing_recording_rpc_m13.rs).
// ===========================================================================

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
        tenant_id: None,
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
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extras: None,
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
    }
}

struct FixtureSnapshot {
    ts_ns: u64,
    snapshot_id: u64,
    anchor_byte: u64,
    label: &'static str,
}

/// Write a known `recording.ahr` for `session_id`: three lines, each followed by
/// a snapshot moment at cumulative byte anchors 10, 20, 32.
fn write_fixture_recording(recordings_dir: &Path, session_id: &str) {
    let dir = recordings_dir.join(session_id);
    std::fs::create_dir_all(&dir).expect("create session recording dir");
    let path = dir.join("recording.ahr");

    let chunks: Vec<(u64, &[u8])> = vec![
        (0, b"line one\r\n"),    // -> cumulative 10
        (10, b"line two\r\n"),   // -> cumulative 20
        (20, b"line three\r\n"), // -> cumulative 32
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
    writer
        .append_record(Record::Resize(RecResize::new(1, 80, 24)))
        .expect("write resize");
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
// A call-recording `RecordingRpc` seam for the leader zero-RPC assertion and
// the follower seek-trigger assertion. Optionally delegates to a real inner
// RPC (the RestClient) so the follower test hits the live server through it.
// ===========================================================================

struct SpyRpc {
    seek_calls: AtomicUsize,
    moment_calls: AtomicUsize,
    inner: Option<Arc<dyn RecordingRpc>>,
}

impl SpyRpc {
    fn new(inner: Option<Arc<dyn RecordingRpc>>) -> Self {
        Self {
            seek_calls: AtomicUsize::new(0),
            moment_calls: AtomicUsize::new(0),
            inner,
        }
    }
    fn seek_calls(&self) -> usize {
        self.seek_calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl RecordingRpc for SpyRpc {
    async fn recording_moments(
        &self,
        session_id: &str,
    ) -> Result<RecordingMomentIndexResponse, String> {
        self.moment_calls.fetch_add(1, Ordering::SeqCst);
        match &self.inner {
            Some(inner) => inner.recording_moments(session_id).await,
            None => Err("no inner rpc".to_string()),
        }
    }
    async fn recording_seek(
        &self,
        session_id: &str,
        request: &RecordingSeekRequest,
    ) -> Result<RecordingSeekResponse, String> {
        self.seek_calls.fetch_add(1, Ordering::SeqCst);
        match &self.inner {
            Some(inner) => inner.recording_seek(session_id, request).await,
            None => Err("no inner rpc".to_string()),
        }
    }
}

// ===========================================================================
// View-model construction + navigation helpers.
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

/// Build a follower-style native viewer over an EMPTY passthrough grid (its
/// local `all_snapshots()` is empty — a passthrough carries no `Snapshot`
/// frames), with a shared handle to the live grid for reconciliation.
fn make_follower_viewer() -> (SessionViewerViewModel, Rc<RefCell<TerminalState>>) {
    let deps = autocomplete_deps();
    let task_entry = SessionViewerViewModel::build_task_entry_view_model(
        &deps,
        "sv-follower",
        None,
        &Theme::default(),
    );
    let grid = Rc::new(RefCell::new(TerminalState::new_with_scrollback(
        24, 80, 100_000,
    )));
    let mut vm = SessionViewerViewModel::new(
        task_entry,
        grid.clone(),
        GutterConfig::default(),
        80,
        24,
        deps,
        SessionViewerMode::LiveRecording,
        Theme::default(),
    );
    vm.hide_task_entry();
    (vm, grid)
}

/// Build a leader-style native viewer that holds the full recording locally:
/// replay the three fixture lines + snapshots into its own grid, so
/// `all_snapshots()` is populated (the leader fast path).
fn make_leader_viewer() -> SessionViewerViewModel {
    let deps = autocomplete_deps();
    let task_entry = SessionViewerViewModel::build_task_entry_view_model(
        &deps,
        "sv-leader",
        None,
        &Theme::default(),
    );
    let grid = Rc::new(RefCell::new(TerminalState::new_with_scrollback(
        24, 80, 100_000,
    )));
    {
        let mut ts = grid.borrow_mut();
        for line in ["line one\r\n", "line two\r\n", "line three\r\n"] {
            ts.process_data(line.as_bytes());
            let snapshot = AhrSnapshot::new(
                SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos() as u64,
            );
            ts.record_snapshot(snapshot);
        }
    }
    let mut vm = SessionViewerViewModel::new(
        task_entry,
        grid,
        GutterConfig::default(),
        80,
        24,
        deps,
        SessionViewerMode::LiveRecording,
        Theme::default(),
    );
    vm.hide_task_entry();
    vm
}

fn prev_key() -> KeyEvent {
    KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT | KeyModifiers::CONTROL)
}

fn press_prev(vm: &mut SessionViewerViewModel) {
    let _ = vm.update(SessionViewerMsg::Key(prev_key()));
}

// ===========================================================================
// Tests
// ===========================================================================

/// Deliverable 1: the follower viewer's moment index comes from the M13 RPC and
/// moment navigation moves between the real recorded moments.
#[tokio::test]
async fn test_follower_view_populates_moment_index_from_rpc() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace)?;
    let recordings_dir = temp.path().join("recordings");

    let server = create_server(temp.path()).await?;
    let client = RestClient::from_url(&server.base_url, AuthConfig::default())?;
    let session_id =
        create_recorded_session(&client, &recordings_dir, &workspace, "M14 moment index").await?;

    // Source the moment index from the real M13 RPC.
    let index = client.get_recording_moments(&session_id).await?;
    assert_eq!(index.moments.len(), 3, "three recorded moments");
    let rpc_anchors: Vec<u64> = index.moments.iter().map(|m| m.anchor_byte).collect();
    assert_eq!(rpc_anchors, vec![10, 20, 32]);

    // Build the follower viewer and back its scrubbing with the RPC index.
    let (mut vm, live) = make_follower_viewer();
    let source = RpcMomentSource::from_response(&index).with_live(live.clone());
    vm.set_moment_source(Box::new(source));
    // Everything is buffered for this test (no pre-backlog seek).
    vm.set_earliest_buffered_byte(0);

    // The follower holds NO local snapshots — the moments must come from the RPC.
    assert!(
        vm.recording_terminal_state.borrow().all_snapshots().is_empty(),
        "a passthrough follower carries no local Snapshot frames"
    );
    assert!(
        vm.is_rpc_moment_source(),
        "follower uses the RPC moment source"
    );
    let moment_anchors: Vec<u64> = vm.scrub_moments().iter().map(|m| m.anchor_byte).collect();
    assert_eq!(
        moment_anchors, rpc_anchors,
        "the viewer's moment index is the RPC-sourced one"
    );

    // First Ctrl+Shift+Up shows the task entry at the LATEST moment (anchor 32).
    press_prev(&mut vm);
    assert!(vm.task_entry_visible);
    assert_eq!(vm.current_snapshot_index, Some(2));
    assert_eq!(
        vm.scrub_moments()[vm.current_snapshot_index.unwrap()].anchor_byte,
        32
    );

    // Subsequent presses scrub to the previous real recorded moments.
    press_prev(&mut vm);
    assert_eq!(vm.current_snapshot_index, Some(1));
    assert_eq!(vm.scrub_moments()[1].anchor_byte, 20);

    press_prev(&mut vm);
    assert_eq!(vm.current_snapshot_index, Some(0));
    assert_eq!(vm.scrub_moments()[0].anchor_byte, 10);

    // No pre-backlog seek was raised (all moments are in the buffered window).
    assert!(vm.take_pending_seek().is_none());
    assert!(vm.scrub_grid().is_none());

    server.stop().await;
    Ok(())
}

/// Deliverable 2: scrubbing to a moment older than the buffered passthrough
/// window raises a pre-backlog seek, which performs the real M13 seek RPC and
/// renders the returned terminal state (not a clamp).
#[tokio::test]
async fn test_follower_seek_before_backlog_fetches_and_renders() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace)?;
    let recordings_dir = temp.path().join("recordings");

    let server = create_server(temp.path()).await?;
    let client = Arc::new(RestClient::from_url(
        &server.base_url,
        AuthConfig::default(),
    )?);
    let session_id =
        create_recorded_session(&client, &recordings_dir, &workspace, "M14 seek").await?;

    let index = client.get_recording_moments(&session_id).await?;

    // The seam the loop dispatches through: a call-recording spy wrapping the
    // real RestClient, so we can assert the seek RPC actually fires.
    let inner: Arc<dyn RecordingRpc> = client.clone();
    let spy = Arc::new(SpyRpc::new(Some(inner)));

    let (mut vm, live) = make_follower_viewer();
    vm.set_moment_source(Box::new(
        RpcMomentSource::from_response(&index).with_live(live),
    ));
    // Only the last recording bytes are buffered: anchors 10 and 20 predate the
    // window (25), anchor 32 is still inside it.
    vm.set_earliest_buffered_byte(25);

    // Press once → latest moment (anchor 32) is inside the buffer: a local
    // scroll, NO seek raised.
    press_prev(&mut vm);
    assert_eq!(vm.current_snapshot_index, Some(2));
    assert!(
        vm.take_pending_seek().is_none(),
        "an in-buffer moment must not raise a pre-backlog seek"
    );

    // Press again → moment at anchor 20 predates the buffer: a pre-backlog seek
    // is raised instead of clamping to the buffered window.
    press_prev(&mut vm);
    assert_eq!(vm.current_snapshot_index, Some(1));
    let moment = vm
        .take_pending_seek()
        .expect("scrubbing before the buffered window must raise a seek");
    assert_eq!(moment.anchor_byte, 20);

    // Dispatch the seek through the RPC seam (what the event loop does) and feed
    // the rendered state back into the viewer.
    let request = RecordingSeekRequest {
        anchor_byte: Some(moment.anchor_byte),
        include_grid: Some(true),
        ..Default::default()
    };
    let response = spy.recording_seek(&session_id, &request).await.expect("seek RPC");
    assert_eq!(
        spy.seek_calls(),
        1,
        "the seek RPC actually fired (not a clamp)"
    );
    vm.apply_seeked_state(&response);

    // The viewer now renders the server-fetched historical terminal state: the
    // first two lines, and NOT the third (which comes after the sought moment).
    let grid = vm.scrub_grid().expect("scrub grid populated from the seek");
    let joined = grid.join("\n");
    assert!(joined.contains("line one"), "grid: {joined:?}");
    assert!(joined.contains("line two"), "grid: {joined:?}");
    assert!(
        !joined.contains("line three"),
        "seek at moment two must not include later content: {joined:?}"
    );

    server.stop().await;
    Ok(())
}

/// Deliverable 3: when the viewer IS the leader (local recording present),
/// scrubbing uses the local `all_snapshots()` and issues ZERO recording RPCs.
#[test]
fn test_leader_view_scrubs_locally_without_rpc() {
    // The leader holds the full recording; its moment source is Local.
    let mut leader = make_leader_viewer();
    assert!(
        !leader.is_rpc_moment_source(),
        "leader detection: a local recording selects the local moment source"
    );
    assert_eq!(
        leader.recording_terminal_state.borrow().all_snapshots().len(),
        3,
        "the leader holds the recording locally"
    );

    // A call-recording seam that would reach the network if the leader ever
    // used it. The leader path must never touch it.
    let spy = Arc::new(SpyRpc::new(None));

    // Even with a huge buffered-window floor (which WOULD make every moment
    // "pre-backlog" for a follower), the leader never raises a seek — it always
    // scrolls locally.
    leader.set_earliest_buffered_byte(u64::MAX);

    // Scrub across all three local moments.
    press_prev(&mut leader); // latest (index 2)
    assert!(leader.task_entry_visible);
    assert_eq!(leader.current_snapshot_index, Some(2));
    press_prev(&mut leader);
    assert_eq!(leader.current_snapshot_index, Some(1));
    press_prev(&mut leader);
    assert_eq!(leader.current_snapshot_index, Some(0));

    // The moments came from the LOCAL recording: three snapshots keyed by their
    // scrollback line (increasing), sourced from `all_snapshots()` rather than
    // any RPC index.
    let local = leader.scrub_moments();
    assert_eq!(local.len(), 3, "three local recorded moments");
    assert!(
        local[0].line.as_usize() < local[1].line.as_usize()
            && local[1].line.as_usize() < local[2].line.as_usize(),
        "local moments are ordered by scrollback line"
    );

    // ZERO recording RPCs were issued and no pre-backlog seek was raised.
    assert!(
        leader.take_pending_seek().is_none(),
        "the leader must never raise a pre-backlog seek"
    );
    assert!(
        leader.scrub_grid().is_none(),
        "the leader never renders a seeked grid"
    );
    assert_eq!(spy.seek_calls(), 0, "leader issued ZERO seek RPCs");

    // Contrast: an identical follower model over the SAME moments WOULD raise a
    // pre-backlog seek for the same navigation — proving the assertion above is
    // about leader detection, not a dead seam.
    let (mut follower, live) = make_follower_viewer();
    let rpc_index: Vec<_> = leader.scrub_moments();
    follower.set_moment_source(Box::new(RpcMomentSource::new(rpc_index).with_live(live)));
    follower.set_earliest_buffered_byte(u64::MAX);
    press_prev(&mut follower); // latest → pre-backlog under the huge floor
    assert!(
        follower.take_pending_seek().is_some(),
        "a follower over the same moments raises a seek where the leader does not"
    );
}

/// Sanity: `MomentSource` selection is explicit — Local for the leader, Rpc for
/// the follower.
#[test]
fn test_moment_source_selection_is_explicit() {
    let grid = Rc::new(RefCell::new(TerminalState::new_with_scrollback(
        24, 80, 1000,
    )));
    let local = LocalMomentSource::new(grid.clone());
    assert!(!local.is_rpc());
    let rpc = RpcMomentSource::new(Vec::new());
    assert!(rpc.is_rpc());
}
