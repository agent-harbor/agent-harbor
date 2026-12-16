// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent session loop with dependency injection.
//!
//! This module is the glue between the existing session viewer (vt100 playback)
//! and the new Agent Activity mock mode introduced for ACP milestone 0.5. The
//! loop is constructed from `AgentSessionDependencies`, mirroring the DI style
//! used by the dashboard. Tests and mock-agent simulations can now drive the
//! viewer without reaching into internal constructors.

use crate::session_viewer_deps::{AgentSessionDependencies, AgentSessionUiMode};
use crate::switchable::ActiveUi;
use crate::view::Theme;
use crate::view_model::agent_session_model::{AgentSessionMsg, AgentSessionViewModel};
use crate::view_model::task_execution::{AgentActivityRow, InputType};
use crate::viewer::ViewerConfig;
use ah_core::TaskManager;
use ah_recorder::TerminalState;
use crossbeam_channel as chan;
use crossterm::event::Event;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::cell::RefCell;
use std::mem::ManuallyDrop;
use std::rc::Rc;
use std::sync::Arc;
use std::thread;
use std::time::Duration;
#[cfg(test)]
use tokio::sync::mpsc;
use tokio::time::Instant;

/// Message type for the async activity scheduler (used in tests).
#[derive(Debug)]
#[cfg(test)]
pub(crate) enum LoopMsg {
    Activity(AgentActivityRow),
}

/// Spawn an async scheduler that emits activity rows at their target timestamps (milliseconds).
/// This is used by tests. The main TUI loop uses thread-based scheduling instead.
#[cfg(test)]
pub(crate) fn spawn_activity_scheduler(
    mut activity: Vec<(u64, AgentActivityRow)>,
    tx: mpsc::UnboundedSender<LoopMsg>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let start = Instant::now();
        activity.sort_by_key(|(t, _)| *t);
        for (at_ms, row) in activity.into_iter() {
            let deadline = start + Duration::from_millis(at_ms);
            tokio::time::sleep_until(deadline).await;
            if tx.send(LoopMsg::Activity(row)).is_err() {
                break;
            }
        }
    })
}

/// Snapshot a recorded vt100 [`TerminalState`] to a byte stream that recreates
/// the same visible grid when replayed into a fresh parser. Used to seed the
/// co-owned native SessionViewer across the `spawn_blocking` boundary (the
/// `Rc<RefCell<TerminalState>>` itself is not `Send`).
fn dump_terminal_state_bytes(state: &Rc<RefCell<TerminalState>>) -> Vec<u8> {
    state.borrow().snapshot_formatted()
}

/// The view `deps.ui_mode` starts on.
fn initial_active_ui(ui_mode: AgentSessionUiMode) -> ActiveUi {
    match ui_mode {
        AgentSessionUiMode::SessionViewer => ActiveUi::Native,
        AgentSessionUiMode::AgentActivity => ActiveUi::Activity,
    }
}

/// What the co-owned native SessionViewer's grid starts from; `None` when the
/// session has no native view, which makes the loop suppress the switch
/// affordance and the toggle (the ACP suppression), so a structured-only
/// session — a joined shared view (`ah session join` S3) — can never land on a
/// permanently-empty terminal.
///
/// Having a structured event stream says nothing about this: a live follower
/// (`ah session view`) has both a terminal and the session's events.
///
/// * A live follower's grid starts **empty**: the follower's backlog replays
///   the session's terminal from its start, and a dump of the (blank)
///   placeholder state would put a screenful of empty rows above it.
/// * Otherwise the grid is seeded from the recorded terminal, so it shows real
///   content the moment the user switches to it.
fn native_terminal_seed(deps: &AgentSessionDependencies) -> Option<Vec<u8>> {
    if !deps.has_native_view {
        None
    } else if deps.live_pty_rx.is_some() {
        Some(Vec::new())
    } else {
        Some(dump_terminal_state_bytes(&deps.recording_terminal_state))
    }
}

/// The terminal modes of the two views: the Agent Activity view uses the
/// caller's `terminal_config` (the playback keeps native scrollback/selection,
/// no alternate screen), the native SessionViewer takes over the alternate
/// screen with mouse capture.
fn viewer_terminal_configs(
    terminal_config: &crate::terminal::TerminalConfig,
) -> (
    crate::terminal::TerminalConfig,
    crate::terminal::TerminalConfig,
) {
    let native_config = crate::terminal::TerminalConfig {
        alternate_screen: true,
        mouse_capture: true,
        bracketed_paste: terminal_config.bracketed_paste,
        ..crate::terminal::TerminalConfig::minimal()
    };
    (native_config, terminal_config.clone())
}

/// The parts of [`AgentSessionDependencies`] the switchable session itself is
/// built from — shared by the viewer loop and
/// [`build_session_viewer_switchable`].
struct ViewerSessionParts {
    viewer_config: ViewerConfig,
    native_terminal_seed: Option<Vec<u8>>,
    initial_active: ActiveUi,
    terminal_config: crate::terminal::TerminalConfig,
    settings: crate::settings::Settings,
    autocomplete: Option<Arc<crate::view_model::autocomplete::AutocompleteDependencies>>,
    theme: Theme,
    show_task_entry: bool,
    session_id: Option<String>,
    agent_display_name: Option<String>,
    status_row_facts: crate::session_viewer_deps::SessionStatusRowFacts,
    keystroke_tx: Option<tokio::sync::mpsc::UnboundedSender<Vec<u8>>>,
    acp_agent_name: Option<String>,
    shared_view_banner: Option<String>,
    recorded_replay: Option<crate::session_viewer_deps::RecordedReplay>,
    /// The session whose workspace tools the viewer opens, and its
    /// workspace ([`AgentSessionDependencies::workspace_tools_session_id`]
    /// with the viewer's workspace root); `None` leaves every tool
    /// unconfigured.
    workspace_tools: Option<(String, std::path::PathBuf)>,
}

/// Session-Sharing M14: over a follower, back the native viewer's
/// snapshot-moment scrubbing with the M13 moment-index RPC (reconciled with
/// any live-observed markers on the passthrough grid `live`) instead of the
/// empty local `all_snapshots()`. The leader (no moment index supplied) keeps
/// the default local moment source — an explicit leader-vs-follower decision.
fn install_rpc_moment_index(
    session: &mut crate::switchable::SwitchableSession,
    index: &ah_rest_api_contract::RecordingMomentIndexResponse,
    live: Rc<RefCell<TerminalState>>,
    earliest_buffered_byte: u64,
) {
    use crate::view_model::moment_source::RpcMomentSource;
    let source = RpcMomentSource::from_response(index).with_live(live);
    session.native_mut().set_moment_source(Box::new(source));
    session.native_mut().set_earliest_buffered_byte(earliest_buffered_byte);
    // Session-Sharing M16: carry each moment's AgentHarborFS-snapshot correlation
    // so seeking a terminal moment resolves the filesystem state to
    // browse/diff at that moment.
    session.native_mut().set_moment_fs_correlation(index);
    tracing::debug!(
        moments = index.moments.len(),
        earliest_buffered_byte,
        "session-viewer(M14): follower scrubbing backed by RPC moment index"
    );
}

/// Take every update `updates` holds now, queue its sizes in `sequencer`, and
/// size the native grid to each one due before the next output chunk. The
/// grid is the agent's: its output is drawn for the agent's width, and a grid
/// of another width wraps every line. Returns the moment indexes drained on
/// the way, for the caller to install.
fn apply_agent_grid_resizes(
    session: &mut crate::switchable::SwitchableSession,
    sequencer: &mut crate::follower_updates::ResizeSequencer,
    updates: &chan::Receiver<crate::follower_updates::FollowerUpdate>,
) -> Vec<ah_rest_api_contract::RecordingMomentIndexResponse> {
    use crate::follower_updates::FollowerUpdate;
    let mut indexes = Vec::new();
    while let Ok(update) = updates.try_recv() {
        match update {
            FollowerUpdate::AgentGridResize(resize) => sequencer.push(resize),
            FollowerUpdate::MomentIndex(index) => indexes.push(*index),
            FollowerUpdate::Intent(intent) => session.apply_viewer_intent(intent),
        }
    }
    for (cols, rows) in sequencer.due() {
        tracing::debug!(
            cols,
            rows,
            "session-viewer: sizing the native grid to the agent's"
        );
        session.resize_native_grid(cols, rows);
    }
    indexes
}

/// Build the switchable session the viewer loop drives: the native
/// SessionViewer over a fresh vt100 grid (seeded as
/// [`native_terminal_seed`] decided) and the Agent Activity model, with the
/// session's identity and follower wiring applied. Returns the native grid
/// too, for the follower's moment source.
fn build_viewer_session(
    parts: ViewerSessionParts,
) -> (
    crate::switchable::SwitchableSession,
    Rc<RefCell<TerminalState>>,
) {
    let ViewerSessionParts {
        viewer_config,
        native_terminal_seed,
        initial_active,
        terminal_config,
        settings,
        autocomplete,
        theme,
        show_task_entry,
        session_id,
        agent_display_name,
        status_row_facts,
        keystroke_tx,
        acp_agent_name,
        shared_view_banner,
        recorded_replay,
        workspace_tools,
    } = parts;
    let (native_config, activity_config) = viewer_terminal_configs(&terminal_config);
    let native_terminal_state = Rc::new(RefCell::new(TerminalState::new_with_scrollback(
        viewer_config.terminal_rows,
        viewer_config.terminal_cols,
        viewer_config.scrollback.max(1000),
    )));
    // "Has a native view" ⇔ the caller supplied a seed (see
    // `native_terminal_seed`); for those without one the switch affordance is
    // suppressed and the toggle is inert (threaded into `SwitchableSession`).
    let has_native_view = native_terminal_seed.is_some();
    if let Some(seed) = native_terminal_seed {
        native_terminal_state.borrow_mut().process_data(&seed);
    }
    let native_model = crate::viewer::build_session_viewer_view_model(
        native_terminal_state.clone(),
        &viewer_config,
        autocomplete.clone(),
        &theme,
    );
    let mut activity_model = build_agent_activity_view_model(
        &viewer_config,
        settings.clone(),
        autocomplete,
        theme.clone(),
    );
    // Configure task entry visibility based on show_task_entry flag
    activity_model.set_show_task_entry(show_task_entry);
    // Session-Sharing M12: bind the Share popup to this REST session id. Without
    // it, `open_share` no-ops (the popup needs a session id to mint/list/revoke).
    if let Some(session_id) = session_id.as_deref() {
        activity_model.set_session_id(session_id);
    }
    // Follower-pane split mode from config (Session-Viewer-UI-Extensions M3).
    let follower_split_mode = settings.default_split_mode();
    // The workspace tools port, built before `settings` moves into the
    // session: the post-record viewer opens the recorded session's tools
    // (terminal, changes viewer, editor) in its workspace, from the status
    // row's keyless chips (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ13;
    // `specs/TUI-PRD.md` § Task Window and Workspace Tools, TWT-AREQ2: the
    // workspace stays the tools' working directory after the session ended,
    // until branch cleanup removes it). The same `[workspace-tools]` port the
    // live recorder is given (`record.rs` `execute`, right after
    // `build_live_switchable_session`).
    let workspace_tools = workspace_tools.map(|(session_id, workspace)| {
        crate::workspace_tools::workspace_tools_for_this_terminal(&settings, &session_id, workspace)
    });
    let mut session = crate::switchable::SwitchableSession::new(
        initial_active,
        native_model,
        activity_model,
        native_config,
        activity_config,
        settings,
        theme,
        has_native_view,
    );
    session.set_follower_split_mode(follower_split_mode);
    if let Some(tools) = workspace_tools {
        session.set_workspace_tools(Box::new(tools));
    }
    // A contributed status row widget's plugin is told the session this
    // viewer shows (`specs/Plugin-Framework.md` § Per-viewer slot content).
    session.set_viewed_session(session_id.clone());
    // Session-Sharing M12: when attached to a live in-process follower, wire the
    // keystroke sink so keys typed on the native PTY-passthrough view are encoded
    // and forwarded to the remote agent's PTY (interactive shared session).
    if let Some(tx) = keystroke_tx {
        session.set_keystroke_tx(tx);
    }
    // Name the session's agent in the Activity view's title and its footer
    // switch affordance (e.g. " F4 Switch to Codex TUI "); falls back to
    // "Native" when unknown.
    session.set_agent_display_name(agent_display_name);
    // The status row's gutter follows the session's agent and its changes
    // segment the session's snapshot mode (`specs/Session-Viewer-Status-Bar.md`
    // SVSB-AREQ1, SVSB-AREQ5).
    session.set_status_row_agent(status_row_facts.agent_software);
    session.set_fs_snapshot_mode(status_row_facts.fs_snapshot_mode);
    // A built-in indicator the agent already shows on its own screen is
    // hidden from the native row (SVSB-AREQ16, ACM-AREQ2).
    session.set_agent_screen_facts(status_row_facts.agent_screen_facts);
    // For structured-only ACP sessions (no native view), name the bridged ACP
    // agent in the passive footer label (e.g. " Codex (ACP) "). A no-op for
    // record/replay sessions (`None`), which draw the switch affordance instead.
    session.set_acp_agent_name(acp_agent_name);
    // `ah session join` S3: a joined shared session (no native view) shows a
    // passive read-only banner in the same footer slot as the ACP label. Reusing
    // `set_acp_info_label` keeps it non-interactive (no hit zone) and mutually
    // exclusive with the switch affordance (which `has_native_view = false`
    // already suppresses). Set after `set_acp_agent_name` so it wins if both are
    // somehow present (they never are in practice).
    if let Some(banner) = shared_view_banner {
        session.activity_mut().set_acp_info_label(banner);
    }
    if let Some(replay) = recorded_replay {
        apply_recorded_replay(&mut session, replay);
    }
    (session, native_terminal_state)
}

