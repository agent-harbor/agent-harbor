// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SessionViewerModel layer for SessionViewer UI presentation logic
//!
//! This module follows the same MVVM architecture as agents_selector_model.rs,
//! providing UI presentation logic and state management for both live session
//! tracking mode and post-facto session examination modes.

use crate::settings::KeyboardOperation;
use crate::theme::Theme;

// Keyboard operations used in session viewer
use crate::view_model::autocomplete::{AutocompleteDependencies, InlineAutocomplete};
use crate::view_model::changes_modal::{ChangesModalRow, ChangesModalViewModel};
use crate::view_model::input::minor_modes;
use crate::view_model::moment_source::{LocalMomentSource, MomentSource};
use crate::view_model::session_indicators::{FsSnapshotMode, SessionIndicatorsViewModel};
use crate::view_model::task_entry::DRAFT_TEXT_EDITING_MODE;
use crate::view_model::task_entry::{
    AutocompleteManager, KeyboardOperationResult, TaskEntryControlsViewModel, TaskEntryViewModel,
};
use crate::view_model::{ButtonStyle, ButtonViewModel, DraftSaveState};
use ah_recorder::{LineIndex, Snapshot, TerminalState};
use ah_rest_api_contract::types::{
    ReclaimSessionFsSnapshotsResponse, SessionFsSnapshot, SessionSnapshotFootprint,
};
use chrono::Utc;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::style::{Modifier, Style};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use tracing::debug;

// Minor mode for terminal navigation operations that work even when task entry is focused.
// This includes ALL navigation operations; in LiveRecording mode, the subset that should
// be forwarded to the agent PTY is filtered out by `should_forward_to_agent()`.
pub static TERMINAL_NAVIGATION_MODE: crate::view_model::input::InputMinorMode =
    crate::view_model::input::InputMinorMode::new(&[
        KeyboardOperation::MoveToNextLine,
        KeyboardOperation::MoveToPreviousLine,
        KeyboardOperation::ScrollUpOneScreen,
        KeyboardOperation::ScrollDownOneScreen,
        KeyboardOperation::MoveToBeginningOfDocument,
        KeyboardOperation::MoveToEndOfDocument,
        KeyboardOperation::MoveToPreviousSnapshot,
        KeyboardOperation::MoveToNextSnapshot,
        KeyboardOperation::IncrementalSearchForward,
        // FocusDashboard (F1) must be included so resolves_key() returns true,
        // preventing the key from being forwarded to the agent PTY. Normally tmux
        // intercepts F1 via a root-table binding before crossterm sees it, but
        // if that binding is missing or fails, this ensures the key is consumed
        // by the session viewer rather than sent to the agent process.
        KeyboardOperation::FocusDashboard,
    ]);

// Minor mode for session viewer navigation (for viewing terminal sessions and navigating snapshots)
pub static SESSION_VIEWER_MODE: crate::view_model::input::InputMinorMode =
    crate::view_model::input::InputMinorMode::new(&[
        KeyboardOperation::MoveToNextField,
        KeyboardOperation::MoveToPreviousField,
        KeyboardOperation::DismissOverlay,
        // New conversation, `n` (operator decision Q3 of 2026-11-21); not
        // while the task entry has the focus, where `n` is a letter.
        KeyboardOperation::NewConversation,
        // Runtime switch to the Agent Activity UI (Session-Viewer-UI-Extensions
        // M2). Resolved through this minor-mode table so the native viewer can
        // flip to the Activity view without tearing down the session.
        KeyboardOperation::ToggleAgentActivityUi,
        // Status-bar view switcher sub-menu + tool-execution follower pane
        // (Session-Viewer-UI-Extensions M3), resolved in the native viewer.
        KeyboardOperation::OpenViewSwitcher,
        KeyboardOperation::ShowExecutionFollower,
        // Keyboard parity for click-to-open (Session-Viewer-UI-Extensions M5):
        // `keys:activate-current-item` opens the current file-path link.
        KeyboardOperation::ActivateCurrentItem,
    ]);

// Minor mode active while the recorded-changes management modal is open
// (`specs/Agent-Activity-TUI-PRD.md` §4.9 SNAPSHOT_MANAGEMENT_MODE).
// Follows the same conventions as `MODAL_NAVIGATION_MODE`: navigate between
// rows, toggle the focused checkbox, and dismiss the modal.
pub static SNAPSHOT_MANAGEMENT_MODE: crate::view_model::input::InputMinorMode =
    crate::view_model::input::InputMinorMode::new(&[
        KeyboardOperation::NavigateUp,
        KeyboardOperation::NavigateDown,
        KeyboardOperation::MoveToNextLine,
        KeyboardOperation::MoveToPreviousLine,
        KeyboardOperation::ActivateCurrentItem,
        KeyboardOperation::DismissOverlay,
    ]);

/// What the status row says after a moment jump lands on the oldest held line
/// because the moment's own line has dropped off the top of the scrollback
/// (`specs/ah-agent-record.md` §7.7). A jump never lands there silently.
pub const DROPPED_MOMENT_NOTICE: &str =
    "this moment's output is no longer held; showing the oldest line kept";

/// Deep-link navigation intent produced by activating a status-bar indicator.
///
/// The Analytics session view itself is delivered by Session-Analytics M5; this
/// enum is the stable seam the SessionViewer emits today so the destination can
/// be wired without further TUI churn once that screen exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionViewerNavIntent {
    /// Navigate to the Analytics view for the current session.
    OpenAnalyticsForSession {
        /// Session ID to focus, when known.
        session_id: Option<String>,
    },
}

/// Operations that should be forwarded to the agent PTY in LiveRecording mode
/// instead of being handled by the session viewer. These are keys the agent needs
/// for interactive input (prompt history, tab completion, etc.).
const AGENT_PTY_PASSTHROUGH_OPERATIONS: &[KeyboardOperation] = &[
    KeyboardOperation::MoveToNextLine, // Down arrow — agent prompt history
    KeyboardOperation::MoveToPreviousLine, // Up arrow — agent prompt history
    KeyboardOperation::MoveToNextField, // Tab — agent tab completion, Codex prompt queue
    KeyboardOperation::MoveToPreviousField, // Shift+Tab — agent interaction
    // Enter — submits the agent's prompt and confirms its dialogs (folder
    // trust, permission prompts). The live viewer has no current item to
    // activate (click-to-open runs in the post-record viewer), and consuming
    // Enter here left a recorded agent unable to accept any input (FC4 UXFIX,
    // HL15 of the Host-Home Launch Composition milestones).
    KeyboardOperation::ActivateCurrentItem,
];

/// The session-viewer command bound to `key` that the viewer resolves ahead of
/// its minor modes, whatever has the focus: `keys:show-recorded-changes`
/// (Ctrl+Shift+S) and `keys:scroll-up-three-lines` /
/// `keys:scroll-down-three-lines` (Ctrl+Up/Down). A cursor-key matcher also
/// accepts Shift, so a key bound to snapshot navigation (Ctrl+Shift+Up/Down)
/// is left to it rather than taken as a three-line scroll.
///
/// `keys:show-recorded-changes` is the viewer's key even in a session without
/// snapshots, where its command is not offered and does nothing
/// (SVSB-AREQ1): falling through, `Ctrl+Shift+S` would open the search,
/// whose `Ctrl+S` it also matches.
fn focus_independent_operation(
    keymap: &crate::settings::KeymapConfig,
    key: &KeyEvent,
) -> Option<KeyboardOperation> {
    if keymap.matches(KeyboardOperation::ShowRecordedChanges, key) {
        return Some(KeyboardOperation::ShowRecordedChanges);
    }
    let snapshot_navigation = [
        KeyboardOperation::MoveToPreviousSnapshot,
        KeyboardOperation::MoveToNextSnapshot,
    ];
    if snapshot_navigation.iter().any(|op| keymap.matches(*op, key)) {
        return None;
    }
    [
        KeyboardOperation::ScrollUpThreeLines,
        KeyboardOperation::ScrollDownThreeLines,
    ]
    .into_iter()
    .find(|op| keymap.matches(*op, key))
}

/// Best-effort switch the tmux client back to the dashboard window.
///
/// Resolves the dashboard window target through three fallback strategies:
/// 1. Session-level `@ah_dashboard_window` option
/// 2. Global-level `@ah_dashboard_window` option
/// 3. Scanning all windows for one named `ah-dashboard`
///
/// Uses `switch-client` instead of `select-window` because the dashboard and
/// agent panes live in different tmux sessions. All `tmux` invocations use
/// `-L <socket>` because bare `tmux` connects to the default server, not the
/// Agent Harbor server.
///
/// The `switch-client` call explicitly specifies the client via `-c`.
/// It first attempts to resolve the exact current client by matching the
/// current process TTY (`tty`) against `list-clients`; if that fails,
/// it falls back to the first listed client. Without `-c`, tmux requires
/// implicit client context (e.g. from `run-shell`), which is unreliable when
/// called from a child process of the pane.
///
/// This is a no-op when not running inside tmux (`$TMUX` not set).
pub fn switch_to_dashboard_window() {
    if std::env::var_os("TMUX").is_none() {
        return;
    }
    let socket = ah_mux::tmux::resolve_tmux_socket();
    // Build the switch command with explicit client discovery via list-clients.
    let cmd = build_dashboard_switch_command(&socket);
    // Not waited for here, so the viewer never blocks on tmux; dropping the
    // handle hands the shell to a reaper thread, so it does not stay a zombie
    // of the viewer once the switch is done (`specs/Auto-Daemonization.md`
    // § "Reaping what a long-lived process spawns").
    let _ = ah_proc_contain::ReapOnDrop::spawn(
        std::process::Command::new("sh")
            .arg("-c")
            .arg(&cmd)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null()),
    );
}

/// Synchronous variant of [`switch_to_dashboard_window`].
///
/// Use this before terminating the current pane process (e.g. ESC-exit from
/// an agent viewer) so the tmux client switch completes before pane teardown.
pub fn switch_to_dashboard_window_sync() {
    if std::env::var_os("TMUX").is_none() {
        return;
    }
    let socket = ah_mux::tmux::resolve_tmux_socket();
    let cmd = build_dashboard_switch_command(&socket);
    let _ = std::process::Command::new("sh")
        .arg("-c")
        .arg(&cmd)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// Build the shell command string that resolves the dashboard target and
/// switches the tmux client to it.
///
/// Exposed for testing — the command is self-contained and can be executed
/// with `sh -c`.
pub fn build_dashboard_switch_command(socket: &str) -> String {
    // 1. Resolve dashboard target (session:window) through three fallbacks.
    //    Query the GLOBAL option first because `install_tmux_dashboard_shortcut`
    //    always sets it to the current dashboard's target. Session-scoped options
    //    can contain stale values from previous dashboard runs in other sessions
    //    (e.g. an earlier dashboard ran in session "ah", set the option there,
    //    and the current dashboard now runs in "agent-harbor"). Without `-t`,
    //    `show-options -v` reads from the current session — which may not be the
    //    dashboard's session — and would pick up the stale value.
    // 2. Discover the current client explicitly. Prefer the client currently
    //    viewing this pane by matching `tty` to `#{pane_tty}`; fallback to
    //    first client if needed.
    //    Bare `switch-client` (without `-c`) requires implicit context that a
    //    pane child process does not reliably inherit.
    // 3. Switch the discovered client to the dashboard target.
    r#"target="$(tmux -L AHSOCK show-options -gv @ah_dashboard_window 2>/dev/null)"; if [ -z "$target" ]; then target="$(tmux -L AHSOCK show-options -v @ah_dashboard_window 2>/dev/null)"; fi; if [ -z "$target" ]; then target="$(tmux -L AHSOCK list-windows -a -F '#S:#I:#W' 2>/dev/null | awk -F: '$3=="ah-dashboard"{print $1 ":" $2; exit}')"; fi; if [ -n "$target" ]; then pane_tty="$(tty 2>/dev/null || true)"; client=""; if [ -n "$pane_tty" ]; then client="$(tmux -L AHSOCK list-clients -F '#{pane_tty}:#{client_name}' 2>/dev/null | awk -F: -v pane_tty="$pane_tty" '$1==pane_tty{print $2; exit}')"; fi; if [ -z "$client" ]; then client="$(tmux -L AHSOCK list-clients -F '#{client_name}' 2>/dev/null | head -1)"; fi; if [ -n "$client" ]; then tmux -L AHSOCK switch-client -c "$client" -t "$target" 2>/dev/null; else tmux -L AHSOCK switch-client -t "$target" 2>/dev/null; fi; fi"#
        .replace("AHSOCK", socket)
}

/// Mouse actions for the SessionViewer interface
#[derive(Debug, Clone)]
pub enum SessionViewerMouseAction {
    /// Click on a specific line in the terminal output
    ClickLine(usize),
    /// Footer switch affordance click — flip to the Agent Activity UI
    /// (Session-Viewer-UI-Extensions M2).
    SwitchUi,
    /// Click on a detected file-path link — opens the target(s)
    /// (Session-Viewer-UI-Extensions M5). Carries the index into the view
    /// model's terminal [`link_spans`](SessionViewerViewModel::link_spans).
    OpenFileLink(usize),
    /// Click on the live recorder's leader caption: enter leader mode, so the
    /// follower list is discoverable by mouse (`specs/ah-agent-record.md`
    /// §6.0.5 LRK-AREQ8).
    EnterLeader,
    /// The previous inbox item (LRK-AREQ7); no widget of the row runs it
    /// (Prev stays a key, SVSB-AREQ14).
    InboxPrev,
    /// Click on `Alt+] Next in inbox` (SVSB-AREQ14): the next inbox item.
    InboxNext,
    /// Click on the bell (SVSB-AREQ14, operator decision Q1 of 2026-11-21):
    /// the inbox list.
    OpenInbox,
    /// Click on `<key> New conversation` (SVSB-AREQ14): what
    /// `keys:draft-new-task` does, without the leader.
    NewConversation,
    /// Click on `<key> All shortcuts` (SVSB-AREQ14): the list of every
    /// shortcut, without the leader.
    ShowAllShortcuts,
    /// Click on `N% ctx`: open the context breakdown popup
    /// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ3).
    OpenContextBreakdown,
    /// Click on the cost or the spending-rate segment: open the cost popup
    /// (SVSB-AREQ6, SVSB-AREQ10).
    OpenCostPopup,
    /// Click on the leader-mode row's version item: end leader mode and open
    /// the version popup (SVSB-AREQ12, § The version item).
    OpenVersionPopup,
    /// Click on the runway segment: open the account popup (SVSB-AREQ7).
    OpenAccountPopup,
    /// Click on the halts indicator: open the halts popup (SVSB-AREQ19),
    /// whose `Open analytics` row opens the host's Session Analytics view.
    OpenHaltsPopup,
    /// Click on a contributed status row widget with an action (SVSB-AREQ9):
    /// the index of its name among the template's contributed widgets
    /// ([`crate::view::status_bar::StatusTemplate::contributed_names`]).
    ContributedWidget(usize),
    /// Click on a `tools` chip (SVSB-AREQ13): open the workspace tool, or
    /// focus the one already open, as its key does (TWT-AREQ2).
    OpenWorkspaceTool(crate::workspace_tools::WorkspaceTool),
}

/// What the live recorder's leader shows in place of the native status row
/// (`specs/Session-Viewer-Status-Bar.md` § Leader mode,
/// `specs/ah-agent-record.md` §6.0.5 LRK-AREQ5). Set by the switchable
/// session before every render; `None` outside the live recorder. The
/// ordinary row's leader caption and inbox widgets are shortcut widgets
/// ([`SessionViewerViewModel::status_shortcuts`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveStatusRow {
    /// While leader mode is active: the followers that replace the whole row,
    /// in order, truncated from the right to fit.
    pub leader_followers: Option<Vec<String>>,
    /// While leader mode is active: the version the leader-mode row's
    /// version item shows at its right end, the local Agent Harbor version
    /// without its build metadata (`specs/Session-Viewer-Status-Bar.md`
    /// § The version item).
    pub version_item: Option<String>,
}

