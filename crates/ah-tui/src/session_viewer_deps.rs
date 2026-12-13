// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Dependency container for running session viewer loops.
//!
//! The live session viewer originally wired its dependencies inline inside the
//! record/replay commands. For mock-agent driven simulations and unit-style
//! harnesses we need a lightweight way to assemble the viewer with alternate
//! data sources (e.g. pre-baked terminal states or scenario transcripts).
//! `AgentSessionDependencies` mirrors the dependency-injection style used by
//! `dashboard_loop.rs`, enabling test/production parity while keeping the
//! viewer code agnostic of how the dependencies are produced.

use std::{cell::RefCell, rc::Rc, sync::Arc};

use crate::settings::Settings;
use crate::view_model::task_execution::AgentActivityRow;
use crate::{
    terminal::TerminalConfig, view_model::autocomplete::AutocompleteDependencies,
    viewer::ViewerConfig,
};
use ah_core::TaskManager;
use ah_recorder::TerminalState;

/// Which UI should be rendered for an agent session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentSessionUiMode {
    /// Existing vt100-based session viewer.
    SessionViewer,
    /// Agent Activity TUI (milestone 0.5 mock mode).
    AgentActivity,
}

/// What the status row needs to know about a session that its event streams
/// do not tell the viewer (`specs/Session-Viewer-Status-Bar.md`). Unknown
/// facts keep their defaults: the default gutter, and a session that takes
/// snapshots.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionStatusRowFacts {
    /// The session's third-party agent, whose row inset the native views'
    /// status row matches at both ends (SVSB-AREQ5).
    pub agent_software: Option<ah_domain_types::AgentSoftware>,
    /// Whether the session takes filesystem snapshots: the changes segment
    /// and the recorded-changes command follow it (SVSB-AREQ1).
    pub fs_snapshot_mode: crate::view_model::session_indicators::FsSnapshotMode,
    /// The status-row facts the session's agent shows on its own screen, at
    /// its version, from the capability model (`specs/Agent-Capability-Model.md`
    /// ACM-AREQ2): the native views hide their widgets
    /// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ16). Empty when the
    /// agent shows none or has no record
    /// ([`crate::view::status_bar::agent_screen_facts`]).
    pub agent_screen_facts: &'static [ah_scenario_format::agent_question::ScreenFact],
}

/// A recording replayed in the session viewer (`ah agent replay --viewer
/// --ui`, `specs/ah-agent-record.md` § `--viewer` with `--ui`, `--theme` and
/// `--frozen`). Its session events are folded into the Agent Activity model
/// before the loop starts, on a clock that steps with the recording's own
/// times, so a card's duration is the recorded one and the clock ends at the
/// recording's last record.
#[derive(Clone, Debug, Default)]
pub struct RecordedReplay {
    /// The session events, in recorded order, each with its record's time
    /// (Unix nanoseconds).
    pub events: Vec<(u64, ah_core::SessionEvent)>,
    /// The time of the recording's first record.
    pub start_ts_ns: u64,
    /// The time of the recording's last record.
    pub end_ts_ns: u64,
    /// `--frozen`: the clock stays at the last record while the viewer runs,
    /// and animations show their first frame.
    pub frozen: bool,
}