/// Fold a replayed recording's session events into the Activity model on a
/// [`crate::clock::ManualClock`] that steps with the recording's own record
/// times, so each card's start, end and duration are the recorded ones, and
/// leave the clock at the recording's last record. With `frozen` the render
/// clock and the viewer's clock are pinned there too
/// (`specs/ah-agent-record.md` § `--viewer` with `--ui`, `--theme` and
/// `--frozen`).
pub fn apply_recorded_replay(
    session: &mut crate::switchable::SwitchableSession,
    replay: crate::session_viewer_deps::RecordedReplay,
) {
    let clock = Arc::new(crate::clock::ManualClock::new());
    session.activity_mut().set_clock(clock.clone());
    // The clock starts at the recording's first record, whose time of day
    // the cards' times count from.
    session.activity_mut().set_wall_anchor(
        crate::clock::Clock::now(clock.as_ref()),
        std::time::UNIX_EPOCH + Duration::from_nanos(replay.start_ts_ns),
    );
    let mut at = replay.start_ts_ns;
    for (ts_ns, event) in &replay.events {
        if *ts_ns > at {
            clock.advance(Duration::from_nanos(ts_ns - at));
            at = *ts_ns;
        }
        session.feed_session_event(event);
    }
    if replay.end_ts_ns > at {
        clock.advance(Duration::from_nanos(replay.end_ts_ns - at));
    }
    if replay.frozen {
        let now = crate::clock::Clock::now(clock.as_ref());
        session.activity_mut().set_render_now(Some(now));
        session.pin_instant(Some(now));
    }
}

/// The switchable session [`run_session_viewer`] drives for `deps`, built the
/// same way but without touching the terminal or consuming `deps`' channels —
/// for asserting on the launch paths' view state (the native grid, the
/// switch, the Activity title) without a real terminal. Feed it the way the
/// loop does (`feed_pty_bytes`, `feed_session_event`) and render it into a
/// `TestBackend`.
pub fn build_session_viewer_switchable(
    deps: &AgentSessionDependencies,
) -> crate::switchable::SwitchableSession {
    build_viewer_session(ViewerSessionParts {
        viewer_config: deps.viewer_config.clone(),
        native_terminal_seed: native_terminal_seed(deps),
        initial_active: initial_active_ui(deps.ui_mode),
        terminal_config: deps.terminal_config.clone(),
        settings: deps.settings.clone(),
        autocomplete: deps.autocomplete.clone(),
        theme: deps.theme.clone(),
        show_task_entry: deps.show_task_entry,
        session_id: deps.session_id.clone(),
        agent_display_name: deps.agent_display_name.clone(),
        status_row_facts: deps.status_row_facts,
        keystroke_tx: deps.keystroke_tx.clone(),
        // `run_session_viewer` never shows the passive ACP label.
        acp_agent_name: None,
        shared_view_banner: deps.shared_view_banner.clone(),
        recorded_replay: deps.recorded_replay.clone(),
        workspace_tools: deps.workspace_tools_session_id.clone().zip(deps.workspace_root.clone()),
    })
    .0
}

/// Run an agent session UI. Session-Viewer-UI-Extensions M2 de-branches this
/// dispatch: instead of choosing one of two loops for the whole session, it
/// always runs the switchable loop and uses `deps.ui_mode` only to pick the
/// *initial* active view. Both the native SessionViewer and the Agent Activity
/// UI remain reachable at runtime via the F4 toggle / footer switch.
pub async fn run_session_viewer(deps: AgentSessionDependencies) -> anyhow::Result<()> {
    let initial_active = initial_active_ui(deps.ui_mode);
    let native_seed = native_terminal_seed(&deps);
    run_agent_activity_loop(
        deps.viewer_config.clone(),
        deps.task_manager,
        deps.activity_entries,
        deps.terminal_config,
        deps.settings.clone(),
        deps.autocomplete.clone(),
        deps.theme.clone(),
        deps.live_activity_rx,
        deps.prompt_tx,
        deps.show_task_entry,
        native_seed,
        initial_active,
        deps.terminal_link_spans,
        deps.workspace_root,
        deps.workspace_tools_session_id,
        deps.session_share_api,
        deps.session_id,
        deps.agent_display_name,
        deps.status_row_facts,
        deps.live_pty_rx,
        deps.keystroke_tx,
        // The record/replay path always has a native view and draws the switch
        // affordance, so no passive ACP-agent label is shown.
        None,
        // `ah session join` S3: live shared-session event stream + read-only
        // banner. `None` for every non-share deps; `Some` only from
        // `build_shared_view_session_deps`.
        deps.live_session_event_rx,
        deps.live_mark_event_rx,
        deps.shared_view_banner,
        // Session-Sharing M14: follower moment index + seek RPC seam + live
        // backlog-floor updates.
        deps.recording_moment_index,
        deps.recording_seek_rpc,
        deps.earliest_buffered_byte,
        deps.backlog_floor_rx,
        deps.follower_updates_rx,
        deps.recorded_replay,
    )
    .await
}

/// Assemble [`AgentSessionDependencies`] for viewing a session over a **live
/// in-process follower** (Session-Sharing M12 — the `ah session view` launch
/// path). "Connecting to a shared session is the same as connecting to a local
/// session": the native PTY-passthrough SessionViewer is the primary view, its
/// vt100 grid is fed live from `live_pty_rx` (bytes decoded from the recorder's
/// `ServerToFollower::PtyData` frames), and keys typed while it is active are
/// forwarded back through `keystroke_tx` to the remote agent's PTY. The REST
/// client is still threaded in as the Share-popup seam (`session_share_api`)
/// with `session_id` set, so Ctrl+Alt+S mints / lists / revokes LIVE.
///
/// `ui_mode: SessionViewer` makes the native view the initial active UI; the
/// loop then starts the native grid empty (the follower backlog replays the
/// terminal from its start) with `has_native_view = true`, so the F4 toggle /
/// footer switch to the Agent Activity view stays reachable. The CLI adds the
/// session's agent name (`agent_display_name`) and its structured event stream
/// (`live_session_event_rx`) for the Activity view; the native view stays.
/// Because the deps are built here, the launch path's wiring is directly
/// testable without driving the terminal
/// (`build_session_viewer_switchable`).
#[allow(clippy::too_many_arguments)]
pub fn build_follower_session_view_deps(
    share_api: Arc<dyn crate::view_model::share_modal::SessionShareApi>,
    session_id: impl Into<String>,
    live_pty_rx: crossbeam_channel::Receiver<Vec<u8>>,
    keystroke_tx: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    // Session-Sharing M14: the follower's scrubbing moment index (M13
    // moment-index RPC) + the seek RPC seam + the buffered-window floor. `None`
    // moment index ⇒ the viewer keeps the local moment source (no RPC scrubbing).
    recording_moment_index: Option<ah_rest_api_contract::RecordingMomentIndexResponse>,
    recording_seek_rpc: Option<Arc<dyn crate::view_model::moment_source::RecordingRpc>>,
    // Session-Sharing M14: live updates to the follower's pre-backlog seek floor.
    // The recorder advertises the earliest replayed backlog byte's recording-byte
    // offset as a `ServerToFollower::BacklogFloor` frame; the follower forwards it
    // here and the viewer loop raises `earliest_buffered_byte` to it.
    backlog_floor_rx: crossbeam_channel::Receiver<u64>,
) -> AgentSessionDependencies {
    let viewer_config = ViewerConfig {
        terminal_cols: 120,
        terminal_rows: 40,
        scrollback: ah_recorder::LIVE_SCROLLBACK_LINES,
        // A followed session is live, not a review of a finished recording:
        // `LiveRecording` shows no task composer and keeps the newest output
        // on screen (a review starts with the composer up, which suspends
        // auto-follow and pins the viewport to the first row).
        is_replay_mode: false,
    };
    let recording_terminal_state = Rc::new(RefCell::new(TerminalState::new_with_scrollback(
        viewer_config.terminal_rows,
        viewer_config.terminal_cols,
        viewer_config.scrollback.max(1000),
    )));
    AgentSessionDependencies {
        recording_terminal_state,
        viewer_config,
        task_manager: crate::acp_client::NullTaskManager::new(),
        autocomplete: None,
        settings: crate::settings::Settings::default(),
        theme: Theme::default(),
        terminal_config: crate::terminal::TerminalConfig {
            alternate_screen: false,
            mouse_capture: false,
            bracketed_paste: true,
            ..crate::terminal::TerminalConfig::minimal()
        },
        // Native PTY-passthrough viewer is the initial active UI (live output).
        ui_mode: AgentSessionUiMode::SessionViewer,
        activity_entries: Vec::new(),
        live_activity_rx: None,
        prompt_tx: None,
        // Read-only structured composer is not used; keystrokes flow to the PTY.
        show_task_entry: false,
        terminal_link_spans: Vec::new(),
        workspace_root: None,
        workspace_tools_session_id: None,
        // The whole point of the launch path: drive the Share popup LIVE.
        session_share_api: Some(share_api),
        session_id: Some(session_id.into()),
        agent_display_name: None,
        status_row_facts: Default::default(),
        live_pty_rx: Some(live_pty_rx),
        keystroke_tx: Some(keystroke_tx),
        recording_moment_index,
        recording_seek_rpc,
        // The follower starts with everything treated as buffered (floor 0); the
        // real floor arrives over `backlog_floor_rx` as soon as the recorder
        // advertises it on attach.
        earliest_buffered_byte: 0,
        backlog_floor_rx: Some(backlog_floor_rx),
        follower_updates_rx: None,
        // The caller attaches the session's structured event stream for the
        // Agent Activity view (`ah session view` does, from its REST server).
        live_session_event_rx: None,
        live_mark_event_rx: None,
        shared_view_banner: None,
        // The follower feeds the terminal; its events feed the Activity view
        // alongside it.
        has_native_view: true,
        recorded_replay: None,
    }
}