/// What the `.ahr` replay viewer's leader shows in place of its status row
/// (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ9,
/// `specs/Session-Viewer-Status-Bar.md` § Leader mode). Set by the replay
/// viewer before every render. Its leader caption is a shortcut widget of
/// the ordinary row, on the post-record template
/// ([`SessionViewerViewModel::status_shortcuts`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReplayLeaderRow {
    /// While leader mode is active: the replay viewer's followers
    /// (`c Context`, `$ Cost`, `Esc Cancel`), which replace the whole row.
    pub leader_followers: Option<Vec<String>>,
    /// While leader mode is active: the version item's version, as for the
    /// live recorder's row.
    pub version_item: Option<String>,
}

/// UI messages for the SessionViewer interface
#[derive(Debug, Clone)]
pub enum SessionViewerMsg {
    /// User keyboard input events
    Key(KeyEvent),
    /// Mouse click events
    MouseClick { column: u16, row: u16 },
    /// Mouse button pressed — starts text selection
    MouseDown { column: u16, row: u16 },
    /// Mouse dragged — extends text selection
    MouseDrag { column: u16, row: u16 },
    /// Mouse button released — finalizes selection, copies selected text to clipboard
    MouseUp { column: u16, row: u16 },
    /// Mouse scroll up event
    MouseScrollUp,
    /// Mouse scroll down event
    MouseScrollDown,
    /// Periodic timer tick for animations/updates
    Tick,
    /// Application lifecycle events
    Quit,
}

/// Search mode state for incremental search
#[derive(Debug, Clone)]
pub struct SearchState {
    /// Current search query
    pub query: String,
    /// Current cursor position in query
    pub cursor_pos: usize,
    /// Search results (row indices)
    pub results: Vec<usize>,
    /// Current result index
    pub current_result: usize,
}

/// Focus states specific to the SessionViewer interface
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SessionViewerFocusState {
    TaskEntry, // The task entry card is focused
    Terminal,  // The terminal output area is focused (for scrolling)
}

/// Display items for rendering the session viewer UI
#[derive(Debug, Clone, PartialEq)]
pub enum DisplayItem {
    /// A terminal line at the specified absolute line index
    TerminalLine(LineIndex),
    /// The task entry UI component
    TaskEntry,
}

/// A span of terminal output lines
#[derive(Debug, Clone, PartialEq)]
pub struct TerminalOutputSpan {
    /// The first line index (inclusive)
    pub first_line: LineIndex,
    /// The last line index (inclusive)
    pub last_line: LineIndex,
}

impl TerminalOutputSpan {
    /// Create an empty span
    pub fn empty() -> Self {
        Self {
            first_line: LineIndex(1),
            last_line: LineIndex(0),
        }
    }

    /// Check if the span is empty
    pub fn is_empty(&self) -> bool {
        self.first_line.as_usize() > self.last_line.as_usize()
    }

    /// Get the number of lines in this span
    pub fn len(&self) -> usize {
        if self.is_empty() {
            0
        } else {
            self.last_line.as_usize() - self.first_line.as_usize() + 1
        }
    }
}

/// Structure describing the display layout of the session viewer
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayStructure {
    /// Terminal output span for all visible lines
    pub terminal_output: TerminalOutputSpan,
    /// Terminal lines before the task entry: every visible line, since the
    /// task entry is drawn at the bottom of the pane (`specs/ah-agent-record.md`
    /// §6.0.1)
    pub before_task_entry: TerminalOutputSpan,
    /// Height of a task entry drawn between terminal lines: always 0, since
    /// that placement is retired
    pub task_entry_height: usize,
    /// Terminal lines after a task entry drawn between them: always empty
    pub after_task_entry: TerminalOutputSpan,
}

/// Status bar view model for recorder interface
#[derive(Debug, Clone)]
pub struct StatusBarViewModel {
    pub recording_status: String, // "Recording", "Paused", "Stopped", etc.
    pub duration: String,         // Recording duration
    pub snapshot_count: usize,    // Number of snapshots taken
    pub error_message: Option<String>, // Error messages
    pub status_message: Option<String>, // Success/status messages
    pub exit_confirmation_message: Option<String>, // Exit confirmation message
}

/// Session mode indicating whether we're recording live or reviewing a completed session
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SessionViewerMode {
    /// Currently recording a live session
    LiveRecording,
    /// Reviewing a completed session from an AHR file
    SessionReview,
}

/// Main SessionViewerViewModel for the SessionViewer interface
pub struct SessionViewerViewModel {
    /// Current UI focus state
    pub focus_element: SessionViewerFocusState,

    /// Theme for styling
    pub theme: Theme,

    /// Task entry card for creating recording tasks
    pub task_entry: TaskEntryViewModel,

    /// Status bar state
    pub status_bar: StatusBarViewModel,

    /// Terminal recording state (shared with viewer)
    pub recording_terminal_state: Rc<RefCell<TerminalState>>,

    /// Autocomplete state for task entry
    pub autocomplete: InlineAutocomplete,

    autocomplete_dependencies: Arc<AutocompleteDependencies>,

    /// Full terminal size available to the viewer
    pub terminal_cols: u16,
    pub terminal_rows: u16,

    /// UI state
    pub exit_confirmation_armed: bool,
    pub exit_requested: bool,

    /// Scroll state
    /// The LineIndex of the first visible line in the terminal viewport.
    /// This represents an absolute line position in the complete terminal output history,
    /// using the same coordinate system as snapshot positioning (LineIndex).
    ///
    /// Every line position the viewer computes (this offset, the display
    /// structure's spans, the scroll indicator, the click-to-open line map) is
    /// in this absolute numbering; only `TerminalState` converts to in-memory
    /// indices when it reads a line. Once the recorder's scrollback passes its
    /// cap, lines drop off the top: the count of lines held stops growing while
    /// absolute indices keep advancing (`specs/ah-agent-record.md` §7.7).
    ///
    /// Valid range: `first_held_line() <= scroll_offset <= first_held_line() +
    /// max(0, lines_in_memory - viewport_height)`, where [`Self::first_held_line`] is the
    /// absolute index of the oldest line still in memory (0 until the cap is
    /// reached). At the lower bound the oldest held line is at the top of the
    /// viewport; at the upper bound the newest lines are visible. Callers may
    /// store a value below the lower bound (e.g. `LineIndex(0)` for "the top");
    /// [`Self::get_display_structure`] clamps it.
    pub scroll_offset: LineIndex,
    pub auto_follow: bool,
    /// True when `auto_follow` was disabled specifically by tmux wheel scrolling
    /// (WheelUpPane/WheelDownPane bindings sending Ctrl+Up/Ctrl+Down) while we
    /// were previously auto-following.
    ///
    /// Why this exists:
    /// - Cursor-addressed TUI agents (Codex, Claude Code, etc.) can generate rapid
    ///   "virtual scrollback" growth as we capture redraw frames.
    /// - Trackpad inertia can emit hundreds of wheel events, moving the viewer far
    ///   from the bottom and making it look like the agent stopped rendering.
    ///
    /// We treat wheel-detach as a "soft" detach: on the next content growth, we
    /// re-engage auto-follow unless the user performs an explicit keyboard scroll
    /// action (PageUp/Home/etc.) which clears this flag.
    pub(crate) auto_follow_suspended_by_wheel: bool,

    /// Tracks `total_rows()` from the previous render cycle. Used to detect when
    /// content has grown (e.g. Codex frame captures adding to virtual scrollback).
    /// When content grows and the user was near the bottom when they last scrolled
    /// up, auto_follow is re-engaged to prevent the view from drifting far away
    /// from the bottom due to rapid frame scrollback accumulation.
    pub(crate) prev_total_rows: usize,

    /// Session mode: live recording or session review
    pub session_mode: SessionViewerMode,

    /// Whether the task entry UI is currently shown
    pub task_entry_visible: bool,

    /// Incremental search state
    pub search_state: Option<SearchState>,

    /// Current snapshot index for task entry navigation (in live mode)
    pub current_snapshot_index: Option<usize>,

    /// Prevented-halts count for this session, as the session's host published
    /// it (`specs/Prevented-Halts-Metric.md` PHM-AREQ1): the daemon on the
    /// session event stream, or the live recorder to the viewer it hosts.
    /// Surfaced by the "N halts prevented" indicator.
    ///
    /// Set only from that publication — `SwitchableSession::feed_session_event`
    /// forwards `ah_core::SessionEvent::PreventedHalts` here. This view model
    /// never counts events, so there is exactly one implementation of the
    /// counting rule (`ah_analytics::PreventedHaltsDerivation`). Zero until a
    /// publication arrives; the host publishes the fold over a session's
    /// stored history as soon as the stream opens, so a session with episodes
    /// is not shown as zero for longer than that first frame takes.
    pub halts_prevented: usize,

    /// The leaves of [`Self::halts_prevented`], as the session's host
    /// published them with it (`specs/Prevented-Halts-Metric.md` §
    /// "Publication of the leaves"). Held for the halts popup; never derived
    /// here.
    pub halts_leaves: Vec<ah_domain_types::PreventedHaltLeafCount>,

    /// Aggregated snapshot disk footprint for the session (Session-Analytics
    /// M2). Drives the "N changes recorded · S MB" indicator and updates live
    /// after a reclaim.
    pub snapshot_footprint: SessionSnapshotFootprint,

    /// Per-snapshot detail used to populate the recorded-changes management
    /// modal. When empty, the modal falls back to the recorder's live snapshot
    /// list (which lacks disk/pin attribution).
    pub fs_snapshots: Vec<SessionFsSnapshot>,

    /// The recorded-changes management modal, when open.
    pub changes_modal: Option<ChangesModalViewModel>,

    /// Pending deep-link navigation intent produced by activating an indicator.
    /// Drained by the event loop (Analytics destination lands in SA M5).
    pub pending_nav: Option<SessionViewerNavIntent>,

    /// Session ID used for indicator deep-links, when known.
    pub session_id: Option<String>,

    /// Whether to render the footer runtime UI-switch affordance
    /// (Session-Viewer-UI-Extensions M2). Only the switchable session loop
    /// enables it; standalone renders leave it off so the status bar is
    /// unchanged.
    pub show_switch_affordance: bool,

    /// The footer runtime UI-switch affordance label (e.g. `F4 Switch to AH TUI`).
    /// Computed with the dynamically-resolved key hint by the switchable session
    /// loop (which owns the keymap); empty until that loop sets it. Only rendered
    /// when `show_switch_affordance` is enabled.
    pub switch_affordance_label: String,

    /// The switch affordance's short form (`AH TUI`), drawn when the row is
    /// too narrow for [`Self::switch_affordance_label`]
    /// (`specs/Session-Viewer-Status-Bar.md` § "When the row is too narrow").
    /// Set with the label by the switchable session loop.
    pub switch_affordance_short: String,

    /// Whether the session takes filesystem snapshots: the changes segment
    /// and the recorded-changes command are offered only when it does
    /// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ1). Unknown sessions
    /// count as taking them.
    fs_snapshot_mode: FsSnapshotMode,

    /// The gutter table's inset for the session's agent
    /// ([`crate::view::status_bar::status_row_inset`]): the status row's
    /// gutter at both ends until one is measured from the agent's screen
    /// (SVSB-AREQ5, [`Self::status_row_gutter`]).
    status_row_inset: u16,

    /// The status-row facts the session's agent shows on its own screen
    /// (`specs/Agent-Capability-Model.md` ACM-AREQ2), whose built-in widgets
    /// this native view leaves out of its row (SVSB-AREQ16). Empty: none.
    agent_screen_facts: &'static [ah_scenario_format::agent_question::ScreenFact],

    /// `tui.status-bar.gutter`: measure the status row's gutter or use the
    /// configured one ([`Self::status_row_gutter`]).
    status_row_gutter_setting: crate::view::status_bar::GutterSetting,

    /// The status row's configured templates, with their priorities
    /// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ8).
    status_template: crate::view::status_bar::StatusTemplateState,

    /// The widgets Extensions contribute to the status row (SVSB-AREQ9).
    contributed_widgets: crate::view_model::contributed_widgets::ContributedWidgets,

    /// The live recorder's status-row additions (leader caption, leader-mode
    /// followers, inbox segment); `None` elsewhere.
    pub live_status: Option<LiveStatusRow>,

    /// The `.ahr` replay viewer's leader caption and leader-mode row
    /// (`specs/ah-agent-record.md` §6.0.5 LRK-AREQ9); `None` in every other
    /// view. The row stays laid out from the post-record template.
    pub replay_leader: Option<ReplayLeaderRow>,

    /// The live recorder's relay notice (`specs/ah-agent-record.md` § "Relay
    /// guarantees"), e.g. `agent not reading input (12.0 KiB held)`, shown at
    /// the left of the status row while the relay is degraded. `None` otherwise.
    pub relay_notice: Option<String>,

    /// The dropped-moment notice ([`DROPPED_MOMENT_NOTICE`]) while the last
    /// moment jump landed on the oldest held line in place of a moment whose
    /// line has dropped off (`specs/ah-agent-record.md` §7.7). Transient like
    /// the exit confirmation: the next key clears it on every path a key
    /// takes (`handle_key_event`, the live recorder's `run_operation`,
    /// `handle_instruction_key`, closing the overlay, `refocus_on_agent_input`
    /// before input written to the agent), as does a wheel scroll; the next
    /// jump sets it again or clears it. `None` otherwise.
    moment_notice: Option<&'static str>,

    /// Terminal file-link source map (Session-Viewer-UI-Extensions M5): the
    /// `SPAN_TERMINAL` [`LinkSpan`]s produced by the executor's eager resolver
    /// (M4), keyed by absolute vt100 line. Consumed to draw the clickable
    /// overlay and hit-test clicks via the shared `hit_test_terminal`.
    pub link_spans: Vec<ah_rest_api_contract::LinkSpan>,

    /// Whether click-to-open is enabled (`session-viewer.click-to-open`). When
    /// off, no link overlay is drawn and no hit zones are registered.
    pub click_to_open_enabled: bool,

    /// The terminal content [`Rect`] from the most recent render, used to map a
    /// mouse cell back to an absolute vt100 line + column.
    pub last_terminal_area: ratatui::layout::Rect,

    /// The absolute vt100 line index of the first rendered row (effective scroll
    /// offset) from the most recent render.
    pub last_scroll_top: usize,

    /// The cell the mouse currently hovers (for hover-underline), if any.
    pub hover_cell: Option<(u16, u16)>,