/// Bundles all dependencies required to run an agent session loop.
pub struct AgentSessionDependencies {
    pub recording_terminal_state: Rc<RefCell<TerminalState>>,
    pub viewer_config: ViewerConfig,
    pub task_manager: Arc<dyn TaskManager>,
    pub autocomplete: Option<Arc<AutocompleteDependencies>>,
    pub settings: Settings,
    pub theme: crate::theme::Theme,
    pub terminal_config: TerminalConfig,
    pub ui_mode: AgentSessionUiMode,
    /// Optional pre-seeded activity entries for Agent Activity UI mode (time, row).
    pub activity_entries: Vec<(u64, AgentActivityRow)>,
    /// Optional live activity stream; when provided, rows are consumed in real time.
    pub live_activity_rx: Option<tokio::sync::mpsc::UnboundedReceiver<AgentActivityRow>>,
    /// Optional channel to send prompts originating from the UI (task entry) to the runner.
    pub prompt_tx: Option<tokio::sync::mpsc::UnboundedSender<String>>,
    /// Whether to show the task entry card. When false (non-interactive mode), the task
    /// entry is hidden and only agent activity rows are displayed.
    pub show_task_entry: bool,
    /// Terminal file-link source map (Session-Viewer-UI-Extensions M5): the
    /// `SPAN_TERMINAL` link spans (M4) for the native viewer's click-to-open.
    pub terminal_link_spans: Vec<ah_rest_api_contract::LinkSpan>,
    /// Workspace root, used to read files opened in-viewer via click-to-open.
    pub workspace_root: Option<std::path::PathBuf>,
    /// The Agent Harbor session whose workspace tools (terminal, changes
    /// viewer, editor) this viewer opens from its status row's chips, each
    /// through `ah session run <id>` with [`Self::workspace_root`] as the
    /// session's workspace (`specs/TUI-PRD.md` § Task Window and Workspace
    /// Tools, TWT-AREQ2; `specs/Session-Viewer-Status-Bar.md` SVSB-AREQ13).
    /// `Some` for the post-record viewer (the recorded session's id); `None`
    /// (or no workspace root) leaves every tool unconfigured, so the row
    /// shows no chip.
    pub workspace_tools_session_id: Option<String>,
    /// REST-backed Share popup seam (Session-Sharing M12). When present
    /// (remote/REST session), the agent-activity loop drives the popup's
    /// mint / list / revoke against it LIVE; `None` for local / mock / ACP
    /// sessions with no REST server (graceful degradation — the popup still
    /// opens, only the network round-trip is absent).
    pub session_share_api: Option<Arc<dyn crate::view_model::share_modal::SessionShareApi>>,
    /// REST session id this viewer is bound to (Session-Sharing M12). When
    /// present, the agent-session view model's `session_id` is populated so the
    /// Share popup (Ctrl+Alt+S) mints / lists / revokes against this session.
    /// `None` for local / mock / ACP sessions where no server-side session id
    /// exists — the popup then no-ops on open (graceful degradation).
    pub session_id: Option<String>,
    /// Display name of the third-party agent this session is recording (e.g.
    /// "Codex", "Claude Code"), used to name the destination TUI in the Activity
    /// view's footer switch affordance. `None` when the agent identity is
    /// unknown/generic — the affordance then falls back to "Switch to Native TUI".
    pub agent_display_name: Option<String>,
    /// The session's agent and snapshot mode, for the status row's gutter and
    /// its changes segment. Defaults when unknown.
    pub status_row_facts: SessionStatusRowFacts,
    /// Live PTY-byte stream from an in-process follower (Session-Sharing M12 /
    /// `ah session view`). When present, the agent-session loop feeds each chunk
    /// into the native SessionViewer's vt100 grid (`SwitchableSession::feed_pty_bytes`)
    /// so live remote output appears (and grows the scrollback) in real time.
    /// `None` for pure replay / local sessions.
    pub live_pty_rx: Option<crossbeam_channel::Receiver<Vec<u8>>>,
    /// Keystroke sink toward the in-process follower (Session-Sharing M12). When
    /// present, keys typed while the native viewer is active are encoded to
    /// terminal bytes and forwarded to the remote agent's PTY. `None` for
    /// read-only / local sessions.
    pub keystroke_tx: Option<tokio::sync::mpsc::UnboundedSender<Vec<u8>>>,
    /// Follower snapshot-moment index sourced from the M13 moment-index RPC
    /// (Session-Sharing M14). When present, the native viewer's scrubbing
    /// navigation is backed by an `RpcMomentSource` built from this instead of
    /// the (empty over a passthrough) local `all_snapshots()`. `None` for the
    /// leader / local sessions, which keep the local moment source.
    pub recording_moment_index: Option<ah_rest_api_contract::RecordingMomentIndexResponse>,
    /// Follower recording RPC seam (Session-Sharing M14). Backs the pre-backlog
    /// seek: when scrubbing lands on a moment older than the buffered passthrough
    /// window, the loop performs the M13 seek RPC through this. `None` for the
    /// leader / local sessions.
    pub recording_seek_rpc: Option<Arc<dyn crate::view_model::moment_source::RecordingRpc>>,
    /// Oldest PTY byte offset still held in the follower's local passthrough
    /// scrollback (Session-Sharing M14). Moments below this predate the buffered
    /// window and require a seek RPC to render. `0` (leader / everything
    /// buffered) disables pre-backlog seeking. This is the *initial* floor; the
    /// live value is raised at runtime from [`Self::backlog_floor_rx`].
    pub earliest_buffered_byte: u64,
    /// Live updates to the follower's pre-backlog seek floor (Session-Sharing
    /// M14). The recorder advertises the recording-byte offset of the earliest
    /// replayed backlog byte as a `ServerToFollower::BacklogFloor` frame on
    /// attach; the follower forwards it here and the viewer loop calls
    /// [`crate::view_model::session_viewer_model::SessionViewerViewModel::set_earliest_buffered_byte`].
    /// `None` for the leader / mock / local sessions (no follower stream).
    pub backlog_floor_rx: Option<crossbeam_channel::Receiver<u64>>,
    /// What an in-process follower (`ah session view`) reports besides the
    /// output on [`Self::live_pty_rx`]: the agent's terminal size, which the
    /// native grid takes at its place in the output, and the snapshot-moment
    /// index once it arrives (`crate::follower_updates`). `None` for every
    /// session without such a follower.
    pub follower_updates_rx:
        Option<crossbeam_channel::Receiver<crate::follower_updates::FollowerUpdate>>,
    /// A recording replayed in this viewer (`ah agent replay --viewer --ui`,
    /// `specs/ah-agent-record.md`): its session events, folded into the
    /// Agent Activity model before the loop starts. `None` for every other
    /// session.
    pub recorded_replay: Option<RecordedReplay>,
    /// Live contract-`SessionEvent` stream from a joined **shared** session
    /// (`ah session join` S3). When present, the agent-session loop folds each
    /// event into the Agent Activity model via
    /// `SwitchableSession::feed_session_event`. `None` for every non-share
    /// session. Events arrive as `ah_core::SessionEvent` (the CLI bridge converts
    /// the wire contract type via `ah_core::session_event_from_contract`).
    pub live_session_event_rx: Option<crossbeam_channel::Receiver<ah_core::SessionEvent>>,
    /// The session's wire events that carry the annotation stage's marks on
    /// event text, in stream order: the events whose text the stage annotates
    /// and its `IdentifierSpans` batches
    /// ([`crate::view_model::event_text_marks::is_mark_event`]). The Agent
    /// Activity view places the marks on its cards and opens a file mark on a
    /// click (`specs/Clickable-Identifiers.md`, CLK-AREQ1). The bridge that
    /// converts the stream for [`Self::live_session_event_rx`] sends them
    /// here unconverted, because the conversion drops the batches. `None`
    /// when the source has no wire events.
    pub live_mark_event_rx: Option<crossbeam_channel::Receiver<ah_rest_api_contract::SessionEvent>>,
    /// Passive footer banner for a read-only shared-session view (`ah session
    /// join` S3), e.g. ` viewing shared session · view `. Rendered in the Agent
    /// Activity footer's passive-label slot (no hit zone). `None` otherwise.
    pub shared_view_banner: Option<String>,
    /// Whether the session has a native third-party terminal to show
    /// (`specs/ah-agent-record.md` §6.0.2, "Presence of the switch depends on
    /// there being a native view"). `true` for the record/replay path and for a
    /// live follower (`ah session view`), whose structured event stream feeds
    /// the Agent Activity view *alongside* the terminal; `false` only for a
    /// structured-only session, such as a joined shared view, which has no
    /// terminal and so offers no switch.
    pub has_native_view: bool,
}