/// Assemble [`AgentSessionDependencies`] for **viewing a joined shared session**
/// read-only (`ah session join <permalink>` — Session-Sharing "ah session join"
/// S3). Unlike the live-follower path, a shared *view* join has **no native
/// PTY-passthrough view**: the grantee sees the redaction-filtered structured
/// `SessionEvent` stream from the `/s/{id}?st=` SSE route folded into the Agent
/// Activity timeline, nothing else.
///
/// Concretely this builder:
/// * starts in `AgentActivity` and sets `native_terminal_seed = None` — so the
///   loop computes `has_native_view = false`, which suppresses the runtime
///   switch affordance and makes the toggle inert (the exact ACP suppression);
/// * feeds the joined event stream via `live_session_event_rx`; and
/// * shows a passive, non-interactive footer banner naming the share mode (and
///   noting redaction when the grantee stream is redaction-filtered).
///
/// **Read-only vs. interactive (S4).** `shared_input_tx` selects the mode:
/// * `None` (a `view` join, or `--read-only`) keeps the S3 read-only shape —
///   `prompt_tx = None`, `show_task_entry = false`, a passive "viewing …" banner;
/// * `Some(tx)` (a `suggest` / `drive` join) re-enables the composer:
///   `show_task_entry = true` and `prompt_tx = Some(tx)` so a composed submit is
///   routed onto the caller's channel (the CLI drains it and dispatches to
///   `POST /shared/{id}/drive` or `POST /sessions/{id}/suggestions`), plus an
///   interactive "driving …" / "suggesting …" banner. There is still no native
///   PTY view and no `keystroke_tx` — the structured composer is the only input.
///
/// The whole `shared_input_tx` seam is additive: passing `None` reproduces the
/// exact S3 read-only deps, so every existing caller is unaffected.
pub fn build_shared_view_session_deps(
    descriptor: &ah_rest_api_contract::sharing::SharedViewDescriptor,
    session_event_rx: crossbeam_channel::Receiver<ah_core::SessionEvent>,
    settings: crate::settings::Settings,
    theme: Theme,
    // S4: composer-submit sink for a `suggest` / `drive` join. `None` ⇒ read-only
    // (view / `--read-only`); `Some` ⇒ the composer is enabled and each submitted
    // prompt is sent here for the CLI to dispatch to the network.
    shared_input_tx: Option<tokio::sync::mpsc::UnboundedSender<String>>,
) -> AgentSessionDependencies {
    // Interactivity is decided entirely by the presence of an input sink: the CLI
    // only supplies one when the effective mode is `suggest`/`drive` and
    // `--read-only` is not forcing view.
    let interactive = shared_input_tx.is_some();
    let banner = if interactive {
        shared_input_banner_label(descriptor)
    } else {
        shared_view_banner_label(descriptor)
    };
    let viewer_config = ViewerConfig {
        terminal_cols: 120,
        terminal_rows: 40,
        scrollback: ah_recorder::LIVE_SCROLLBACK_LINES,
        is_replay_mode: true,
    };
    // A shared view never feeds the native grid, but the loop still builds a
    // (permanently empty) native model; give it a real backing terminal state.
    let recording_terminal_state = Rc::new(RefCell::new(TerminalState::new_with_scrollback(
        viewer_config.terminal_rows,
        viewer_config.terminal_cols,
        viewer_config.scrollback.max(1000),
    )));
    AgentSessionDependencies {
        recording_terminal_state,
        viewer_config,
        task_manager: crate::acp_client::NullTaskManager::new(),
        autocomplete: None,
        settings,
        theme,
        terminal_config: crate::terminal::TerminalConfig {
            alternate_screen: false,
            mouse_capture: false,
            bracketed_paste: true,
            ..crate::terminal::TerminalConfig::minimal()
        },
        // Start in (and stay on) the Agent Activity timeline: with no native
        // seed there is no other view to switch to.
        ui_mode: AgentSessionUiMode::AgentActivity,
        activity_entries: Vec::new(),
        live_activity_rx: None,
        // S4: a `suggest`/`drive` join wires the composer submit onto the CLI's
        // input channel (`prompt_tx`) and shows the task-entry composer; a `view`
        // join (or `--read-only`) stays read-only (both `None`/`false`).
        prompt_tx: shared_input_tx,
        show_task_entry: interactive,
        terminal_link_spans: Vec::new(),
        workspace_root: None,
        workspace_tools_session_id: None,
        // No live Share-popup seam / bound REST session for a joined grantee.
        session_share_api: None,
        session_id: Some(descriptor.session_id.clone()),
        agent_display_name: None,
        status_row_facts: Default::default(),
        // No native PTY passthrough and no keystroke forwarding (read-only).
        live_pty_rx: None,
        keystroke_tx: None,
        recording_moment_index: None,
        recording_seek_rpc: None,
        earliest_buffered_byte: 0,
        backlog_floor_rx: None,
        follower_updates_rx: None,
        // The joined shared-session event stream — the sole data source here.
        live_session_event_rx: Some(session_event_rx),
        live_mark_event_rx: None,
        // The footer banner: passive "viewing …" for a read-only view, or the
        // interactive "driving …" / "suggesting …" label for a composer join.
        shared_view_banner: Some(banner),
        // A joined shared view is structured-only: no terminal, no switch.
        has_native_view: false,
        recorded_replay: None,
    }
}

/// Build the passive footer banner for a joined shared-session view: names the
/// effective share mode and notes when the grantee stream is redaction-filtered.
/// Padded with one leading/trailing space to match the other footer slot labels.
pub fn shared_view_banner_label(
    descriptor: &ah_rest_api_contract::sharing::SharedViewDescriptor,
) -> String {
    let phase = if descriptor.live { "live" } else { "replay" };
    if descriptor.redacted {
        format!(
            " viewing shared session · {} · {} · redacted ",
            descriptor.mode.as_str(),
            phase
        )
    } else {
        format!(
            " viewing shared session · {} · {} ",
            descriptor.mode.as_str(),
            phase
        )
    }
}

/// Build the footer banner for an **interactive** joined shared session (S4 —
/// `suggest` / `drive`). Names the action the composer performs ("driving" /
/// "suggesting") plus the effective mode and live/replay phase, and notes
/// redaction when the grantee stream is redaction-filtered. The banner is still a
/// passive, non-interactive label (`set_acp_info_label`); the composer, not the
/// banner, is the input surface. Padded to match the other footer slot labels.
pub fn shared_input_banner_label(
    descriptor: &ah_rest_api_contract::sharing::SharedViewDescriptor,
) -> String {
    use ah_rest_api_contract::sharing::ShareMode;
    let verb = match descriptor.mode {
        ShareMode::Drive => "driving shared session",
        ShareMode::Suggest => "suggesting to shared session",
        // Not reached for an interactive join (the CLI only supplies an input
        // sink for suggest/drive), but keep the label honest if it ever is.
        ShareMode::View => "viewing shared session",
    };
    let phase = if descriptor.live { "live" } else { "replay" };
    if descriptor.redacted {
        format!(
            " {} · {} · {} · redacted ",
            verb,
            descriptor.mode.as_str(),
            phase
        )
    } else {
        format!(" {} · {} · {} ", verb, descriptor.mode.as_str(), phase)
    }
}

/// Dispatch an external-multiplexer editor launch decided by a click-to-open
/// click (Session-Viewer-UI-Extensions M5). New-window placements open a window;
/// pane/split placements split the current pane. Best-effort — failures (e.g. no
/// mux server) are logged, not fatal.
fn external_editor_command_line(command: &[String]) -> String {
    shell_words::join(command.iter().map(String::as_str))
}

fn dispatch_external_editor_open(open: &crate::switchable::ExternalOpen) {
    use ah_mux_core::{Multiplexer, SplitDirection, WindowOptions};

    if open.command.is_empty() {
        return;
    }
    // Multiplexer adapters receive a shell command line. Preserve argv
    // boundaries so repository-controlled file names cannot introduce shell
    // syntax when substituted into the editor command.
    let command_line = external_editor_command_line(&open.command);
    let cwd = open.cwd.as_deref();
    let mux = match ah_mux::multiplexer_by_name(&open.backend) {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!(backend = %open.backend, error = %e, "click-to-open: no mux backend");
            return;
        }
    };
    let result = if open.placement.is_new_window() {
        mux.open_window(&WindowOptions {
            title: Some("editor"),
            cwd,
            init_command: Some(&command_line),
            focus: true,
            ..WindowOptions::default()
        })
        .map(|_| ())
    } else {
        // The viewer's split routine under an outer multiplexer, the one a
        // workspace tool with `placement = split` goes through too
        // (`specs/Clickable-Identifiers.md` § Split routine).
        let dir = open.placement.split_direction().unwrap_or(SplitDirection::Auto);
        ah_tui_multiplexer::split_beside_viewer(&*mux, dir, cwd, &command_line).map(|_| ())
    };
    if let Err(e) = result {
        tracing::warn!(backend = %open.backend, error = %e, "click-to-open: editor launch failed");
    }
}

/// Parameters for running the Agent Activity loop on a separate thread.
/// This struct is `Send` unlike `AgentSessionDependencies` which contains `Rc`.
pub struct AgentActivityParams {
    pub viewer_config: ViewerConfig,
    pub task_manager: Arc<dyn TaskManager>,
    pub activity_entries: Vec<(u64, AgentActivityRow)>,
    pub terminal_config: crate::terminal::TerminalConfig,
    pub settings: crate::settings::Settings,
    pub autocomplete: Option<Arc<crate::view_model::autocomplete::AutocompleteDependencies>>,
    pub theme: Theme,
    /// Receiver for live activity rows. Uses crossbeam channel for direct integration
    /// with the blocking select loop - no bridge thread needed.
    pub live_activity_rx: Option<chan::Receiver<AgentActivityRow>>,
    pub prompt_tx: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    pub show_task_entry: bool,
    /// Optional sender to notify when the TUI exits.
    /// When the TUI quits (ESC pressed), it sends `()` on this channel to signal shutdown.
    pub shutdown_tx: Option<chan::Sender<()>>,
    /// Optional in-process bridge to the sudo broker's pending-request registry
    /// (M4). When the broker (armed in the same process via M3's `ArmedBroker`)
    /// escalates a privileged command it raises a `SudoApprovalRequest` and
    /// BLOCKS on `PendingRegistry::decide`; the TUI renders the approval dialog
    /// and, on a decision, calls `resolve(id, outcome)` here to unblock it.
    /// `None` when the broker is disarmed (the default) — no dialog ever shows.
    pub sudo_registry: Option<ah_sudo_broker::PendingRegistry>,
    /// Optional in-process bridge to the egress broker's pending domain-request
    /// registry (EG1). When the egress broker (armed via `--allow-dynamic-domains`)
    /// receives an `ah agent request-domain` call for a not-yet-allowlisted host,
    /// it raises a `DomainApprovalRequest` and BLOCKS on
    /// `PendingRegistry::decide`; the TUI renders the approval dialog and, on a
    /// decision, calls `resolve(id, outcome)` here to unblock it. `None` when the
    /// egress broker is disarmed (the default) — no dialog ever shows.
    pub domain_registry:
        Option<ah_egress_broker::PendingRegistry<ah_egress_broker::DomainApprovalRequest>>,
    /// Recorded terminal dump used to seed the co-owned native SessionViewer
    /// (Session-Viewer-UI-Extensions M2). `None` for structured-only sessions
    /// (e.g. the ACP interactive path) where the native view starts empty.
    pub native_terminal_seed: Option<Vec<u8>>,
    /// Which view is active when the loop starts. Both remain reachable at
    /// runtime via the F4 toggle / footer switch affordance.
    pub initial_active: ActiveUi,
    /// Terminal file-link source map (Session-Viewer-UI-Extensions M5): the
    /// `SPAN_TERMINAL` link spans (M4) consumed by the native viewer's
    /// click-to-open. Empty when no spans are available.
    pub terminal_link_spans: Vec<ah_rest_api_contract::LinkSpan>,
    /// Workspace root, used to read files opened in-viewer via click-to-open.
    pub workspace_root: Option<std::path::PathBuf>,
    /// REST-backed Share popup seam (Session-Sharing M12). `Some` for
    /// remote/REST sessions — the ShareIntent arm then drives mint / list /
    /// revoke against it live; `None` for local / mock / ACP sessions
    /// (graceful degradation, the arm just logs the intent).
    pub session_share_api: Option<Arc<dyn crate::view_model::share_modal::SessionShareApi>>,
    /// REST session id bound to this viewer (Session-Sharing M12). `Some` for
    /// remote/REST sessions — the activity model's `session_id` is populated so
    /// the Share popup mints / lists / revokes against it; `None` otherwise.
    pub session_id: Option<String>,
    /// Display name of the third-party agent this session is recording (e.g.
    /// "Codex", "Claude Code"), used to name the destination TUI in the Activity
    /// view's footer switch affordance. `None` ⇒ "Switch to Native TUI".
    pub agent_display_name: Option<String>,
    /// Live PTY-byte stream from an in-process follower (Session-Sharing M12).
    /// Each chunk is fed into the native SessionViewer's vt100 grid via
    /// `SwitchableSession::feed_pty_bytes`. `None` for pure replay / local.
    pub live_pty_rx: Option<chan::Receiver<Vec<u8>>>,
    /// Keystroke sink toward the in-process follower (Session-Sharing M12).
    /// Wired into `SwitchableSession` so keys typed on the native view reach the
    /// remote agent's PTY. `None` for read-only / local sessions.
    pub keystroke_tx: Option<tokio::sync::mpsc::UnboundedSender<Vec<u8>>>,
    /// Display name of the bridged ACP agent for structured-only sessions (no
    /// native view). When set, the Activity footer's right slot shows a passive,
    /// non-interactive ` <Agent> (ACP) ` label instead of a switch affordance.
    /// `None` for record/replay sessions (which draw the switch affordance).
    pub acp_agent_name: Option<String>,
    /// Live contract-`SessionEvent` stream from a joined **shared** session
    /// (Session-Sharing "ah session join" S3). Each event is folded into the
    /// Agent Activity model via `SwitchableSession::feed_session_event`. `None`
    /// for every non-share caller (the select arm parks on a `never()` channel
    /// and is inert). The events are already `ah_core::SessionEvent` — the CLI
    /// bridge converts the wire `ah_rest_api_contract::SessionEvent` via
    /// `ah_core::session_event_from_contract` before sending.
    pub live_session_event_rx: Option<chan::Receiver<ah_core::SessionEvent>>,
    /// Passive, non-interactive footer banner for a read-only shared-session
    /// view (`ah session join` S3), e.g. ` viewing shared session · view `. When
    /// set it is rendered in the Activity footer's right slot through the same
    /// passive-label path as [`Self::acp_agent_name`] (no hit zone, no switch
    /// affordance). `None` for every other caller.
    pub shared_view_banner: Option<String>,
}