    /// Source of the snapshot-moment index the scrubbing navigation moves
    /// through (Session-Sharing M14). Defaults to [`LocalMomentSource`] over
    /// this viewer's recording — the leader fast path, which issues no RPCs. The
    /// `ah session view` follower launch path replaces it with an
    /// [`crate::view_model::moment_source::RpcMomentSource`] sourced from the M13
    /// moment-index RPC.
    moment_source: Box<dyn MomentSource>,

    /// The PTY byte offset of the oldest byte the local passthrough scrollback
    /// still holds (Session-Sharing M14). A moment whose `anchor_byte` is below
    /// this predates the buffered window; over a follower ([`MomentSource::is_rpc`])
    /// scrubbing to it must fetch the state via the M13 seek RPC rather than
    /// clamping to the buffer. `0` (the default) means "everything is buffered",
    /// which is always true for the leader.
    pub earliest_buffered_byte: u64,

    /// A pending pre-backlog seek produced by scrubbing to a moment older than
    /// [`Self::earliest_buffered_byte`] over a follower (Session-Sharing M14).
    /// Drained by the event loop, which performs the M13 seek RPC and feeds the
    /// result back via [`Self::apply_seeked_state`]. Mirrors the Share popup's
    /// intent/dispatch split so the view model stays sync and RPC-free.
    pending_seek: Option<Snapshot>,

    /// The rendered terminal grid returned by the last pre-backlog seek RPC
    /// (Session-Sharing M14). When `Some`, the viewer is showing recorded
    /// history fetched from the server rather than the live passthrough buffer;
    /// cleared when scrubbing returns to an in-buffer moment or the live tail.
    scrub_grid: Option<Vec<String>>,

    /// Context-window usage percentage for the unified footer, propagated from
    /// the co-owned Agent Activity model by the switchable session loop (which is
    /// the only component with a live usage source). `None` when no token source
    /// is attached (standalone native renders), which hides `N% ctx`.
    pub footer_context_percent: Option<u8>,

    /// The cost and spending-rate segments (SVSB-AREQ6, SVSB-AREQ10), set like
    /// [`Self::footer_context_percent`] from the co-owned Agent Activity
    /// model's usage source, each frame (the rate moves with the clock).
    /// `None` hides both.
    pub footer_cost: Option<crate::view_model::context_breakdown::CostSegment>,

    /// What the status row says about the last inbox step whose focus
    /// command failed (`specs/Terminal-Multiplexers/TUI-Multiplexers-Overview.md`
    /// § External focus commands), in the relay notice's place; `None` once
    /// a step focuses a pane.
    pub navigation_notice: Option<String>,

    /// What the status row says about a launch prompt the live recorder did
    /// not type (`specs/Configuration.md` § "The launch prompt of an
    /// `assembly` launch"): the person who launched the session has to type
    /// it again. `None` otherwise.
    pub launch_prompt_notice: Option<String>,

    /// Whether the status row leaves the switch affordance out: in the live
    /// recorder's native view (SVSB-AREQ4; operator, 2026-11-21), where the
    /// switch is reached through the leader (`Tab`, or `F4`) and the command
    /// palette.
    /// The Agent Activity view and the post-record viewer keep it.
    pub switch_hidden_in_row: bool,

    /// The session's current model for the `model` widget (SVSB-AREQ14),
    /// set like [`Self::footer_cost`]; `None` hides it.
    pub footer_model: Option<String>,

    /// The shortcut widgets the row offers and the keys they show
    /// (SVSB-AREQ14). The switchable session sets them from the user's
    /// keymap; a standalone viewer offers `? All shortcuts` and its own
    /// New conversation key.
    pub status_shortcuts: crate::view::status_bar::StatusShortcuts,

    /// The runway segment (SVSB-AREQ7), set like [`Self::footer_cost`] from
    /// the usage source's account data each frame (the countdown moves with
    /// the clock). `None` hides it.
    pub footer_runway: Option<crate::view_model::account_popup::RunwaySegment>,

    /// Whether the `?` keyboard-shortcut help modal is open. Mirrors the Agent
    /// Activity view so both views expose the same `?` help affordance.
    pub show_shortcut_help: bool,

    /// Session-Sharing M16: per-moment AgentHarborFS filesystem-snapshot correlation
    /// sourced from the M13 moment-index RPC. A follower seeking a terminal
    /// moment resolves the correlated (or nearest) AgentHarborFS snapshot from here so
    /// it can browse the tree / diff at that moment via the
    /// `/sessions/{id}/snapshots` + `/diff` endpoints. Empty on the leader path
    /// and for moments without an FS correlation.
    moment_fs_correlation: Vec<MomentFsCorrelation>,
}

/// Session-Sharing M16: one terminal-moment ↔ AgentHarborFS-snapshot correlation.
#[derive(Debug, Clone)]
pub struct MomentFsCorrelation {
    /// PTY byte anchor of the terminal moment (aligns with `Snapshot::anchor_byte`).
    pub anchor_byte: u64,
    /// Snapshot timestamp in nanoseconds since the UNIX epoch.
    pub ts_ns: u64,
    /// The correlated AgentHarborFS filesystem-snapshot id.
    pub fs_snapshot_id: String,
}

/// Session-Sharing M16: the follower seek-control scrubber state for the
/// timeline UI (position within the moment index + total).
#[derive(Debug, Clone, PartialEq)]
pub struct SeekScrubber {
    /// The moment index the scrubber is currently landed on, `None` before the
    /// first move (the scrubber renders at the live tail).
    pub index: Option<usize>,
    /// Total number of scrubbable moments.
    pub total: usize,
}

impl SeekScrubber {
    /// One-based human position (`total` when the scrubber has not moved yet, so
    /// it reads as "at the latest moment").
    pub fn position(&self) -> usize {
        match self.index {
            Some(i) => i + 1,
            None => self.total,
        }
    }

    /// A compact scrubber label for the status bar, e.g. `◀ 2/3 ▶`.
    pub fn label(&self) -> String {
        format!("◀ {}/{} ▶", self.position(), self.total)
    }
}