impl Clone for AgentSessionDependencies {
    fn clone(&self) -> Self {
        Self {
            recording_terminal_state: self.recording_terminal_state.clone(),
            viewer_config: self.viewer_config.clone(),
            task_manager: self.task_manager.clone(),
            autocomplete: self.autocomplete.clone(),
            settings: self.settings.clone(),
            theme: self.theme.clone(),
            terminal_config: self.terminal_config.clone(),
            ui_mode: self.ui_mode,
            activity_entries: self.activity_entries.clone(),
            live_activity_rx: None, // Receivers cannot be cloned, so we set to None
            prompt_tx: None,
            show_task_entry: self.show_task_entry,
            terminal_link_spans: self.terminal_link_spans.clone(),
            workspace_root: self.workspace_root.clone(),
            workspace_tools_session_id: self.workspace_tools_session_id.clone(),
            session_share_api: self.session_share_api.clone(),
            session_id: self.session_id.clone(),
            agent_display_name: self.agent_display_name.clone(),
            status_row_facts: self.status_row_facts,
            live_pty_rx: None, // Receivers cannot be cloned, so we set to None
            keystroke_tx: self.keystroke_tx.clone(),
            recording_moment_index: self.recording_moment_index.clone(),
            recording_seek_rpc: self.recording_seek_rpc.clone(),
            earliest_buffered_byte: self.earliest_buffered_byte,
            backlog_floor_rx: None, // Receivers cannot be cloned, so we set to None
            follower_updates_rx: None,
            live_session_event_rx: None, // Receivers cannot be cloned, so we set to None
            live_mark_event_rx: None,
            shared_view_banner: self.shared_view_banner.clone(),
            has_native_view: self.has_native_view,
            recorded_replay: self.recorded_replay.clone(),
        }
    }
}