/// Run the Agent Activity loop. This function is designed to be called from a separate thread.
/// It creates its own tokio runtime only for the activity scheduler (timed playback).
/// The main event loop uses blocking crossbeam select for best responsiveness.
pub fn run_agent_activity_on_thread(params: AgentActivityParams) -> anyhow::Result<()> {
    run_agent_activity_loop_sync(
        params.viewer_config,
        params.task_manager,
        params.activity_entries,
        params.terminal_config,
        params.settings,
        params.autocomplete,
        params.theme,
        params.live_activity_rx,
        params.prompt_tx,
        params.show_task_entry,
        params.shutdown_tx,
        params.sudo_registry,
        params.domain_registry,
        params.native_terminal_seed,
        params.initial_active,
        params.terminal_link_spans,
        params.workspace_root,
        // The Agent Activity on-thread path (ACP and mock sessions) opens no
        // workspace tools.
        None,
        params.session_share_api,
        params.session_id,
        params.agent_display_name,
        // Structured-only ACP sessions: no native view whose gutter could
        // follow an agent, and no snapshot mode known.
        Default::default(),
        params.live_pty_rx,
        params.keystroke_tx,
        params.acp_agent_name,
        params.live_session_event_rx,
        // The on-thread launcher's sources carry no wire events.
        None,
        params.shared_view_banner,
        // Session-Sharing M14: the on-thread Agent Activity params path is the
        // mock / non-follower launcher, which never sources moments from RPCs and
        // has no follower stream advertising a backlog floor.
        None,
        None,
        0,
        None,
        None,
        // Not a replayed recording.
        None,
    )
}

/// Build a fresh Agent Activity view model using the DI-provided viewer settings.
///
/// The title starts empty: it names the session's agent once one is known
/// (`SwitchableSession::set_agent_display_name`), never a placeholder.
pub fn build_agent_activity_view_model(
    viewer_config: &ViewerConfig,
    settings: crate::settings::Settings,
    autocomplete: Option<Arc<crate::view_model::autocomplete::AutocompleteDependencies>>,
    theme: Theme,
) -> AgentSessionViewModel {
    AgentSessionViewModel::new(
        "",
        Vec::new(),
        viewer_config.terminal_rows.saturating_sub(4) as usize,
        settings,
        autocomplete,
        theme,
    )
}