impl SessionViewerViewModel {
    /// Create a new SessionViewer view model
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        task_entry: TaskEntryViewModel,
        recording_terminal_state: Rc<RefCell<TerminalState>>,
        terminal_cols: u16,
        terminal_rows: u16,
        autocomplete_dependencies: std::sync::Arc<AutocompleteDependencies>,
        session_mode: SessionViewerMode,
        theme: Theme,
    ) -> Self {
        let task_entry_visible = match session_mode {
            SessionViewerMode::LiveRecording => false, // Hidden by default in live mode
            SessionViewerMode::SessionReview => true,  // Shown by default in review mode
        };

        // Focus starts on the terminal when the task entry is hidden (live recording mode),
        // otherwise on the task entry (session review mode).
        let initial_focus = if task_entry_visible {
            SessionViewerFocusState::TaskEntry
        } else {
            SessionViewerFocusState::Terminal
        };

        // Leader fast path by default: the moments are the local recording's
        // snapshots and no RPCs are issued. The follower launch path swaps in an
        // `RpcMomentSource` via `set_moment_source`.
        let moment_source: Box<dyn MomentSource> =
            Box::new(LocalMomentSource::new(recording_terminal_state.clone()));

        Self {
            focus_element: initial_focus,
            theme,
            task_entry,
            status_bar: StatusBarViewModel {
                recording_status: "Ready".to_string(),
                duration: "00:00:00".to_string(),
                snapshot_count: 0,
                error_message: None,
                status_message: None,
                exit_confirmation_message: None,
            },
            recording_terminal_state,
            autocomplete: InlineAutocomplete::with_dependencies(autocomplete_dependencies.clone()),
            autocomplete_dependencies,
            terminal_cols,
            terminal_rows,
            exit_confirmation_armed: false,
            exit_requested: false,
            scroll_offset: LineIndex(0),
            auto_follow: true,
            auto_follow_suspended_by_wheel: false,
            prev_total_rows: 0,
            session_mode,
            task_entry_visible,
            search_state: None,
            current_snapshot_index: None,
            halts_prevented: 0,
            halts_leaves: Vec::new(),
            snapshot_footprint: SessionSnapshotFootprint::default(),
            fs_snapshots: Vec::new(),
            changes_modal: None,
            pending_nav: None,
            session_id: None,
            show_switch_affordance: false,
            switch_affordance_label: String::new(),
            switch_affordance_short: String::new(),
            fs_snapshot_mode: FsSnapshotMode::default(),
            status_row_inset: crate::view::status_bar::DEFAULT_STATUS_ROW_INSET,
            agent_screen_facts: &[],
            status_row_gutter_setting: crate::view::status_bar::GutterSetting::Auto,
            status_template: Default::default(),
            contributed_widgets: Default::default(),
            live_status: None,
            replay_leader: None,
            relay_notice: None,
            moment_notice: None,
            link_spans: Vec::new(),
            click_to_open_enabled: false,
            last_terminal_area: ratatui::layout::Rect::default(),
            last_scroll_top: 0,
            hover_cell: None,
            moment_source,
            earliest_buffered_byte: 0,
            pending_seek: None,
            scrub_grid: None,
            footer_context_percent: None,
            footer_cost: None,
            footer_model: None,
            switch_hidden_in_row: false,
            navigation_notice: None,
            launch_prompt_notice: None,
            status_shortcuts: crate::view::status_bar::StatusShortcuts::without_leader(
                crate::live_keys::primary_key_label(
                    &crate::Settings::default().keymap(),
                    KeyboardOperation::NewConversation,
                ),
            ),
            footer_runway: None,
            show_shortcut_help: false,
            moment_fs_correlation: Vec::new(),
        }
    }

    /// Install the snapshot-moment source used by scrubbing navigation
    /// (Session-Sharing M14). The `ah session view` follower launch path calls
    /// this with an [`crate::view_model::moment_source::RpcMomentSource`] built
    /// from the M13 moment-index RPC; the leader keeps the default
    /// [`LocalMomentSource`].
    pub fn set_moment_source(&mut self, source: Box<dyn MomentSource>) {
        self.moment_source = source;
    }

    /// Set the oldest PTY byte offset still held in the local passthrough
    /// scrollback (Session-Sharing M14). Scrubbing to a moment below this over a
    /// follower issues a pre-backlog seek RPC instead of clamping.
    pub fn set_earliest_buffered_byte(&mut self, byte: u64) {
        self.earliest_buffered_byte = byte;
    }

    /// Whether the viewer sources its moments from the follower RPC path
    /// (`true`) or the local leader recording (`false`). Explicit
    /// leader-vs-follower detection (Session-Sharing M14 deliverable 3).
    pub fn is_rpc_moment_source(&self) -> bool {
        self.moment_source.is_rpc()
    }

    /// The ordered scrubbing moments the navigation moves through. Leader: the
    /// local recording's `all_snapshots()`; follower: the M13 RPC index
    /// reconciled with any live markers (Session-Sharing M14).
    pub fn scrub_moments(&self) -> Vec<Snapshot> {
        self.moment_source.moments()
    }

    /// Drain a pending pre-backlog seek produced by scrubbing to a moment older
    /// than the buffered window (Session-Sharing M14). The event loop performs
    /// the M13 seek RPC for the returned moment and calls
    /// [`Self::apply_seeked_state`] with the result.
    pub fn take_pending_seek(&mut self) -> Option<Snapshot> {
        self.pending_seek.take()
    }

    /// Apply the terminal grid returned by a pre-backlog seek RPC
    /// (Session-Sharing M14): the viewer now shows recorded history fetched from
    /// the server. `None`/empty grids clear any prior scrub state.
    pub fn apply_seeked_state(&mut self, response: &ah_rest_api_contract::RecordingSeekResponse) {
        self.scrub_grid = response.grid.clone().filter(|g| !g.is_empty());
    }

    /// The rendered grid from the last pre-backlog seek, when the viewer is
    /// showing server-fetched history rather than the live buffer.
    pub fn scrub_grid(&self) -> Option<&[String]> {
        self.scrub_grid.as_deref()
    }

    // -- Session-Sharing M16: moment ↔ AgentHarborFS-snapshot correlation + seek control

    /// Install the per-moment AgentHarborFS filesystem-snapshot correlation from an
    /// M13 moment-index response (Session-Sharing M16). Only moments carrying a
    /// correlated `fs_snapshot_id` are retained; scrubbing to (or near) one of
    /// them then resolves the AgentHarborFS snapshot a follower can browse/diff.
    /// The follower launch path calls this alongside [`Self::set_moment_source`].
    pub fn set_moment_fs_correlation(
        &mut self,
        response: &ah_rest_api_contract::RecordingMomentIndexResponse,
    ) {
        self.moment_fs_correlation = response
            .moments
            .iter()
            .filter_map(|m| {
                m.fs_snapshot_id.as_ref().map(|id| MomentFsCorrelation {
                    anchor_byte: m.anchor_byte,
                    ts_ns: m.ts_ns,
                    fs_snapshot_id: id.clone(),
                })
            })
            .collect();
    }

    /// Whether any moment carries an AgentHarborFS filesystem-snapshot correlation.
    pub fn has_fs_correlation(&self) -> bool {
        !self.moment_fs_correlation.is_empty()
    }

    /// Resolve the AgentHarborFS filesystem-snapshot a follower should browse/diff for
    /// the terminal `moment` (Session-Sharing M16). Prefers an exact PTY-anchor
    /// correlation; otherwise falls back to the nearest correlated snapshot by
    /// byte anchor (then timestamp), so a moment without an exact FS correlation
    /// still resolves the closest filesystem state. `None` when there is no
    /// correlation at all (e.g. the leader path).
    pub fn resolve_fs_snapshot_for_moment(&self, moment: &Snapshot) -> Option<String> {
        if self.moment_fs_correlation.is_empty() {
            return None;
        }
        // Exact anchor correlation wins.
        if let Some(exact) =
            self.moment_fs_correlation.iter().find(|c| c.anchor_byte == moment.anchor_byte)
        {
            return Some(exact.fs_snapshot_id.clone());
        }
        // Otherwise the nearest by |anchor diff|, breaking ties by |ts diff|.
        self.moment_fs_correlation
            .iter()
            .min_by_key(|c| {
                (
                    c.anchor_byte.abs_diff(moment.anchor_byte),
                    c.ts_ns.abs_diff(moment.ts_ns),
                )
            })
            .map(|c| c.fs_snapshot_id.clone())
    }

    /// The AgentHarborFS filesystem-snapshot correlated with the moment the seek
    /// control is currently landed on (Session-Sharing M16), or `None` when no
    /// moment is selected / no correlation exists. This is the id a follower's
    /// tree-browse or `/diff` call targets for the current moment.
    pub fn current_fs_snapshot_id(&self) -> Option<String> {
        let index = self.current_snapshot_index?;
        let moments = self.scrub_moments();
        let moment = moments.get(index)?;
        self.resolve_fs_snapshot_for_moment(moment)
    }

    /// Session-Sharing M16 seek control (folds in the M4 "completed-view seek
    /// control"): move the timeline scrubber to moment `index` and land on it.
    ///
    /// This is the programmatic affordance behind the keyboard-driven follower
    /// scrubber. It works in both live-recording and session-review modes and
    /// updates the rendered view: over a follower it raises a pre-backlog seek
    /// (drained via [`Self::take_pending_seek`]) or scrolls in-buffer; over the
    /// leader it scrolls the local recording. Returns `true` when the scrubber
    /// moved to a real moment.
    pub fn seek_control_to_index(&mut self, index: usize) -> bool {
        let moments = self.scrub_moments();
        let Some(moment) = moments.get(index).cloned() else {
            return false;
        };
        // Make the scrubber usable without first arming the task-entry overlay,
        // so it is a real standalone seek control (the M4 completed-view case).
        if matches!(self.session_mode, SessionViewerMode::LiveRecording) && !self.task_entry_visible
        {
            self.show_task_entry_at_latest_snapshot();
        }
        self.current_snapshot_index = Some(index);
        self.update_task_entry_for_snapshot(&moment);
        self.land_on_moment(&moment);
        true
    }

    /// Session-Sharing M16 seek control: step the scrubber one moment towards
    /// the start of the timeline. Returns `true` when it moved.
    pub fn seek_control_backward(&mut self) -> bool {
        let moments = self.scrub_moments();
        if moments.is_empty() {
            return false;
        }
        let current = self.current_snapshot_index.unwrap_or(moments.len());
        let target = current.saturating_sub(1);
        if Some(target) == self.current_snapshot_index {
            return false;
        }
        self.seek_control_to_index(target)
    }

    /// Session-Sharing M16 seek control: step the scrubber one moment towards the
    /// live tail / end of the timeline. Returns `true` when it moved.
    pub fn seek_control_forward(&mut self) -> bool {
        let moments = self.scrub_moments();
        if moments.is_empty() {
            return false;
        }
        let last = moments.len().saturating_sub(1);
        let current = self.current_snapshot_index.unwrap_or(last);
        let target = (current + 1).min(last);
        if Some(target) == self.current_snapshot_index {
            return false;
        }
        self.seek_control_to_index(target)
    }

    /// Session-Sharing M16: the follower seek-control scrubber state for the
    /// timeline UI — the current position and total moment count, plus a compact
    /// label. `None` when there are no moments to scrub. Consumed by the viewer
    /// render to draw the timeline scrubber.
    pub fn seek_scrubber(&self) -> Option<SeekScrubber> {
        let total = self.scrub_moments().len();
        if total == 0 {
            return None;
        }
        Some(SeekScrubber {
            index: self.current_snapshot_index,
            total,
        })
    }

    /// Replace the terminal file-link source map (M5). Only `SPAN_TERMINAL`
    /// spans are retained (activity spans belong to the Agent Activity UI).
    pub fn set_link_spans(&mut self, spans: Vec<ah_rest_api_contract::LinkSpan>) {
        self.link_spans = spans
            .into_iter()
            .filter(|s| s.kind == ah_rest_api_contract::link_map::SPAN_TERMINAL)
            .collect();
    }

    /// The terminal link span under an absolute vt100 line + column, via the
    /// shared M4 hit-test. `None` when click-to-open is disabled or no link is
    /// there.
    pub fn terminal_link_at(&self, line: u32, col: u32) -> Option<&ah_rest_api_contract::LinkSpan> {
        if !self.click_to_open_enabled {
            return None;
        }
        ah_rest_api_contract::link_map::hit_test_terminal(&self.link_spans, line, col)
    }

    /// Map a mouse cell `(col, row)` to an absolute vt100 line + column within
    /// the last-rendered terminal area, or `None` when outside it.
    pub fn cell_to_terminal_pos(&self, col: u16, row: u16) -> Option<(u32, u32)> {
        let area = self.last_terminal_area;
        if area.width == 0
            || col < area.x
            || row < area.y
            || col >= area.x.saturating_add(area.width)
            || row >= area.y.saturating_add(area.height)
        {
            return None;
        }
        let abs_line = self.last_scroll_top as u32 + (row - area.y) as u32;
        let abs_col = (col - area.x) as u32;
        Some((abs_line, abs_col))
    }

    /// The display area columns: the agent's terminal gets the viewer's whole
    /// width. Nothing is drawn beside it (`specs/ah-agent-record.md` §6), so
    /// the recorder sizes the agent's PTY to this width.
    pub fn display_cols(&self) -> u16 {
        self.terminal_cols
    }

    /// Get the dimensions of the recorded terminal content
    pub fn recording_dims(&self) -> (u16, u16) {
        let state = self.recording_terminal_state.borrow();
        state.dimensions()
    }

    /// Calculate the display area rows: the terminal height minus the status
    /// bar and, while it is open, the task entry, which is drawn at the bottom
    /// of the pane for a selected moment too (`specs/ah-agent-record.md`
    /// §6.0.1).
    pub fn display_rows(&self) -> u16 {
        let mut rows = self.terminal_rows.saturating_sub(1); // status bar

        if self.task_entry_visible {
            rows = rows.saturating_sub(self.task_entry.full_height());
        }

        rows
    }

    /// Show the task entry UI
    pub fn show_task_entry(&mut self) {
        self.task_entry_visible = true;
    }

    /// Hide the task entry UI
    pub fn hide_task_entry(&mut self) {
        self.task_entry_visible = false;
    }

    /// Returns the currently active task entry overlay if visible
    pub fn task_entry_overlay(&self) -> Option<&TaskEntryViewModel> {
        self.task_entry_visible.then_some(&self.task_entry)
    }

    /// Returns the currently active task entry overlay mutably if visible
    pub fn task_entry_overlay_mut(&mut self) -> Option<&mut TaskEntryViewModel> {
        if self.task_entry_visible {
            Some(&mut self.task_entry)
        } else {
            None
        }
    }

    /// Replace the current task entry overlay and mark it visible
    pub fn set_task_entry_overlay(&mut self, task_entry: TaskEntryViewModel) {
        self.task_entry = task_entry;
        self.task_entry_visible = true;
    }

    /// Clear the task entry overlay contents without modifying the underlying model
    pub fn clear_task_entry_overlay(&mut self) {
        self.task_entry_visible = false;
        // The dropped-moment notice belongs to the jump that opened the
        // overlay; closing it (the recorder's `Esc`, a launched task) is the
        // next key.
        self.moment_notice = None;
    }

    /// Check if the session is in live recording mode
    pub fn is_live_recording(&self) -> bool {
        matches!(self.session_mode, SessionViewerMode::LiveRecording)
    }

    /// Check if the session is in review mode
    pub fn is_session_review(&self) -> bool {
        matches!(self.session_mode, SessionViewerMode::SessionReview)
    }

    /// Check whether a key event maps to a known keyboard operation in this viewer.
    /// Used by the record.rs event loop to avoid forwarding handled keys to the PTY.
    ///
    /// In LiveRecording mode, keys that the agent needs for interactive input (Up/Down
    /// for prompt history, Tab for completion) are NOT claimed — they pass through to
    /// the agent PTY instead.
    pub fn resolves_key(&self, key: &KeyEvent) -> bool {
        // While the recorded-changes modal is open it captures all input.
        if self.changes_modal.is_some() {
            return true;
        }

        let settings = crate::Settings::default();

        // `keys:show-recorded-changes` (Ctrl+Shift+S) and the three-line
        // scrolls (Ctrl+Up/Down, from tmux's mouse-wheel bindings) work
        // regardless of focus.
        if focus_independent_operation(&settings.keymap(), key).is_some() {
            return true;
        }

        // Check TERMINAL_NAVIGATION_MODE
        if let Some(op) = TERMINAL_NAVIGATION_MODE.resolve_key_to_operation(key, &settings) {
            if self.should_forward_to_agent(&op) {
                return false;
            }
            return true;
        }

        // Check DRAFT_TEXT_EDITING_MODE (only when task entry is focused)
        if self.focus_element == SessionViewerFocusState::TaskEntry
            && DRAFT_TEXT_EDITING_MODE.resolve_key_to_operation(key, &settings).is_some()
        {
            return true;
        }

        // Check SESSION_VIEWER_MODE
        if let Some(op) = SESSION_VIEWER_MODE.resolve_key_to_operation(key, &settings) {
            if self.new_conversation_is_typed(&op) {
                return false;
            }
            if self.should_forward_to_agent(&op) {
                return false;
            }
            return true;
        }

        false
    }

    /// Whether `operation` is New conversation's bare key where it is not
    /// ours: typed into the focused task entry, where it is a letter
    /// (operator decision Q3 of 2026-11-21: `n` "no text field focused"), or
    /// in the live recorder, where bare keys are the agent's and New
    /// conversation follows the leader.
    fn new_conversation_is_typed(&self, operation: &KeyboardOperation) -> bool {
        *operation == KeyboardOperation::NewConversation
            && (self.focus_element == SessionViewerFocusState::TaskEntry
                || self.session_mode == SessionViewerMode::LiveRecording)
    }

    /// Whether the given operation should be forwarded to the agent PTY rather than
    /// handled by the session viewer. True only in LiveRecording mode for keys the
    /// agent needs (Up/Down/Tab/Shift+Tab).
    fn should_forward_to_agent(&self, operation: &KeyboardOperation) -> bool {
        self.session_mode == SessionViewerMode::LiveRecording
            && AGENT_PTY_PASSTHROUGH_OPERATIONS.contains(operation)
    }

    /// Handle UI messages and return any domain messages that need processing
    pub fn update(&mut self, msg: SessionViewerMsg) -> Vec<super::Msg> {
        match msg {
            SessionViewerMsg::Key(key_event) => self.handle_key_event(key_event),
            SessionViewerMsg::MouseClick { column, row } => self.handle_mouse_click(column, row),
            SessionViewerMsg::MouseDown { .. } => {
                // Text selection start — placeholder for future implementation.
                vec![]
            }
            SessionViewerMsg::MouseDrag { .. } => {
                // Text selection extend — placeholder for future implementation.
                vec![]
            }
            SessionViewerMsg::MouseUp { .. } => {
                // Text selection finalize — placeholder for future implementation.
                vec![]
            }
            SessionViewerMsg::MouseScrollUp => self.handle_mouse_scroll_up(),
            SessionViewerMsg::MouseScrollDown => self.handle_mouse_scroll_down(),
            SessionViewerMsg::Tick => self.handle_tick(),
            SessionViewerMsg::Quit => {
                self.exit_requested = true;
                vec![super::Msg::Quit]
            }
        }
    }

    /// Handle keyboard events
    fn handle_key_event(&mut self, key: KeyEvent) -> Vec<super::Msg> {
        // The dropped-moment notice lasts until the next key; a key that jumps
        // to another moment sets it again if that moment has dropped off too.
        self.moment_notice = None;

        // The recorded-changes management modal captures all input while open.
        if self.changes_modal.is_some() {
            return self.handle_changes_modal_key(key);
        }

        // The `?` keyboard-shortcut help modal (shared with the Agent Activity
        // view). While open, any key dismisses it. When closed, `?` opens it —
        // unless the task entry is focused (where `?` is a literal character).
        if self.show_shortcut_help {
            self.show_shortcut_help = false;
            return vec![];
        }
        if matches!(key.code, KeyCode::Char('?'))
            && self.focus_element != SessionViewerFocusState::TaskEntry
        {
            self.show_shortcut_help = true;
            return vec![];
        }

        let settings = crate::Settings::default();

        // `keys:show-recorded-changes` (Ctrl+Shift+S) opens the recorded-changes
        // management modal, regardless of focus.
        let focus_independent = focus_independent_operation(&settings.keymap(), &key);
        if focus_independent == Some(KeyboardOperation::ShowRecordedChanges) {
            return self.run_operation(KeyboardOperation::ShowRecordedChanges);
        }

        // Clear exit confirmation on any non-ESC key
        if !matches!(key.code, KeyCode::Esc) {
            self.exit_confirmation_armed = false;
            self.status_bar.exit_confirmation_message = None;
        }

        // `keys:scroll-up-three-lines` / `keys:scroll-down-three-lines`
        // (Ctrl+Up/Down) → 3-line scroll, regardless of focus. Triggered by tmux
        // WheelUpPane/WheelDownPane bindings which send C-Up/C-Down to
        // alternate-screen panes (where tmux copy-mode has no scrollback buffer).
        // Ctrl+Shift+Up/Down stay snapshot navigation
        // (`focus_independent_operation`).
        if let Some(operation) = focus_independent {
            return self.run_operation(operation);
        }

        // Try terminal navigation operations first (always available, even when task entry is focused).
        // In LiveRecording mode, agent-passthrough keys (Up/Down) are skipped so they reach the PTY.
        if let Some(operation) = TERMINAL_NAVIGATION_MODE.resolve_key_to_operation(&key, &settings)
        {
            if self.should_forward_to_agent(&operation) {
                tracing::debug!(
                    "resolve_key_to_operation (TERMINAL_NAVIGATION): {:?} -> {:?} (forwarding to agent)",
                    key,
                    operation
                );
                // Fall through — key will be forwarded to agent PTY by caller
            } else {
                tracing::debug!(
                    "resolve_key_to_operation (TERMINAL_NAVIGATION): {:?} -> {:?}",
                    key,
                    operation
                );
                return self.handle_keyboard_operation(operation, &key);
            }
        }

        // Try task entry operations (when task entry is focused)
        if self.focus_element == SessionViewerFocusState::TaskEntry {
            if let Some(operation) =
                DRAFT_TEXT_EDITING_MODE.resolve_key_to_operation(&key, &settings)
            {
                tracing::debug!(
                    "resolve_key_to_operation (TASK_ENTRY): {:?} -> {:?}",
                    key,
                    operation
                );
                return self.handle_keyboard_operation(operation, &key);
            }
        }

        // Try session viewer operations.
        // In LiveRecording mode, agent-passthrough keys (Tab/Shift+Tab) are skipped.
        if let Some(operation) = SESSION_VIEWER_MODE
            .resolve_key_to_operation(&key, &settings)
            .filter(|operation| !self.new_conversation_is_typed(operation))
        {
            if self.should_forward_to_agent(&operation) {
                tracing::debug!(
                    "resolve_key_to_operation (SESSION_VIEWER): {:?} -> {:?} (forwarding to agent)",
                    key,
                    operation
                );
                // Fall through — key will be forwarded to agent PTY by caller
            } else {
                tracing::debug!(
                    "resolve_key_to_operation (SESSION_VIEWER): {:?} -> {:?}",
                    key,
                    operation
                );
                return self.handle_keyboard_operation(operation, &key);
            }
        }

        tracing::debug!("resolve_key_to_operation: {:?} -> None", key);

        // Key not handled by any input mode
        vec![]
    }

    /// Handle keyboard input while the recorded-changes management modal is open
    /// (`SNAPSHOT_MANAGEMENT_MODE`). Returns any domain messages to emit.
    ///
    /// Navigation moves the focused row, `activate-current-item` toggles the
    /// focused checkbox (or confirms a pending delete), and `dismiss-overlay`
    /// closes the modal (or cancels a pending delete). The actual reclaim REST
    /// call is issued by the event loop when this returns
    /// [`super::Msg`]-carried confirmation; the modal exposes the request via
    /// [`ChangesModalViewModel::reclaim_request`].
    fn handle_changes_modal_key(&mut self, key: KeyEvent) -> Vec<super::Msg> {
        let settings = crate::Settings::default();
        let operation = SNAPSHOT_MANAGEMENT_MODE.resolve_key_to_operation(&key, &settings);
        let Some(modal) = self.changes_modal.as_mut() else {
            return vec![];
        };
        match operation {
            Some(KeyboardOperation::NavigateUp) | Some(KeyboardOperation::MoveToPreviousLine) => {
                modal.move_up();
            }
            Some(KeyboardOperation::NavigateDown) | Some(KeyboardOperation::MoveToNextLine) => {
                modal.move_down();
            }
            Some(KeyboardOperation::ActivateCurrentItem) => {
                if modal.confirming {
                    // Confirm the destructive delete: surface the request so the
                    // event loop can call the REST reclaim endpoint.
                    return vec![];
                }
                modal.toggle_focused();
            }
            Some(KeyboardOperation::DismissOverlay) => {
                if modal.confirming {
                    modal.cancel_delete();
                } else {
                    self.close_changes_modal();
                }
            }
            _ => {}
        }
        vec![]
    }

    /// Handle a KeyboardOperation with the original KeyEvent context
    pub fn handle_keyboard_operation(
        &mut self,
        operation: KeyboardOperation,
        key: &KeyEvent,
    ) -> Vec<super::Msg> {
        // When the TaskEntry is focused, delegate handled keyboard operations to it
        if self.focus_element == SessionViewerFocusState::TaskEntry {
            // Check if this operation is handled by the task entry
            if DRAFT_TEXT_EDITING_MODE.handles_operation(&operation) {
                struct AutocompleteManagerImpl<'a> {
                    autocomplete: &'a mut InlineAutocomplete,
                    needs_redraw: &'a mut bool,
                }

                impl<'a> AutocompleteManager for AutocompleteManagerImpl<'a> {
                    fn show(&mut self, _prefix: &str) {
                        // The autocomplete shows itself automatically
                    }

                    fn hide(&mut self) {
                        self.autocomplete.close(&mut false);
                    }

                    fn after_textarea_change(&mut self, textarea: &tui_textarea::TextArea) {
                        self.autocomplete.after_textarea_change(textarea, self.needs_redraw);
                    }

                    fn set_needs_redraw(&mut self) {
                        *self.needs_redraw = true;
                    }
                }

                let _autocomplete_manager = AutocompleteManagerImpl {
                    autocomplete: &mut self.autocomplete,
                    needs_redraw: &mut false, // Recorder doesn't need redraw signals
                }; // unused: manager logic not required in recorder context
                match self.task_entry.handle_keyboard_operation(operation, key, &mut false) {
                    KeyboardOperationResult::Handled => {
                        // Operation was handled by task entry
                        return vec![];
                    }
                    KeyboardOperationResult::Bubble { .. } => {
                        // Let the operation continue bubbling to session viewer handlers
                    }
                    KeyboardOperationResult::TaskLaunched {
                        split_mode: _, // ignored in recorder continuation context
                        focus: _,      // ignored in recorder continuation context
                        starting_point,
                        working_copy_mode,
                    } => {
                        // Task was launched from session viewer
                        // If we have snapshot context, modify the launch parameters
                        let (final_starting_point, final_working_copy_mode) =
                            if let Some(snapshot_index) = self.current_snapshot_index {
                                // We're continuing from a snapshot, use FilesystemSnapshot starting point
                                let recording_state = self.recording_terminal_state.borrow();
                                let snapshots = recording_state.all_snapshots();
                                if let Some(snapshot) = snapshots.get(snapshot_index) {
                                    let snapshot_id =
                                        format!("snapshot_{}_{}", snapshot.line.0, snapshot.ts_ns);
                                    (
                                    Some(
                                        ah_core::task_manager::StartingPoint::FilesystemSnapshot {
                                            snapshot_id,
                                        },
                                    ),
                                    Some(ah_core::WorkingCopyMode::Isolated),
                                )
                                } else {
                                    (starting_point, working_copy_mode)
                                }
                            } else {
                                (starting_point, working_copy_mode)
                            };

                        // For now, we don't have a direct way to launch tasks from session viewer
                        // This would need to be integrated with the dashboard or have its own task manager
                        // For now, just mark as handled
                        tracing::info!(
                            "Task launched from session viewer with starting_point: {:?}, working_copy_mode: {:?}",
                            final_starting_point,
                            final_working_copy_mode
                        );
                        return vec![];
                    }
                    KeyboardOperationResult::NotHandled => {
                        // Operation not handled by task entry, continue with other handling
                    }
                }
            }
        }

        self.run_operation(operation)
    }

    /// Run a session-viewer command (scrolling, snapshot navigation, search,
    /// the instruction overlay, focus dashboard) on its own, without a key:
    /// the bare key's behaviour, also reached in the live recorder as the
    /// leader's follower or from its command palette
    /// (`specs/ah-agent-record.md` §6.0.5). Operations the viewer has no
    /// handling for do nothing.
    pub fn run_operation(&mut self, operation: KeyboardOperation) -> Vec<super::Msg> {
        // The live recorder runs its leader commands here without
        // `handle_key_event`; the dropped-moment notice lasts until the next
        // one, and a moment jump sets it again.
        self.moment_notice = None;
        match operation {
            KeyboardOperation::MoveToNextSnapshot | KeyboardOperation::MoveToNextLine => {
                debug!(operation = ?operation, "Resolved keyboard operation in session viewer");
                self.navigate_to_next_snapshot();
                return vec![];
            }
            KeyboardOperation::MoveToPreviousSnapshot => {
                debug!(operation = ?operation, "Resolved keyboard operation in session viewer");
                if matches!(self.session_mode, SessionViewerMode::LiveRecording)
                    && !self.task_entry_visible
                {
                    // First time: show task entry at latest snapshot
                    self.show_task_entry_at_latest_snapshot();
                } else {
                    // Subsequent times: navigate to previous snapshot
                    self.navigate_to_previous_snapshot();
                }
                return vec![];
            }
            KeyboardOperation::MoveToEndOfDocument => {
                debug!(operation = ?operation, "Resolved keyboard operation in session viewer");
                let viewport_height = self.display_rows() as usize;
                self.scroll_offset = LineIndex(self.total_rows().saturating_sub(viewport_height));
                self.auto_follow = true;
                self.auto_follow_suspended_by_wheel = false;
                return vec![];
            }
            KeyboardOperation::MoveToBeginningOfDocument => {
                debug!(operation = ?operation, "Resolved keyboard operation in session viewer");
                self.scroll_offset = LineIndex(self.first_held_line());
                self.auto_follow = false;
                self.auto_follow_suspended_by_wheel = false;
                return vec![];
            }
            KeyboardOperation::ScrollUpOneScreen => {
                let viewport_height = self.display_rows() as usize;
                // When auto-following (scrolled to bottom), compute current position from
                // total lines so we scroll up from the bottom, not from scroll_offset=0.
                let current_scroll = if self.auto_follow {
                    self.total_rows().saturating_sub(viewport_height)
                } else {
                    self.scroll_offset.as_usize()
                };
                self.scroll_offset = LineIndex(current_scroll.saturating_sub(viewport_height));
                self.auto_follow = false;
                self.auto_follow_suspended_by_wheel = false;
                // Clamp to valid content bounds to prevent overscroll when content
                // has shrunk (e.g. Codex full-screen redraws).
                self.clamp_scroll_offset();
                return vec![];
            }
            KeyboardOperation::ScrollDownOneScreen => {
                debug!(operation = ?operation, "Resolved keyboard operation in session viewer");
                let viewport_height = self.display_rows() as usize;
                self.scroll_offset =
                    LineIndex(self.scroll_offset.as_usize().saturating_add(viewport_height));
                let max_scroll = self.total_rows().saturating_sub(viewport_height);
                if self.scroll_offset.as_usize() >= max_scroll {
                    self.scroll_offset = LineIndex(max_scroll);
                    self.auto_follow = true;
                } else {
                    self.auto_follow = false;
                }
                self.auto_follow_suspended_by_wheel = false;
                return vec![];
            }
            KeyboardOperation::IncrementalSearchForward => {
                debug!(operation = ?operation, "Resolved keyboard operation in session viewer");
                self.start_search();
                return vec![];
            }
            KeyboardOperation::DismissOverlay => {
                debug!(operation = ?operation, "Resolved keyboard operation in session viewer");
                if self.task_entry_visible {
                    self.cancel_instruction_overlay();
                } else if self.exit_confirmation_armed {
                    // Second ESC - quit
                    self.exit_requested = true;
                    return vec![super::Msg::Quit];
                } else {
                    // First ESC - arm confirmation
                    self.exit_confirmation_armed = true;
                    self.status_bar.exit_confirmation_message =
                        Some("Press Esc again to quit".to_string());
                }
                return vec![];
            }
            KeyboardOperation::DraftNewTask | KeyboardOperation::NewConversation => {
                debug!(operation = ?operation, "Resolved keyboard operation in session viewer");
                if !self.task_entry_visible {
                    // Show task entry at latest snapshot for new draft
                    self.show_task_entry_at_latest_snapshot();
                }
                return vec![];
            }
            KeyboardOperation::FocusDashboard => {
                debug!(operation = ?operation, "FocusDashboard in session viewer — attempting tmux switch");
                switch_to_dashboard_window();
                return vec![];
            }
            KeyboardOperation::ShowRecordedChanges => {
                // Not offered in a session without snapshots (SVSB-AREQ1),
                // whichever path the command came by.
                if self.fs_snapshot_mode.records_changes() {
                    self.open_changes_modal();
                }
                return vec![];
            }
            KeyboardOperation::ScrollUpThreeLines => return self.handle_mouse_scroll_up(),
            KeyboardOperation::ScrollDownThreeLines => return self.handle_mouse_scroll_down(),
            _ => {}
        }

        // If we reach here, the operation wasn't handled
        vec![]
    }

    /// Handle mouse click events
    fn handle_mouse_click(&mut self, _column: u16, _row: u16) -> Vec<super::Msg> {
        // TODO: Implement mouse click handling for recorder interface
        vec![]
    }

    fn handle_mouse_scroll_up(&mut self) -> Vec<super::Msg> {
        self.moment_notice = None;
        // Scroll up by 3 lines (typical mouse wheel scroll amount)
        let viewport_height = self.display_rows() as usize;
        let total_lines = self.total_rows();

        // If currently auto-following, start from the bottom position
        let was_auto_following = self.auto_follow;
        let current_scroll = if was_auto_following {
            total_lines.saturating_sub(viewport_height)
        } else {
            self.scroll_offset.as_usize()
        };

        let new_scroll = current_scroll.saturating_sub(3);
        debug!(
            "Mouse scroll up: total_lines={}, viewport_height={}, current_scroll={}, new_scroll={}",
            total_lines, viewport_height, current_scroll, new_scroll
        );

        self.scroll_offset = LineIndex(new_scroll);
        self.auto_follow = false;
        // Mark wheel-detach only when we were previously auto-following. If the
        // user is already manually scrolled (auto_follow=false), wheel scrolling
        // should behave like an intentional browse and must not auto-snap them
        // back to bottom on the next content growth.
        if was_auto_following {
            self.auto_follow_suspended_by_wheel = true;
        }
        // Clamp to valid content bounds to prevent stale offsets when content
        // has shrunk (e.g. Codex full-screen redraws).
        self.clamp_scroll_offset();
        vec![]
    }

    fn handle_mouse_scroll_down(&mut self) -> Vec<super::Msg> {
        self.moment_notice = None;
        // Scroll down by 3 lines (typical mouse wheel scroll amount)
        let viewport_height = self.display_rows() as usize;

        // If currently auto-following, stay at bottom
        if self.auto_follow {
            return vec![];
        }

        self.scroll_offset = LineIndex(self.scroll_offset.as_usize().saturating_add(3));
        let max_scroll = self.total_rows().saturating_sub(viewport_height);
        if self.scroll_offset.as_usize() >= max_scroll {
            self.scroll_offset = LineIndex(max_scroll);
            self.auto_follow = true;
            self.auto_follow_suspended_by_wheel = false;
        }
        vec![]
    }

    /// Show task entry UI at the latest snapshot position (live mode)
    fn show_task_entry_at_latest_snapshot(&mut self) {
        // Session-Sharing M14: source the moments via the moment-source seam so
        // a follower shows the RPC index rather than the empty passthrough list.
        let snapshots = self.scrub_moments();
        let snapshot_info = snapshots.last().cloned().map(|snapshot| {
            let index = snapshots.len().saturating_sub(1);
            (snapshot, index)
        });

        if let Some((latest_snapshot, latest_index)) = snapshot_info {
            // Set the current snapshot index to the latest
            self.current_snapshot_index = Some(latest_index);

            // Create task entry at the snapshot position
            let instruction_text = Some(format!(
                "Continue from snapshot at line {}",
                latest_snapshot.line.0 + 1
            ));
            self.start_instruction_overlay("latest", instruction_text);

            // Scroll to make the snapshot visible (or seek if pre-backlog).
            self.land_on_moment(&latest_snapshot);
        }
    }

    /// Show task entry at a specific snapshot index (for testing)
    pub fn show_task_entry_at_snapshot_index(&mut self, snapshot_index: usize) {
        // Session-Sharing M14: source via the moment-source seam.
        let snapshots = self.scrub_moments();
        let snapshot_info = snapshots
            .get(snapshot_index)
            .cloned()
            .map(|snapshot| (snapshot, snapshot_index));

        if let Some((snapshot, index)) = snapshot_info {
            // Set the current snapshot index
            self.current_snapshot_index = Some(index);

            // Create task entry at the snapshot position
            let instruction_text = Some(format!(
                "Continue from snapshot at line {}",
                snapshot.line.0 + 1
            ));
            self.start_instruction_overlay("test", instruction_text);

            // Scroll to make the snapshot visible (or seek if pre-backlog).
            self.land_on_moment(&snapshot);
        }
    }

    /// Navigate to the next snapshot
    fn navigate_to_next_snapshot(&mut self) {
        if !self.task_entry_visible {
            return; // Only navigate if task entry is already shown
        }

        // Session-Sharing M14: the moments come from the moment source — the
        // local recording for the leader, the M13 RPC index for a follower.
        let all_snapshots = self.scrub_moments();

        if all_snapshots.is_empty() {
            return;
        }

        // Initialize current_snapshot_index to the latest snapshot if not set
        let current_index = self.current_snapshot_index.unwrap_or_else(|| {
            let latest_index = all_snapshots.len().saturating_sub(1);
            self.current_snapshot_index = Some(latest_index);
            latest_index
        });

        let next_index = (current_index + 1).min(all_snapshots.len().saturating_sub(1));

        if next_index != current_index {
            self.current_snapshot_index = Some(next_index);
            debug!(next_index = next_index, "Navigating to next snapshot");
            let snapshot = all_snapshots[next_index].clone();
            self.update_task_entry_for_snapshot(&snapshot);
            self.land_on_moment(&snapshot);
        }
    }

    /// Navigate to the previous snapshot
    fn navigate_to_previous_snapshot(&mut self) {
        if !self.task_entry_visible {
            return; // Only navigate if task entry is already shown
        }

        // Session-Sharing M14: moments sourced via the moment-source seam.
        let all_snapshots = self.scrub_moments();

        if all_snapshots.is_empty() {
            return;
        }

        // Initialize current_snapshot_index to the latest snapshot if not set
        let current_index = self.current_snapshot_index.unwrap_or_else(|| {
            let latest_index = all_snapshots.len().saturating_sub(1);
            self.current_snapshot_index = Some(latest_index);
            latest_index
        });

        let prev_index = current_index.saturating_sub(1);

        if prev_index != current_index {
            self.current_snapshot_index = Some(prev_index);
            let snapshot = all_snapshots[prev_index].clone();
            self.update_task_entry_for_snapshot(&snapshot);
            self.land_on_moment(&snapshot);
        }
    }

    /// Land on `moment` after scrubbing (Session-Sharing M14).
    ///
    /// Over a **follower** ([`MomentSource::is_rpc`]) a moment whose
    /// `anchor_byte` predates [`Self::earliest_buffered_byte`] is *not* in the
    /// local passthrough scrollback, so instead of clamping to the buffered
    /// window we schedule a pre-backlog seek: the event loop performs the M13
    /// seek RPC for [`Self::take_pending_seek`] and renders the returned state
    /// via [`Self::apply_seeked_state`]. Every other case (leader, or an
    /// in-buffer follower moment) is a local scroll with no round-trip.
    fn land_on_moment(&mut self, moment: &Snapshot) {
        if self.moment_source.is_rpc() && moment.anchor_byte < self.earliest_buffered_byte {
            self.pending_seek = Some(moment.clone());
            self.moment_notice = None;
        } else {
            self.scrub_grid = None;
            self.pending_seek = None;
            self.scroll_to_snapshot(moment);
            // A moment whose line has dropped off the top lands on the oldest
            // held line (`scroll_to_snapshot` clamps there); say so (§7.7).
            self.moment_notice =
                (moment.line.as_usize() < self.first_held_line()).then_some(DROPPED_MOMENT_NOTICE);
        }
    }

    /// Update the task entry instruction text for a snapshot
    fn update_task_entry_for_snapshot(&mut self, snapshot: &ah_recorder::Snapshot) {
        let instruction_text = format!("Continue from snapshot at line {}", snapshot.line.0 + 1);
        let bg_color = self.theme.bg;
        if let Some(task_entry) = self.task_entry_overlay_mut() {
            // Clear existing text and set new instruction
            task_entry.description = tui_textarea::TextArea::new(vec![instruction_text]);
            task_entry.description.set_style(ratatui::style::Style::default().bg(bg_color));
        }
    }

    /// Position the window on a snapshot: it ends at the snapshot's line, so
    /// that line, drawn as the branch point, sits right above the task entry
    /// at the bottom of the pane, with the output before it above
    /// (`specs/ah-agent-record.md` §6.0.1). A snapshot with less than a
    /// window of output before it leaves the window at the first held line.
    fn scroll_to_snapshot(&mut self, snapshot: &ah_recorder::Snapshot) {
        let viewport_height = self.display_rows() as usize;
        let target_line = snapshot.line.as_usize();
        let (min_scroll, max_scroll) = self.scroll_bounds(viewport_height);

        // A moment older than the oldest held line lands on the oldest held line.
        let target_scroll = (target_line + 1).saturating_sub(viewport_height);
        self.scroll_offset = LineIndex(target_scroll.clamp(min_scroll, max_scroll));
        self.auto_follow = false;
        self.auto_follow_suspended_by_wheel = false;
    }

    /// Handle periodic tick events
    fn handle_tick(&mut self) -> Vec<super::Msg> {
        // Update status bar with current recording duration
        // TODO: Implement duration tracking

        // Auto-follow if enabled
        if self.auto_follow {
            let viewport_height = self.display_rows() as usize;
            self.scroll_offset = LineIndex(self.total_rows().saturating_sub(viewport_height));
        }

        vec![]
    }

    /// Update recording status
    pub fn set_recording_status(&mut self, status: String) {
        self.status_bar.recording_status = status;
    }

    /// Update snapshot count
    pub fn set_snapshot_count(&mut self, count: usize) {
        self.status_bar.snapshot_count = count;
    }

    /// Set the prevented-halts count surfaced by the status-bar indicator.
    ///
    /// The only production caller is
    /// `SwitchableSession::feed_session_event`, forwarding the count the
    /// session's host published (`specs/Prevented-Halts-Metric.md`
    /// PHM-AREQ1). Nothing in this crate derives the number.
    pub fn set_halts_prevented(&mut self, count: usize) {
        self.halts_prevented = count;
    }

    /// Set the leaves of the published prevented-halts level, alongside
    /// [`Self::set_halts_prevented`] and from the same callers.
    pub fn set_halts_leaves(&mut self, leaves: Vec<ah_domain_types::PreventedHaltLeafCount>) {
        self.halts_leaves = leaves;
    }

    /// Context-window usage percentage for the unified footer, or `None` to hide
    /// `N% ctx` (no usage source attached). Set by the switchable session
    /// loop from the co-owned Agent Activity model's `N% ctx` (LRC-AREQ3).
    pub fn footer_context_percent(&self) -> Option<u8> {
        self.footer_context_percent
    }

    /// Set (or clear) the unified footer's context percentage.
    pub fn set_footer_context_percent(&mut self, pct: Option<u8>) {
        self.footer_context_percent = pct;
    }

    /// The cost and spending-rate segments, or `None` to hide them.
    pub fn footer_cost(&self) -> Option<&crate::view_model::context_breakdown::CostSegment> {
        self.footer_cost.as_ref()
    }

    /// Set (or clear) the cost and spending-rate segments.
    pub fn set_footer_cost(
        &mut self,
        cost: Option<crate::view_model::context_breakdown::CostSegment>,
    ) {
        self.footer_cost = cost;
    }

    /// The runway segment, or `None` to hide it.
    pub fn footer_runway(&self) -> Option<&crate::view_model::account_popup::RunwaySegment> {
        self.footer_runway.as_ref()
    }

    /// Set (or clear) the runway segment.
    pub fn set_footer_runway(
        &mut self,
        runway: Option<crate::view_model::account_popup::RunwaySegment>,
    ) {
        self.footer_runway = runway;
    }

    /// Whether the `?` shortcut-help modal is open.
    pub fn show_shortcut_help(&self) -> bool {
        self.show_shortcut_help
    }

    /// Adopt an aggregated snapshot disk footprint (drives the changes-recorded
    /// indicator and updates it live after a reclaim).
    pub fn set_snapshot_footprint(&mut self, footprint: SessionSnapshotFootprint) {
        self.snapshot_footprint = footprint;
    }

    /// Provide the per-snapshot detail used to populate the changes modal.
    pub fn set_fs_snapshots(&mut self, snapshots: Vec<SessionFsSnapshot>) {
        self.fs_snapshots = snapshots;
    }

    /// Number of recorded changes (filesystem snapshots) the session holds.
    ///
    /// Prefers the aggregated footprint (populated in review/REST-backed modes);
    /// falls back to the recorder's live snapshot list otherwise.
    pub fn changes_recorded(&self) -> usize {
        let recorder = self.recording_terminal_state.borrow().all_snapshots().len();
        (self.snapshot_footprint.snapshot_count as usize).max(recorder)
    }

    /// On-disk bytes the recorded changes consume.
    pub fn changes_disk_bytes(&self) -> u64 {
        self.snapshot_footprint.total_nominal_bytes
    }

    /// The absolute index of the oldest line still held in memory: the number
    /// of lines that have dropped off the top of the scrollback (0 until the
    /// scrollback cap is reached). No viewport may start above it.
    pub fn first_held_line(&self) -> usize {
        self.recording_terminal_state.borrow().first_line_index_in_memory().as_usize()
    }

    /// Whether the session takes filesystem snapshots (SVSB-AREQ1).
    pub fn fs_snapshot_mode(&self) -> FsSnapshotMode {
        self.fs_snapshot_mode
    }

    /// Set whether the session takes filesystem snapshots, from the
    /// `--fs-snapshots` selector its launch ran with. Without snapshots the
    /// status row shows no changes segment and `keys:show-recorded-changes`
    /// does nothing (SVSB-AREQ1).
    pub fn set_fs_snapshot_mode(&mut self, mode: FsSnapshotMode) {
        self.fs_snapshot_mode = mode;
    }

    /// The blank columns at the two ends of the status row (SVSB-AREQ5,
    /// § Gutters): the configured gutter, else the one measured from the
    /// agent's screen ([`ah_recorder::TerminalState::measured_gutter`]), else
    /// the gutter table's inset for the session's agent.
    pub fn status_row_gutter(&self) -> crate::view::status_bar::Gutter {
        crate::view::status_bar::resolve_status_row_gutter(
            self.status_row_gutter_setting,
            self.recording_terminal_state.borrow().measured_gutter(),
            self.status_row_inset,
        )
    }

    /// Set the gutter table's inset for the session's agent
    /// ([`crate::view::status_bar::status_row_inset`]), the status row's
    /// gutter until one is measured.
    pub fn set_status_row_inset(&mut self, inset: u16) {
        self.status_row_inset = inset;
    }

    /// Set the status-row facts the session's agent shows on its own screen
    /// (`specs/Agent-Capability-Model.md` ACM-AREQ2,
    /// [`crate::view::status_bar::agent_screen_facts`]): this native view's
    /// row leaves out their built-in widgets, whatever the template names
    /// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ16).
    pub fn set_agent_screen_facts(
        &mut self,
        facts: &'static [ah_scenario_format::agent_question::ScreenFact],
    ) {
        self.agent_screen_facts = facts;
    }

    /// Whether the session's agent shows the fact of the built-in widget
    /// `name` on its own screen (SVSB-AREQ16).
    pub fn agent_shows(&self, name: &str) -> bool {
        self.agent_screen_facts.iter().any(|fact| fact.widget_name() == name)
    }

    /// Apply the status row's configured layout (`tui.status-bar.template`,
    /// the native views' templates; SVSB-AREQ8, SVSB-AREQ15).
    /// The announcement of a rejected template survives setting the same
    /// layout again.
    pub fn set_status_bar_layout(&mut self, layout: crate::view::status_bar::StatusBarLayout) {
        if self.status_template.layout() != &layout {
            self.status_template = crate::view::status_bar::StatusTemplateState::new(layout);
        }
    }

    /// The status row's template state.
    pub fn status_template(&self) -> &crate::view::status_bar::StatusTemplateState {
        &self.status_template
    }

    /// The view the native status row is laid out for: the live recorder's
    /// while it carries the live status, else the post-record viewer's.
    pub fn status_view(&self) -> crate::view::status_bar::StatusView {
        if self.live_status.is_some() {
            crate::view::status_bar::StatusView::NativeLive
        } else {
            crate::view::status_bar::StatusView::PostRecord
        }
    }

    /// Set the contributed widgets the status row may show (SVSB-AREQ9).
    pub fn set_contributed_widgets(
        &mut self,
        widgets: crate::view_model::contributed_widgets::ContributedWidgets,
    ) {
        self.contributed_widgets = widgets;
    }

    /// The contributed widgets the status row may show.
    pub fn contributed_widgets(
        &self,
    ) -> &crate::view_model::contributed_widgets::ContributedWidgets {
        &self.contributed_widgets
    }

    /// Apply `tui.status-bar.gutter` ([`Self::status_row_gutter`]).
    pub fn set_status_row_gutter_setting(
        &mut self,
        setting: crate::view::status_bar::GutterSetting,
    ) {
        self.status_row_gutter_setting = setting;
    }

    /// Derive the render-ready status-bar indicators from model state: the
    /// halts-prevented count, and the changes-recorded count and disk with
    /// whether the session takes snapshots at all (SVSB-AREQ1). The row shows
    /// no scroll position (SVSB-AREQ2).
    pub fn status_bar_indicators(&self) -> SessionIndicatorsViewModel {
        SessionIndicatorsViewModel::derive(
            self.halts_prevented,
            self.changes_recorded(),
            self.changes_disk_bytes(),
            self.fs_snapshot_mode,
        )
        .with_halts_leaves(self.halts_leaves.clone())
    }

    /// Emit a deep-link into the Analytics session view, for a host that
    /// draws that view elsewhere (the dashboard's
    /// `ViewModel::activate_analytics_deeplink`). The recorder and the viewers
    /// draw their own instead (`specs/Session-Viewer-Status-Bar.md` § "Open
    /// analytics in the recorder and the viewers").
    pub fn activate_analytics_deeplink(&mut self) {
        self.pending_nav = Some(SessionViewerNavIntent::OpenAnalyticsForSession {
            session_id: self.session_id.clone(),
        });
    }

    /// Drain any pending deep-link navigation intent.
    pub fn take_pending_nav(&mut self) -> Option<SessionViewerNavIntent> {
        self.pending_nav.take()
    }

    /// Whether the recorded-changes management modal is currently open.
    pub fn changes_modal_open(&self) -> bool {
        self.changes_modal.is_some()
    }

    /// Open the recorded-changes management modal.
    ///
    /// Uses the per-snapshot detail supplied via [`set_fs_snapshots`] when
    /// available; otherwise synthesizes rows from the recorder's live snapshot
    /// list, pinning the active (latest) snapshot to protect time-travel.
    pub fn open_changes_modal(&mut self) {
        let modal = if !self.fs_snapshots.is_empty() {
            ChangesModalViewModel::from_snapshots(
                &self.fs_snapshots,
                self.snapshot_footprint.clone(),
            )
        } else {
            self.changes_modal_from_recorder()
        };
        self.changes_modal = Some(modal);
    }

    /// Close the recorded-changes management modal.
    pub fn close_changes_modal(&mut self) {
        self.changes_modal = None;
    }

    /// Apply the result of a REST reclaim call: update the open modal and the
    /// session footprint so the status-bar indicator updates live.
    pub fn apply_reclaim_response(&mut self, response: &ReclaimSessionFsSnapshotsResponse) {
        if let Some(modal) = self.changes_modal.as_mut() {
            modal.apply_reclaim_result(response);
        }
        self.snapshot_footprint = response.footprint.clone();
        // Drop reclaimed entries from the cached detail so a re-open is correct.
        let deleted: std::collections::HashSet<&str> =
            response.deleted.iter().map(String::as_str).collect();
        self.fs_snapshots.retain(|s| !deleted.contains(s.id.as_str()));
    }

    /// Build a changes modal from the recorder's live snapshot list. Byte
    /// attribution is unavailable here, so rows report `notReportable`; the
    /// latest snapshot is pinned as the active one.
    fn changes_modal_from_recorder(&self) -> ChangesModalViewModel {
        let recording_state = self.recording_terminal_state.borrow();
        let snapshots = recording_state.all_snapshots();
        let last_index = snapshots.len().saturating_sub(1);
        let rows = snapshots
            .iter()
            .enumerate()
            .map(|(idx, snapshot)| {
                let pinned = idx == last_index && !snapshots.is_empty();
                ChangesModalRow {
                    id: format!("snapshot_{}_{}", snapshot.line.0, snapshot.ts_ns),
                    time_label: format!("#{}", idx + 1),
                    label: format!("snapshot at line {}", snapshot.line.0 + 1),
                    nominal_bytes: 0,
                    reclaimable_bytes: None,
                    reportability: "notReportable".to_string(),
                    pinned,
                    pinned_reason: pinned.then(|| "activeSnapshot".to_string()),
                    selected: false,
                }
            })
            .collect();
        ChangesModalViewModel {
            rows,
            focus: 0,
            footprint: self.snapshot_footprint.clone(),
            confirming: false,
        }
    }

    /// Set error message
    pub fn set_error_message(&mut self, message: Option<String>) {
        self.status_bar.error_message = message;
    }

    /// The dropped-moment notice the status row shows after a moment jump
    /// landed on the oldest held line in place of a moment whose line has
    /// dropped off the scrollback (`specs/ah-agent-record.md` §7.7).
    pub fn moment_notice(&self) -> Option<&'static str> {
        self.moment_notice
    }

    /// Set status message
    pub fn set_status_message(&mut self, message: Option<String>) {
        self.status_bar.status_message = message;
    }

    /// Begin an incremental search session
    pub fn start_search(&mut self) {
        self.search_state = Some(SearchState {
            query: String::new(),
            cursor_pos: 0,
            results: Vec::new(),
            current_result: 0,
        });
    }

    /// Update the search query
    pub fn update_search(&mut self, query: String) {
        if let Some(ref mut search) = self.search_state {
            search.cursor_pos = query.len();
            search.query = query;
            // TODO: populate search.results by scanning terminal contents
            search.results.clear();
            search.current_result = 0;
        }
    }

    /// Move to the next search result when available
    pub fn next_search_result(&mut self) {
        if let Some(ref mut search) = self.search_state {
            if !search.results.is_empty() {
                search.current_result = (search.current_result + 1) % search.results.len();
            }
        }
    }

    /// Move to the previous search result when available
    pub fn prev_search_result(&mut self) {
        if let Some(ref mut search) = self.search_state {
            if !search.results.is_empty() {
                if search.current_result == 0 {
                    search.current_result = search.results.len() - 1;
                } else {
                    search.current_result -= 1;
                }
            }
        }
    }

    /// Exit the incremental search mode
    pub fn exit_search(&mut self) {
        self.search_state = None;
    }

    /// One past the absolute index of the newest terminal row, in the same
    /// numbering as [`Self::scroll_offset`]: the rows held in memory (padded up
    /// to the terminal height) after the rows that have dropped off the top.
    pub fn total_rows(&self) -> usize {
        let state = self.recording_terminal_state.borrow();
        let first_held = state.first_line_index_in_memory().as_usize();
        // For empty terminals, we conceptually have terminal_height worth of empty lines
        first_held + state.total_output_lines_in_memory().max(self.terminal_rows as usize)
    }

    /// The valid range of the absolute scroll offset for a `viewport`-tall
    /// window: from the oldest held line to the newest full window, which
    /// collapses to the oldest held line when the content fits on one screen.
    fn scroll_bounds(&self, viewport: usize) -> (usize, usize) {
        let state = self.recording_terminal_state.borrow();
        let first_held = state.first_line_index_in_memory().as_usize();
        let max_scroll = first_held + state.total_output_lines_in_memory().saturating_sub(viewport);
        (first_held, max_scroll)
    }

    /// Clamp `scroll_offset` to the valid range `[first_held_line, max_scroll]`.
    ///
    /// The maximum scroll position is the newest full window
    /// (`first_held_line + lines_in_memory - viewport_height`), and the
    /// minimum is the oldest line still held. This helper is called after
    /// every scroll-up operation and from `get_display_structure` to repair
    /// stale offsets caused by content shrinking (e.g. Codex full-screen
    /// redraws that reduce frame scrollback) or by lines dropping off the top
    /// of a full scrollback.
    fn clamp_scroll_offset(&mut self) {
        let (min_scroll, max_scroll) = self.scroll_bounds(self.display_rows() as usize);
        let clamped = self.scroll_offset.as_usize().clamp(min_scroll, max_scroll);
        if clamped != self.scroll_offset.as_usize() {
            self.scroll_offset = LineIndex(clamped);
        }
    }

    /// Start instruction overlay seeded with optional text
    pub fn start_instruction_overlay(&mut self, id_suffix: &str, text: Option<String>) {
        let task_entry = Self::build_task_entry_view_model(
            &self.autocomplete_dependencies,
            id_suffix,
            text,
            &self.theme,
        );
        self.set_task_entry_overlay(task_entry);
    }

    /// Cancel the current instruction overlay
    pub fn cancel_instruction_overlay(&mut self) {
        self.clear_task_entry_overlay();
    }

    /// Fetch current instruction text if overlay is visible
    pub fn instruction_text(&self) -> Option<String> {
        self.task_entry_overlay()
            .map(|entry| entry.description.lines().join("\n"))
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())
    }

    /// Get the display structure describing what should be shown.
    ///
    /// This method returns a DisplayStructure that describes the terminal lines of the session
    /// viewer's pane. The task entry is drawn at the bottom of the pane, below these lines, and
    /// `display_rows` leaves its rows out, so it is never placed between them:
    /// - `terminal_output`: The complete span of visible terminal lines
    /// - `before_task_entry`: The same lines, all of which are above the task entry
    /// - `task_entry_height`: Always 0 (no task entry between terminal lines)
    /// - `after_task_entry`: Always empty
    ///
    /// The total height of all spans is the display height.
    pub fn get_display_structure(&mut self) -> DisplayStructure {
        let viewport_height = self.display_rows() as usize;
        let (min_scroll, max_scroll) = self.scroll_bounds(viewport_height);

        let recording_state = self.recording_terminal_state.borrow();
        let total_lines_in_memory = recording_state.total_output_lines_in_memory();

        // Every line position below is absolute (`LineIndex`), the numbering
        // the view reads lines back in: the held lines start at `min_scroll`,
        // the number of lines that have dropped off the top of the scrollback.
        // Picking the window from the in-memory count instead froze the viewer
        // once the scrollback passed its cap, because that count stops growing
        // (`specs/ah-agent-record.md` §7.7).
        //
        // Total lines for display: use the actual content size, padded to fill
        // the viewport when content is shorter than one screen. Never inflate
        // beyond content bounds — the old formula
        //   (scroll_offset + viewport_height).max(total_lines_in_memory)
        // created phantom lines that caused overscroll.
        let total_lines = min_scroll + total_lines_in_memory.max(viewport_height);

        // Compute effective scroll offset, clamped to valid content bounds.
        // Also repair the stored scroll_offset when it has become stale due to
        // content shrinking (e.g. Codex full-screen redraws that reduce frame
        // scrollback) or lines dropping off the top. Without this, subsequent
        // scroll operations would start from the stale position and the
        // viewport would appear frozen.
        let effective_scroll_offset = if self.auto_follow && !self.task_entry_visible {
            // Auto-follow: show the last viewport_height lines
            total_lines.saturating_sub(viewport_height)
        } else {
            let clamped = self.scroll_offset.as_usize().clamp(min_scroll, max_scroll);
            if clamped != self.scroll_offset.as_usize() {
                self.scroll_offset = LineIndex(clamped);
            }
            clamped
        };

        // The terminal lines from `start` up to `end` (exclusive), or the empty
        // span when none fit (a zero-row viewport, or a task entry filling it).
        let span = |start: usize, end: usize| {
            if start < end {
                TerminalOutputSpan {
                    first_line: LineIndex(start),
                    last_line: LineIndex(end - 1),
                }
            } else {
                TerminalOutputSpan::empty()
            }
        };

        // The task entry is drawn at the bottom of the pane, below the
        // window, for a selected moment too (`specs/ah-agent-record.md`
        // §6.0.1): `display_rows` already leaves its rows out, and all the
        // terminal lines are before it.
        let start_line = effective_scroll_offset;
        let end_line = (start_line + viewport_height).min(total_lines);

        let structure = DisplayStructure {
            terminal_output: span(start_line, end_line),
            before_task_entry: span(start_line, end_line),
            task_entry_height: 0,
            after_task_entry: TerminalOutputSpan::empty(),
        };

        // Validate the structure
        self.validate_display_structure(&structure);

        structure
    }

    /// Validate that the display structure is correct
    fn validate_display_structure(&self, structure: &DisplayStructure) {
        let expected_viewport_height = self.display_rows() as usize;

        // Calculate total height from structure
        let before_height = structure.before_task_entry.len();
        let after_height = structure.after_task_entry.len();
        let total_height = before_height + structure.task_entry_height + after_height;

        // Validate that total height matches viewport height
        assert_eq!(
            total_height, expected_viewport_height,
            "Display structure height {} does not match viewport height {} - this would cause incorrect rendering",
            total_height, expected_viewport_height
        );

        // Validate that after_task_entry is empty when task entry is not visible
        if !self.task_entry_visible {
            assert!(
                structure.after_task_entry.is_empty(),
                "after_task_entry should be empty when task entry is not visible"
            );
        }
    }

    /// Handle keyboard input destined for the instruction overlay
    pub fn handle_instruction_key(&mut self, key: &KeyEvent) -> bool {
        if !self.task_entry_visible {
            return false;
        }
        // A key in the overlay is the next key for the dropped-moment notice;
        // its moment keys set it again if they land on a dropped moment.
        self.moment_notice = None;

        struct NoOpAutocompleteManager;
        impl AutocompleteManager for NoOpAutocompleteManager {
            fn show(&mut self, _prefix: &str) {}
            fn hide(&mut self) {}
            fn after_textarea_change(&mut self, _textarea: &tui_textarea::TextArea) {}
            fn set_needs_redraw(&mut self) {}
        }

        let settings = crate::Settings::default();

        // Check for session viewer selection operations (includes DismissOverlay, NewDraft)
        if let Some(operation) =
            minor_modes::SESSION_VIEWER_SELECTION_MODE.resolve_key_to_operation(key, &settings)
        {
            if matches!(operation, KeyboardOperation::DismissOverlay) {
                self.clear_task_entry_overlay();
                return true;
            }
            // Other selection operations are handled by the task entry itself
        }

        // Check for navigation operations (includes MoveToPrevious/MoveToNextSnapshot)
        if let Some(operation) = SESSION_VIEWER_MODE.resolve_key_to_operation(key, &settings) {
            // Handle Previous Snapshot key
            if matches!(operation, KeyboardOperation::MoveToPreviousSnapshot) {
                self.navigate_to_previous_snapshot();
                return true;
            }

            // Handle Next Snapshot key
            if matches!(operation, KeyboardOperation::MoveToNextSnapshot) {
                self.navigate_to_next_snapshot();
                return true;
            }

            if let Some(task_entry) = self.task_entry_overlay_mut() {
                let _autocomplete_manager = NoOpAutocompleteManager; // unused: overlay task_entry path does not need autocomplete manager
                let mut needs_redraw = false;
                match task_entry.handle_keyboard_operation(operation, key, &mut needs_redraw) {
                    KeyboardOperationResult::Handled => return true,
                    KeyboardOperationResult::Bubble { .. } => {}
                    KeyboardOperationResult::TaskLaunched { .. } => {
                        self.clear_task_entry_overlay();
                        return true;
                    }
                    KeyboardOperationResult::NotHandled => {}
                }
            }
        }

        if let Some(task_entry) = self.task_entry_overlay_mut() {
            if matches!(key.code, KeyCode::Char(_)) {
                task_entry.description.input(*key);
                return true;
            }
        }

        false
    }

    /// Scroll upwards by specified lines (show older content)
    pub fn scroll_up(&mut self, lines: usize) {
        self.scroll_offset = LineIndex(self.scroll_offset.as_usize().saturating_sub(lines));
        self.auto_follow = false;
        self.auto_follow_suspended_by_wheel = false;
        // Clamp to valid content bounds to prevent stale offsets when content
        // has shrunk (e.g. Codex full-screen redraws).
        self.clamp_scroll_offset();
    }

    /// Scroll downwards by specified lines (show newer content)
    pub fn scroll_down(&mut self, lines: usize, viewport_height: usize) {
        self.scroll_offset = LineIndex(self.scroll_offset.as_usize().saturating_add(lines));
        let max_scroll = self.total_rows().saturating_sub(viewport_height);
        if self.scroll_offset.as_usize() >= max_scroll {
            self.scroll_offset = LineIndex(max_scroll);
            self.auto_follow = true;
            self.auto_follow_suspended_by_wheel = false;
        } else {
            self.auto_follow = false;
            self.auto_follow_suspended_by_wheel = false;
        }
    }

    /// Scroll to the bottom of the buffer
    pub fn scroll_to_bottom(&mut self, viewport_height: usize) {
        self.scroll_offset = LineIndex(self.total_rows().saturating_sub(viewport_height));
        self.auto_follow = true;
        self.auto_follow_suspended_by_wheel = false;
    }

    /// When the user sends interactive input to the agent PTY while the viewer is scrolled away
    /// from the bottom, snap back to the live cursor/command line.
    ///
    /// TUIs like Codex and Claude Code often update the prompt in-place via cursor positioning,
    /// so `total_rows()` may not increase. Without this refocus, the user can type while scrolled
    /// up and never see their own input until they manually return to the bottom.
    pub fn refocus_on_agent_input(&mut self) {
        // Input written to the agent ends the dropped-moment notice: the user
        // has moved on, and the window is about to leave the oldest held line.
        self.moment_notice = None;
        if self.session_mode != SessionViewerMode::LiveRecording {
            return;
        }
        if self.task_entry_visible || self.search_state.is_some() {
            return;
        }

        let viewport_height = self.display_rows() as usize;
        self.scroll_to_bottom(viewport_height);
    }

    pub fn build_task_entry_view_model(
        deps: &Arc<AutocompleteDependencies>,
        id_suffix: &str,
        existing_instruction: Option<String>,
        theme: &Theme,
    ) -> TaskEntryViewModel {
        use tui_textarea::{CursorMove, TextArea};

        let mut textarea = TextArea::new(vec![existing_instruction.unwrap_or_default()]);
        textarea.set_style(Style::default().bg(theme.bg).remove_modifier(Modifier::UNDERLINED));
        textarea.set_cursor_line_style(Style::default());
        textarea.disable_cursor_rendering();
        textarea.move_cursor(CursorMove::End);

        let visible_lines = textarea
            .lines()
            .len()
            .max(crate::view_model::task_entry::MIN_TEXTAREA_VISIBLE_LINES);
        let height =
            crate::view_model::task_entry::TaskEntryViewModel::full_height_for_lines(visible_lines);

        TaskEntryViewModel {
            id: format!("instruction-{}", id_suffix),
            repository: String::new(),
            branch: String::new(),
            selected_agents: vec![],
            arena_mode_enabled: false,
            arena_mode_available: false,
            arena_opponent: None,
            created_at: Utc::now().to_rfc3339(),
            height,
            controls: TaskEntryControlsViewModel {
                repository_button: ButtonViewModel {
                    text: "Repository".to_string(),
                    is_focused: false,
                    style: ButtonStyle::Normal,
                },
                branch_button: ButtonViewModel {
                    text: "Branch".to_string(),
                    is_focused: false,
                    style: ButtonStyle::Normal,
                },
                model_button: ButtonViewModel {
                    text: "Model".to_string(),
                    is_focused: false,
                    style: ButtonStyle::Normal,
                },
                go_button: ButtonViewModel {
                    text: "Go".to_string(),
                    is_focused: false,
                    style: ButtonStyle::Normal,
                },
            },
            save_state: DraftSaveState::Unsaved,
            description: textarea,
            focus_element: crate::view_model::task_entry::CardFocusElement::TaskDescription,
            auto_save_timer: None,
            dirty_generation: 0,
            last_saved_generation: 0,
            pending_save_request_id: None,
            pending_save_invalidated: false,
            advanced_options: None, // No advanced options for session viewer
            repositories_enumerator: None,
            branches_enumerator: None,
            autocomplete: InlineAutocomplete::with_dependencies(deps.clone()),
            submission_state: crate::view_model::task_entry::SubmissionState::Idle,
            is_agent_processing: false,
            repository_id: None, // Session viewer instructions have no catalog link
            repository_catalog_missing: false, // N/A for session viewer
            // Branch enhancement metadata (Phase 4.5.7) - not applicable for session viewer
            branch_icon: crate::view_model::BranchIcon::default(),
            branch_state: crate::view_model::BranchState::default(),
            branch_ahead_behind: None,
            working_tree_dirty: false,
            branch_missing: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use ah_process_output::ReliableOutput;
    // Only the Unix-gated tmux tests below spawn external processes.
    #[cfg(unix)]
    use std::process::Command;

    /// Verifies the dashboard switch command resolves the target and performs
    /// `switch-client -c <client>` with an explicit client, which is required
    /// when the command is spawned from a child process of a tmux pane rather
    /// than from `run-shell`.
    ///
    /// This test creates a real tmux server on an isolated socket with two
    /// sessions ("dashboard" and "agent"), sets `@ah_dashboard_window`, and
    /// verifies that the shell command built by `build_dashboard_switch_command`
    /// resolves the correct target and includes explicit client discovery.
    // Unix-only: spawns a real `tmux` server (no Windows build) on an isolated
    // socket and runs the resolution command through `sh -c`; both `tmux` and
    // `sh`, plus the `/tmp` log path, are unavailable on Windows.
    #[cfg(unix)]
    #[test]
    fn dashboard_switch_command_resolves_target_and_uses_explicit_client() {
        let test_name = format!("ah_esc_test_{}", std::process::id());
        let socket = &test_name;
        let log_path = format!("/tmp/{test_name}.log");
        let mut log = std::fs::File::create(&log_path).expect("create log file");
        use std::io::Write;

        // Cleanup any stale server on this socket
        let _ = Command::new("tmux").args(["-L", socket, "kill-server"]).reliable_output();
        std::thread::sleep(std::time::Duration::from_millis(100));

        // Create dashboard session with a named window
        let status = Command::new("tmux")
            .args([
                "-L",
                socket,
                "new-session",
                "-d",
                "-s",
                "dashboard",
                "-n",
                "ah-dashboard",
                "sleep",
                "300",
            ])
            .status()
            .expect("create dashboard session");
        writeln!(log, "create dashboard session: {status}").ok();
        assert!(status.success(), "failed to create dashboard session");

        // Set @ah_dashboard_window at global scope (matches production install)
        let status = Command::new("tmux")
            .args([
                "-L",
                socket,
                "set-option",
                "-g",
                "@ah_dashboard_window",
                "dashboard:0",
            ])
            .status()
            .expect("set dashboard option");
        writeln!(log, "set @ah_dashboard_window: {status}").ok();
        assert!(status.success(), "failed to set @ah_dashboard_window");

        // Create agent session (separate session, like production)
        let status = Command::new("tmux")
            .args([
                "-L",
                socket,
                "new-session",
                "-d",
                "-s",
                "agent",
                "sleep",
                "300",
            ])
            .status()
            .expect("create agent session");
        writeln!(log, "create agent session: {status}").ok();
        assert!(status.success(), "failed to create agent session");

        // Build the command and verify the target resolution (step 1)
        let cmd = build_dashboard_switch_command(socket);

        // Verify the command string includes explicit client discovery
        assert!(
            cmd.contains("list-clients"),
            "command must use list-clients for explicit client discovery: {cmd}"
        );
        assert!(
            cmd.contains("#{pane_tty}:#{client_name}"),
            "command must attempt pane-tty to client matching before fallback: {cmd}"
        );
        assert!(
            cmd.contains("tty 2>/dev/null"),
            "command must derive pane tty from process context: {cmd}"
        );
        assert!(
            cmd.contains("$1==pane_tty"),
            "command must match list-clients pane_tty to current tty: {cmd}"
        );
        assert!(
            cmd.contains("switch-client -c"),
            "command must use switch-client -c for explicit client: {cmd}"
        );

        // Run just the target resolution part to verify it finds the dashboard.
        // Mirrors the global-first order in build_dashboard_switch_command().
        let target_cmd = format!(
            r#"target="$(tmux -L {socket} show-options -gv @ah_dashboard_window 2>/dev/null)"; if [ -z "$target" ]; then target="$(tmux -L {socket} show-options -v @ah_dashboard_window 2>/dev/null)"; fi; if [ -z "$target" ]; then target="$(tmux -L {socket} list-windows -a -F '#S:#I:#W' 2>/dev/null | awk -F: '$3=="ah-dashboard"{{print $1 ":" $2; exit}}')"; fi; echo "$target""#
        );
        let output = Command::new("sh")
            .arg("-c")
            .arg(&target_cmd)
            .reliable_output()
            .expect("run target resolution");
        let target = String::from_utf8_lossy(&output.stdout).trim().to_string();
        writeln!(log, "resolved target: '{target}'").ok();
        assert_eq!(
            target, "dashboard:0",
            "expected 'dashboard:0', got '{target}' (log: {log_path})"
        );

        // Verify list-clients works (no client attached in test, so empty)
        let clients_output = Command::new("tmux")
            .args(["-L", socket, "list-clients", "-F", "#{client_name}"])
            .reliable_output()
            .expect("list clients");
        let clients = String::from_utf8_lossy(&clients_output.stdout).trim().to_string();
        writeln!(log, "clients: '{clients}'").ok();
        // No attached client in headless test — the fallback (switch-client
        // without -c) should still be attempted.
        if clients.is_empty() {
            writeln!(
                log,
                "no attached client (expected in headless test); \
                 fallback path will be used"
            )
            .ok();
        }

        // Run the full command — switch-client will fail (no attached client)
        // but the command itself should not error (|| true / conditional)
        let full_output = Command::new("sh")
            .arg("-c")
            .arg(&cmd)
            .reliable_output()
            .expect("run full switch command");
        writeln!(
            log,
            "full command exit: {} stderr: {}",
            full_output.status,
            String::from_utf8_lossy(&full_output.stderr)
        )
        .ok();

        // Cleanup
        let _ = Command::new("tmux").args(["-L", socket, "kill-server"]).reliable_output();

        // Minimal success breadcrumb — the log file has full details.
        // (println! is disallowed by project clippy config)
        let _ = writeln!(log, "PASSED");
    }

    /// Regression test: a stale session-scoped `@ah_dashboard_window` left by a
    /// previous dashboard run must NOT override the correct global value.
    ///
    /// Scenario (matches the real bug):
    /// 1. First dashboard runs in session "old-dash", sets session + global option
    /// 2. Dashboard exits, tmux server persists, session-scoped option on "old-dash" remains
    /// 3. New dashboard runs in session "new-dash", sets global to "new-dash:0"
    ///    but the stale "old-dash" session still has its own value
    /// 4. F1 is pressed from a pane in "old-dash" → `show-options -v` reads from
    ///    "old-dash" and returns the stale value UNLESS global is queried first
    // Unix-only: spawns a real `tmux` server (no Windows build) on an isolated
    // socket and runs the resolution command through `sh -c`; both `tmux` and
    // `sh`, plus the `/tmp` log path, are unavailable on Windows.
    #[cfg(unix)]
    #[test]
    fn dashboard_switch_ignores_stale_session_option() {
        let test_name = format!("ah_stale_test_{}", std::process::id());
        let socket = &test_name;
        let log_path = format!("/tmp/{test_name}.log");
        let mut log = std::fs::File::create(&log_path).expect("create log file");
        use std::io::Write;

        // Cleanup any stale server
        let _ = Command::new("tmux").args(["-L", socket, "kill-server"]).reliable_output();
        std::thread::sleep(std::time::Duration::from_millis(100));

        // Step 1: Simulate first dashboard run in session "old-dash"
        let status = Command::new("tmux")
            .args([
                "-L",
                socket,
                "new-session",
                "-d",
                "-s",
                "old-dash",
                "sleep",
                "300",
            ])
            .status()
            .expect("create old-dash session");
        assert!(status.success(), "failed to create old-dash session");

        // Set session-scoped option on "old-dash" (simulates install_tmux_dashboard_shortcut)
        let status = Command::new("tmux")
            .args([
                "-L",
                socket,
                "set-option",
                "-t",
                "old-dash",
                "@ah_dashboard_window",
                "old-dash:0",
            ])
            .status()
            .expect("set stale session option");
        writeln!(log, "set stale session option on old-dash: {status}").ok();
        assert!(status.success());

        // Step 2: Simulate second (current) dashboard in session "new-dash"
        let status = Command::new("tmux")
            .args([
                "-L",
                socket,
                "new-session",
                "-d",
                "-s",
                "new-dash",
                "-n",
                "ah-dashboard",
                "sleep",
                "300",
            ])
            .status()
            .expect("create new-dash session");
        assert!(status.success(), "failed to create new-dash session");

        // Set GLOBAL option to the new dashboard (this is what current install does)
        let status = Command::new("tmux")
            .args([
                "-L",
                socket,
                "set-option",
                "-g",
                "@ah_dashboard_window",
                "new-dash:0",
            ])
            .status()
            .expect("set global option");
        writeln!(log, "set global option to new-dash:0: {status}").ok();
        assert!(status.success());

        // Verify the stale session-scoped option still exists on old-dash
        let stale_output = Command::new("tmux")
            .args([
                "-L",
                socket,
                "show-options",
                "-t",
                "old-dash",
                "-v",
                "@ah_dashboard_window",
            ])
            .reliable_output()
            .expect("query stale option");
        let stale_value = String::from_utf8_lossy(&stale_output.stdout).trim().to_string();
        writeln!(log, "stale session value on old-dash: '{stale_value}'").ok();
        assert_eq!(
            stale_value, "old-dash:0",
            "precondition: stale session option must exist (log: {log_path})"
        );

        // Step 3: Run the dashboard switch command's target resolution.
        // This must return "new-dash:0" (from global), NOT "old-dash:0" (from stale session).
        let target_cmd = format!(
            r#"target="$(tmux -L {socket} show-options -gv @ah_dashboard_window 2>/dev/null)"; if [ -z "$target" ]; then target="$(tmux -L {socket} show-options -v @ah_dashboard_window 2>/dev/null)"; fi; if [ -z "$target" ]; then target="$(tmux -L {socket} list-windows -a -F '#S:#I:#W' 2>/dev/null | awk -F: '$3=="ah-dashboard"{{print $1 ":" $2; exit}}')"; fi; echo "$target""#
        );
        let output = Command::new("sh")
            .arg("-c")
            .arg(&target_cmd)
            .reliable_output()
            .expect("run target resolution");
        let target = String::from_utf8_lossy(&output.stdout).trim().to_string();
        writeln!(log, "resolved target: '{target}'").ok();
        assert_eq!(
            target, "new-dash:0",
            "must resolve to current dashboard (global), not stale session value (log: {log_path})"
        );

        // Also verify build_dashboard_switch_command produces a command with global-first order
        let cmd = build_dashboard_switch_command(socket);
        let global_pos = cmd.find("show-options -gv").expect("must contain -gv query");
        let session_pos =
            cmd.find("show-options -v").expect("must contain -v query (session fallback)");
        assert!(
            global_pos < session_pos,
            "global query (-gv) must come before session query (-v) in the command \
             (global_pos={global_pos}, session_pos={session_pos}, log: {log_path})"
        );

        // Cleanup
        let _ = Command::new("tmux").args(["-L", socket, "kill-server"]).reliable_output();
        let _ = writeln!(log, "PASSED");
    }

    /// Verifies `build_dashboard_switch_command` produces a well-structured
    /// shell command with the expected 3-level target resolution fallback
    /// and explicit client discovery.
    ///
    /// This is a pure string-level test (no tmux server needed).
    #[test]
    fn dashboard_switch_command_structure() {
        use std::io::Write;

        let log_path = format!("/tmp/ah_cmd_structure_{}.log", std::process::id());
        let mut log = std::fs::File::create(&log_path).expect("create log file");

        let cmd = build_dashboard_switch_command("test-sock");

        writeln!(log, "command:\n{cmd}").ok();

        // 1. Socket name is interpolated correctly (no AHSOCK placeholder left).
        assert!(
            !cmd.contains("AHSOCK"),
            "socket placeholder must be replaced (log: {log_path})"
        );
        assert!(
            cmd.contains("test-sock"),
            "command must contain the socket name (log: {log_path})"
        );

        // 2. Three-level fallback order: global (-gv) → session (-v) → window scan.
        let global_pos = cmd
            .find("show-options -gv @ah_dashboard_window")
            .expect("must contain global option query");
        let session_pos = cmd
            .find("show-options -v @ah_dashboard_window")
            .expect("must contain session option query");
        let window_scan_pos =
            cmd.find("list-windows -a").expect("must contain window scan fallback");
        assert!(
            global_pos < session_pos,
            "global (-gv) must come before session (-v) (log: {log_path})"
        );
        assert!(
            session_pos < window_scan_pos,
            "session (-v) must come before window scan (log: {log_path})"
        );

        // 3. Client resolution via pane TTY.
        assert!(
            cmd.contains("pane_tty"),
            "must resolve client via pane TTY matching (log: {log_path})"
        );
        assert!(
            cmd.contains("list-clients"),
            "must list clients for explicit client discovery (log: {log_path})"
        );

        // 4. Uses switch-client with explicit -c flag.
        assert!(
            cmd.contains("switch-client -c"),
            "must use switch-client with explicit -c client (log: {log_path})"
        );

        // 5. Also has a bare switch-client fallback (no -c) when client
        //    discovery fails.
        let switch_with_c = cmd.find("switch-client -c").unwrap();
        let bare_switch_pos =
            cmd[switch_with_c + 1..].find("switch-client -t").map(|p| p + switch_with_c + 1);
        assert!(
            bare_switch_pos.is_some(),
            "must have a bare switch-client fallback (log: {log_path})"
        );

        writeln!(log, "PASSED").ok();
    }

    /// Verifies `switch_to_dashboard_window_sync` is a no-op when TMUX
    /// is not set (avoids spawning tmux commands outside tmux).
    #[test]
    fn sync_switch_is_noop_without_tmux_env() {
        use std::io::Write;

        let log_path = format!("/tmp/ah_sync_noop_{}.log", std::process::id());
        let mut log = std::fs::File::create(&log_path).expect("create log file");

        // Ensure TMUX is not set for this test. The function checks
        // `std::env::var_os("TMUX")` and returns early if absent.
        // We can't unset env vars safely in a multi-threaded test, but
        // the CI/test environment should not have TMUX set.
        if std::env::var_os("TMUX").is_some() {
            writeln!(log, "SKIPPED: TMUX is set in this environment").ok();
            return;
        }

        // Call should return without error (no tmux subprocess spawned).
        switch_to_dashboard_window_sync();

        writeln!(log, "PASSED: sync switch was no-op without TMUX").ok();
    }
}