impl AgentSessionDependencies {
    /// Convenience constructor for the existing session viewer mode.
    pub fn session_viewer(
        recording_terminal_state: Rc<RefCell<TerminalState>>,
        viewer_config: ViewerConfig,
        task_manager: Arc<dyn TaskManager>,
        autocomplete: Option<Arc<AutocompleteDependencies>>,
    ) -> Self {
        Self {
            recording_terminal_state,
            viewer_config,
            task_manager,
            autocomplete,
            settings: Settings::default(),
            theme: crate::theme::Theme::default(),
            terminal_config: TerminalConfig::minimal(),
            ui_mode: AgentSessionUiMode::SessionViewer,
            activity_entries: Vec::new(),
            live_activity_rx: None,
            prompt_tx: None,
            show_task_entry: true,
            terminal_link_spans: Vec::new(),
            workspace_root: None,
            workspace_tools_session_id: None,
            session_share_api: None,
            session_id: None,
            agent_display_name: None,
            status_row_facts: SessionStatusRowFacts::default(),
            live_pty_rx: None,
            keystroke_tx: None,
            recording_moment_index: None,
            recording_seek_rpc: None,
            earliest_buffered_byte: 0,
            backlog_floor_rx: None,
            follower_updates_rx: None,
            live_session_event_rx: None,
            live_mark_event_rx: None,
            shared_view_banner: None,
            has_native_view: true,
            recorded_replay: None,
        }
    }

    /// Convenience constructor for Agent Activity mock sessions (used by mock-agent and tests).
    pub fn agent_activity(
        recording_terminal_state: Rc<RefCell<TerminalState>>,
        viewer_config: ViewerConfig,
        task_manager: Arc<dyn TaskManager>,
        settings: Settings,
        theme: crate::theme::Theme,
        terminal_config: TerminalConfig,
        activity_entries: Vec<(u64, AgentActivityRow)>,
    ) -> Self {
        Self {
            recording_terminal_state,
            viewer_config,
            task_manager,
            autocomplete: None,
            settings,
            theme,
            terminal_config,
            ui_mode: AgentSessionUiMode::AgentActivity,
            activity_entries,
            live_activity_rx: None,
            prompt_tx: None,
            show_task_entry: true,
            terminal_link_spans: Vec::new(),
            workspace_root: None,
            workspace_tools_session_id: None,
            session_share_api: None,
            session_id: None,
            agent_display_name: None,
            status_row_facts: SessionStatusRowFacts::default(),
            live_pty_rx: None,
            keystroke_tx: None,
            recording_moment_index: None,
            recording_seek_rpc: None,
            earliest_buffered_byte: 0,
            backlog_floor_rx: None,
            follower_updates_rx: None,
            live_session_event_rx: None,
            live_mark_event_rx: None,
            shared_view_banner: None,
            has_native_view: true,
            recorded_replay: None,
        }
    }
}