/// Simplified loop for the Agent Activity mock UI (synchronous version).
///
/// This function uses crossbeam channels and `chan::select_biased!` like the dashboard
/// to ensure input events are prioritized over ticks and activity updates.
/// Live activity is received directly via a crossbeam channel - no bridge thread needed.
#[allow(clippy::too_many_arguments)]
fn run_agent_activity_loop_sync(
    viewer_config: ViewerConfig,
    _task_manager: Arc<dyn TaskManager>,
    activity: Vec<(u64, crate::view_model::task_execution::AgentActivityRow)>,
    terminal_config: crate::terminal::TerminalConfig,
    settings: crate::settings::Settings,
    autocomplete: Option<Arc<crate::view_model::autocomplete::AutocompleteDependencies>>,
    theme: Theme,
    live_activity_rx: Option<chan::Receiver<crate::view_model::task_execution::AgentActivityRow>>,
    prompt_tx: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    show_task_entry: bool,
    shutdown_tx: Option<chan::Sender<()>>,
    sudo_registry: Option<ah_sudo_broker::PendingRegistry>,
    domain_registry: Option<
        ah_egress_broker::PendingRegistry<ah_egress_broker::DomainApprovalRequest>,
    >,
    // Session-Viewer-UI-Extensions M2: the co-owned native SessionViewer starts
    // from this recorded terminal dump (bytes replayed into a fresh vt100 grid)
    // and the initial active view is selected here. Both remain reachable at
    // runtime via the F4 toggle / footer switch affordance.
    native_terminal_seed: Option<Vec<u8>>,
    initial_active: crate::switchable::ActiveUi,
    terminal_link_spans: Vec<ah_rest_api_contract::LinkSpan>,
    workspace_root: Option<std::path::PathBuf>,
    // The session whose workspace tools the viewer opens, in
    // `workspace_root` (`AgentSessionDependencies::workspace_tools_session_id`).
    workspace_tools_session_id: Option<String>,
    // Session-Sharing M12: REST-backed Share popup seam. `Some` only for
    // remote/REST sessions; `None` for local / mock / ACP sessions (the
    // ShareIntent arm then degrades to logging the intent).
    session_share_api: Option<Arc<dyn crate::view_model::share_modal::SessionShareApi>>,
    // Session-Sharing M12: REST session id bound to the Share popup. When
    // `Some`, it is set on the activity view model so `open_share` mints /
    // lists / revokes against the right session; `None` for local sessions.
    session_id: Option<String>,
    agent_display_name: Option<String>,
    status_row_facts: crate::session_viewer_deps::SessionStatusRowFacts,
    // Session-Sharing M12: live in-process follower channels. `live_pty_rx`
    // streams the remote recorder's PTY bytes into the native viewer's grid;
    // `keystroke_tx` carries locally-typed keys back to the remote agent's PTY.
    // Both `None` for pure replay / local sessions.
    live_pty_rx: Option<chan::Receiver<Vec<u8>>>,
    keystroke_tx: Option<tokio::sync::mpsc::UnboundedSender<Vec<u8>>>,
    // Structured-only ACP sessions (no native view) pass the bridged ACP agent's
    // display name here; the Activity footer then shows a passive ` <Agent> (ACP) `
    // label in place of the switch affordance. `None` for record/replay sessions.
    acp_agent_name: Option<String>,
    // `ah session join` S3: live contract-`SessionEvent` stream from a joined
    // shared session. Each event is folded into the Agent Activity model via
    // `SwitchableSession::feed_session_event` (mirroring the `rx_pty_bytes` arm).
    // `None` for every non-share caller — the arm parks on a `never()` channel.
    live_session_event_rx: Option<chan::Receiver<ah_core::SessionEvent>>,
    // The wire events carrying the annotation stage's marks on event text
    // (`AgentSessionDependencies::live_mark_event_rx`). `None` parks the arm.
    live_mark_event_rx: Option<chan::Receiver<ah_rest_api_contract::SessionEvent>>,
    // `ah session join` S3: passive footer banner naming the read-only shared
    // session (` viewing shared session · <mode> `). Rendered through the same
    // passive-label slot as `acp_agent_name`. `None` for every other caller.
    shared_view_banner: Option<String>,
    // Session-Sharing M14: the follower's snapshot-moment index (M13 RPC), the
    // seek RPC seam, and the buffered-window floor. When the moment index is
    // present the native viewer's scrubbing is backed by an `RpcMomentSource`
    // (reconciled with live markers) and pre-backlog moments seek via the RPC.
    recording_moment_index: Option<ah_rest_api_contract::RecordingMomentIndexResponse>,
    recording_seek_rpc: Option<Arc<dyn crate::view_model::moment_source::RecordingRpc>>,
    earliest_buffered_byte: u64,
    // Session-Sharing M14: live pre-backlog seek-floor updates from the follower.
    // When the recorder advertises a `ServerToFollower::BacklogFloor` on attach,
    // the follower forwards its value here and the loop raises the native model's
    // `earliest_buffered_byte` so moments older than it seek instead of clamp.
    backlog_floor_rx: Option<chan::Receiver<u64>>,
    follower_updates_rx: Option<chan::Receiver<crate::follower_updates::FollowerUpdate>>,
    // `ah agent replay --viewer --ui`: the recording's session events, folded
    // into the Activity model before the loop starts (`apply_recorded_replay`).
    recorded_replay: Option<crate::session_viewer_deps::RecordedReplay>,
) -> anyhow::Result<()> {
    use crate::switchable::{
        ActiveUi, CrosstermModeSwitch, NativeKeyOutcome, SwitchKeyOutcome, SwitchMouseOutcome,
    };

    // The two UIs may want different terminal modes (`viewer_terminal_configs`).
    // Set up the terminal for whichever view starts active.
    let (native_config, activity_config) = viewer_terminal_configs(&terminal_config);
    let initial_config = match initial_active {
        ActiveUi::Native => native_config,
        ActiveUi::Activity => activity_config,
    };
    crate::terminal::setup_terminal(initial_config)
        .map_err(|e| anyhow::anyhow!("failed to setup terminal: {e}"))?;
    let backend = CrosstermBackend::new(std::io::stdout());
    // Wrap in ManuallyDrop to prevent ratatui's Terminal::drop() from panicking
    // when stdout/stderr are already closed (e.g. tmux pane killed during shutdown).
    // Terminal::drop() calls show_cursor() → eprintln!() on error → SIGABRT.
    let mut terminal = ManuallyDrop::new(Terminal::new(backend)?);
    let mut switch = CrosstermModeSwitch;

    // Snapshot the settings for the M5 click-to-open configuration below, before
    // `settings` is moved into the switchable session.
    let session_settings = settings.clone();
    // Both views over the co-owned models (M2), the native grid seeded from the
    // recorded terminal when there is one. Session-Sharing M14: keep a handle to
    // the live passthrough grid so a follower's `RpcMomentSource` can reconcile
    // live-observed markers with the RPC-sourced moment index below.
    let (mut session, native_terminal_state_for_moments) =
        build_viewer_session(ViewerSessionParts {
            viewer_config,
            native_terminal_seed,
            initial_active,
            terminal_config,
            settings,
            autocomplete,
            theme,
            show_task_entry,
            session_id: session_id.clone(),
            agent_display_name,
            status_row_facts,
            keystroke_tx,
            acp_agent_name,
            shared_view_banner,
            recorded_replay,
            workspace_tools: workspace_tools_session_id.zip(workspace_root.clone()),
        });

    // Session-Sharing M14: a follower's scrubbing is backed by the RPC moment
    // index (`install_rpc_moment_index`), installed with the seek floor in
    // force: the initial one, raised by the follower's `BacklogFloor`s, so an
    // index that arrives late (`FollowerUpdate::MomentIndex`) keeps the floor.
    // A card's header shows its event's time of day (AAT-AREQ1); a replay
    // anchored its recording's own times already.
    if !session.activity().has_wall_anchor() {
        let now = session.activity().clock_now();
        session.activity_mut().set_wall_anchor(now, std::time::SystemTime::now());
    }
    let mut current_buffered_floor = earliest_buffered_byte;
    if let Some(index) = recording_moment_index.as_ref() {
        install_rpc_moment_index(
            &mut session,
            index,
            native_terminal_state_for_moments.clone(),
            current_buffered_floor,
        );
    }
    // `ah session view`: the agent's terminal size and the late moment index
    // (`crate::follower_updates`). `never()` without a follower.
    let mut rx_follower_updates: chan::Receiver<crate::follower_updates::FollowerUpdate> =
        follower_updates_rx.unwrap_or_else(chan::never);
    let mut agent_grid_resizes = crate::follower_updates::ResizeSequencer::new();

    // Outer/new-pane multiplexer backend selection (Session-Viewer-UI-Extensions
    // M3, ah-agent-record §6.0.4): prefer an already-active external multiplexer
    // (so new top-level panes/windows are launched there), else the built-in
    // `ah`. This governs only the outer/new-pane launch path; the session
    // viewer's own internal splits/overlays always compose from `ah-mux-ah`.
    let external_mux = ah_mux::detect_active_external_multiplexer();
    let outer_backend = ah_mux::select_backend(external_mux.as_deref(), None);
    tracing::debug!(
        %outer_backend,
        external = ?external_mux,
        "session-viewer(M3): selected outer multiplexer backend for new top-level panes"
    );
    session.set_outer_backend(outer_backend);

    // Click-to-open-file configuration (Session-Viewer-UI-Extensions M5).
    // The native viewer draws the clickable file-path overlay and hit-tests
    // clicks against the M4 source map; opened files land in the editor (under
    // an external mux) or as an in-viewer view (built-in `ah`).
    {
        let settings = session_settings.clone();
        session.set_click_to_open(settings.click_to_open());
        session.set_file_open_split_mode(settings.file_open_split_mode());
        session.set_editor_placement(settings.editor_placement());
        session.set_editor_open_command(settings.editor_open_command());
        session.set_editor_program(settings.editor_program());
        if let Some(root) = workspace_root.clone() {
            session.set_workspace_root(root);
        }
        if !terminal_link_spans.is_empty() {
            session.set_terminal_link_spans(terminal_link_spans);
        }
    }

    // Use crossbeam channels for the main loop (like the dashboard).
    let (tx_input, rx_input) = chan::unbounded::<Event>();

    // For activity, we either use the provided live_activity_rx or create our own
    // channel for scenario playback.
    let (tx_activity, rx_activity) = if live_activity_rx.is_some() {
        // When we have a live receiver, create a dummy sender (won't be used for live)
        // but we still need it for scenario playback
        chan::unbounded::<AgentActivityRow>()
    } else {
        chan::unbounded::<AgentActivityRow>()
    };

    // Merge the live activity receiver with scenario playback receiver
    let rx_activity = live_activity_rx.unwrap_or(rx_activity);

    // Live-PTY follower channel (Session-Sharing M12). When attached, the
    // in-process follower (owned by the caller) sends decoded `PtyData` chunks
    // here; the select loop feeds them into the native viewer's vt100 grid, and
    // its disconnecting (the follower ended) closes the viewer. When absent, the
    // arm reads a never-firing channel.
    let rx_pty_bytes: chan::Receiver<Vec<u8>> = live_pty_rx.unwrap_or_else(chan::never);
    // Session-Sharing M14: live follower backlog-floor updates. `never()` when
    // there is no follower stream (leader / mock), so the arm never fires.
    let mut rx_backlog_floor: chan::Receiver<u64> = backlog_floor_rx.unwrap_or_else(chan::never);
    // `ah session join` S3: live shared-session `SessionEvent` stream. `never()`
    // when this is not a joined share, so the arm is inert for every existing
    // caller (mirrors the `rx_pty_bytes` / `rx_backlog_floor` never-channel
    // default above).
    let mut rx_session_event: chan::Receiver<ah_core::SessionEvent> =
        live_session_event_rx.unwrap_or_else(chan::never);
    // The wire events carrying the annotation stage's marks on event text;
    // `never()` when the source has none.
    let mut rx_mark_event: chan::Receiver<ah_rest_api_contract::SessionEvent> =
        live_mark_event_rx.unwrap_or_else(chan::never);

    // Input reader lives on a dedicated thread and sends to crossbeam channel.
    thread::spawn(move || {
        while let Ok(ev) = crossterm::event::read() {
            if tx_input.send(ev).is_err() {
                break;
            }
        }
    });

    // Scenario playback: schedule activity rows at their timestamps.
    // This runs on its own thread with its own runtime for async sleep.
    // Note: When live_activity_rx is provided, scenario playback goes to tx_activity
    // which is not connected to rx_activity, so scenario entries are effectively ignored.
    // This is intentional - live mode and scenario playback are mutually exclusive.
    if !activity.is_empty() {
        thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .expect("Failed to create scheduler runtime");
            rt.block_on(async move {
                let start = Instant::now();
                let mut activity = activity;
                activity.sort_by_key(|(t, _)| *t);
                for (at_ms, row) in activity.into_iter() {
                    let deadline = start + Duration::from_millis(at_ms);
                    tokio::time::sleep_until(deadline).await;
                    if tx_activity.send(row).is_err() {
                        break;
                    }
                }
            });
        });
    }

    let mut needs_redraw = true;

    // Sudo-broker auto-raise (M4): when a broker is armed in-process and
    // escalates a privileged command, it registers a pending
    // `SudoApprovalRequest` on `sudo_registry` and BLOCKS on
    // `PendingRegistry::decide`. The blocking `chan::select_biased!` below would
    // never notice that without a wakeup, so a lightweight ticker thread feeds a
    // periodic signal into the select; on each tick we poll `list_pending()` and
    // open the approval dialog when one is pending and none is currently shown.
    // The ticker only runs when a registry is present (broker armed), so the
    // disarmed default path adds no work and never wakes. A modest cadence keeps
    // the dialog snappy without busy-looping.
    let (tx_sudo_tick, rx_sudo_tick) = chan::unbounded::<()>();
    if sudo_registry.is_some() {
        let tx_sudo_tick = tx_sudo_tick.clone();
        thread::spawn(move || {
            while tx_sudo_tick.send(()).is_ok() {
                thread::sleep(Duration::from_millis(100));
            }
        });
    }
    // Keep the original sender alive (so the receiver never disconnects) even
    // when no ticker thread runs; dropping it here would close the channel.
    let _sudo_tick_keepalive = tx_sudo_tick;

    // Egress-broker domain-approval auto-raise (EG1): identical wakeup mechanism
    // to the sudo ticker above. Runs only when a domain registry is present
    // (egress broker armed), so the disarmed default path adds no work.
    let (tx_domain_tick, rx_domain_tick) = chan::unbounded::<()>();
    if domain_registry.is_some() {
        let tx_domain_tick = tx_domain_tick.clone();
        thread::spawn(move || {
            while tx_domain_tick.send(()).is_ok() {
                thread::sleep(Duration::from_millis(100));
            }
        });
    }
    let _domain_tick_keepalive = tx_domain_tick;

    // Live-PTY pump (Session-Viewer-UI-Extensions M5): an in-viewer click-to-open
    // opens a real `$EDITOR` process in a hosted pane's PTY. The blocking
    // `chan::select_biased!` below would never notice the editor's output without
    // a wakeup, so a lightweight ticker feeds a periodic signal into the select;
    // on each tick we non-blockingly drain the interactive hosted pane(s) and
    // close any whose child has exited. The pump is a cheap no-op when no editor
    // pane is open (the read-only follower / no-hosted-view cases are untouched,
    // preserving snapshot parity), so it is safe to run unconditionally.
    // One pending wakeup is sufficient: PTY reads drain until WouldBlock. A
    // bounded channel prevents an unresponsive UI loop accumulating ticks.
    let (tx_pty_tick, rx_pty_tick) = chan::bounded::<()>(1);
    {
        let tx_pty_tick = tx_pty_tick.clone();
        thread::spawn(move || {
            loop {
                thread::sleep(Duration::from_millis(16));
                if matches!(
                    tx_pty_tick.try_send(()),
                    Err(chan::TrySendError::Disconnected(_))
                ) {
                    break;
                }
            }
        });
    }
    let _pty_tick_keepalive = tx_pty_tick;

    // Share popup live wiring (Session-Sharing M12). When a REST-backed
    // `SessionShareApi` was threaded in (remote/REST session), the ShareIntent
    // arm drives the popup's mint / list / revoke against it on a dedicated
    // current-thread runtime (block_on from this sync loop, mirroring the
    // scheduler runtime the loop already builds) and yanks minted permalinks to
    // the system clipboard via the existing shell-out copy path (the same
    // mechanism the card Copy op uses — no new clipboard dependency). `None` for
    // local / mock / ACP sessions: the arm then just logs the intent.
    let share_api = session_share_api;
    let share_rt = if share_api.is_some() {
        Some(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| anyhow::anyhow!("failed to build share runtime: {e}"))?,
        )
    } else {
        None
    };
    let share_clipboard: Box<crate::view_model::share_modal::ClipboardWriter> =
        Box::new(|s: &str| crate::view_model::agents_selector_model::copy_to_system_clipboard(s));

    // Session-Sharing M14: pre-backlog seek runtime. When scrubbing lands on a
    // moment older than the follower's buffered passthrough window, the native
    // model raises a `pending_seek`; we perform the M13 seek RPC here on a
    // dedicated current-thread runtime (mirroring `share_rt`) and feed the
    // returned terminal grid back into the viewer. Only wired for followers (an
    // RPC seam present).
    let seek_rt = if recording_seek_rpc.is_some() {
        Some(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| anyhow::anyhow!("failed to build recording-seek runtime: {e}"))?,
        )
    } else {
        None
    };

    // Handle an Agent Activity message surfaced while the Activity UI is active.
    // Returns `true` when the loop should quit. Kept as a closure-free helper via
    // a macro-like block so the same handling runs for keyboard- and mouse-driven
    // messages without duplicating the (borrow-sensitive) logic.
    macro_rules! handle_activity_msg {
        ($msg:expr) => {{
            let mut should_quit = false;
            match $msg {
                AgentSessionMsg::QuitRequested => {
                    if let Some(ref tx) = shutdown_tx {
                        let _ = tx.send(());
                    }
                    should_quit = true;
                }
                AgentSessionMsg::RedrawRequested => needs_redraw = true,
                // The runtime UI switch is intercepted by `handle_key` /
                // `handle_mouse_click`; if it ever reaches here just redraw.
                AgentSessionMsg::ToggleAgentActivityUi => needs_redraw = true,
                AgentSessionMsg::TaskEntry(op) => {
                    tracing::info!(?op, "agent_session_loop: TaskEntry message");
                    if let Some(tx) = prompt_tx.as_ref() {
                        let vm = session.activity_mut();
                        let text = vm.task_entry().description.lines().join("\n");
                        let text = text.trim();
                        tracing::info!(?text, "agent_session_loop: sending prompt");
                        if !text.is_empty() {
                            vm.push_row(AgentActivityRow::UserInput {
                                author: "YOU".to_string(),
                                content: text.to_string(),
                                input_type: InputType::Text,
                                confirmed: false,
                                timestamp: std::time::Instant::now(),
                            });
                            vm.task_entry_mut().clear();
                            match tx.send(text.to_string()) {
                                Ok(()) => tracing::info!("agent_session_loop: prompt sent successfully to channel"),
                                Err(e) => tracing::error!(?e, "agent_session_loop: failed to send prompt to channel"),
                            }
                        }
                    } else {
                        tracing::warn!("agent_session_loop: prompt_tx is None");
                    }
                    needs_redraw = true;
                }
                AgentSessionMsg::ActivateControl { .. } => needs_redraw = true,
                AgentSessionMsg::ForkAt(_) => needs_redraw = true,
                AgentSessionMsg::AnswerQuestion { request, answer } => {
                    tracing::info!(
                        %request,
                        %answer,
                        "agent_session_loop: delivering inline question answer"
                    );
                    if let Some(tx) = prompt_tx.as_ref() {
                        if let Err(e) = tx.send(answer) {
                            tracing::error!(?e, "agent_session_loop: failed to deliver question answer");
                        }
                    } else {
                        tracing::warn!("agent_session_loop: prompt_tx is None; cannot deliver question answer");
                    }
                    needs_redraw = true;
                }
                AgentSessionMsg::SudoDecision { id, outcome } => {
                    if let Some(registry) = sudo_registry.as_ref() {
                        let resolved = registry.resolve(id, outcome);
                        tracing::info!(id, resolved, "agent_session_loop: posted sudo decision to broker");
                    } else {
                        tracing::warn!(id, "agent_session_loop: sudo decision with no broker registry");
                    }
                    needs_redraw = true;
                }
                AgentSessionMsg::DomainDecision { id, outcome } => {
                    if let Some(registry) = domain_registry.as_ref() {
                        let resolved = registry.resolve(id, outcome);
                        tracing::info!(id, resolved, "agent_session_loop: posted domain decision to egress broker");
                    } else {
                        tracing::warn!(id, "agent_session_loop: domain decision with no egress broker registry");
                    }
                    needs_redraw = true;
                }
                AgentSessionMsg::ShareIntent(intent) => {
                    // Share popup (Session-Sharing M12) intent. When a REST-backed
                    // `SessionShareApi` is present (remote/REST session) the mint /
                    // list / revoke run LIVE here through `dispatch_share_intent`,
                    // which calls the M6 endpoints via `view_model::share_copy_link`
                    // / `share_refresh_links` / `share_revoke_link`, writes the
                    // results back into the popup, and (on Copy) yanks the resolved
                    // permalink to the system clipboard. Local / mock / ACP sessions
                    // carry no REST client, so we degrade gracefully: log the intent
                    // and no-op the network (the popup interaction is still real;
                    // only the server round-trip is absent).
                    if let (Some(api), Some(rt)) = (share_api.as_ref(), share_rt.as_ref()) {
                        if dispatch_share_intent(
                            session.activity_mut(),
                            &intent,
                            api.as_ref(),
                            rt,
                            share_clipboard.as_ref(),
                        ) {
                            needs_redraw = true;
                        }
                    } else {
                        tracing::debug!(
                            ?intent,
                            "agent_session_loop: share popup intent (no REST client; local session — network no-op)"
                        );
                        needs_redraw = true;
                    }
                }
            }
            should_quit
        }};
    }

    // Main event loop using blocking crossbeam select (like the dashboard).
    loop {
        // Redraw the ACTIVE UI before waiting if needed. The hidden model keeps
        // ingesting its source (PTY bytes / SessionEvents) so it is up to date
        // whenever it becomes visible again.
        if needs_redraw {
            needs_redraw = false;
            // A switch between the alternate and the primary screen lands on a
            // screen that still shows what it showed before, while ratatui's
            // previous frame is the one drawn on the other screen; clearing makes
            // the next frame draw every cell instead of only the ones that differ
            // (otherwise shared glyphs are left out: `Switch to Na ive TUI`).
            if session.take_screen_switched() {
                terminal.clear()?;
            }
            session.render(&mut *terminal)?;
            // The cursor ratatui does not draw: a hidden one's cell and the
            // shape (`specs/ah-agent-record.md` §6.0.6 CUR-AREQ5).
            let suffix = session.cursor_frame_suffix();
            if !suffix.is_empty() {
                use std::io::Write as _;
                let backend = terminal.backend_mut();
                backend.write_all(&suffix)?;
                backend.flush()?;
            }
        }

        chan::select_biased! {
            recv(rx_input) -> msg => {
                let event = match msg {
                    Ok(e) => e,
                    Err(_) => break,
                };

                match event {
                    Event::Key(key) => {
                        // Ignore key up events - we only want to process key down events
                        // to avoid double processing (key down and key up).
                        use crossterm::event::KeyEventKind;
                        if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
                            continue;
                        }

                        match session.handle_key(key, &mut switch)? {
                            SwitchKeyOutcome::Toggled => needs_redraw = true,
                            SwitchKeyOutcome::Composited => needs_redraw = true,
                            SwitchKeyOutcome::Activity(msg) => {
                                tracing::debug!(?msg, "agent_session_loop: received message");
                                if handle_activity_msg!(msg) {
                                    crate::terminal::cleanup_terminal();
                                    return Ok(());
                                }
                            }
                            SwitchKeyOutcome::Native(outcome) => match outcome {
                                NativeKeyOutcome::Quit => {
                                    if let Some(ref tx) = shutdown_tx {
                                        let _ = tx.send(());
                                    }
                                    crate::terminal::cleanup_terminal();
                                    return Ok(());
                                }
                                NativeKeyOutcome::Redraw => needs_redraw = true,
                                NativeKeyOutcome::None => {}
                            },
                            SwitchKeyOutcome::Ignored => {}
                        }

                        // Session-Sharing M14: if the key scrubbed to a moment
                        // older than the follower's buffered passthrough window,
                        // the native model raised a pre-backlog seek. Perform the
                        // M13 seek RPC and render the returned terminal state
                        // rather than clamping to the buffer.
                        if let (Some(rpc), Some(rt)) =
                            (recording_seek_rpc.as_ref(), seek_rt.as_ref())
                        {
                            if let Some(moment) = session.native_mut().take_pending_seek() {
                                if dispatch_recording_seek(
                                    session.native_mut(),
                                    &moment,
                                    rpc.as_ref(),
                                    rt,
                                    session_id.as_deref(),
                                ) {
                                    needs_redraw = true;
                                }
                            }
                        }
                    }
                    Event::Mouse(mouse) => {
                        use crossterm::event::{MouseButton, MouseEventKind};
                        if matches!(mouse.kind, MouseEventKind::Down(MouseButton::Left)) {
                            match session.handle_mouse_click(mouse.column, mouse.row, &mut switch)? {
                                SwitchMouseOutcome::Toggled => needs_redraw = true,
                                SwitchMouseOutcome::Activity(Some(msg)) => {
                                    if handle_activity_msg!(msg) {
                                        crate::terminal::cleanup_terminal();
                                        return Ok(());
                                    }
                                }
                                SwitchMouseOutcome::Activity(None)
                                | SwitchMouseOutcome::Native
                                | SwitchMouseOutcome::Composited
                                | SwitchMouseOutcome::Ignored => needs_redraw = true,
                            }
                            // M5: dispatch any external-mux editor launch decided
                            // by the click (kept off the switchable session so it
                            // stays side-effect free / unit-testable).
                            if let Some(open) = session.take_pending_external_open() {
                                dispatch_external_editor_open(&open);
                            }
                        } else if matches!(mouse.kind, MouseEventKind::Moved) {
                            // M5: hover-underline the file-path link under the mouse.
                            if session.handle_mouse_move(mouse.column, mouse.row) {
                                needs_redraw = true;
                            }
                        }
                    }
                    Event::Resize(width, height) => {
                        // A full redraw even at an unchanged size: tmux may
                        // have changed the pane anyway (`specs/ah-agent-record.md` §6).
                        let _ = crate::terminal::redraw_in_full_after_resize(&mut *terminal);
                        // M5: keep any live editor pane's PTY in step with the new
                        // terminal geometry (SIGWINCH).
                        session.resize_interactive_panes(width, height);
                        needs_redraw = true;
                    }
                    _ => {}
                }
            }

            recv(rx_activity) -> msg => {
                match msg {
                    Ok(row) => {
                        // The Agent Activity model keeps ingesting rows whether or
                        // not it is the active view (M2 hidden-model catch-up).
                        session.activity_mut().push_row(row);
                        needs_redraw = true;
                    }
                    Err(_) => {
                        // Activity channel closed, but we can continue
                        // processing input until user quits
                    }
                }
            }

            recv(rx_pty_bytes) -> msg => {
                match msg {
                    Ok(bytes) => {
                        // Session-Sharing M12: live remote PTY output. Feed it into
                        // the native viewer's shared vt100 grid — this grows the
                        // scrollback (so history navigation works) and is rendered
                        // the moment the native view is active (M2 hidden-model
                        // catch-up keeps it current even from the Activity view).
                        // The agent's size changes that precede this chunk take
                        // effect first: the bytes were drawn for that grid.
                        let late_indexes = apply_agent_grid_resizes(
                            &mut session,
                            &mut agent_grid_resizes,
                            &rx_follower_updates,
                        );
                        for index in late_indexes {
                            install_rpc_moment_index(
                                &mut session,
                                &index,
                                native_terminal_state_for_moments.clone(),
                                current_buffered_floor,
                            );
                        }
                        session.feed_pty_bytes(&bytes);
                        agent_grid_resizes.chunk_fed();
                        needs_redraw = true;
                    }
                    Err(_) => {
                        // The follower exited: the followed session ended (its
                        // runner's exit frame, e.g. after `ah session stop`) or
                        // its stream closed. Nothing more can reach this
                        // terminal, so the viewer ends with it rather than
                        // staying open until it is killed (`specs/CLI/session.md`
                        // § "Leaving the viewer"). Only a live follower's
                        // receiver disconnects; without one this arm reads a
                        // never-firing channel.
                        tracing::info!("the followed session's stream ended; closing the viewer");
                        if let Some(ref tx) = shutdown_tx {
                            let _ = tx.send(());
                        }
                        crate::terminal::cleanup_terminal();
                        return Ok(());
                    }
                }
            }

            recv(rx_session_event) -> msg => {
                match msg {
                    Ok(ev) => {
                        // `ah session join` S3: a contract `SessionEvent` from the
                        // joined shared session's `/s/{id}?st=` SSE stream (decoded
                        // + converted to `ah_core::SessionEvent` by the CLI bridge).
                        // Fold it into the Agent Activity model — the canonical
                        // `SessionEvent`→row translator — exactly as the ACP path
                        // does, and redraw. The hidden-model catch-up contract keeps
                        // it current regardless of which UI is active (there is no
                        // native view for a shared join, so it is always Activity).
                        if session.feed_session_event(&ev) {
                            needs_redraw = true;
                        }
                    }
                    Err(_) => {
                        // The shared stream ended (session finished / replay
                        // complete / socket EOF). Park the arm on a never-firing
                        // receiver so the disconnected channel stops waking the
                        // select loop in a busy spin.
                        rx_session_event = chan::never();
                    }
                }
            }

            recv(rx_mark_event) -> msg => {
                match msg {
                    Ok(ev) => {
                        // An annotated event's text or the stage's marks on
                        // it: the Agent Activity cards draw and open them.
                        if session.feed_mark_event(&ev) {
                            needs_redraw = true;
                        }
                    }
                    // The source ended: park the arm (as `rx_session_event`).
                    Err(_) => rx_mark_event = chan::never(),
                }
            }

            recv(rx_backlog_floor) -> msg => {
                match msg {
                    Ok(floor) => {
                        // Session-Sharing M14: the recorder advertised the
                        // recording-byte offset of the earliest byte still in the
                        // replayed backlog. Raise the native model's pre-backlog
                        // seek floor so moments older than it fetch history via the
                        // seek RPC instead of clamping to the buffered window. Only
                        // effective when the moment source is the follower RPC one.
                        tracing::debug!(
                            backlog_floor = floor,
                            "session-viewer(M14): applying recorder-advertised backlog floor"
                        );
                        session.native_mut().set_earliest_buffered_byte(floor);
                        current_buffered_floor = floor;
                        needs_redraw = true;
                    }
                    Err(_) => {
                        // Follower closed the floor channel; park the arm.
                        rx_backlog_floor = chan::never();
                    }
                }
            }

            recv(rx_follower_updates) -> msg => {
                match msg {
                    Ok(crate::follower_updates::FollowerUpdate::AgentGridResize(resize)) => {
                        // Applied at its place in the output: now when no
                        // output it follows is still queued, else just before
                        // the next chunk (`apply_agent_grid_resizes`).
                        agent_grid_resizes.push(resize);
                        apply_agent_grid_resizes(
                            &mut session,
                            &mut agent_grid_resizes,
                            &chan::never(),
                        );
                        needs_redraw = true;
                    }
                    Ok(crate::follower_updates::FollowerUpdate::Intent(intent)) => {
                        session.apply_viewer_intent(intent);
                        needs_redraw = true;
                    }
                    Ok(crate::follower_updates::FollowerUpdate::MomentIndex(index)) => {
                        install_rpc_moment_index(
                            &mut session,
                            &index,
                            native_terminal_state_for_moments.clone(),
                            current_buffered_floor,
                        );
                        needs_redraw = true;
                    }
                    Err(_) => {
                        rx_follower_updates = chan::never();
                    }
                }
            }

            recv(rx_sudo_tick) -> _ => {
                // Poll the broker's pending-request registry and auto-raise the
                // approval dialog when a request is pending and none is shown.
                if let Some(registry) = sudo_registry.as_ref() {
                    if maybe_open_pending_sudo(session.activity_mut(), registry) {
                        needs_redraw = true;
                    }
                }
            }

            recv(rx_domain_tick) -> _ => {
                // Poll the egress broker's pending domain-request registry and
                // auto-raise the domain approval dialog when a request is pending
                // and NEITHER approval dialog is shown (sudo and domain requests
                // are surfaced one at a time — see `maybe_open_pending_domain`).
                if let Some(registry) = domain_registry.as_ref() {
                    if maybe_open_pending_domain(session.activity_mut(), registry) {
                        needs_redraw = true;
                    }
                }
            }

            recv(rx_pty_tick) -> _ => {
                // M5 live-PTY pump: drain any hosted click-to-open editor pane,
                // present its final terminal frame, then close it on a later tick
                // when its child exits. No-op when no editor pane is open.
                if session.pump_and_reap_editors() {
                    needs_redraw = true;
                }
                // A link confirmation left unanswered for 60 s is cancelled
                // (M9i, `specs/Intents.md` § Deciding, "Asking").
                if session.tick_link_confirmation() {
                    needs_redraw = true;
                }
            }
        }
    }

    crate::terminal::cleanup_terminal();
    Ok(())
}

/// Perform a pre-backlog seek (Session-Sharing M14). Scrubbing to a moment older
/// than the follower's buffered passthrough window raised a `pending_seek` on the
/// native model; here the loop performs the M13 seek RPC (by the moment's
/// `anchor_byte`, requesting the rendered grid) on the caller-supplied
/// current-thread runtime and feeds the returned terminal state back into the
/// viewer via [`SessionViewerViewModel::apply_seeked_state`]. Returns `true` when
/// the caller should redraw. Kept out of the select loop body so it is a small,
/// directly-testable seam (Session-Sharing M14 production-path coverage).
pub fn dispatch_recording_seek(
    native: &mut crate::view_model::session_viewer_model::SessionViewerViewModel,
    moment: &ah_recorder::Snapshot,
    rpc: &dyn crate::view_model::moment_source::RecordingRpc,
    rt: &tokio::runtime::Runtime,
    session_id: Option<&str>,
) -> bool {
    let Some(session_id) = session_id else {
        tracing::warn!("session-viewer(M14): pre-backlog seek with no session id; skipping");
        return false;
    };
    let request = ah_rest_api_contract::RecordingSeekRequest {
        anchor_byte: Some(moment.anchor_byte),
        include_grid: Some(true),
        ..Default::default()
    };
    match rt.block_on(rpc.recording_seek(session_id, &request)) {
        Ok(response) => {
            native.apply_seeked_state(&response);
            true
        }
        Err(e) => {
            tracing::warn!(error = %e, anchor_byte = moment.anchor_byte, "session-viewer(M14): pre-backlog seek RPC failed");
            false
        }
    }
}

/// Drive a Share popup [`ShareModalIntent`] against the live REST seam
/// (Session-Sharing M12). The popup's key handling produced the intent
/// synchronously (mirroring the sudo/domain request/apply split); here the loop
/// performs the async mint / list / revoke through the
/// [`SessionShareApi`](crate::view_model::share_modal::SessionShareApi) seam (a
/// real `RestClient` in production, a fake in tests) on the caller-supplied
/// current-thread runtime, writing the results back into the popup so its
/// link list / permalink / footer badge update. `CopyRequested` additionally
/// yanks the server-resolved permalink into the system clipboard via the
/// injected writer. Returns `true` when the caller should redraw.
///
/// Factored out of the loop's `ShareIntent` arm so the live dispatch is
/// unit-testable end to end with a fake API + capturing clipboard, not just at
/// the view-model layer.
pub fn dispatch_share_intent(
    view_model: &mut AgentSessionViewModel,
    intent: &crate::view_model::share_modal::ShareModalIntent,
    api: &dyn crate::view_model::share_modal::SessionShareApi,
    rt: &tokio::runtime::Runtime,
    clipboard: &crate::view_model::share_modal::ClipboardWriter,
) -> bool {
    use crate::view_model::share_modal::{
        ShareModalIntent, share_copy_link, share_refresh_links, share_revoke_link,
    };
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    // The popup may have been dismissed (e.g. a `Closed` intent removed it in the
    // view model) before we get here — nothing to update then.
    let Some(modal) = view_model.share_modal_mut() else {
        return false;
    };
    match intent {
        ShareModalIntent::CopyRequested => {
            match rt.block_on(share_copy_link(modal, api, clipboard, now_secs)) {
                Ok(link) => {
                    tracing::info!(%link, "agent_session_loop: minted + copied share link")
                }
                Err(e) => {
                    tracing::warn!(error = %e, "agent_session_loop: share mint/copy failed")
                }
            }
        }
        ShareModalIntent::RefreshRequested => {
            if let Err(e) = rt.block_on(share_refresh_links(modal, api, now_secs)) {
                tracing::warn!(error = %e, "agent_session_loop: share link refresh failed");
            }
        }
        ShareModalIntent::RevokeRequested(grant_id) => {
            if let Err(e) = rt.block_on(share_revoke_link(modal, api, grant_id)) {
                tracing::warn!(error = %e, "agent_session_loop: share revoke failed");
            }
        }
        ShareModalIntent::Closed => {}
    }
    true
}

/// Auto-raise the sudo approval dialog for the next pending broker request.
///
/// Polls `registry.list_pending()` and, when at least one request is pending
/// AND no approval dialog is currently shown, opens the dialog for the
/// lowest-id (oldest) pending request via `open_sudo_approval`. Returns `true`
/// when a dialog was opened (the caller should redraw).
///
/// This enforces the M4 contract: only one dialog is shown at a time; if
/// multiple requests are pending they are surfaced one after another (each is
/// resolved and dismissed before the next is raised, because a shown dialog
/// short-circuits this poll). Already-shown requests are not re-opened.
pub(crate) fn maybe_open_pending_sudo(
    view_model: &mut AgentSessionViewModel,
    registry: &ah_sudo_broker::PendingRegistry,
) -> bool {
    // A sudo OR domain approval dialog is already up — surface requests one at a
    // time across both brokers so neither request type is dropped or stacked.
    if view_model.sudo_approval().is_some() || view_model.domain_approval().is_some() {
        return false;
    }
    // `list_pending` is ordered by id (request order); take the oldest.
    if let Some(request) = registry.list_pending().into_iter().next() {
        view_model.open_sudo_approval(request);
        return true;
    }
    false
}

/// Auto-raise the domain approval dialog for the next pending egress-broker
/// request (EG1). The egress analog of [`maybe_open_pending_sudo`].
///
/// Polls `registry.list_pending()` and, when at least one domain request is
/// pending AND neither approval dialog (sudo or domain) is currently shown, opens
/// the dialog for the lowest-id (oldest) pending request. Returns `true` when a
/// dialog was opened (the caller should redraw).
///
/// Sudo and domain requests are surfaced one at a time: a shown dialog of either
/// kind short-circuits this poll, so if a sudo and a domain request are both
/// pending they are handled sequentially (each resolved and dismissed before the
/// next is raised) rather than either being dropped.
pub(crate) fn maybe_open_pending_domain(
    view_model: &mut AgentSessionViewModel,
    registry: &ah_egress_broker::PendingRegistry<ah_egress_broker::DomainApprovalRequest>,
) -> bool {
    if view_model.sudo_approval().is_some() || view_model.domain_approval().is_some() {
        return false;
    }
    if let Some(request) = registry.list_pending().into_iter().next() {
        view_model.open_domain_approval(request);
        return true;
    }
    false
}

/// Simplified loop for the Agent Activity mock UI (async version for AgentSessionDependencies).
///
/// This version is kept for compatibility with the existing `run_session_viewer` function
/// which uses `AgentSessionDependencies` containing tokio mpsc channels.
#[allow(clippy::too_many_arguments)]
async fn run_agent_activity_loop(
    viewer_config: ViewerConfig,
    task_manager: Arc<dyn TaskManager>,
    activity: Vec<(u64, crate::view_model::task_execution::AgentActivityRow)>,
    terminal_config: crate::terminal::TerminalConfig,
    settings: crate::settings::Settings,
    autocomplete: Option<Arc<crate::view_model::autocomplete::AutocompleteDependencies>>,
    theme: Theme,
    live_activity_rx: Option<
        tokio::sync::mpsc::UnboundedReceiver<crate::view_model::task_execution::AgentActivityRow>,
    >,
    prompt_tx: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    show_task_entry: bool,
    native_terminal_seed: Option<Vec<u8>>,
    initial_active: ActiveUi,
    terminal_link_spans: Vec<ah_rest_api_contract::LinkSpan>,
    workspace_root: Option<std::path::PathBuf>,
    workspace_tools_session_id: Option<String>,
    session_share_api: Option<Arc<dyn crate::view_model::share_modal::SessionShareApi>>,
    session_id: Option<String>,
    agent_display_name: Option<String>,
    status_row_facts: crate::session_viewer_deps::SessionStatusRowFacts,
    live_pty_rx: Option<chan::Receiver<Vec<u8>>>,
    keystroke_tx: Option<tokio::sync::mpsc::UnboundedSender<Vec<u8>>>,
    acp_agent_name: Option<String>,
    live_session_event_rx: Option<chan::Receiver<ah_core::SessionEvent>>,
    live_mark_event_rx: Option<chan::Receiver<ah_rest_api_contract::SessionEvent>>,
    shared_view_banner: Option<String>,
    recording_moment_index: Option<ah_rest_api_contract::RecordingMomentIndexResponse>,
    recording_seek_rpc: Option<Arc<dyn crate::view_model::moment_source::RecordingRpc>>,
    earliest_buffered_byte: u64,
    backlog_floor_rx: Option<chan::Receiver<u64>>,
    follower_updates_rx: Option<chan::Receiver<crate::follower_updates::FollowerUpdate>>,
    recorded_replay: Option<crate::session_viewer_deps::RecordedReplay>,
) -> anyhow::Result<()> {
    // Convert tokio mpsc to crossbeam channel via a bridge thread if needed
    let crossbeam_rx = if let Some(rx_live) = live_activity_rx {
        let (tx, rx) = chan::unbounded::<AgentActivityRow>();
        thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("Failed to create live bridge runtime");
            rt.block_on(async move {
                let mut rx = rx_live;
                while let Some(row) = rx.recv().await {
                    if tx.send(row).is_err() {
                        break;
                    }
                }
            });
        });
        Some(rx)
    } else {
        None
    };

    // Delegate to the sync version (no shutdown_tx for async version - it's not used)
    tokio::task::spawn_blocking(move || {
        run_agent_activity_loop_sync(
            viewer_config,
            task_manager,
            activity,
            terminal_config,
            settings,
            autocomplete,
            theme,
            crossbeam_rx,
            prompt_tx,
            show_task_entry,
            None, // No shutdown_tx for async version
            None, // No sudo broker bridge for the async wrapper
            None, // No egress (domain) broker bridge for the async wrapper
            native_terminal_seed,
            initial_active,
            terminal_link_spans,
            workspace_root,
            workspace_tools_session_id,
            session_share_api,
            session_id,
            agent_display_name,
            status_row_facts,
            live_pty_rx,
            keystroke_tx,
            acp_agent_name,
            live_session_event_rx,
            live_mark_event_rx,
            shared_view_banner,
            recording_moment_index,
            recording_seek_rpc,
            earliest_buffered_byte,
            backlog_floor_rx,
            follower_updates_rx,
            recorded_replay,
        )
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use ah_process_output::ReliableOutput;
    // `decide` is provided by the `ApprovalDecider` trait; bring it into scope so
    // the tests can drive the real blocking decider on `PendingRegistry`.
    use ah_sudo_broker::ApprovalDecider as _;
    use tokio::time;

    fn sudo_request(id: u64) -> ah_sudo_broker::SudoApprovalRequest {
        ah_sudo_broker::SudoApprovalRequest {
            id,
            session_id: "sess".to_string(),
            requester: ah_sudo_broker::PeerIdentity {
                uid: Some(1000),
                gid: Some(1000),
                sid: None,
            },
            command: format!("systemctl restart svc{id}"),
            reason: Some("needs a restart".to_string()),
            cwd: "/work".to_string(),
            run_as: "root".to_string(),
            armed: true,
        }
    }

    fn empty_view_model() -> AgentSessionViewModel {
        AgentSessionViewModel::new(
            "test session",
            Vec::new(),
            10,
            crate::settings::Settings::default(),
            None,
            Theme::default(),
        )
    }

    #[cfg(unix)]
    #[test]
    fn external_editor_command_line_preserves_literal_argv() {
        use std::io::Write as _;

        let log_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-tui/external-editor-command");
        std::fs::create_dir_all(&log_dir).expect("create external editor test log directory");
        let log = log_dir.join(format!("literal-argv-{}.log", uuid::Uuid::new_v4()));
        let workspace = tempfile::tempdir().expect("create external editor shell workspace");
        let malicious = "$(touch${IFS}AH-EXTERNAL-EDITOR-INJECTION)";
        let command = vec!["printf".to_owned(), "%s".to_owned(), malicious.to_owned()];
        let command_line = external_editor_command_line(&command);
        let output = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(&command_line)
            .current_dir(workspace.path())
            .reliable_output()
            .expect("execute quoted external editor command");
        let marker = workspace.path().join("AH-EXTERNAL-EDITOR-INJECTION");
        let mut log_file = std::fs::File::create(&log).expect("create external editor test log");
        writeln!(
            log_file,
            "command={command_line:?}\nstatus={}\nstdout={:?}\nstderr={:?}\nmarker_exists={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
            marker.exists(),
        )
        .expect("write external editor test log");
        let size = log_file.metadata().map(|metadata| metadata.len()).unwrap_or(0);

        assert!(
            output.status.success(),
            "quoted external editor command failed; log={} ({size} bytes)",
            log.display()
        );
        assert_eq!(
            output.stdout,
            malicious.as_bytes(),
            "external editor argv was reinterpreted; log={} ({size} bytes)",
            log.display()
        );
        assert!(
            !marker.exists(),
            "external editor argument executed as shell syntax; log={} ({size} bytes)",
            log.display()
        );
    }

    /// M4 auto-raise: a request registered on the `PendingRegistry` is detected
    /// by the loop's poll (`maybe_open_pending_sudo`) and the approval dialog is
    /// opened with the matching request. Drives the REAL blocking
    /// `PendingRegistry::decide` from a background thread (exactly what the armed
    /// broker does) so the polling path is exercised end to end, then resolves
    /// the decision through the same `resolve` seam the loop uses and asserts the
    /// blocked decider returns it.
    #[test]
    fn auto_raises_dialog_for_pending_sudo_request() {
        let registry = ah_sudo_broker::PendingRegistry::new();
        let mut view_model = empty_view_model();

        // Nothing pending yet → no dialog is raised.
        assert!(!maybe_open_pending_sudo(&mut view_model, &registry));
        assert!(view_model.sudo_approval().is_none());

        // The broker (a background thread here) escalates a command: it blocks
        // on the real decider, which registers the request as pending.
        let reg2 = registry.clone();
        let decider = thread::spawn(move || reg2.decide(&sudo_request(1)));

        // Wait until the request is registered as pending.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while registry.list_pending().is_empty() && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }

        // The poll auto-opens the dialog for the pending request.
        assert!(maybe_open_pending_sudo(&mut view_model, &registry));
        let dialog = view_model.sudo_approval().expect("dialog must be open");
        assert_eq!(dialog.request().id, 1);
        assert_eq!(dialog.request().command, "systemctl restart svc1");

        // A second poll while the dialog is shown must NOT re-open / stack it
        // (one dialog at a time).
        assert!(!maybe_open_pending_sudo(&mut view_model, &registry));

        // Resolving through the same seam the loop uses unblocks the decider.
        assert!(registry.resolve(1, ah_sudo_broker::ApprovalOutcome::allow()));
        let outcome = decider.join().unwrap().unwrap();
        assert_eq!(outcome.decision, ah_sudo_broker::Decision::Allow);
    }

    /// M4 auto-raise: multiple pending requests are surfaced one after another.
    /// While a dialog is shown the poll is a no-op; after it is dismissed the
    /// next-oldest pending request is raised.
    #[test]
    fn surfaces_multiple_pending_requests_one_at_a_time() {
        let registry = ah_sudo_broker::PendingRegistry::new();
        let mut view_model = empty_view_model();

        // Two escalations block on the decider, registering two pending requests.
        let r1 = registry.clone();
        let d1 = thread::spawn(move || r1.decide(&sudo_request(1)));
        let r2 = registry.clone();
        let d2 = thread::spawn(move || r2.decide(&sudo_request(2)));

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while registry.list_pending().len() < 2 && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(registry.list_pending().len(), 2);

        // First poll raises the oldest (id 1).
        assert!(maybe_open_pending_sudo(&mut view_model, &registry));
        assert_eq!(view_model.sudo_approval().unwrap().request().id, 1);

        // Simulate the loop posting the decision for the shown dialog: the view
        // model dismisses it, then the loop resolves it against the registry.
        let (id, outcome) = view_model
            .handle_sudo_approval_key(ratatui::crossterm::event::KeyEvent::new(
                ratatui::crossterm::event::KeyCode::Enter,
                ratatui::crossterm::event::KeyModifiers::empty(),
            ))
            .expect("approve decision");
        assert_eq!(id, 1);
        assert!(registry.resolve(id, outcome));
        d1.join().unwrap().unwrap();
        assert!(view_model.sudo_approval().is_none());

        // The next poll raises the second pending request (id 2).
        assert!(maybe_open_pending_sudo(&mut view_model, &registry));
        assert_eq!(view_model.sudo_approval().unwrap().request().id, 2);

        // Resolve it too so the second decider thread can finish.
        let (id, outcome) = view_model
            .handle_sudo_approval_key(ratatui::crossterm::event::KeyEvent::new(
                ratatui::crossterm::event::KeyCode::Enter,
                ratatui::crossterm::event::KeyModifiers::empty(),
            ))
            .expect("approve decision");
        assert_eq!(id, 2);
        assert!(registry.resolve(id, outcome));
        d2.join().unwrap().unwrap();
    }

    fn domain_request(id: u64) -> ah_egress_broker::DomainApprovalRequest {
        ah_egress_broker::DomainApprovalRequest {
            id,
            session_id: "sess".to_string(),
            requester: ah_egress_broker::PeerIdentity {
                uid: Some(1000),
                gid: Some(1000),
                sid: None,
            },
            host: format!("host{id}.example.com"),
            reason: Some("needs the api".to_string()),
            cwd: "/work".to_string(),
        }
    }

    /// EG1 auto-raise: a domain request registered on the egress broker's
    /// `PendingRegistry<DomainApprovalRequest>` is detected by the loop's poll
    /// (`maybe_open_pending_domain`) and the domain approval dialog is opened with
    /// the matching request. Drives the REAL blocking `PendingRegistry::decide`
    /// from a background thread (exactly what the armed egress broker does), then
    /// resolves the decision through the same `resolve` seam the loop uses and
    /// asserts the blocked decider returns it.
    #[test]
    fn auto_raises_dialog_for_pending_domain_request() {
        use ah_egress_broker::ApprovalDecider as _;
        let registry: ah_egress_broker::PendingRegistry<ah_egress_broker::DomainApprovalRequest> =
            ah_egress_broker::PendingRegistry::new();
        let mut view_model = empty_view_model();

        // Nothing pending yet → no dialog is raised.
        assert!(!maybe_open_pending_domain(&mut view_model, &registry));
        assert!(view_model.domain_approval().is_none());

        // The egress broker (a background thread here) blocks on the real decider.
        let reg2 = registry.clone();
        let decider = thread::spawn(move || reg2.decide(&domain_request(1)));

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while registry.list_pending().is_empty() && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }

        // The poll auto-opens the dialog for the pending domain request.
        assert!(maybe_open_pending_domain(&mut view_model, &registry));
        let dialog = view_model.domain_approval().expect("dialog must be open");
        assert_eq!(dialog.request().id, 1);
        assert_eq!(dialog.request().host, "host1.example.com");

        // A second poll while the dialog is shown must NOT re-open / stack it.
        assert!(!maybe_open_pending_domain(&mut view_model, &registry));

        // Resolving through the same seam the loop uses unblocks the decider.
        assert!(registry.resolve(1, ah_egress_broker::ApprovalOutcome::allow()));
        let outcome = decider.join().unwrap().unwrap();
        assert_eq!(outcome.decision, ah_egress_broker::Decision::Allow);
    }

    /// EG1 concurrent-pending ordering: when a sudo AND a domain request are both
    /// pending, they are surfaced one at a time — neither is dropped. While either
    /// approval dialog is shown, both polls are a no-op; after it is dismissed the
    /// other request is raised.
    #[test]
    fn sudo_and_domain_requests_surface_one_at_a_time() {
        // `ah_sudo_broker::ApprovalDecider` is already in scope module-wide (top
        // of `mod tests`); only the egress decider trait needs importing here.
        use ah_egress_broker::ApprovalDecider as _;

        let sudo_registry = ah_sudo_broker::PendingRegistry::new();
        let domain_registry: ah_egress_broker::PendingRegistry<
            ah_egress_broker::DomainApprovalRequest,
        > = ah_egress_broker::PendingRegistry::new();
        let mut view_model = empty_view_model();

        // Both brokers escalate concurrently.
        let sr = sudo_registry.clone();
        let ds = domain_registry.clone();
        let sudo_thread = thread::spawn(move || sr.decide(&sudo_request(1)));
        let domain_thread = thread::spawn(move || ds.decide(&domain_request(2)));

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while (sudo_registry.list_pending().is_empty() || domain_registry.list_pending().is_empty())
            && std::time::Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(5));
        }

        // The sudo poll raises its dialog first.
        assert!(maybe_open_pending_sudo(&mut view_model, &sudo_registry));
        assert!(view_model.sudo_approval().is_some());

        // While the sudo dialog is shown, the domain poll is a NO-OP (one at a
        // time across both brokers) — the domain request is NOT dropped.
        assert!(!maybe_open_pending_domain(
            &mut view_model,
            &domain_registry
        ));
        assert!(view_model.domain_approval().is_none());
        assert_eq!(domain_registry.list_pending().len(), 1);

        // Resolve + dismiss the sudo dialog through the model seam.
        let (id, outcome) = view_model
            .handle_sudo_approval_key(ratatui::crossterm::event::KeyEvent::new(
                ratatui::crossterm::event::KeyCode::Enter,
                ratatui::crossterm::event::KeyModifiers::empty(),
            ))
            .expect("sudo approve");
        assert!(sudo_registry.resolve(id, outcome));
        sudo_thread.join().unwrap().unwrap();
        assert!(view_model.sudo_approval().is_none());

        // Now the domain request is surfaced.
        assert!(maybe_open_pending_domain(&mut view_model, &domain_registry));
        assert_eq!(view_model.domain_approval().unwrap().request().id, 2);

        let (id, outcome) = view_model
            .handle_domain_approval_key(ratatui::crossterm::event::KeyEvent::new(
                ratatui::crossterm::event::KeyCode::Enter,
                ratatui::crossterm::event::KeyModifiers::empty(),
            ))
            .expect("domain approve");
        assert!(domain_registry.resolve(id, outcome));
        domain_thread.join().unwrap().unwrap();
    }

    /// Verifies activity scheduler delivers events at correct times in order.
    #[tokio::test(start_paused = true)]
    async fn activity_scheduler_respects_timestamps_and_order() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let _handle = spawn_activity_scheduler(
            vec![
                (
                    30,
                    AgentActivityRow::AgentThought {
                        thought: "late".into(),
                    },
                ),
                (
                    10,
                    AgentActivityRow::AgentThought {
                        thought: "early".into(),
                    },
                ),
            ],
            tx,
        );

        // Before first deadline, no messages.
        time::advance(Duration::from_millis(9)).await;
        assert!(rx.try_recv().is_err(), "no activity before first deadline");

        // After 10ms we should receive the first (earliest) row.
        time::advance(Duration::from_millis(2)).await;
        let first = rx.recv().await.expect("first activity");
        match first {
            LoopMsg::Activity(AgentActivityRow::AgentThought { thought }) => {
                assert_eq!(thought, "early");
            }
            other => panic!("unexpected message: {other:?}"),
        }

        // Advance to 30ms to receive the second row.
        time::advance(Duration::from_millis(20)).await;
        let second = rx.recv().await.expect("second activity");
        match second {
            LoopMsg::Activity(AgentActivityRow::AgentThought { thought }) => {
                assert_eq!(thought, "late");
            }
            other => panic!("unexpected message: {other:?}"),
        }
    }
}
