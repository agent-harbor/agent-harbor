// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Runtime switch between the native SessionViewer TUI and the Agent Activity UI
//! (Session-Viewer-UI-Extensions M2).
//!
//! The session viewer historically dispatched `AgentSessionUiMode` exactly once
//! when the loop was built (`run_session_viewer`). M2 turns that one-shot choice
//! into a *runtime* switch: a single outer loop co-owns **both** view models and
//! renders whichever is active, flipping between them without tearing down the
//! session. The hidden model keeps ingesting its source — the SessionViewer keeps
//! its vt100 [`TerminalState`] fed with PTY bytes, and the Agent Activity model
//! keeps folding [`ah_core::SessionEvent`]s — so switching in never loses data.
//!
//! This module holds the reusable, terminal-agnostic pieces so they can be unit
//! tested without a real TTY:
//! - [`ActiveUi`] and [`initial_active_ui`] — which view starts active.
//! - [`TerminalModes`] + [`reconfigure_terminal`] — the alternate-screen / mouse /
//!   bracketed-paste reconfiguration applied on each switch, idempotent and
//!   leak-free across repeated toggles.
//! - [`SwitchableSession`] — co-owns both models, renders the active one, resolves
//!   the toggle through both models' minor-mode tables, and forwards the footer
//!   hit-zone click.

use std::io;
use std::path::PathBuf;

use ah_domain_types::{AgentUiStyle, SplitMode};
use ah_mux_ah::overlay::{FloatingOverlay, centered_overlay_rect};
use ah_mux_ah::pane::AhPane;
use ah_rest_api_contract::{LinkSpan, LinkTarget};
use ratatui::Terminal;
use ratatui::backend::Backend;
use ratatui::crossterm::event::{KeyEvent, MouseEvent};
use ratatui::layout::{Position, Rect};

use crate::click_to_open::{self, EditorPlacement, OpenAction, OpenContext};
use crate::compositor::{ViewCompositor, ViewRef, ViewSwitcher};
pub use crate::live_keys::{CommandPalette, InboxSource, InboxStep, PaletteEntry};
use crate::live_keys::{
    INBOX_STEPS, LeaderForm, leader_followers_offering, live_status_shortcuts, session_commands,
};
use crate::live_mouse::AgentMouseTracking;
use crate::settings::{KeyboardOperation, Settings};
use crate::terminal::TerminalConfig;
use crate::theme::Theme;
use crate::view::HitTestRegistry;
use crate::view::agent_session_view::render_agent_session;
use crate::view::session_viewer::{apply_frame_cursor, render_session_viewer_frame};
use crate::view::status_popup::{
    PopupAction, PopupClickOutcome, PopupKeyOutcome, StatusPopup, StatusPopupKind, anchor_index_of,
    find_anchor, render_status_popup,
};
use crate::view_model::account_switch::{AccountSwitchFlow, FlowOutcome};
use crate::view_model::agent_session_model::{
    ACTIVITY_NAV_MODE, AgentSessionMouseAction, AgentSessionMsg, AgentSessionViewModel,
};
use crate::view_model::picker::PickerInput;
use crate::view_model::session_viewer_model::{
    SESSION_VIEWER_MODE, SessionViewerMouseAction, SessionViewerViewModel,
};
pub use crate::workspace_tools::{
    HostedTool, ToolOpened, ToolOpening, UnconfiguredWorkspaceTools, WorkspaceTool,
    WorkspaceToolError, WorkspaceTools,
};
use ah_mux_ah::cursor::{CursorShapeSync, FrameCursor, OverlayCursor};

/// Draw the account picker of **Switch Account** (SVSB-AREQ7) over the
/// account popup, when one is open, and keep the zones it reports for the
/// clicks. The flow first takes what the hub and the breakdown endpoint served
/// since the last frame, so the confirmation's cost is the current one.
fn render_account_switch(
    frame: &mut ratatui::Frame<'_>,
    flow: &mut Option<AccountSwitchFlow>,
    layout: &mut Option<crate::view::picker::PickerLayout>,
    usage: &crate::view_model::context_breakdown::SessionUsage,
    theme: &Theme,
) {
    let Some(flow) = flow.as_mut() else {
        *layout = None;
        return;
    };
    flow.sync(usage);
    let area = frame.area();
    *layout = Some(crate::view::picker::render_picker(
        frame,
        flow.picker(),
        area,
        crate::view::picker::PickerPlacement::Modal,
        theme,
    ));
}

/// Build the footer affordance label shown by the **native** SessionViewer —
/// clicking it (or pressing the bound key) flips to the Agent Activity UI. The
/// copy names the destination UI (the Agent Harbor Activity UI, "AH TUI") and is
/// prefixed with the dynamically-resolved key hint (e.g. `F4`) when a binding
/// exists. The status row sets it off from its neighbours
/// (`specs/Session-Viewer-Status-Bar.md` § Layout).
pub fn switch_label_to_activity(key: Option<&str>) -> String {
    match key {
        Some(k) => format!("{k} Switch to AH TUI"),
        None => "Switch to AH TUI".to_string(),
    }
}

/// The short form of the native view's switch affordance, `AH TUI`, which the
/// status row falls back to when it is too narrow for the full label
/// (`specs/Session-Viewer-Status-Bar.md` § "When the row is too narrow").
pub fn switch_label_to_activity_short() -> String {
    "AH TUI".to_string()
}

/// Encode a crossterm [`KeyEvent`] into the terminal byte sequence a PTY-based
/// agent expects on its stdin (Session-Sharing M12 interactive follower). Covers
/// printable characters, Ctrl+<letter> control codes, Enter/Tab/Backspace/Esc,
/// and the cursor/navigation keys via their ANSI escape sequences. Returns
/// `None` for keys with no meaningful byte encoding (e.g. bare modifier presses,
/// function keys we do not forward), so the caller can drop them.
pub fn encode_key_to_bytes(key: &KeyEvent) -> Option<Vec<u8>> {
    use ratatui::crossterm::event::{KeyCode, KeyModifiers};
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let mut out: Vec<u8> = Vec::new();
    match key.code {
        KeyCode::Char(c) => {
            if ctrl {
                // Map Ctrl+<letter> / Ctrl+<symbol> to its C0 control code.
                let upper = c.to_ascii_uppercase();
                let code = match upper {
                    '@'..='_' => (upper as u8) & 0x1f,
                    'a'..='z' => (upper as u8) & 0x1f,
                    ' ' => 0x00,
                    '?' => 0x7f,
                    _ => return None,
                };
                if alt {
                    out.push(0x1b);
                }
                out.push(code);
            } else {
                if alt {
                    out.push(0x1b);
                }
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
        KeyCode::Enter => out.push(b'\r'),
        KeyCode::Tab => out.push(b'\t'),
        KeyCode::BackTab => out.extend_from_slice(b"\x1b[Z"),
        KeyCode::Backspace => out.push(0x7f),
        KeyCode::Esc => out.push(0x1b),
        KeyCode::Up => out.extend_from_slice(b"\x1b[A"),
        KeyCode::Down => out.extend_from_slice(b"\x1b[B"),
        KeyCode::Right => out.extend_from_slice(b"\x1b[C"),
        KeyCode::Left => out.extend_from_slice(b"\x1b[D"),
        KeyCode::Home => out.extend_from_slice(b"\x1b[H"),
        KeyCode::End => out.extend_from_slice(b"\x1b[F"),
        KeyCode::Delete => out.extend_from_slice(b"\x1b[3~"),
        KeyCode::Insert => out.extend_from_slice(b"\x1b[2~"),
        _ => return None,
    }
    if out.is_empty() { None } else { Some(out) }
}

/// The Agent Activity view's header title for a session of `agent` (e.g.
/// `"Claude session"`), the same concise name the footer switch uses.
pub fn activity_title(agent: &str) -> String {
    format!("{agent} session")
}

/// Build the footer affordance label shown by the **Agent Activity** UI —
/// clicking it (or pressing the bound key) flips to the native third-party agent
/// TUI. The copy names the destination agent's TUI (e.g. `Codex`, `Claude Code`)
/// and is prefixed with the dynamically-resolved key hint when a binding exists.
/// Falls back to "Native" when the recorded agent's identity is unknown/generic.
pub fn switch_label_to_native(key: Option<&str>, agent: Option<&str>) -> String {
    let agent = agent.unwrap_or("Native");
    match key {
        Some(k) => format!("{k} Switch to {agent} TUI"),
        None => format!("Switch to {agent} TUI"),
    }
}

/// The short form of the Agent Activity view's switch affordance,
/// `<agent> TUI` (`Native TUI` when the agent is unknown), which the status
/// row falls back to when it is too narrow for the full label
/// (`specs/Session-Viewer-Status-Bar.md` § "When the row is too narrow").
pub fn switch_label_to_native_short(agent: Option<&str>) -> String {
    format!("{} TUI", agent.unwrap_or("Native"))
}

/// Build the **passive**, non-interactive footer label shown by the Agent
/// Activity UI in structured-only ACP sessions (no native view, so no switch
/// affordance). It identifies the bridged ACP agent — formatted `<Agent> (ACP)`,
/// like the switch labels without padding of its own — and is informational
/// only: it registers no hit zone and clicking it does nothing.
pub fn acp_info_label(name: &str) -> String {
    format!("{name} (ACP)")
}

/// Which of the two co-owned UIs is currently rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveUi {
    /// The native vt100 SessionViewer.
    Native,
    /// The structured Agent Activity timeline.
    Activity,
}

impl ActiveUi {
    /// The other UI — a runtime toggle always makes the hidden view reachable.
    pub fn toggled(self) -> Self {
        match self {
            ActiveUi::Native => ActiveUi::Activity,
            ActiveUi::Activity => ActiveUi::Native,
        }
    }

    pub fn is_native(self) -> bool {
        matches!(self, ActiveUi::Native)
    }

    pub fn is_activity(self) -> bool {
        matches!(self, ActiveUi::Activity)
    }
}

impl From<AgentUiStyle> for ActiveUi {
    fn from(style: AgentUiStyle) -> Self {
        match style {
            AgentUiStyle::Ah => ActiveUi::Activity,
            AgentUiStyle::Native => ActiveUi::Native,
        }
    }
}

/// Resolve the **initial** active UI (both remain reachable at runtime).
///
/// Precedence (highest first):
/// 1. `--agent-activity-ui` boolean flag (`activity_flag`) — an explicit request
///    for the Agent Activity UI selects it as the initial view.
/// 2. `--agent-ui-style` (`ui_style`) — `ah` ⇒ Activity, `native` ⇒ Native.
/// 3. The configured `agent-ui-style` string (`config_style`).
/// 4. Default: the native SessionViewer.
///
/// This only chooses the *starting* view; the [`ActiveUi::toggled`] path keeps
/// the other one reachable at run time.
pub fn initial_active_ui(
    activity_flag: bool,
    ui_style: Option<AgentUiStyle>,
    config_style: Option<&str>,
) -> ActiveUi {
    if activity_flag {
        return ActiveUi::Activity;
    }
    if let Some(style) = ui_style {
        return ActiveUi::from(style);
    }
    if let Some(cfg) = config_style {
        if let Ok(style) = cfg.parse::<AgentUiStyle>() {
            return ActiveUi::from(style);
        }
    }
    ActiveUi::Native
}

/// The set of terminal modes the two UIs may differ on. The native viewer and
/// the Agent Activity UI can require different [`TerminalConfig`]s (e.g. the
/// activity playback keeps native scrollback/selection by *not* entering the
/// alternate screen). We track exactly these three so a switch reconfigures the
/// minimum and repeated toggles never leak a mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalModes {
    pub alternate_screen: bool,
    pub mouse_capture: bool,
    pub bracketed_paste: bool,
}

impl TerminalModes {
    pub fn from_config(config: &TerminalConfig) -> Self {
        Self {
            alternate_screen: config.alternate_screen,
            mouse_capture: config.mouse_capture,
            bracketed_paste: config.bracketed_paste,
        }
    }

    pub const fn all_off() -> Self {
        Self {
            alternate_screen: false,
            mouse_capture: false,
            bracketed_paste: false,
        }
    }

    /// Whether any tracked mode is still enabled — used by tests to assert no
    /// leaked alternate-screen/mouse-capture state.
    pub fn any_on(&self) -> bool {
        self.alternate_screen || self.mouse_capture || self.bracketed_paste
    }
}

/// The seam through which a terminal switch applies mode changes. The real
/// implementation ([`CrosstermModeSwitch`]) drives crossterm and keeps the
/// global cleanup bookkeeping in sync; tests substitute a recording double to
/// assert idempotent, leak-free reconfiguration without a TTY.
pub trait TerminalModeSwitch {
    fn set_alternate_screen(&mut self, on: bool) -> io::Result<()>;
    fn set_mouse_capture(&mut self, on: bool) -> io::Result<()>;
    fn set_bracketed_paste(&mut self, on: bool) -> io::Result<()>;
}

/// Apply only the *differences* between `current` and `target`, updating
/// `current` in place. Applying twice with the same target is a no-op (nothing
/// differs), which is what keeps repeated toggles from leaking modes.
pub fn reconfigure_terminal(
    switch: &mut dyn TerminalModeSwitch,
    current: &mut TerminalModes,
    target: &TerminalModes,
) -> io::Result<()> {
    if current.alternate_screen != target.alternate_screen {
        switch.set_alternate_screen(target.alternate_screen)?;
        current.alternate_screen = target.alternate_screen;
    }
    if current.mouse_capture != target.mouse_capture {
        switch.set_mouse_capture(target.mouse_capture)?;
        current.mouse_capture = target.mouse_capture;
    }
    if current.bracketed_paste != target.bracketed_paste {
        switch.set_bracketed_paste(target.bracketed_paste)?;
        current.bracketed_paste = target.bracketed_paste;
    }
    Ok(())
}

/// The production [`TerminalModeSwitch`] — drives crossterm through the shared
/// `terminal` module helpers so the global cleanup bookkeeping stays correct and
/// `cleanup_terminal()` restores exactly what is still on at exit.
pub struct CrosstermModeSwitch;

impl TerminalModeSwitch for CrosstermModeSwitch {
    fn set_alternate_screen(&mut self, on: bool) -> io::Result<()> {
        crate::terminal::set_alternate_screen_enabled(on)
            .map_err(|e| io::Error::other(e.to_string()))
    }

    fn set_mouse_capture(&mut self, on: bool) -> io::Result<()> {
        crate::terminal::set_mouse_capture_enabled(on).map_err(|e| io::Error::other(e.to_string()))
    }

    fn set_bracketed_paste(&mut self, on: bool) -> io::Result<()> {
        crate::terminal::set_bracketed_paste_enabled(on)
            .map_err(|e| io::Error::other(e.to_string()))
    }
}

/// A [`TerminalModeSwitch`] that writes the mode changes to `out` instead of
/// stdout, with the same bookkeeping as [`CrosstermModeSwitch`]. The live
/// recorder passes its queued terminal output (`crate::live_relay`), so a
/// switch lands in order with the frames queued around it and never blocks
/// the relay on a terminal that stops draining.
pub struct WriterModeSwitch<'a, W: io::Write>(pub &'a mut W);

impl<W: io::Write> TerminalModeSwitch for WriterModeSwitch<'_, W> {
    fn set_alternate_screen(&mut self, on: bool) -> io::Result<()> {
        crate::terminal::set_alternate_screen_enabled_on(self.0, on)
            .map_err(|e| io::Error::other(e.to_string()))
    }

    fn set_mouse_capture(&mut self, on: bool) -> io::Result<()> {
        crate::terminal::set_mouse_capture_enabled_on(self.0, on)
            .map_err(|e| io::Error::other(e.to_string()))
    }

    fn set_bracketed_paste(&mut self, on: bool) -> io::Result<()> {
        crate::terminal::set_bracketed_paste_enabled_on(self.0, on)
            .map_err(|e| io::Error::other(e.to_string()))
    }
}

/// Outcome of dispatching a key through [`SwitchableSession::handle_key`].
#[derive(Debug)]
pub enum SwitchKeyOutcome {
    /// The key was the toggle binding; the active UI flipped and the terminal
    /// was reconfigured.
    Toggled,
    /// The key was forwarded to the Agent Activity model, which produced a
    /// message the outer loop should act on (quit, task entry, sudo, …).
    Activity(AgentSessionMsg),
    /// The native SessionViewer handled the key with the given result.
    Native(NativeKeyOutcome),
    /// The key drove the M3 view-composition layer (view switcher / follower
    /// pane / overlay dismissal); the outer loop should just redraw.
    Composited,
    /// No handler consumed the key.
    Ignored,
}

/// Result of the native SessionViewer's minimal key handling inside the
/// switchable loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeKeyOutcome {
    Quit,
    Redraw,
    None,
}

/// Outcome of the live recorder's key router, [`SwitchableSession::handle_live_key`]
/// (`specs/ah-agent-record.md` §6.0.5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveKeyOutcome {
    /// Write these bytes to the agent's PTY.
    Forward(Vec<u8>),
    /// Native ⇄ Agent Activity flipped.
    Toggled,
    /// An Agent Harbor command the recorder loop performs (close session,
    /// focus dashboard, scrolling, search, ...), reached by leader + key or
    /// from the palette. Session-viewer commands run through
    /// [`SessionViewerViewModel::run_operation`].
    Operation(KeyboardOperation),
    /// Inbox navigation ran on the attached source (no leader needed).
    Inbox(InboxStep),
    /// The key drove the Agent Activity view.
    Activity(AgentSessionMsg),
    /// The recorder took the key and nothing else happens: the leader
    /// itself, Esc in leader mode, a discarded follower, palette editing.
    Consumed,
}

/// Outcome of the live recorder's mouse router,
/// [`SwitchableSession::handle_live_mouse`] (§6.0.5 LRK-AREQ8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveMouseOutcome {
    /// Write these bytes (the event re-encoded for the agent) to its PTY.
    Forward(Vec<u8>),
    /// The Agent Activity view's click produced a message.
    Activity(AgentSessionMsg),
    /// Agent Harbor took the event (status row, palette, Activity view).
    Consumed,
    /// A native-view event outside the agent's terminal and the status row,
    /// or one the agent does not track; the recorder ignores it.
    Native,
}

/// Outcome of dispatching a mouse click through [`SwitchableSession::handle_mouse_click`].
#[derive(Debug)]
pub enum SwitchMouseOutcome {
    Toggled,
    Activity(Option<AgentSessionMsg>),
    Native,
    /// A click on the status-bar view-switcher zone opened its sub-menu popup
    /// (M3); the outer loop should redraw.
    Composited,
    Ignored,
}

/// The scope key a session host's own analytics fold files the session
/// under. The host shows one session, so the key only has to be the same for
/// the fold and the view built from it; no other session shares the store.
pub(crate) const HOSTED_SESSION_SCOPE: &str = "hosted-session";

/// The id a session host's analytics fold files the session under: the id the
/// recording names, else the one the host was told, else
/// [`HOSTED_SESSION_SCOPE`].
pub(crate) fn hosted_fold_id(recorded: Option<&str>, viewed: Option<&str>) -> String {
    recorded
        .or(viewed)
        .filter(|id| !id.is_empty())
        .unwrap_or(HOSTED_SESSION_SCOPE)
        .to_string()
}

/// Co-owns both view models and drives the runtime switch between them.
///
/// The struct is deliberately terminal-agnostic: rendering targets any
/// [`Backend`] (a real crossterm terminal in production, a `TestBackend` in
/// tests) and terminal reconfiguration goes through the injected
/// [`TerminalModeSwitch`], so the whole switch behaviour is exercised headlessly.
pub struct SwitchableSession {
    active: ActiveUi,
    native: SessionViewerViewModel,
    activity: AgentSessionViewModel,
    native_config: TerminalConfig,
    activity_config: TerminalConfig,
    modes: TerminalModes,
    settings: Settings,
    theme: Theme,
    native_reg: HitTestRegistry<SessionViewerMouseAction>,
    activity_reg: HitTestRegistry<AgentSessionMouseAction>,
    /// The consolidated view-composition layer (M3): hosts in-viewer splits,
    /// full-screen views, follower panes, and floating overlays, all composed
    /// from `ah-mux-ah` building blocks.
    compositor: ViewCompositor,
    /// The status-bar view switcher (M3) — generalizes the Native ⇄ Activity
    /// toggle into a cycle/select over all session views and opened files.
    switcher: ViewSwitcher,
    /// The frame area from the most recent [`render`](Self::render), used to
    /// anchor the switcher sub-menu popup.
    last_area: Rect,
    /// The clickable status-bar view-switcher zone from the most recent render
    /// (only present when the switcher has grown past the two primary views).
    switcher_zone: Option<Rect>,
    /// The id of the currently-hosted tool-execution follower pane, if any
    /// (`show-sandbox-execution`); `None` when no follower is open.
    follower_view_id: Option<String>,
    /// Monotonic counter so successive follower panes get distinct ids.
    follower_seq: u32,
    /// Split mode used when hosting the follower pane (from config).
    follower_split_mode: SplitMode,
    /// The outer/new-pane multiplexer backend chosen by
    /// [`ah_mux::select_backend`] (M3): an already-active external mux, else the
    /// configured `terminal-multiplexer`, else the built-in `ah`. Governs only
    /// where **new top-level panes/windows** would be launched; the viewer's own
    /// internal splits/overlays always compose from `ah-mux-ah`.
    outer_backend: String,

    // ── M5: click-to-open-file ───────────────────────────────────────────
    /// Master toggle (`session-viewer.click-to-open`).
    click_to_open: bool,
    /// In-viewer layout for opened files (`session-viewer.file-open-split-mode`).
    file_open_split_mode: SplitMode,
    /// Editor placement under an external multiplexer (`editor.placement`).
    editor_placement: EditorPlacement,
    /// Editor command template (`editor.open-command`; empty ⇒ derive from
    /// `editor_program`).
    editor_open_command: String,
    /// Editor program (`editor`).
    editor_program: String,
    /// Workspace root, used to read opened files for the in-viewer view.
    workspace_root: Option<PathBuf>,
    /// Active disambiguation popup state, when one is shown.
    disambig: Option<DisambigState>,
    /// Monotonic counter so successive opened-file views get distinct ids.
    file_open_seq: u32,
    /// The most recent open action taken (for tests / diagnostics).
    last_open: Option<LastOpen>,
    /// A pending external-mux editor launch the outer loop should dispatch (kept
    /// out of this struct so it stays side-effect free and unit-testable).
    pending_external_open: Option<ExternalOpen>,

    /// Display name of the third-party agent this session is recording (e.g.
    /// "Codex", "Claude Code"), used to name the destination TUI in the Activity
    /// view's footer switch affordance. `None` when the agent identity is
    /// unknown/generic — the label then falls back to "Switch to Native TUI".
    agent_display_name: Option<String>,

    /// Whether this session actually has a native third-party TUI to switch to.
    /// The record/replay path seeds the native vt100 SessionViewer from a recorded
    /// terminal dump (`native_terminal_seed.is_some()`) — for those sessions the
    /// runtime switch affordance + toggle are offered. Structured-only sessions
    /// (e.g. the ACP interactive path, which seeds nothing and never feeds the
    /// native view) have `false` here: no switch affordance is drawn on either
    /// view, the F4 toggle / footer-click `SwitchUi` is inert, and the status-bar
    /// view switcher omits the empty native entry so the user can never land on it.
    has_native_view: bool,

    /// Live-follower keystroke sink (Session-Sharing M12 / `ah session view`).
    /// When `Some`, this session is attached to a live recorder session socket
    /// through an in-process follower: while the native SessionViewer is active,
    /// keys are encoded to terminal bytes and forwarded here (→ the follower's
    /// `FollowerToServer::Keystrokes` writer → the remote agent's PTY). Local
    /// history navigation (PageUp/PageDown) and the detach binding are kept out
    /// of the forward path. `None` for pure replay / local sessions, where
    /// `handle_native_key` keeps its scroll-only behaviour.
    keystroke_tx: Option<tokio::sync::mpsc::UnboundedSender<Vec<u8>>>,

    /// Display name of the bridged ACP agent for structured-only sessions (e.g.
    /// "Codex", "Claude"). When set (and there is no native view), the Activity
    /// footer's right slot shows the passive ` <Agent> (ACP) ` label
    /// ([`acp_info_label`]) in place of the switch affordance. `None` for
    /// record/replay sessions, which draw the switch affordance instead.
    acp_agent_name: Option<String>,

    /// Set when a switch moved between the alternate and the primary screen,
    /// until the outer loop takes it ([`Self::take_screen_switched`]) and
    /// clears the terminal so the next frame is drawn whole on the new screen.
    screen_switched: bool,

    // ── The live recorder's leader key (`specs/ah-agent-record.md` §6.0.5) ──
    /// Whether this is the live recorder's session
    /// ([`Self::for_live_recording`]): its native view gives every key to the
    /// agent except the leader and what follows it.
    live: bool,
    /// Leader mode: the next key press is a follower (LRK-AREQ3).
    leader_pending: bool,
    /// How the status row and the palette name the leader in this host
    /// (LRK-AREQ2); the recorder sets it from the terminal it runs in.
    leader_form: LeaderForm,
    /// Whether the session runs inside Agent Harbor's own multiplexer, the
    /// one New conversation opens its session in: with the session's
    /// snapshots, what decides whether New conversation is offered
    /// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ18). The live recorder
    /// sets it from `$TMUX` ([`Self::set_multiplexer_is_agent_harbors`]);
    /// `true` until it does, so a session built without a recorder (a test)
    /// keeps the command.
    multiplexer_is_agent_harbors: bool,
    /// The open command palette (LRK-AREQ4).
    palette: Option<CommandPalette>,
    /// Where the palette was drawn by the last render, for click-outside.
    palette_rect: Option<Rect>,
    /// The one open status-row popup (`specs/Session-Viewer-Status-Bar.md`
    /// SVSB-AREQ11): the context breakdown, the cost popup, the version popup
    /// or a contributed widget's panel. While it is open it takes every key and every click.
    status_popup: Option<StatusPopup>,
    /// The session's analytics, folded from every contract event this session
    /// is given ([`Self::feed_contract_session_event`],
    /// [`Self::set_session_events`]) as it arrives, so no event list is kept:
    /// what the halts popup's `Open analytics` draws
    /// (`specs/Session-Viewer-Status-Bar.md` § "Open analytics in the recorder
    /// and the viewers").
    analytics_fold: ah_analytics::SessionAnalyticsFold,
    /// Whether this session is given its events to fold: the live recorder
    /// from its start, any other host once it is fed one
    /// ([`Self::feed_contract_session_event`], [`Self::set_session_events`]).
    /// A viewer fed only converted events (a joined shared session, a
    /// follower) is not, and its Session Analytics view says so.
    analytics_fed: bool,
    /// The open Session Analytics view, drawn over the whole terminal. While
    /// it is open it takes every key and every click; `Esc` closes it.
    analytics: Option<crate::view_model::AnalyticsViewModel>,
    /// The timing of the confirmation a popup link from the operating system
    /// shows (M9i, `specs/Intents.md` § Deciding, "Asking"): the 500 ms
    /// arming, the 60 s timeout and one confirmation at a time.
    link_gate: ah_intents::confirm::OsConfirmationGate,
    /// The instant the viewer reads instead of the clock, for tests of the
    /// confirmation's timing ([`Self::pin_instant`]).
    pinned_instant: Option<std::time::Instant>,
    /// The account picker the account popup's **Switch Account** button
    /// opened (SVSB-AREQ7), a dialog over the popup: while it is open it
    /// takes every key and click, and the popup stays open under it.
    account_switch: Option<AccountSwitchFlow>,
    /// Where the last render drew [`Self::account_switch`]'s dialog.
    account_switch_layout: Option<crate::view::picker::PickerLayout>,
    /// The version popup's sources and its requests
    /// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ12): the local version
    /// the leader-mode row's version item shows, and the hubs asked when the
    /// popup opens.
    versions: crate::view_model::version_popup::VersionPopupModel,
    /// The status row widgets Extensions contribute, whose panels open as
    /// status-row popups (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ9).
    status_widgets: crate::status_widgets::StatusWidgetHost,
    /// The id of the session this viewer shows, which each contributed
    /// widget's plugin is told with the view (protocol 1.4,
    /// `specs/Plugin-Framework.md` § Per-viewer slot content); `None` until
    /// the launcher names it, and then no plugin is told anything.
    viewed_session: Option<String>,
    /// The attached inbox order (LRK-AREQ7); `None` until `ah inbox` ships.
    inbox: Option<Box<dyn InboxSource>>,
    /// What brings an inbox item's own pane to the front before Next
    /// follows it in this window (`specs/Agent-Activity-TUI-PRD.md` § "What
    /// Next does to the screen", the 2026-11-19 amendment); `None`: every
    /// step follows here.
    navigator: Option<crate::external_focus::PaneNavigator>,
    /// The port the workspace tools' commands open the tools through
    /// (`specs/TUI-PRD.md` § Task Window and Workspace Tools, TWT-AREQ2):
    /// leader `t`, `g`, `e`, the palette's "Open another …" and the status
    /// row's `tools` chips. It also says which tools are configured, for the
    /// leader-mode row and the chips (SVSB-AREQ13). Every tool is
    /// unconfigured until a launcher injects one
    /// ([`Self::set_workspace_tools`]).
    workspace_tools: Box<dyn WorkspaceTools>,
    /// The workspace tools this viewer hosts itself (no external
    /// multiplexer; [`ToolOpened::InViewer`]), by the compositor view id
    /// each runs in, oldest first. The tool's key focuses the newest one
    /// still hosted; a view leaves this list when its tool ends.
    hosted_tools: Vec<(WorkspaceTool, String)>,
    /// Monotonic counter so successive hosted tool views get distinct ids.
    hosted_tool_seq: u32,

    // ── The hardware cursor (`specs/ah-agent-record.md` §6.0.6) ──
    /// The cursor the most recent [`Self::render`] decided.
    frame_cursor: FrameCursor,
    /// The cursor shape last written to the terminal.
    cursor_shape: CursorShapeSync,
}

/// State for an active click-to-open disambiguation popup.
struct DisambigState {
    /// The ranked candidate targets, in overlay item order.
    targets: Vec<LinkTarget>,
}

/// A record of the most recent click-to-open action (for tests / diagnostics).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LastOpen {
    /// Opened through an external multiplexer.
    External {
        backend: String,
        placement: EditorPlacement,
        command: Vec<String>,
        path: String,
    },
    /// Opened as an in-viewer `ah-mux-ah` view.
    InViewer {
        id: String,
        path: String,
        split_mode: SplitMode,
    },
}

/// A pending external-mux editor launch for the outer loop to dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalOpen {
    /// Multiplexer backend name (`tmux`, `zellij`, …).
    pub backend: String,
    /// Requested placement.
    pub placement: EditorPlacement,
    /// The assembled editor command (argv).
    pub command: Vec<String>,
    /// Working directory for the launch (workspace root).
    pub cwd: Option<PathBuf>,
}

/// What the open status-row popup's content is built from this frame.
struct StatusPopupSources<'a> {
    usage: &'a crate::view_model::context_breakdown::SessionUsage,
    widgets: &'a mut crate::status_widgets::StatusWidgetHost,
    versions: Option<&'a crate::view_model::version_popup::VersionPopupModel>,
    /// The published prevented-halt leaves the halts popup lists.
    halts_leaves: &'a [ah_domain_types::PreventedHaltLeafCount],
    /// The inbox list's rows while it is open.
    inbox: Option<&'a [crate::live_keys::InboxListItem]>,
}

/// Draw the open status-row popup: the inbox list from the inbox source's
/// items, every other popup from [`render_status_popup`].
fn draw_status_popup(
    f: &mut ratatui::Frame<'_>,
    popup: &mut StatusPopup,
    anchor: Option<Rect>,
    sources: StatusPopupSources<'_>,
    theme: &Theme,
) {
    match sources.inbox {
        Some(items) => {
            let area = f.area();
            let content = crate::view::inbox_popup::inbox_popup_content(items, area.width, theme);
            popup.render(f, area, anchor, &content, theme);
        }
        None => {
            render_status_popup(
                f,
                popup,
                anchor,
                sources.usage,
                sources.widgets,
                crate::view::status_popup::PopupModels {
                    versions: sources.versions,
                    halts_leaves: sources.halts_leaves,
                },
                theme,
            );
        }
    }
}

/// Overlay id of the click-to-open disambiguation popup.
const DISAMBIG_OVERLAY_ID: &str = "__ah_click_to_open_disambig__";

/// Overlay id of the status-bar view-switcher sub-menu popup.
const VIEW_SWITCHER_OVERLAY_ID: &str = "__ah_view_switcher__";

/// Draw the status-bar view-switcher chrome (a compact `⧉ <view> ▾` indicator)
/// at the far-left of the bottom status row and return its clickable rect. Only
/// called when the switcher has more than the two primary views, so the default
/// case never draws this and keeps snapshot parity with M2.
fn draw_switcher_chrome(
    buf: &mut ratatui::buffer::Buffer,
    area: Rect,
    label: &str,
    theme: &Theme,
) -> Rect {
    use ratatui::style::Style;
    let width = (label.chars().count() as u16).min(area.width);
    let y = area.y + area.height.saturating_sub(1);
    let style = Style::default().fg(theme.accent).bg(theme.bg);
    let mut x = area.x;
    for ch in label.chars() {
        if x >= area.x + width {
            break;
        }
        if let Some(cell) = buf.cell_mut((x, y)) {
            cell.set_symbol(&ch.to_string());
            cell.set_style(style);
        }
        x += 1;
    }
    Rect {
        x: area.x,
        y,
        width,
        height: 1,
    }
}

impl SwitchableSession {
    /// Build a switchable session co-owning both models. `modes` is initialised
    /// to the active UI's [`TerminalConfig`] so the very first reconfiguration on
    /// switch is a correct diff.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        active: ActiveUi,
        mut native: SessionViewerViewModel,
        mut activity: AgentSessionViewModel,
        native_config: TerminalConfig,
        activity_config: TerminalConfig,
        settings: Settings,
        theme: Theme,
        // Whether this session has a native third-party TUI to switch to. The
        // caller must decide: `true` for the record/replay path (the native
        // SessionViewer is seeded from a recorded terminal dump), `false` for
        // structured-only sessions (e.g. the ACP interactive path) that never feed
        // the native view. When `false` the runtime switch affordance + toggle are
        // suppressed so the user can never land on the permanently-empty native
        // view (see the `has_native_view` field docs).
        has_native_view: bool,
    ) -> Self {
        // Both views advertise the runtime switch affordance in their footer — but
        // only when there is a native view to switch to. Gating the flag here is
        // sufficient: both render sites skip drawing the label, reserving its
        // width, and registering the `SwitchUi` hit zone when the flag is off.
        native.show_switch_affordance = has_native_view;
        activity.set_show_switch_affordance(has_native_view);
        let modes = TerminalModes::from_config(match active {
            ActiveUi::Native => &native_config,
            ActiveUi::Activity => &activity_config,
        });
        // Structured-only sessions omit the native entry from the status-bar view
        // switcher so the F6 cycle can never land on the empty native view.
        let switcher = if has_native_view {
            ViewSwitcher::primary(active.is_activity())
        } else {
            ViewSwitcher::activity_only()
        };
        // The cost segments show the configured figure over the configured
        // rate window (`tui.status-bar.cost`, `tui.status-bar.cost-rate-window`).
        activity.session_usage_mut().set_cost_choice(settings.status_bar_cost());
        activity
            .session_usage_mut()
            .set_cost_rate_window(settings.status_bar_cost_rate_window_minutes());
        // The native views' gutter is measured or configured
        // (`tui.status-bar.gutter`, SVSB-AREQ5).
        native.set_status_row_gutter_setting(settings.status_bar_gutter());
        // The configured templates, with their priorities (SVSB-AREQ8, SVSB-AREQ15).
        native.set_status_bar_layout(settings.status_bar_layout.clone());
        activity.set_status_bar_layout(settings.status_bar_layout.clone());
        let mut session = Self {
            active,
            native,
            activity,
            native_config,
            activity_config,
            modes,
            settings,
            theme,
            native_reg: HitTestRegistry::new(),
            activity_reg: HitTestRegistry::new(),
            compositor: ViewCompositor::new(),
            switcher,
            last_area: Rect::default(),
            switcher_zone: None,
            follower_view_id: None,
            follower_seq: 0,
            follower_split_mode: SplitMode::Auto,
            outer_backend: "ah".to_string(),
            click_to_open: false,
            file_open_split_mode: SplitMode::None,
            editor_placement: EditorPlacement::default(),
            editor_open_command: String::new(),
            editor_program: String::new(),
            workspace_root: None,
            disambig: None,
            file_open_seq: 0,
            last_open: None,
            pending_external_open: None,
            agent_display_name: None,
            has_native_view,
            keystroke_tx: None,
            acp_agent_name: None,
            screen_switched: false,
            live: false,
            leader_pending: false,
            leader_form: LeaderForm::default(),
            multiplexer_is_agent_harbors: true,
            palette: None,
            palette_rect: None,
            status_popup: None,
            analytics_fold: ah_analytics::SessionAnalyticsFold::new(HOSTED_SESSION_SCOPE),
            analytics: None,
            analytics_fed: false,
            link_gate: ah_intents::confirm::OsConfirmationGate::new(),
            pinned_instant: None,
            account_switch: None,
            account_switch_layout: None,
            versions: crate::view_model::version_popup::VersionPopupModel::default(),
            status_widgets: crate::status_widgets::StatusWidgetHost::from_env(),
            viewed_session: None,
            inbox: None,
            navigator: None,
            workspace_tools: Box::new(UnconfiguredWorkspaceTools),
            hosted_tools: Vec::new(),
            hosted_tool_seq: 0,
            frame_cursor: FrameCursor::default(),
            cursor_shape: CursorShapeSync::default(),
        };
        // Compute the dynamic footer switch labels (resolved key + agent name)
        // and push them onto both view models, so the render sites draw the copy
        // without re-resolving the keymap on every frame.
        session.refresh_switch_labels();
        // Seed the native footer's `N% ctx` from the co-owned Agent Activity
        // model so both views render the identical spine from the first frame.
        session.sync_native_context_percent();
        // Both views know from the first frame whether a plugin host feeds
        // the contributed widgets: with one, a template naming a widget is
        // not rejected before the host has said which plugins it runs.
        session.sync_status_widgets();
        session
    }

    /// Build the switchable session the **live** `ah agent record` viewer drives
    /// (`specs/ah-agent-record.md` §6.0.2, "The live recorder offers the switch
    /// too"). It starts on the native view — the agent's terminal — and always
    /// has one to switch back to. Both views use `live_config`: the live
    /// recorder stays on the primary screen and its mouse modes follow the
    /// agent's, not the view (§6.0.5 LRK-AREQ8), so a switch reconfigures
    /// nothing and flipping back restores the live native configuration
    /// trivially. `agent_display_name` names the recorded agent in the
    /// Activity footer (`None` falls back to "Native").
    ///
    /// Its native view routes keys through [`Self::handle_live_key`]: every
    /// key is the agent's unless it follows the leader (§6.0.5), so the native
    /// status row names the leader, and its switch affordance names the
    /// switch's post-leader key; both views show the same row
    /// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ1).
    pub fn for_live_recording(
        native: SessionViewerViewModel,
        activity: AgentSessionViewModel,
        live_config: TerminalConfig,
        settings: Settings,
        theme: Theme,
        agent_display_name: Option<String>,
    ) -> Self {
        let mut session = Self::new(
            ActiveUi::Native,
            native,
            activity,
            live_config.clone(),
            live_config,
            settings,
            theme,
            true,
        );
        session.live = true;
        // The recorder feeds this session every event it records from the
        // start, so an empty fold is a session with nothing to show yet.
        session.analytics_fed = true;
        // The live recorder runs the usage feed (LRC-AREQ1), so `N% ctx` is
        // shown from the first frame (SVSB-AREQ3).
        session.activity.attach_usage_source();
        session.sync_native_context_percent();
        session.set_agent_display_name(agent_display_name);
        session
    }

    /// Feed a structured event in the REST/daemon contract shape — the form the
    /// live recorder emits and forwards to the daemon — into the Agent Activity
    /// model, converting it the same way the remote task manager does.
    pub fn feed_contract_session_event(
        &mut self,
        event: ah_rest_api_contract::SessionEvent,
    ) -> bool {
        // Every recorded event is analytics input, whether or not it is a
        // card; the fold ignores the derived prevented-halts publication.
        self.analytics_fold.observe(&event);
        self.analytics_fed = true;
        // Agent Harbor's lifecycle records are no card (AAT-AREQ5).
        if !crate::view_model::hydration::shown_in_timeline(&event) {
            return false;
        }
        // A usage record (LRC-AREQ1) takes the same conversion and the same
        // path as every other event: the Activity model's usage ledger.
        let event = ah_core::rest_task_manager::session_event_from_contract(event);
        self.feed_session_event(&event)
    }

    /// The session's usage records as the live view received them, each
    /// provider request once (LRC-AREQ1).
    pub fn usage_ledger(&self) -> &ah_llm_usage::UsageLedger {
        self.activity.usage_ledger()
    }

    /// The open status-row popup, if any (SVSB-AREQ11).
    pub fn status_popup(&self) -> Option<&StatusPopup> {
        self.status_popup.as_ref()
    }

    /// Whether a status-row popup of `kind` is open.
    fn status_popup_is(&self, kind: &StatusPopupKind) -> bool {
        self.status_popup.as_ref().is_some_and(|popup| popup.kind() == kind)
    }

    /// The viewer's clock: the pinned instant in a test, else now.
    fn now(&self) -> std::time::Instant {
        self.pinned_instant.unwrap_or_else(std::time::Instant::now)
    }

    /// Read `at` instead of the clock (`None`: the clock again). For tests of
    /// the link confirmation's timing.
    #[doc(hidden)]
    pub fn pin_instant(&mut self, at: Option<std::time::Instant>) {
        self.pinned_instant = at;
    }

    /// Whether the confirmation of a popup link from the operating system is
    /// open (M9i).
    pub fn link_confirmation_open(&self) -> bool {
        matches!(
            self.status_popup.as_ref().map(StatusPopup::kind),
            Some(StatusPopupKind::LinkConfirmation { .. })
        )
    }

    /// The viewer's clock ticked: cancel a link confirmation left unanswered
    /// for 60 s. Returns whether the screen changed.
    pub fn tick_link_confirmation(&mut self) -> bool {
        if !self.link_confirmation_open() {
            return false;
        }
        let now = self.now();
        if self.link_gate.timed_out(now) {
            tracing::info!("link confirmation: not answered in 60 s, cancelled");
            self.status_popup = None;
            return true;
        }
        false
    }

    /// The link confirmation was answered: open its popup when `confirmed`
    /// after the arming delay; cancel otherwise.
    fn answer_link_confirmation(&mut self, confirmed: bool) {
        use ah_intents::confirm::Answer;
        let Some(StatusPopupKind::LinkConfirmation { popup }) =
            self.status_popup.as_ref().map(|p| p.kind().clone())
        else {
            return;
        };
        let answer = if confirmed {
            self.link_gate.confirm(self.now())
        } else {
            self.link_gate.cancel()
        };
        tracing::info!(?answer, ?popup, "link confirmation answered");
        match answer {
            // Too early: a key or a click meant for something else.
            Answer::Ignored => {}
            Answer::Confirmed => {
                self.status_popup = None;
                self.apply_viewer_intent(ah_core::dashboard_wire::ViewerIntent::Popup { popup });
            }
            Answer::Cancelled | Answer::TimedOut => self.status_popup = None,
        }
    }

    /// Whether the context breakdown popup is open
    /// (`specs/Session-Viewer-Status-Bar.md` § Context breakdown).
    pub fn context_popup_open(&self) -> bool {
        self.status_popup_is(&StatusPopupKind::ContextBreakdown)
    }

    /// Open the context breakdown popup over either view (SVSB-AREQ3): a
    /// click on `N% ctx`, the leader followed by
    /// `keys:show-context-breakdown` (`c`), or the palette.
    pub fn open_context_popup(&mut self) {
        self.status_popup = Some(crate::view::context_breakdown::context_popup());
        // Opening the popup asks the endpoint for the files and parts
        // (LRC-AREQ4); the usage rows are drawn at once, and the answer is
        // kept per request, so reopening asks nothing again.
        self.activity.open_context_breakdown();
    }

    /// Ask `source` for the context breakdown whenever the popup or the `F2`
    /// sidebar opens (LRC-AREQ4).
    pub fn set_context_source(
        &mut self,
        source: std::sync::Arc<dyn crate::view_model::context_endpoint::ContextBreakdownSource>,
    ) {
        self.activity.set_context_source(source);
    }

    /// Whether the endpoint answered since the last check: the live loop
    /// redraws the popup or sidebar that is showing it.
    pub fn context_breakdown_changed(&self) -> bool {
        self.activity.context_usage().endpoint().changed()
    }

    /// How many asks the viewer made of the context breakdown endpoint.
    pub fn context_breakdown_asks(&self) -> usize {
        self.activity.context_usage().endpoint().asks()
    }

    /// Whether the cost popup is open (`specs/Session-Viewer-Status-Bar.md`
    /// § Cost popup).
    pub fn cost_popup_open(&self) -> bool {
        self.status_popup_is(&StatusPopupKind::Cost)
    }

    /// Open the cost popup over either view (SVSB-AREQ6, SVSB-AREQ10), from
    /// the leader followed by `keys:show-cost-breakdown` (`$`) or the
    /// palette's "Show the session cost": anchored to the cost segment.
    pub fn open_cost_popup(&mut self) {
        self.open_cost_popup_at(0);
    }

    /// Open the cost popup anchored to the `anchor_index`-th of its segments
    /// (0: the cost, 1: the spending rate): the one that was clicked.
    fn open_cost_popup_at(&mut self, anchor_index: usize) {
        self.status_popup = Some(crate::view::cost_popup::cost_popup_at(anchor_index));
        // The popup names the account and its limits (SVSB-AREQ17): read them
        // once more as it opens, as the account popup does.
        let usage = self.activity.session_usage();
        if usage.account_popup_offered() {
            usage.open_account();
        }
    }

    /// Whether the version popup is open (`specs/Session-Viewer-Status-Bar.md`
    /// § Version popup).
    pub fn version_popup_open(&self) -> bool {
        self.status_popup_is(&StatusPopupKind::Version)
    }

    /// Open the version popup over either view (SVSB-AREQ12): a click on the
    /// leader-mode row's version item, the leader followed by
    /// `keys:show-version-popup` (`v`), or the palette's "Show the Agent
    /// Harbor versions". Opening asks the daemon for its hubs and each hub
    /// for its version.
    pub fn open_version_popup(&mut self) {
        self.status_popup = Some(crate::view::version_popup::version_popup());
        self.versions.open();
    }

    /// The version popup's sources and the state of its requests.
    pub fn version_popup(&self) -> &crate::view_model::version_popup::VersionPopupModel {
        &self.versions
    }

    /// Set what the version popup and the version item show besides the
    /// hubs: the local version the `ah` binary hands over, the daemon whose
    /// hubs are listed, and the agent CLI's recorded version.
    pub fn set_version_sources(
        &mut self,
        sources: crate::view_model::version_popup::VersionSources,
    ) {
        self.versions.set_sources(sources);
        self.refresh_live_status();
    }

    /// Whether a hub or the daemon answered the version popup since the last
    /// check: the live loop redraws the popup.
    pub fn version_popup_changed(&self) -> bool {
        self.versions.changed()
    }

    /// Whether the account popup is open (`specs/Session-Viewer-Status-Bar.md`
    /// § Account popup).
    pub fn account_popup_open(&self) -> bool {
        self.status_popup_is(&StatusPopupKind::Account)
    }

    /// Open the account popup over either view (SVSB-AREQ7): a click on the
    /// runway segment, the leader followed by `keys:show-account-popup` (`a`)
    /// or the palette's "Show the session's account". Opening asks the hub
    /// again for the account's limits and for the alternates. A session with
    /// no hub to read its account from does not offer it, and nothing opens.
    pub fn open_account_popup(&mut self) {
        let usage = self.activity.session_usage();
        if !usage.account_popup_offered() {
            return;
        }
        usage.open_account();
        self.status_popup = Some(crate::view::account_popup::account_popup());
    }

    /// Read the session's account data (the runway segment and the account
    /// popup) from `source`: the hub of a remote-proxy launch. Attaching one
    /// offers the account popup, its follower `a` and its palette entry.
    pub fn set_account_source(
        &mut self,
        source: std::sync::Arc<dyn crate::view_model::account_popup::AccountSource>,
    ) {
        self.activity.session_usage_mut().account_mut().set_source(source);
        self.refresh_live_status();
    }

    /// Whether the hub answered for the runway segment or the account popup
    /// since the last check: the live loop redraws.
    pub fn account_changed(&self) -> bool {
        self.activity.session_usage().account().changed()
    }

    /// The viewer's clock ticked (the live loop calls it every second): ask
    /// the hub for the account's limits when they are due, and say whether
    /// the row or the popup must be drawn again (an answer arrived, or the
    /// countdown's minute changed).
    pub fn tick_account(&mut self) -> bool {
        self.activity.session_usage_mut().tick_account()
    }

    /// The signal the account answers set; the live loop awaits it instead of
    /// ticking every second (RA-M4b).
    pub fn account_answers(&self) -> std::sync::Arc<crate::view_model::account_popup::Changed> {
        self.activity.session_usage().account_answers()
    }

    /// How long until [`Self::tick_account`] next has something to do on its
    /// own: the poll's deadline or the countdown's next minute; `None` when
    /// nothing is timed.
    pub fn account_next_look(&self) -> Option<std::time::Duration> {
        self.activity.session_usage().account_next_look()
    }

    /// Close the open status-row popup; the version popup's requests still
    /// awaited are not asked for any more.
    fn close_status_popup(&mut self) {
        // Closing the link confirmation (`Esc`, an outside click) cancels it.
        if self.link_confirmation_open() {
            self.link_gate.cancel();
        }
        self.status_popup = None;
        self.account_switch = None;
        self.account_switch_layout = None;
        self.versions.close();
    }

    /// Run what a status-row popup's content key or click target does.
    fn run_popup_action(&mut self, action: PopupAction) {
        match action {
            PopupAction::RefreshContextBreakdown => self.activity.refresh_context_breakdown(),
            PopupAction::ToggleRealCost => self.toggle_real_cost(),
            PopupAction::SwitchAccount => self.open_account_switch(),
            PopupAction::OpenInboxItem(index) => {
                self.close_status_popup();
                self.go_to_inbox_item(index);
            }
            // The cost popup's `Account` row: one status-row popup is open at
            // a time (SVSB-AREQ11), so the account popup replaces it.
            PopupAction::OpenAccountPopup => {
                self.close_status_popup();
                self.open_account_popup();
            }
            PopupAction::ConfirmLink => self.answer_link_confirmation(true),
            PopupAction::CancelLink => self.answer_link_confirmation(false),
            PopupAction::OpenAnalytics => {
                self.close_status_popup();
                self.open_session_analytics();
            }
        }
    }

    /// Whether the halts popup is open (`specs/Session-Viewer-Status-Bar.md`
    /// § Halts popup).
    pub fn halts_popup_open(&self) -> bool {
        self.status_popup_is(&StatusPopupKind::Halts)
    }

    /// Open the halts popup over either view (SVSB-AREQ19): a click on the
    /// halts indicator. Its `Open analytics` row, and its `Enter`, close it
    /// and open the Session Analytics view ([`Self::open_session_analytics`]).
    pub fn open_halts_popup(&mut self) {
        self.status_popup = Some(crate::view::halts_popup::halts_popup());
    }

    /// Give the session's recorded events to its analytics, replacing what
    /// was folded before: the post-record viewer, which is not fed the
    /// session's events one by one, is given the finished recording's
    /// (`specs/Session-Viewer-Status-Bar.md` § "Open analytics in the recorder
    /// and the viewers").
    pub fn set_session_events(&mut self, events: &[ah_rest_api_contract::SessionEvent]) {
        let mut fold = ah_analytics::SessionAnalyticsFold::new(hosted_fold_id(
            crate::replay::contract_session_id(events).as_deref(),
            self.viewed_session.as_deref(),
        ));
        for event in events {
            fold.observe(event);
        }
        self.analytics_fold = fold;
        self.analytics_fed = true;
    }

    /// Open the Session Analytics view over the whole terminal: the halts
    /// popup's `Open analytics` (SVSB-AREQ19). It shows the session as folded
    /// so far, with the snapshot count and size the changes segment shows.
    pub fn open_session_analytics(&mut self) {
        let indicators = match self.active {
            ActiveUi::Activity => self.activity.footer_indicators(),
            ActiveUi::Native => self.native.status_bar_indicators(),
        };
        let footprint = ah_analytics::SnapshotFootprintInput {
            snapshot_count: indicators.changes_recorded as u64,
            total_nominal_bytes: indicators.disk_bytes,
            total_reclaimable_bytes: 0,
        };
        self.palette = None;
        self.leader_pending = false;
        self.analytics = Some(if self.analytics_fed {
            crate::view_model::AnalyticsViewModel::for_session(&self.analytics_fold, footprint)
        } else {
            crate::view_model::AnalyticsViewModel::without_session_events()
        });
    }

    /// Whether the Session Analytics view is open.
    pub fn analytics_open(&self) -> bool {
        self.analytics.is_some()
    }

    /// A key while the Session Analytics view is open: it takes every key,
    /// and `Esc` closes it.
    fn handle_analytics_key(&mut self, key: KeyEvent) {
        use crate::view_model::AnalyticsOverlayKey;
        let Some(analytics) = self.analytics.as_mut() else {
            return;
        };
        if analytics.handle_overlay_key(key.code) == AnalyticsOverlayKey::Close {
            self.analytics = None;
        }
    }

    /// Whether the inbox list is open (operator decision Q1 of 2026-11-21).
    pub fn inbox_list_open(&self) -> bool {
        self.status_popup_is(&StatusPopupKind::Inbox)
    }

    /// Open the inbox list over either view: a click on the bell. Its rows
    /// are the attached inbox source's items; nothing opens without a
    /// source (the bell is not drawn then).
    pub fn open_inbox_list(&mut self) {
        if self.inbox.is_none() {
            return;
        }
        self.status_popup = Some(StatusPopup::open_list(StatusPopupKind::Inbox));
    }

    /// Go to the inbox's `index`-th item, as Next goes to the next one: under
    /// a navigator its own pane first, else here.
    fn go_to_inbox_item(&mut self, index: usize) {
        let Some(inbox) = self.inbox.as_mut() else {
            return;
        };
        let target = self.navigator.as_ref().and_then(|_| inbox.item_target(index));
        if let (Some(navigator), Some(target)) = (self.navigator.as_ref(), target) {
            match navigator.focus(&target) {
                crate::external_focus::FocusOutcome::Focused => {
                    inbox.select(index);
                    self.set_navigation_notice(None);
                    return;
                }
                crate::external_focus::FocusOutcome::NotFocused { notice } => {
                    self.set_navigation_notice(notice);
                }
            }
        }
        if let Some(inbox) = self.inbox.as_mut() {
            inbox.show(index);
        }
    }

    /// Whether the account picker of **Switch Account** is open over the
    /// account popup.
    pub fn account_switch_open(&self) -> bool {
        self.account_switch.is_some()
    }

    /// The open account picker's state (its picker, with the confirm step
    /// when it shows).
    pub fn account_switch(&self) -> Option<&AccountSwitchFlow> {
        self.account_switch.as_ref()
    }

    /// The account popup's **Switch Account** button (SVSB-AREQ7,
    /// ACCP-AREQ3): open M13's account picker with the confirm step over the
    /// popup, and ask for the context breakdown whose cost the confirmation
    /// states. Nothing opens for a session launched with a named account
    /// (`pinned`: the button is drawn disabled), while the hub has not listed
    /// the session's account, or with the popup closed. Nothing is sent to
    /// the hub until the operator confirms.
    pub fn open_account_switch(&mut self) {
        self.open_account_switch_to(None);
    }

    /// The Switch Account confirmation with `to` highlighted (M9e: a viewer
    /// intent for `agent-harbor://account/switch?to=...`). Opens only as
    /// [`Self::open_account_switch`] does.
    pub fn open_account_switch_to(&mut self, to: Option<&str>) {
        if !self.account_popup_open() {
            return;
        }
        self.account_switch = AccountSwitchFlow::open_to(self.activity.session_usage(), to);
    }

    /// A key while the account picker is open: it takes every key
    /// (`Esc` on the list closes it, on the confirmation goes Back).
    fn handle_account_switch_key(&mut self, key: KeyEvent) {
        if let Some(input) = PickerInput::from_key_event(&key) {
            self.run_account_switch_input(input);
        }
    }

    /// A left click while the account picker is open: on one of its zones the
    /// picker acts, anywhere else nothing happens (it is a dialog).
    fn handle_account_switch_click(&mut self, col: u16, row: u16) {
        let hit = self.account_switch_layout.as_ref().and_then(|layout| layout.hit_at(col, row));
        if let Some(hit) = hit {
            self.run_account_switch_input(PickerInput::Click(hit));
        }
    }

    /// Apply a picker input to the open flow: closing drops it, and Confirm
    /// sends the switch to the hub through the session's account source and
    /// drops it; the popup under it shows the answer.
    fn run_account_switch_input(&mut self, input: PickerInput) {
        let Some(flow) = self.account_switch.as_mut() else {
            return;
        };
        match flow.handle(input) {
            FlowOutcome::Updated | FlowOutcome::Ignored => {}
            FlowOutcome::Closed => {
                self.account_switch = None;
                self.account_switch_layout = None;
            }
            FlowOutcome::Send(request) => {
                let agent = flow.agent().to_string();
                self.account_switch = None;
                self.account_switch_layout = None;
                self.activity.session_usage().account().switch(request, Some(&agent));
            }
        }
    }

    /// A key while a status-row popup is open (§ The shared status-row
    /// popup): it takes every key, the leader included, and none reaches the
    /// agent; `Esc` closes it, the scroll keys scroll it, its content's keys
    /// run their actions.
    fn handle_status_popup_key(&mut self, key: KeyEvent) -> LiveKeyOutcome {
        let Some(popup) = self.status_popup.as_mut() else {
            return LiveKeyOutcome::Consumed;
        };
        match popup.handle_key(&key) {
            PopupKeyOutcome::Close => self.close_status_popup(),
            PopupKeyOutcome::Action(action) => self.run_popup_action(action),
            PopupKeyOutcome::Taken => {}
        }
        LiveKeyOutcome::Consumed
    }

    /// A left click while a status-row popup is open: inside, its content's
    /// target runs; outside, it closes and nothing else happens.
    fn handle_status_popup_click(&mut self, col: u16, row: u16) {
        let Some(popup) = self.status_popup.as_mut() else {
            return;
        };
        match popup.handle_click(col, row) {
            PopupClickOutcome::Close => self.close_status_popup(),
            PopupClickOutcome::Action(action) => self.run_popup_action(action),
            PopupClickOutcome::Taken => {}
        }
    }

    /// The **Show real cost** checkbox (SVSB-AREQ6): switch the figure the
    /// row's cost and spending rate show, and persist the choice as
    /// `tui.status-bar.cost` in the user configuration when the settings came
    /// from it, so it survives a restart of the viewer.
    pub fn toggle_real_cost(&mut self) {
        let choice = self.activity.session_usage().cost_view().choice.other();
        self.activity.session_usage_mut().set_cost_choice(choice);
        self.settings.status_bar_cost = Some(choice);
        if let Some(path) = self.settings.status_bar_config_path.clone() {
            if let Err(error) = crate::settings::persist_status_bar_cost(&path, choice) {
                tracing::warn!(%error, path = %path.display(), "could not persist tui.status-bar.cost");
            }
        }
        self.sync_native_usage();
    }

    /// The contributed status row widgets and their popup (SVSB-AREQ9).
    pub fn status_widgets(&self) -> &crate::status_widgets::StatusWidgetHost {
        &self.status_widgets
    }

    /// See [`Self::status_widgets`]; replace the host (a test's own feed).
    pub fn set_status_widgets(&mut self, host: crate::status_widgets::StatusWidgetHost) {
        self.status_widgets = host;
        self.sync_status_widgets();
    }

    /// See [`Self::status_widgets`].
    pub fn status_widgets_mut(&mut self) -> &mut crate::status_widgets::StatusWidgetHost {
        &mut self.status_widgets
    }

    /// Name the session this viewer shows (`None`: none), which each
    /// contributed widget's plugin is told with the view from the next frame
    /// on (`specs/Session-Viewer-Status-Bar.md` § Contributed widgets).
    pub fn set_viewed_session(&mut self, session: Option<String>) {
        self.viewed_session = session.filter(|s| !s.is_empty());
        // The analytics fold files the session under its id: the derivations
        // that read a session id from the event (the badge derivations) count
        // only events of the session they fold. Named before any event
        // arrived, the fold takes the name.
        if self.analytics_fold.is_empty() {
            self.analytics_fold = ah_analytics::SessionAnalyticsFold::new(hosted_fold_id(
                None,
                self.viewed_session.as_deref(),
            ));
        }
    }

    /// Apply what the plugin host sent since the last frame and give both
    /// views the widgets their rows may show, then tell the host which
    /// widgets the active view shows, for which session and in which view
    /// (protocol 1.4). Returns whether anything changed.
    /// Apply an intent the server or the daemon delivered to this viewer
    /// (`specs/Intents.md` § Open a session popup, § Where the layer runs): open
    /// the popup it names, or the Switch Account confirmation with its account
    /// preselected.
    pub fn apply_viewer_intent(&mut self, intent: ah_core::dashboard_wire::ViewerIntent) {
        use ah_core::dashboard_wire::{ViewerIntent, ViewerPopup};
        // While a link confirmation is open, a further delivered intent is
        // refused, so a page cannot stack dialogs or replace the one asking
        // (`specs/Intents.md` § Deciding, "Asking").
        if self.link_confirmation_open() {
            let now = self.now();
            if self.link_gate.is_open(now) {
                tracing::info!(?intent, "a link confirmation is open: intent refused");
                return;
            }
            // Its 60 s have passed and no tick has closed it yet.
            self.link_gate.timed_out(now);
            self.status_popup = None;
        }
        // What an intent opens is drawn over the session's view, so an open
        // Session Analytics view, which covers it, closes first.
        self.analytics = None;
        match intent {
            ViewerIntent::AskFirst { popup } => {
                // A confirmation the viewer no longer shows (another popup
                // replaced it) does not hold the gate.
                self.link_gate.cancel();
                if self.link_gate.open(self.now()).is_ok() {
                    self.status_popup =
                        Some(crate::view::link_confirmation::link_confirmation(popup));
                }
            }
            ViewerIntent::Popup { popup } => match popup {
                ViewerPopup::Cost => self.open_cost_popup(),
                ViewerPopup::Context => self.open_context_popup(),
                ViewerPopup::Account => self.open_account_popup(),
                ViewerPopup::Version => self.open_version_popup(),
            },
            ViewerIntent::SwitchAccount { to } => {
                self.open_account_popup();
                self.open_account_switch_to(to.as_deref());
            }
        }
    }

    pub fn pump_status_widgets(&mut self) -> bool {
        let open_panel = match self.status_popup.as_ref().map(StatusPopup::kind) {
            Some(StatusPopupKind::Panel {
                contribution_id, ..
            }) => Some(contribution_id.as_str()),
            _ => None,
        };
        let now = std::time::Instant::now();
        let changed = self.status_widgets.pump(now, open_panel);
        // A granted popup of this session, sent by the server to the widget
        // that asked for it, opens here (`specs/Intents.md`, the `viewed` path).
        for intent in self.status_widgets.take_viewer_intents() {
            self.apply_viewer_intent(intent);
        }
        if changed {
            self.sync_status_widgets();
        }
        // A widget's refused intent is said in the relay notice's place, in
        // whichever view is shown (INT-AREQ7).
        for notice in self.status_widgets.take_notices() {
            self.native.status_template().announce_widget(notice.clone(), now);
            self.activity.status_template().announce_widget(notice, now);
        }
        let (template, view) = self.active_status_template(now);
        self.status_widgets.sync_viewer(
            self.viewed_session.as_deref(),
            view,
            &template,
            self.native.terminal_cols,
        );
        changed
    }

    /// The template the active view lays its row out from now, and the view.
    fn active_status_template(
        &self,
        now: std::time::Instant,
    ) -> (
        crate::view::status_bar::StatusTemplate,
        crate::view::status_bar::StatusView,
    ) {
        match self.active {
            ActiveUi::Native => {
                let view = self.native.status_view();
                let template = self
                    .native
                    .status_template()
                    .resolve(view, self.native.contributed_widgets(), now)
                    .0;
                (template, view)
            }
            ActiveUi::Activity => {
                let view = crate::view::status_bar::StatusView::Activity;
                let template = self
                    .activity
                    .status_template()
                    .resolve(view, self.activity.contributed_widgets(), now)
                    .0;
                (template, view)
            }
        }
    }

    fn sync_status_widgets(&mut self) {
        let widgets = self.status_widgets.widgets().clone();
        self.native.set_contributed_widgets(widgets.clone());
        self.activity.set_contributed_widgets(widgets);
    }

    /// Run the action of the contributed widget at `index` of the active
    /// view's template (SVSB-AREQ9); a panel opens as the status-row popup
    /// anchored to the widget.
    fn activate_contributed_widget(&mut self, index: usize) {
        let (template, _) = self.active_status_template(std::time::Instant::now());
        match self.status_widgets.activate(&template, index) {
            crate::status_widgets::WidgetActionOutcome::PanelOpened(contribution_id) => {
                self.status_popup = Some(crate::status_widgets::StatusWidgetHost::panel_popup(
                    contribution_id,
                    index,
                ));
            }
            crate::status_widgets::WidgetActionOutcome::CommandUnavailable(command) => {
                tracing::debug!(
                    %command,
                    "status row widget: input commands are not implemented; nothing to run"
                );
            }
            _ => {}
        }
    }

    /// Propagate the Agent Activity model's `N% ctx` onto the native
    /// SessionViewer footer, so both views render the identical figure
    /// regardless of which is active. The Activity model owns the usage
    /// ledger the figure is built from (LRC-AREQ3).
    fn sync_native_context_percent(&mut self) {
        self.native.set_footer_context_percent(self.activity.context_percent_opt());
    }

    /// [`Self::sync_native_context_percent`] and the cost segments, which
    /// move with the clock (the spending rate) and need the whole cost
    /// ledger: done once per frame, never per record.
    fn sync_native_usage(&mut self) {
        self.sync_native_context_percent();
        self.native.set_footer_cost(self.activity.cost_segment());
        self.native.footer_model = self.activity.context_usage().current_model();
        // The runway counts down against the clock like the spending rate
        // moves with it (SVSB-AREQ7).
        self.native.set_footer_runway(self.activity.runway_segment());
    }

    /// Resolve the display string of the **primary** key currently bound to
    /// [`KeyboardOperation::ToggleAgentActivityUi`] (honoring user overrides),
    /// e.g. `"F4"`. `None` when no binding exists — the label then omits the key
    /// prefix and degrades gracefully.
    fn toggle_key_hint(&self) -> Option<String> {
        self.settings
            .keymap()
            .get_matchers(KeyboardOperation::ToggleAgentActivityUi)
            .first()
            .map(|matcher| matcher.to_string())
    }

    /// Recompute both footer switch labels from the current keymap binding and
    /// recorded agent display name, and store them on the two view models (the
    /// same propagation path as `show_switch_affordance`).
    fn refresh_switch_labels(&mut self) {
        let key = self.toggle_key_hint();
        // The post-record viewer's and the Activity view's affordances name
        // the bare key.
        let agent = self.agent_display_name.as_deref();
        // The live recorder's native view names the switch by its
        // post-leader key (every bare key is the agent's there), although its
        // status row leaves the switch out (SVSB-AREQ4; operator,
        // 2026-11-21): the leader and the palette reach it.
        let native_key = if self.live {
            crate::live_keys::command_key_label(
                &self.settings.keymap(),
                KeyboardOperation::ToggleAgentActivityUi,
            )
        } else {
            key.clone()
        };
        self.native.switch_hidden_in_row = self.live;
        self.native.switch_affordance_label = switch_label_to_activity(native_key.as_deref());
        self.native.switch_affordance_short = switch_label_to_activity_short();
        self.activity
            .set_switch_affordance_label(switch_label_to_native(key.as_deref(), agent));
        self.activity.set_switch_affordance_short(switch_label_to_native_short(agent));
    }

    /// Set the recorded agent's display name (e.g. "Codex", "Claude Code") used
    /// to name the destination TUI in the Activity view's footer switch
    /// affordance, and recompute the labels. `None`/empty falls back to "Native".
    /// A known agent also names the Activity view's header (`<agent> session`,
    /// `specs/ah-agent-record.md` §6.0.2); an unknown one leaves the title as
    /// it was.
    pub fn set_agent_display_name(&mut self, name: Option<String>) {
        self.agent_display_name = name.filter(|n| !n.is_empty());
        if let Some(agent) = self.agent_display_name.as_deref() {
            let title = activity_title(agent);
            self.activity.set_title(title);
        }
        self.refresh_switch_labels();
    }

    /// Whether a switch moved between the alternate and the primary screen
    /// since the last call. The outer loop clears the terminal when it did, so
    /// the next frame is drawn whole: the screen it lands on still shows its
    /// own old content, which a diff against the previous frame (drawn on the
    /// other screen) would leave in every cell the two frames share.
    pub fn take_screen_switched(&mut self) -> bool {
        std::mem::take(&mut self.screen_switched)
    }

    /// Attach a live-follower keystroke sink (Session-Sharing M12). When set,
    /// `handle_native_key` forwards typed keys to the remote agent's PTY instead
    /// of only scrolling; see the field docs on [`Self::keystroke_tx`].
    pub fn set_keystroke_tx(&mut self, tx: tokio::sync::mpsc::UnboundedSender<Vec<u8>>) {
        self.keystroke_tx = Some(tx);
    }

    /// Whether this session is attached to a live follower (interactive remote).
    pub fn has_live_follower(&self) -> bool {
        self.keystroke_tx.is_some()
    }

    /// Set whether the session takes filesystem snapshots, on both views:
    /// without them neither shows the changes segment and the
    /// recorded-changes command is not offered — not in the palette, not as
    /// a follower of the leader, not by its key in the native view
    /// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ1).
    pub fn set_fs_snapshot_mode(
        &mut self,
        mode: crate::view_model::session_indicators::FsSnapshotMode,
    ) {
        self.native.set_fs_snapshot_mode(mode);
        self.activity.set_fs_snapshot_mode(mode);
        // New conversation follows the snapshot mode too (SVSB-AREQ18).
        self.refresh_live_status();
    }

    /// Set the status-row facts the session's agent shows on its own screen
    /// (`specs/Agent-Capability-Model.md` ACM-AREQ2,
    /// [`crate::view::status_bar::agent_screen_facts`]). Only the native view,
    /// which draws the agent's own screen above its row, leaves their widgets
    /// out; the Agent Activity view keeps every widget
    /// (`specs/Session-Viewer-Status-Bar.md` SVSB-AREQ16).
    pub fn set_agent_screen_facts(
        &mut self,
        facts: &'static [ah_scenario_format::agent_question::ScreenFact],
    ) {
        self.native.set_agent_screen_facts(facts);
    }

    /// Set the session's third-party agent, whose inset in the gutter table
    /// the native views' status row keeps at both ends until a gutter has
    /// been measured from the agent's screen (`specs/Session-Viewer-Status-Bar.md`
    /// SVSB-AREQ5, § Gutters). The Agent Activity view keeps the default
    /// gutter. `None` (unknown) gives the default too.
    pub fn set_status_row_agent(&mut self, agent: Option<ah_domain_types::AgentSoftware>) {
        self.native
            .set_status_row_inset(crate::view::status_bar::status_row_inset(agent));
    }

    /// Set the bridged ACP agent's display name for structured-only sessions and
    /// push the derived passive footer label `<Agent> (ACP)` onto the Activity
    /// view model (the native view is never shown in ACP mode). `None`/empty
    /// clears the label. This label is informational: the render site draws it
    /// without registering any hit zone, so clicking it does nothing and the
    /// toggle stays inert.
    pub fn set_acp_agent_name(&mut self, name: Option<String>) {
        self.acp_agent_name = name.filter(|n| !n.is_empty());
        let label = self.acp_agent_name.as_deref().map(acp_info_label).unwrap_or_default();
        self.activity.set_acp_info_label(label);
    }

    // ── M5: click-to-open configuration ──────────────────────────────────

    /// Enable/disable click-to-open (`session-viewer.click-to-open`). Also
    /// toggles the overlay/hit-zone pass on the native view model.
    pub fn set_click_to_open(&mut self, enabled: bool) {
        self.click_to_open = enabled;
        self.native.click_to_open_enabled = enabled;
    }

    /// Whether click-to-open is enabled.
    pub fn click_to_open_enabled(&self) -> bool {
        self.click_to_open
    }

    /// Set the in-viewer file-open layout (`session-viewer.file-open-split-mode`).
    pub fn set_file_open_split_mode(&mut self, mode: SplitMode) {
        self.file_open_split_mode = mode;
    }

    /// Set the external-mux editor placement (`editor.placement`).
    pub fn set_editor_placement(&mut self, placement: EditorPlacement) {
        self.editor_placement = placement;
    }

    /// Set the editor command template (`editor.open-command`).
    pub fn set_editor_open_command(&mut self, template: impl Into<String>) {
        self.editor_open_command = template.into();
    }

    /// Set the editor program name (`editor`).
    pub fn set_editor_program(&mut self, program: impl Into<String>) {
        self.editor_program = program.into();
    }

    /// Set the workspace root used to read opened files for the in-viewer view.
    pub fn set_workspace_root(&mut self, root: impl Into<PathBuf>) {
        self.workspace_root = Some(root.into());
    }

    /// Install the terminal file-link source map (M4 spans) into the native
    /// view model so clicks can be hit-tested against it.
    pub fn set_terminal_link_spans(&mut self, spans: Vec<LinkSpan>) {
        self.native.set_link_spans(spans);
    }

    /// The number of terminal link spans currently loaded (for tests).
    pub fn link_span_count(&self) -> usize {
        self.native.link_spans.len()
    }

    /// The most recent click-to-open action (for tests / diagnostics).
    pub fn last_open(&self) -> Option<&LastOpen> {
        self.last_open.as_ref()
    }

    /// Take any pending external-mux editor launch the outer loop should
    /// dispatch. Called by the production loop after a click.
    pub fn take_pending_external_open(&mut self) -> Option<ExternalOpen> {
        self.pending_external_open.take()
    }

    /// Whether a click-to-open disambiguation popup is currently shown.
    pub fn disambiguation_open(&self) -> bool {
        self.disambig.is_some()
            && self
                .compositor
                .overlays()
                .iter()
                .any(|o| o.id == DISAMBIG_OVERLAY_ID && o.is_visible())
    }

    /// The [`OpenContext`] assembled from the current click-to-open config.
    fn open_context(&self) -> OpenContext {
        OpenContext {
            backend: self.outer_backend.clone(),
            placement: self.editor_placement,
            split_mode: self.file_open_split_mode,
            open_command: self.editor_open_command.clone(),
            editor: self.editor_program.clone(),
        }
    }

    /// Open the terminal link span at `idx` (into the native model's spans) per
    /// the configured placement. Returns `true` when an action was taken.
    pub fn open_link_span(&mut self, idx: usize) -> bool {
        let span = match self.native.link_spans.get(idx) {
            Some(s) => s.clone(),
            None => return false,
        };
        let action = click_to_open::resolve_open(&self.open_context(), &span);
        self.apply_open_action(action)
    }

    /// Open a single resolved target (used after a disambiguation selection).
    fn open_target(&mut self, target: &LinkTarget) -> bool {
        let action = click_to_open::open_action_for_target(&self.open_context(), target);
        self.apply_open_action(action)
    }

    /// Apply a decided [`OpenAction`]: dispatch to the external mux (recorded as
    /// a pending launch for the outer loop), host an in-viewer view, or raise the
    /// disambiguation popup.
    fn apply_open_action(&mut self, action: OpenAction) -> bool {
        match action {
            OpenAction::ExternalMux {
                backend,
                placement,
                command,
                path,
            } => {
                self.pending_external_open = Some(ExternalOpen {
                    backend: backend.clone(),
                    placement,
                    command: command.clone(),
                    cwd: self.workspace_root.clone(),
                });
                self.last_open = Some(LastOpen::External {
                    backend,
                    placement,
                    command,
                    path,
                });
                true
            }
            OpenAction::InViewer {
                path,
                line,
                col,
                split_mode,
            } => {
                let id = self.open_in_viewer(&path, line, col, split_mode);
                self.last_open = Some(LastOpen::InViewer {
                    id,
                    path,
                    split_mode,
                });
                true
            }
            OpenAction::Disambiguate { targets } => {
                if targets.is_empty() {
                    return false;
                }
                self.open_disambiguation(targets);
                true
            }
        }
    }

    /// Host an opened file as an in-viewer `ah-mux-ah` view laid out per
    /// `split_mode` (`none` = full-screen, else split), reachable via the
    /// status-bar view switcher.
    ///
    /// Per the spec (Click-To-Open-File §"Editor launching and placement"), the
    /// in-viewer case **hosts the editor itself**, "running the editor command in
    /// a new pane's PTY". We assemble the editor command from
    /// `editor.open-command` / `editor` / `$EDITOR` (with `{file}`/`{line}`/`{col}`
    /// substitution — the same shared [`click_to_open`] builder the external-mux
    /// path uses) and [`AhPane::spawn`] it in the pane's PTY, so a real editor
    /// process runs inside the view. The production loop pumps this pane's PTY and
    /// routes keystrokes to it while focused. If the spawn fails (or on a platform
    /// without PTY support) we fall back to a read-only file preview so the view is
    /// never empty.
    fn open_in_viewer(
        &mut self,
        path: &str,
        line: Option<u32>,
        col: Option<u32>,
        split_mode: SplitMode,
    ) -> String {
        self.file_open_seq += 1;
        let id = format!("file:{}:{}", self.file_open_seq, path);
        let (cols, rows) = self.file_pane_dims();
        let mut pane = AhPane::new(id.clone(), cols, rows);
        let title = match (line, col) {
            (Some(l), Some(c)) => format!("{path}:{l}:{c}"),
            (Some(l), None) => format!("{path}:{l}"),
            _ => path.to_string(),
        };

        // Assemble the editor command (argv) via the shared builder and run it in
        // the pane's PTY, mirroring the external-mux command assembly.
        let template = self.open_context().effective_template();
        let argv = click_to_open::build_open_command(&template, path, line, col);
        let cwd = self.workspace_root.clone();
        let spawned = argv.split_first().is_some_and(|(program, args)| {
            let args = args.iter().map(std::ffi::OsString::from).collect::<Vec<_>>();
            pane.spawn_argv(std::ffi::OsStr::new(program), &args, cwd.as_deref(), None)
                .is_ok()
        });

        if spawned {
            self.host_interactive_view(id.clone(), title, pane, split_mode)
        } else {
            // Fallback: no editor process — show the file content read-only so the
            // view is never empty (e.g. spawn unsupported / failed).
            let content = self.file_view_content(path, line, col);
            pane.terminal_state_mut().process_data(content.as_bytes());
            self.host_view(id.clone(), title, pane, split_mode)
        }
    }

    fn file_pane_dims(&self) -> (u16, u16) {
        let w = self.last_area.width.max(20);
        let h = self.last_area.height.saturating_sub(1).max(4);
        (w, h)
    }

    /// Build the byte stream shown in the in-viewer file pane. Reads the file
    /// from the workspace root when available; otherwise shows a header line so
    /// the view is never empty.
    fn file_view_content(&self, path: &str, line: Option<u32>, col: Option<u32>) -> String {
        let loc = match (line, col) {
            (Some(l), Some(c)) => format!(" :{l}:{c}"),
            (Some(l), None) => format!(" :{l}"),
            _ => String::new(),
        };
        let mut out = format!("── {path}{loc} ──\r\n");
        if let Some(root) = &self.workspace_root {
            if let Ok(text) = std::fs::read_to_string(root.join(path)) {
                for l in text.lines() {
                    out.push_str(l);
                    out.push_str("\r\n");
                }
                return out;
            }
        }
        out.push_str("(file content unavailable)\r\n");
        out
    }

    /// Raise the disambiguation popup (an `ah-mux-ah` floating overlay) listing
    /// the candidate targets, expanding from the centre of the surface.
    fn open_disambiguation(&mut self, targets: Vec<LinkTarget>) {
        let area = if self.last_area.width == 0 {
            Rect::new(0, 0, 80, 24)
        } else {
            self.last_area
        };
        let labels: Vec<String> = targets.iter().map(|t| t.path_str()).collect();
        let width = labels
            .iter()
            .map(|l| l.chars().count() as u16)
            .max()
            .unwrap_or(12)
            .saturating_add(4)
            .clamp(12, area.width.max(12));
        let height = (labels.len() as u16 + 2).min(area.height.max(3));
        let rect = centered_overlay_rect(area, width, height);
        let overlay =
            FloatingOverlay::menu(DISAMBIG_OVERLAY_ID, rect, " Open which file? ", labels, 0);
        self.compositor.remove_overlay(DISAMBIG_OVERLAY_ID);
        self.compositor.push_overlay(overlay);
        self.disambig = Some(DisambigState { targets });
    }

    /// Dismiss the disambiguation popup without opening anything.
    fn cancel_disambiguation(&mut self) {
        self.compositor.remove_overlay(DISAMBIG_OVERLAY_ID);
        self.disambig = None;
    }

    /// Handle a key while the disambiguation popup is open. Returns `Some` when
    /// the key was consumed by the popup.
    fn handle_disambiguation_key(&mut self, key: KeyEvent) -> Option<SwitchKeyOutcome> {
        use ratatui::crossterm::event::KeyCode;
        self.disambig.as_ref()?;
        let op = self.resolve_key_operation(key);
        match (key.code, op) {
            (KeyCode::Up, _) | (_, Some(KeyboardOperation::NavigateUp)) => {
                if let Some(o) = self.compositor.overlay_mut(DISAMBIG_OVERLAY_ID) {
                    o.select_prev();
                }
                Some(SwitchKeyOutcome::Composited)
            }
            (KeyCode::Down, _) | (_, Some(KeyboardOperation::NavigateDown)) => {
                if let Some(o) = self.compositor.overlay_mut(DISAMBIG_OVERLAY_ID) {
                    o.select_next();
                }
                Some(SwitchKeyOutcome::Composited)
            }
            (KeyCode::Esc, _) | (_, Some(KeyboardOperation::DismissOverlay)) => {
                self.cancel_disambiguation();
                Some(SwitchKeyOutcome::Composited)
            }
            (KeyCode::Enter, _) | (_, Some(KeyboardOperation::ActivateCurrentItem)) => {
                self.activate_disambiguation_selection();
                Some(SwitchKeyOutcome::Composited)
            }
            _ => None,
        }
    }

    /// Open the currently-highlighted disambiguation candidate and close the
    /// popup.
    fn activate_disambiguation_selection(&mut self) {
        let selected = self
            .compositor
            .overlay_mut(DISAMBIG_OVERLAY_ID)
            .and_then(|o| o.selected_index())
            .unwrap_or(0);
        let target = self.disambig.as_ref().and_then(|d| d.targets.get(selected)).cloned();
        self.cancel_disambiguation();
        if let Some(target) = target {
            self.open_target(&target);
        }
    }

    /// Track the mouse position so the hovered file-path link is underlined.
    /// Returns `true` when a redraw is warranted.
    pub fn handle_mouse_move(&mut self, col: u16, row: u16) -> bool {
        // Motion under an open status-row popup or the Session Analytics view
        // does nothing (SVSB-AREQ11).
        if !self.click_to_open
            || !self.active.is_native()
            || self.status_popup.is_some()
            || self.analytics.is_some()
        {
            return false;
        }
        let changed = self.native.hover_cell != Some((col, row));
        self.native.hover_cell = Some((col, row));
        changed
    }

    /// Open the first visible terminal file-path link, if any — keyboard parity
    /// for `keys:activate-current-item` (spec §Keyboard parity). Returns `true`
    /// when a link was activated.
    fn activate_current_link(&mut self) -> bool {
        if !self.click_to_open {
            return false;
        }
        let top = self.native.last_scroll_top as u32;
        let bottom = top + self.native.last_terminal_area.height as u32;
        let idx = self.native.link_spans.iter().position(|s| s.line >= top && s.line < bottom);
        match idx {
            Some(idx) => self.open_link_span(idx),
            None => false,
        }
    }

    /// Configure the split mode used when hosting the tool-execution follower
    /// pane (from `session-viewer.file-open-split-mode` / `default-split-mode`).
    pub fn set_follower_split_mode(&mut self, mode: SplitMode) {
        self.follower_split_mode = mode;
    }

    /// Record the outer/new-pane multiplexer backend for this session (M3). The
    /// caller computes it via [`ah_mux::select_backend`] on the launch path.
    pub fn set_outer_backend(&mut self, backend: impl Into<String>) {
        self.outer_backend = backend.into();
    }

    /// The outer/new-pane multiplexer backend chosen for this session.
    pub fn outer_backend(&self) -> &str {
        &self.outer_backend
    }

    /// Whether a tool-execution follower pane is currently hosted.
    pub fn has_follower_pane(&self) -> bool {
        self.follower_view_id.is_some()
    }

    pub fn active(&self) -> ActiveUi {
        self.active
    }

    pub fn native(&self) -> &SessionViewerViewModel {
        &self.native
    }

    pub fn native_mut(&mut self) -> &mut SessionViewerViewModel {
        &mut self.native
    }

    pub fn activity(&self) -> &AgentSessionViewModel {
        &self.activity
    }

    pub fn activity_mut(&mut self) -> &mut AgentSessionViewModel {
        &mut self.activity
    }

    /// Current tracked terminal modes (for tests / diagnostics).
    pub fn modes(&self) -> TerminalModes {
        self.modes
    }

    /// The [`TerminalModes`] the active UI wants.
    pub fn target_modes(&self) -> TerminalModes {
        TerminalModes::from_config(match self.active {
            ActiveUi::Native => &self.native_config,
            ActiveUi::Activity => &self.activity_config,
        })
    }

    /// Feed a recorded/live [`ah_core::SessionEvent`] into the Agent Activity
    /// model — regardless of which UI is active, so the hidden Activity model
    /// keeps catching up while the native viewer is shown.
    pub fn feed_session_event(&mut self, event: &ah_core::SessionEvent) -> bool {
        let changed = self.activity.handle_session_event(event);
        // The session host's published prevented-halts count reaches BOTH
        // views, like the snapshot mode does ([`Self::set_fs_snapshot_mode`]):
        // the Activity model adopted it above, and the native viewer — which
        // consumes no session events of its own, only PTY bytes and setters —
        // is told here. Neither counts anything (PHM-AREQ1).
        if let ah_core::SessionEvent::PreventedHalts { count, leaves, .. } = event {
            self.native.set_halts_prevented(*count as usize);
            self.native.set_halts_leaves(leaves.clone());
        }
        // Keep the native footer's `N% ctx` in lockstep with the Activity
        // model's.
        self.sync_native_context_percent();
        changed
    }

    /// Feed raw PTY bytes into the native viewer's shared vt100 [`TerminalState`]
    /// — regardless of which UI is active, so the hidden native model keeps
    /// following the recording while the Activity UI is shown.
    pub fn feed_pty_bytes(&mut self, bytes: &[u8]) {
        self.native.recording_terminal_state.borrow_mut().process_data(bytes);
    }

    /// Size the native view's terminal grid to the followed agent's
    /// terminal (`cols`×`rows`), as its PTY was resized. Its output is drawn
    /// for that grid; fed into one of another width, every line wraps where
    /// the agent's did not.
    pub fn resize_native_grid(&mut self, cols: u16, rows: u16) {
        if cols == 0 || rows == 0 {
            return;
        }
        self.native.recording_terminal_state.borrow_mut().resize(cols, rows);
    }

    /// Number of terminal rows the native model currently holds (for tests).
    pub fn native_total_rows(&self) -> usize {
        self.native.total_rows()
    }

    /// The Agent Activity timeline rows (for tests).
    pub fn activity_rows(&self) -> &[crate::view_model::task_execution::AgentActivityRow] {
        self.activity.activity()
    }

    /// Flip the active UI and reconfigure the terminal to the newly-active UI's
    /// modes. Neither model is torn down; the previously-active one simply stops
    /// rendering while it keeps ingesting its source.
    pub fn toggle<S: TerminalModeSwitch>(&mut self, switch: &mut S) -> io::Result<()> {
        // Structured-only sessions have no native view to switch to — the toggle
        // is inert (the user stays on the Activity UI). Both the F4 key path and
        // the footer-click `SwitchUi` mouse action funnel through here, so gating
        // this one method makes the whole switch a no-op for those sessions. (In
        // practice the affordance is not even drawn, so `SwitchUi` never fires;
        // this is the defensive belt-and-braces guard for any other toggle path,
        // e.g. a remapped binding surfaced through the Activity model's message.)
        if !self.has_native_view {
            return Ok(());
        }
        self.set_active(self.active.toggled(), switch)
    }

    /// Whether this session has a native third-party TUI reachable via the runtime
    /// switch (record/replay path). `false` for structured-only sessions (e.g. the
    /// ACP interactive path) — for those the switch affordance is hidden and the
    /// toggle is inert. Exposed for the outer loop and tests.
    pub fn has_native_view(&self) -> bool {
        self.has_native_view
    }

    /// Make `target` the active primary UI and reconfigure the terminal to its
    /// modes. A no-op reconfiguration when `target` is already active. Used by
    /// both the M2 toggle and the M3 view switcher (which can jump to either
    /// primary view directly).
    pub fn set_active<S: TerminalModeSwitch>(
        &mut self,
        target: ActiveUi,
        switch: &mut S,
    ) -> io::Result<()> {
        self.active = target;
        // Keep the status-bar switcher's current entry in sync.
        self.switcher.set_active_primary(self.active.is_activity());
        let target_modes = self.target_modes();
        let was_alternate = self.modes.alternate_screen;
        let result = reconfigure_terminal(switch, &mut self.modes, &target_modes);
        if self.modes.alternate_screen != was_alternate {
            self.screen_switched = true;
        }
        result
    }

    // ── M3: status-bar view switcher input ───────────────────────────────

    /// Advance the status-bar view switcher to the next entry and apply the
    /// selection (switch primary view / focus the hosted view), refreshing the
    /// open sub-menu popup so it reflects the new current entry. This is the
    /// production path bound to `keys:open-view-switcher` and generalizes the
    /// M2 Native ⇄ Activity toggle across every session view + opened file.
    pub fn cycle_view_switcher<S: TerminalModeSwitch>(&mut self, switch: &mut S) -> io::Result<()> {
        self.switcher.cycle_next();
        self.apply_switcher_selection(switch)?;
        // Keep (or open) the sub-menu popup so the user sees the live selection.
        self.refresh_view_switcher_submenu();
        Ok(())
    }

    /// Apply the switcher's currently-selected view: flip to the selected
    /// primary UI, or focus the selected hosted view.
    fn apply_switcher_selection<S: TerminalModeSwitch>(
        &mut self,
        switch: &mut S,
    ) -> io::Result<()> {
        match self.switcher.current_view().cloned() {
            Some(ViewRef::PrimaryNative) => {
                if !self.active.is_native() {
                    self.set_active(ActiveUi::Native, switch)?;
                }
            }
            Some(ViewRef::PrimaryActivity) => {
                if !self.active.is_activity() {
                    self.set_active(ActiveUi::Activity, switch)?;
                }
            }
            Some(ViewRef::Hosted(id)) => {
                self.compositor.focus_view(&id);
            }
            None => {}
        }
        Ok(())
    }

    /// Remove any stale switcher sub-menu overlay and push a fresh one reflecting
    /// the current selection, anchored to expand upward from the status bar.
    fn refresh_view_switcher_submenu(&mut self) {
        self.compositor.remove_overlay(VIEW_SWITCHER_OVERLAY_ID);
        let area = if self.last_area.width == 0 {
            Rect::new(0, 0, 80, 24)
        } else {
            self.last_area
        };
        let overlay = self.switcher.build_submenu(area);
        self.compositor.push_overlay(overlay);
    }

    // ── M3: tool-execution follower pane ─────────────────────────────────

    /// Toggle the in-viewer tool-execution follower pane
    /// (`show-sandbox-execution` / `Ctrl+Shift+T`). Opening hosts the sandbox
    /// terminal snapshot as an `ah-mux-ah` pane on the shared compositor;
    /// pressing again closes it. Returns `true` when a follower is now open.
    pub fn toggle_follower_pane(&mut self) -> bool {
        if let Some(id) = self.follower_view_id.take() {
            self.close_hosted_view(&id);
            false
        } else {
            let bytes = self.native_terminal_snapshot_bytes();
            self.follower_seq += 1;
            let exec_id = format!("exec-{}", self.follower_seq);
            let id = self.host_follower_pane(&exec_id, &bytes, self.follower_split_mode);
            self.follower_view_id = Some(id);
            true
        }
    }

    /// Snapshot the native SessionViewer's recorded vt100 terminal into a byte
    /// stream that recreates the same visible grid when replayed into the
    /// follower pane's fresh parser (the sandbox's live TTY content).
    fn native_terminal_snapshot_bytes(&self) -> Vec<u8> {
        self.native.recording_terminal_state.borrow().snapshot_formatted()
    }

    /// Render the active UI, repopulating its hit-test registry (which now
    /// carries the footer switch zone).
    pub fn render<B: Backend>(&mut self, terminal: &mut Terminal<B>) -> io::Result<()> {
        self.refresh_live_status();
        self.sync_native_usage();
        self.pump_status_widgets();
        // The Session Analytics view covers the whole terminal and owns the
        // frame: no cursor, nothing of the session's view drawn under it.
        if let Some(analytics) = self.analytics.as_mut() {
            let theme = &self.theme;
            let last_area = &mut self.last_area;
            let frame_cursor = &mut self.frame_cursor;
            terminal.draw(|f| {
                let area = f.area();
                *last_area = area;
                crate::view::analytics_view::render_analytics_screen(f, analytics, area, theme);
                let cursor = FrameCursor::resolve(Some(OverlayCursor::hidden()), None);
                apply_frame_cursor(f, cursor);
                theme.finish_frame(f.buffer_mut());
                *frame_cursor = cursor;
            })?;
            return Ok(());
        }
        let status_widgets = &mut self.status_widgets;
        // Split the field borrows so the primary view model, its hit registry,
        // the compositor, and `last_area` can all be used inside the single
        // `draw` closure (they are disjoint fields of `self`).
        let active = self.active;
        let compositor = &mut self.compositor;
        let theme = &self.theme;
        let last_area = &mut self.last_area;
        // Status-bar view-switcher chrome (M3): only drawn once the switcher has
        // grown past the two primary views (an opened file / follower pane), so
        // the default two-view case renders byte-identically to M2 (parity via
        // the same gating precedent as the M2 switch affordance).
        let switcher_label = if self.switcher.len() > 2 {
            Some(format!(
                " \u{29c9} {} \u{25be} ",
                self.switcher.current_label()
            ))
        } else {
            None
        };
        let switcher_zone = &mut self.switcher_zone;
        *switcher_zone = None;
        let palette = self.palette.as_ref();
        let palette_rect = &mut self.palette_rect;
        *palette_rect = None;
        // The open status-row popup (SVSB-AREQ11), its content drawn from
        // the Activity model's usage source in either view: the one view
        // model the `F2` sidebar reads too.
        // The inbox list's rows (operator decision Q1 of 2026-11-21), read
        // from the inbox source while the list is open.
        let inbox_items = (self.status_popup.as_ref().map(StatusPopup::kind)
            == Some(&StatusPopupKind::Inbox))
        .then(|| self.inbox.as_ref().map(|inbox| inbox.items()).unwrap_or_default());
        let status_popup = &mut self.status_popup;
        // The account picker over the account popup (SVSB-AREQ7), a dialog
        // drawn above it with the zones it reports.
        let account_switch = &mut self.account_switch;
        let account_switch_layout = &mut self.account_switch_layout;
        let usage = self.activity.session_usage();
        let versions = Some(&self.versions);
        // The halts popup lists the published leaves the active view's
        // halts indicator counts (both views hold the same publication,
        // [`Self::feed_session_event`]); copied before the Native branch
        // borrows that view mutably (at most one entry per leaf).
        let halts_leaves = match active {
            ActiveUi::Activity => self.activity.footer_indicators().halts_leaves,
            ActiveUi::Native => self.native.halts_leaves.clone(),
        };
        // The frame's hardware cursor (`specs/ah-agent-record.md` §6.0.6):
        // the topmost thing that takes the keys owns it. Above the primary
        // view come the compositor's layer (a focused live pane shows its
        // own cursor, a popup menu hides it) and then the command palette.
        let frame_cursor = &mut self.frame_cursor;
        let layer_cursor = |compositor: &ViewCompositor, area: Rect, below: FrameCursor| {
            if compositor.has_visible_overlay() {
                FrameCursor::resolve(Some(OverlayCursor::hidden()), None)
            } else {
                compositor.focused_pane_cursor(area).unwrap_or(below)
            }
        };
        match active {
            ActiveUi::Activity => {
                self.activity_reg.clear();
                let reg = &mut self.activity_reg;
                let vm = &self.activity;
                terminal.draw(|f| {
                    let area = f.area();
                    *last_area = area;
                    // Pass 1+2: primary pane content + viewer chrome. The
                    // Activity view positions its own composer's cursor; the
                    // live recorder's has no composer, so it shows none.
                    render_agent_session(f, vm, theme, Some(reg));
                    let mut cursor = FrameCursor::default();
                    if let Some(label) = &switcher_label {
                        *switcher_zone =
                            Some(draw_switcher_chrome(f.buffer_mut(), area, label, theme));
                    }
                    // Pass 3: hosted panes + overlay pass, z-topmost.
                    if compositor.needs_layer() {
                        compositor.render_layer(area, f.buffer_mut(), true);
                        cursor = layer_cursor(compositor, area, cursor);
                        apply_frame_cursor(f, cursor);
                    }
                    if let Some(popup) = status_popup.as_mut() {
                        let anchor = find_anchor(reg.zones(), popup);
                        draw_status_popup(
                            f,
                            popup,
                            anchor,
                            StatusPopupSources {
                                usage,
                                widgets: status_widgets,
                                versions,
                                halts_leaves: &halts_leaves,
                                inbox: inbox_items.as_deref(),
                            },
                            theme,
                        );
                        render_account_switch(
                            f,
                            account_switch,
                            account_switch_layout,
                            usage,
                            theme,
                        );
                        cursor = FrameCursor::resolve(Some(OverlayCursor::hidden()), None);
                        apply_frame_cursor(f, cursor);
                    }
                    if let Some(palette) = palette {
                        let (rect, palette_cursor) =
                            render_command_palette(f, area, palette, theme);
                        *palette_rect = Some(rect);
                        cursor = FrameCursor::resolve(Some(palette_cursor), None);
                        apply_frame_cursor(f, cursor);
                    }
                    // A `terminal` theme's dim roles (TCT-AREQ2).
                    theme.finish_frame(f.buffer_mut());
                    *frame_cursor = cursor;
                })?;
            }
            ActiveUi::Native => {
                self.native_reg.clear();
                let reg = &mut self.native_reg;
                let vm = &mut self.native;
                terminal.draw(|f| {
                    let area = f.area();
                    *last_area = area;
                    let mut cursor = render_session_viewer_frame(f, vm, reg, theme);
                    if let Some(label) = &switcher_label {
                        *switcher_zone =
                            Some(draw_switcher_chrome(f.buffer_mut(), area, label, theme));
                    }
                    if compositor.needs_layer() {
                        compositor.render_layer(area, f.buffer_mut(), true);
                        cursor = layer_cursor(compositor, area, cursor);
                    }
                    if let Some(popup) = status_popup.as_mut() {
                        let anchor = find_anchor(reg.zones(), popup);
                        draw_status_popup(
                            f,
                            popup,
                            anchor,
                            StatusPopupSources {
                                usage,
                                widgets: status_widgets,
                                versions,
                                halts_leaves: &halts_leaves,
                                inbox: inbox_items.as_deref(),
                            },
                            theme,
                        );
                        render_account_switch(
                            f,
                            account_switch,
                            account_switch_layout,
                            usage,
                            theme,
                        );
                        cursor = FrameCursor::resolve(Some(OverlayCursor::hidden()), None);
                    }
                    if let Some(palette) = palette {
                        let (rect, palette_cursor) =
                            render_command_palette(f, area, palette, theme);
                        *palette_rect = Some(rect);
                        cursor = FrameCursor::resolve(Some(palette_cursor), None);
                    }
                    apply_frame_cursor(f, cursor);
                    // A `terminal` theme's dim roles (TCT-AREQ2).
                    theme.finish_frame(f.buffer_mut());
                    *frame_cursor = cursor;
                })?;
            }
        }
        Ok(())
    }

    /// The hardware cursor the most recent [`Self::render`] decided
    /// (`specs/ah-agent-record.md` §6.0.6).
    pub fn frame_cursor(&self) -> FrameCursor {
        self.frame_cursor
    }

    /// The bytes that complete the most recent frame's cursor on the
    /// terminal, to be written right after it (§6.0.6 CUR-AREQ5): ratatui
    /// shows and positions a visible cursor itself, but moves no hidden one
    /// and knows no shape, so these move a hidden cursor to its cell (where
    /// an input method and a screen reader still look for it) and select the
    /// cursor's shape when it changed.
    pub fn cursor_frame_suffix(&mut self) -> Vec<u8> {
        let mut bytes = self.frame_cursor.hidden_placement();
        bytes.extend_from_slice(&self.cursor_shape.sync(self.frame_cursor.shape));
        bytes
    }

    /// Forget which cursor shape the terminal has, so the next frame writes
    /// it again: a frame the terminal never took (the live relay refused it)
    /// may have carried a shape change.
    pub fn forget_cursor_shape(&mut self) {
        self.cursor_shape = CursorShapeSync::default();
    }

    /// The clickable status-bar view-switcher zone from the most recent render
    /// (for tests / mouse routing); `None` when the switcher chrome is hidden.
    pub fn switcher_zone(&self) -> Option<Rect> {
        self.switcher_zone
    }

    /// The centre cell of the footer switch affordance in the active UI, as
    /// registered by the most recent [`render`](Self::render). Used by tests to
    /// drive a coordinate-based footer click.
    pub fn switch_zone_cell(&self) -> Option<(u16, u16)> {
        let center =
            |rect: ratatui::layout::Rect| (rect.x + rect.width / 2, rect.y + rect.height / 2);
        match self.active {
            ActiveUi::Activity => self
                .activity_reg
                .zones()
                .iter()
                .find(|z| z.action == AgentSessionMouseAction::SwitchUi)
                .map(|z| center(z.rect)),
            ActiveUi::Native => self
                .native_reg
                .zones()
                .iter()
                .find(|z| matches!(z.action, SessionViewerMouseAction::SwitchUi))
                .map(|z| center(z.rect)),
        }
    }

    // ── M3: consolidated view composition ────────────────────────────────

    /// The consolidated view-composition layer.
    pub fn compositor(&self) -> &ViewCompositor {
        &self.compositor
    }

    /// Mutable access to the view-composition layer.
    pub fn compositor_mut(&mut self) -> &mut ViewCompositor {
        &mut self.compositor
    }

    /// The status-bar view switcher.
    pub fn switcher(&self) -> &ViewSwitcher {
        &self.switcher
    }

    /// Mutable access to the status-bar view switcher.
    pub fn switcher_mut(&mut self) -> &mut ViewSwitcher {
        &mut self.switcher
    }

    /// Host an in-viewer view laid out per `split_mode` (the shared
    /// session-launcher algorithm: `none` = full-screen, else split), and add it
    /// to the status-bar switcher. Returns the hosted view id.
    pub fn host_view(
        &mut self,
        id: impl Into<String>,
        title: impl Into<String>,
        pane: AhPane,
        split_mode: SplitMode,
    ) -> String {
        let title = title.into();
        let id = self.compositor.host_view(id, title.clone(), pane, split_mode);
        self.switcher.add_view(title, ViewRef::Hosted(id.clone()));
        id
    }

    /// Host an **interactive** in-viewer view (a live editor pane running in its
    /// own PTY — M5 click-to-open) and add it to the status-bar switcher. The
    /// production loop pumps the pane's PTY and routes keystrokes/resizes to it
    /// while focused. Returns the hosted view id.
    pub fn host_interactive_view(
        &mut self,
        id: impl Into<String>,
        title: impl Into<String>,
        pane: AhPane,
        split_mode: SplitMode,
    ) -> String {
        let title = title.into();
        let id = self.compositor.host_interactive_view(id, title.clone(), pane, split_mode);
        self.switcher.add_view(title, ViewRef::Hosted(id.clone()));
        id
    }

    /// Whether the viewer hosts any view of its own (an opened file, a
    /// follower pane, a workspace tool): the live recorder pumps their panes
    /// only while there is one.
    pub fn has_hosted_views(&self) -> bool {
        self.compositor.hosted_len() > 0
    }

    /// Whether a live interactive editor pane currently has focus — the gate the
    /// production loop uses to route keystrokes to the editor rather than the
    /// session viewer.
    pub fn has_interactive_focus(&self) -> bool {
        self.compositor.has_interactive_focus()
    }

    /// Non-blockingly drain the interactive hosted panes' PTYs (the M5 editor)
    /// into their terminal state and reap exited children. Returns the raw
    /// [`InteractivePumpOutcome`]; the caller decides how to react (the production
    /// loop redraws on output and closes exited views). A cheap no-op when no
    /// interactive pane is open, so the read-only follower / no-hosted-view cases
    /// behave exactly as before.
    pub fn pump_interactive_panes(&mut self) -> crate::compositor::InteractivePumpOutcome {
        self.compositor.pump_interactive_panes()
    }

    /// Pump the interactive editor panes and close exited views only after their
    /// final terminal state has been rendered. Returns `true` when a redraw is
    /// warranted (output was produced, a final frame is pending, or a view closed).
    /// This is the convenience the production loop calls each PTY-pump tick.
    pub fn pump_and_reap_editors(&mut self) -> bool {
        let outcome = self.compositor.pump_interactive_panes();
        let mut redraw = outcome.had_output || outcome.final_frame_pending;
        for id in outcome.exited {
            self.close_hosted_view(&id);
            redraw = true;
        }
        redraw
    }

    /// Propagate a terminal resize to any live interactive editor panes so their
    /// PTY tracks the on-screen geometry (`SIGWINCH`). No-op when none are open.
    pub fn resize_interactive_panes(&mut self, cols: u16, rows: u16) {
        let area = Rect::new(0, 0, cols, rows);
        self.compositor.resize_interactive_panes(area);
    }

    /// Host a tool-execution follower pane (`show-sandbox-execution` /
    /// `Ctrl+Shift+T`) — an `ah-mux-ah` pane fed with the recorded follower TTY
    /// bytes — through the **same** compositor as every other view. Splits or
    /// full-screens it per `split_mode`.
    pub fn host_follower_pane(
        &mut self,
        execution_id: &str,
        follower_bytes: &[u8],
        split_mode: SplitMode,
    ) -> String {
        let (cols, rows) = self.follower_pane_dims();
        let mut pane = AhPane::new(format!("follower:{execution_id}"), cols, rows);
        pane.terminal_state_mut().process_data(follower_bytes);
        let title = format!("follower {execution_id}");
        self.host_view(format!("follower:{execution_id}"), title, pane, split_mode)
    }

    fn follower_pane_dims(&self) -> (u16, u16) {
        let w = self.last_area.width.max(20);
        let h = self.last_area.height.saturating_sub(1).max(4);
        (w, h)
    }

    /// Close a hosted view and drop it from the switcher; layout restores.
    pub fn close_hosted_view(&mut self, id: &str) -> bool {
        let removed = self.compositor.close_view(id);
        if removed {
            self.switcher.remove_view(&ViewRef::Hosted(id.to_string()));
        }
        removed
    }

    /// Push a floating overlay (popup / sub-menu) onto the compositor's overlay
    /// stack; it is drawn in the overlay pass on top of the pane content.
    pub fn push_overlay(&mut self, overlay: FloatingOverlay) {
        self.compositor.push_overlay(overlay);
    }

    /// Dismiss the top-most visible overlay — `keys:dismiss-overlay`.
    pub fn dismiss_top_overlay(&mut self) -> bool {
        self.compositor.dismiss_top_overlay()
    }

    /// Open the status-bar view-switcher sub-menu popup (an `ah-mux-ah` floating
    /// overlay) listing every session view, anchored to expand upward from the
    /// status bar.
    pub fn open_view_switcher_submenu(&mut self) {
        self.refresh_view_switcher_submenu();
    }

    /// Whether the status-bar view-switcher sub-menu popup is currently shown.
    pub fn view_switcher_submenu_open(&self) -> bool {
        self.compositor
            .overlays()
            .iter()
            .any(|o| o.id == VIEW_SWITCHER_OVERLAY_ID && o.is_visible())
    }

    /// Whether `key` resolves to [`KeyboardOperation::ToggleAgentActivityUi`]
    /// through the **active** model's minor-mode table. Public so the outer loop
    /// and tests can check the binding directly.
    pub fn key_resolves_toggle(&mut self, key: KeyEvent) -> bool {
        match self.active {
            ActiveUi::Native => {
                SESSION_VIEWER_MODE.resolve_key_to_operation(&key, &self.settings)
                    == Some(KeyboardOperation::ToggleAgentActivityUi)
            }
            ActiveUi::Activity => {
                ACTIVITY_NAV_MODE.resolve_key_to_operation(&key, &self.settings)
                    == Some(KeyboardOperation::ToggleAgentActivityUi)
            }
        }
    }

    /// Resolve `key` to a [`KeyboardOperation`] through the **active** primary
    /// view's minor-mode table.
    fn resolve_key_operation(&self, key: KeyEvent) -> Option<KeyboardOperation> {
        match self.active {
            ActiveUi::Native => SESSION_VIEWER_MODE.resolve_key_to_operation(&key, &self.settings),
            ActiveUi::Activity => ACTIVITY_NAV_MODE.resolve_key_to_operation(&key, &self.settings),
        }
    }

    /// Dispatch a key event. The toggle binding — resolved through the active
    /// model's minor-mode table — flips the UI and reconfigures the terminal;
    /// the M3 view-switcher / follower / overlay-dismiss bindings drive the
    /// composition layer; otherwise the key is forwarded to the active model.
    pub fn handle_key<S: TerminalModeSwitch>(
        &mut self,
        key: KeyEvent,
        switch: &mut S,
    ) -> io::Result<SwitchKeyOutcome> {
        // The Session Analytics view takes every key.
        if self.analytics.is_some() {
            self.handle_analytics_key(key);
            return Ok(SwitchKeyOutcome::Composited);
        }
        // The account picker over the account popup takes every key.
        if self.account_switch.is_some() {
            self.handle_account_switch_key(key);
            return Ok(SwitchKeyOutcome::Composited);
        }
        // An open status-row popup takes every key (SVSB-AREQ11).
        if self.status_popup.is_some() {
            self.handle_status_popup_key(key);
            return Ok(SwitchKeyOutcome::Composited);
        }
        // M5: a click-to-open disambiguation popup captures keys first (arrow
        // navigation, activate, dismiss) before they reach the primary view.
        if self.disambig.is_some() {
            if let Some(outcome) = self.handle_disambiguation_key(key) {
                return Ok(outcome);
            }
        }
        // M5: when a live interactive editor pane is focused (an in-viewer
        // click-to-open editor), keystrokes drive the editor's PTY instead of the
        // session viewer. The user leaves it by quitting the editor (the child
        // exits, and the loop's PTY pump closes the view and restores focus).
        if self.compositor.has_interactive_focus() {
            if let Some(pane) = self.compositor.focused_interactive_pane_mut() {
                let _ = pane.send_key(&key);
                return Ok(SwitchKeyOutcome::Composited);
            }
        }
        // Share popup (Session-Sharing M12) is reachable from EITHER primary
        // view. The share binding lives in the Activity model's minor-mode table,
        // so `resolve_key_operation` (which consults the *active* view's table)
        // would miss it while the native SessionViewer is active — the initial
        // state for `ah session view`. Resolve it against the Activity table
        // directly, open the popup, and surface the Activity UI so it renders.
        if ACTIVITY_NAV_MODE.resolve_key_to_operation(&key, &self.settings)
            == Some(KeyboardOperation::ShareSession)
        {
            self.activity.open_share(false, None);
            if !self.active.is_activity() {
                self.set_active(ActiveUi::Activity, switch)?;
            }
            return Ok(SwitchKeyOutcome::Composited);
        }
        match self.resolve_key_operation(key) {
            Some(KeyboardOperation::ToggleAgentActivityUi) => {
                self.toggle(switch)?;
                return Ok(SwitchKeyOutcome::Toggled);
            }
            Some(KeyboardOperation::ActivateCurrentItem)
                if self.active.is_native() && self.keystroke_tx.is_none() =>
            {
                // Keyboard parity for click-to-open: open the current file link.
                // Suppressed when a live follower is attached (Session-Sharing
                // M12) — there Enter is essential input for the remote agent's
                // prompt and must be forwarded, not consumed locally.
                self.activate_current_link();
                return Ok(SwitchKeyOutcome::Composited);
            }
            Some(KeyboardOperation::OpenViewSwitcher) => {
                self.cycle_view_switcher(switch)?;
                return Ok(SwitchKeyOutcome::Composited);
            }
            Some(KeyboardOperation::ShowExecutionFollower) => {
                self.toggle_follower_pane();
                return Ok(SwitchKeyOutcome::Composited);
            }
            Some(KeyboardOperation::DismissOverlay) if self.compositor.has_visible_overlay() => {
                // A visible composition overlay (e.g. the view-switcher sub-menu)
                // is dismissed before the key reaches the primary view.
                self.compositor.dismiss_top_overlay();
                self.compositor.prune_overlays();
                return Ok(SwitchKeyOutcome::Composited);
            }
            _ => {}
        }
        match self.active {
            ActiveUi::Activity => {
                if let Some(msg) = self.activity.handle_key_with_minor_modes(key) {
                    // The model may also surface the toggle via its message path
                    // (e.g. a remapped binding resolved inside the model).
                    if msg == AgentSessionMsg::ToggleAgentActivityUi {
                        self.toggle(switch)?;
                        return Ok(SwitchKeyOutcome::Toggled);
                    }
                    return Ok(SwitchKeyOutcome::Activity(msg));
                }
                Ok(SwitchKeyOutcome::Ignored)
            }
            ActiveUi::Native => Ok(SwitchKeyOutcome::Native(self.handle_native_key(key))),
        }
    }

    /// Minimal native-viewer key handling used while the SessionViewer is the
    /// active UI inside the switchable loop: scrolling and quit. (The richer
    /// instruction-overlay/search flows remain in `ViewerEventLoop` for the
    /// standalone replay path.)
    fn handle_native_key(&mut self, key: KeyEvent) -> NativeKeyOutcome {
        use ratatui::crossterm::event::{KeyCode, KeyModifiers};
        let viewport = self.native.display_rows() as usize;

        // Interactive live-follower path (Session-Sharing M12 / `ah session
        // view`): when attached to a live recorder session socket, most keys are
        // forwarded to the remote agent's PTY. History navigation (PageUp/
        // PageDown) stays local so the viewer's scrollback is still reachable, and
        // a dedicated detach chord (Ctrl+Alt+Q) leaves the viewer without being
        // swallowed by the remote (the F4 toggle / Ctrl+Alt+S share chords are
        // intercepted earlier in `handle_key`).
        if let Some(tx) = self.keystroke_tx.clone() {
            match key.code {
                KeyCode::PageUp => {
                    self.native.scroll_up(viewport);
                    return NativeKeyOutcome::Redraw;
                }
                KeyCode::PageDown => {
                    self.native.scroll_down(viewport, viewport);
                    return NativeKeyOutcome::Redraw;
                }
                KeyCode::Char('q') | KeyCode::Char('Q')
                    if key.modifiers.contains(KeyModifiers::CONTROL)
                        && key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    return NativeKeyOutcome::Quit;
                }
                _ => {
                    if let Some(bytes) = encode_key_to_bytes(&key) {
                        // Best-effort: a closed channel means the follower exited;
                        // the loop will observe EOF on the PTY side and quit.
                        let _ = tx.send(bytes);
                    }
                    // The remote echoes back through the PTY stream; still request
                    // a redraw so any local chrome updates promptly.
                    return NativeKeyOutcome::Redraw;
                }
            }
        }

        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => NativeKeyOutcome::Quit,
            KeyCode::Up => {
                self.native.scroll_up(1);
                NativeKeyOutcome::Redraw
            }
            KeyCode::Down => {
                self.native.scroll_down(1, viewport);
                NativeKeyOutcome::Redraw
            }
            KeyCode::PageUp => {
                self.native.scroll_up(viewport);
                NativeKeyOutcome::Redraw
            }
            KeyCode::PageDown => {
                self.native.scroll_down(viewport, viewport);
                NativeKeyOutcome::Redraw
            }
            _ => NativeKeyOutcome::None,
        }
    }

    /// Dispatch a mouse click at `(col, row)`. A click on the footer switch
    /// affordance flips the UI; otherwise it is forwarded to the active model.
    pub fn handle_mouse_click<S: TerminalModeSwitch>(
        &mut self,
        col: u16,
        row: u16,
        switch: &mut S,
    ) -> io::Result<SwitchMouseOutcome> {
        // The Session Analytics view takes every click and has no target.
        if self.analytics.is_some() {
            return Ok(SwitchMouseOutcome::Composited);
        }
        // M5: a click inside an open disambiguation popup selects + opens that
        // candidate (or dismisses when clicking outside it).
        if self.disambig.is_some() {
            if let Some(rect) = self
                .compositor
                .overlays()
                .iter()
                .find(|o| o.id == DISAMBIG_OVERLAY_ID && o.is_visible())
                .map(|o| o.area)
            {
                // Items begin one row below the top border.
                let inner_top = rect.y + 1;
                if col >= rect.x
                    && col < rect.x + rect.width
                    && row >= inner_top
                    && row < rect.y + rect.height.saturating_sub(1)
                {
                    let idx = (row - inner_top) as usize;
                    if let Some(o) = self.compositor.overlay_mut(DISAMBIG_OVERLAY_ID) {
                        if idx < o.items.len() {
                            o.select(idx);
                        }
                    }
                    self.activate_disambiguation_selection();
                } else {
                    self.cancel_disambiguation();
                }
                return Ok(SwitchMouseOutcome::Composited);
            }
        }
        // The account picker over the account popup: a click on one of its
        // zones acts on it, a click elsewhere does nothing.
        if self.account_switch.is_some() {
            self.handle_account_switch_click(col, row);
            return Ok(SwitchMouseOutcome::Composited);
        }
        // An open status-row popup (SVSB-AREQ11): a click inside goes to its
        // content's target, a click outside closes it and does nothing else.
        if self.status_popup.is_some() {
            self.handle_status_popup_click(col, row);
            return Ok(SwitchMouseOutcome::Composited);
        }
        // The command palette (§6.0.5 LRK-AREQ4): a click outside it closes
        // it; a click inside does nothing else.
        if self.palette.is_some() {
            let inside = self.palette_rect.is_some_and(|r| {
                col >= r.x && col < r.x + r.width && row >= r.y && row < r.y + r.height
            });
            if !inside {
                self.close_palette();
            }
            return Ok(SwitchMouseOutcome::Composited);
        }
        // A click on the status-bar view-switcher zone (shown only when the
        // switcher has grown past the two primary views) opens its sub-menu.
        if let Some(zone) = self.switcher_zone {
            if col >= zone.x
                && col < zone.x + zone.width
                && row >= zone.y
                && row < zone.y + zone.height
            {
                self.open_view_switcher_submenu();
                return Ok(SwitchMouseOutcome::Composited);
            }
        }
        match self.active {
            ActiveUi::Activity => {
                if let Some(hit) = self.activity_reg.hit_test(col, row) {
                    if hit.action == AgentSessionMouseAction::SwitchUi {
                        self.toggle(switch)?;
                        return Ok(SwitchMouseOutcome::Toggled);
                    }
                    if hit.action == AgentSessionMouseAction::OpenContextBreakdown {
                        self.open_context_popup();
                        return Ok(SwitchMouseOutcome::Composited);
                    }
                    if hit.action == AgentSessionMouseAction::OpenCostPopup {
                        let at = anchor_index_of(
                            self.activity_reg.zones(),
                            &StatusPopupKind::Cost,
                            hit.rect,
                        );
                        self.open_cost_popup_at(at);
                        return Ok(SwitchMouseOutcome::Composited);
                    }
                    if hit.action == AgentSessionMouseAction::OpenAccountPopup {
                        self.open_account_popup();
                        return Ok(SwitchMouseOutcome::Composited);
                    }
                    if hit.action == AgentSessionMouseAction::OpenHaltsPopup {
                        self.open_halts_popup();
                        return Ok(SwitchMouseOutcome::Composited);
                    }
                    if let AgentSessionMouseAction::ContributedWidget(index) = hit.action {
                        self.activate_contributed_widget(index);
                        return Ok(SwitchMouseOutcome::Composited);
                    }
                    // The shortcut widgets run their commands without the
                    // leader (SVSB-AREQ14).
                    match hit.action {
                        AgentSessionMouseAction::InboxNext => {
                            self.step_inbox(InboxStep::Next);
                            return Ok(SwitchMouseOutcome::Composited);
                        }
                        AgentSessionMouseAction::OpenInbox => {
                            self.open_inbox_list();
                            return Ok(SwitchMouseOutcome::Composited);
                        }
                        AgentSessionMouseAction::NewConversation => {
                            self.new_conversation(switch)?;
                            return Ok(SwitchMouseOutcome::Composited);
                        }
                        AgentSessionMouseAction::ShowAllShortcuts => {
                            self.show_all_shortcuts();
                            return Ok(SwitchMouseOutcome::Composited);
                        }
                        AgentSessionMouseAction::EnterLeader => {
                            self.leader_pending = true;
                            self.refresh_live_status();
                            return Ok(SwitchMouseOutcome::Composited);
                        }
                        // A `tools` chip does what its follower does
                        // (SVSB-AREQ13).
                        AgentSessionMouseAction::OpenWorkspaceTool(tool) => {
                            self.open_workspace_tool(tool, ToolOpening::OpenOrFocus);
                            return Ok(SwitchMouseOutcome::Composited);
                        }
                        _ => {}
                    }
                    let msg = self.activity.handle_mouse_action(hit.action);
                    return Ok(SwitchMouseOutcome::Activity(msg));
                }
                Ok(SwitchMouseOutcome::Ignored)
            }
            ActiveUi::Native => {
                if let Some(hit) = self.native_reg.hit_test(col, row) {
                    match hit.action {
                        SessionViewerMouseAction::SwitchUi => {
                            self.toggle(switch)?;
                            return Ok(SwitchMouseOutcome::Toggled);
                        }
                        SessionViewerMouseAction::OpenFileLink(idx) => {
                            // M5: click on a detected file-path link opens the
                            // target(s) per the configured placement.
                            self.open_link_span(idx);
                            return Ok(SwitchMouseOutcome::Composited);
                        }
                        // The live recorder's status row (§6.0.5): the leader
                        // caption enters leader mode, `‹`/`›` step the inbox.
                        SessionViewerMouseAction::EnterLeader => {
                            self.leader_pending = true;
                            return Ok(SwitchMouseOutcome::Composited);
                        }
                        SessionViewerMouseAction::InboxPrev => {
                            self.step_inbox(InboxStep::Prev);
                            return Ok(SwitchMouseOutcome::Composited);
                        }
                        SessionViewerMouseAction::InboxNext => {
                            self.step_inbox(InboxStep::Next);
                            return Ok(SwitchMouseOutcome::Composited);
                        }
                        // The bell opens the inbox list (operator decision Q1
                        // of 2026-11-21).
                        SessionViewerMouseAction::OpenInbox => {
                            self.open_inbox_list();
                            return Ok(SwitchMouseOutcome::Composited);
                        }
                        // `n New conversation` and `? All shortcuts` run
                        // their commands without the leader (SVSB-AREQ14).
                        SessionViewerMouseAction::NewConversation => {
                            self.new_conversation(switch)?;
                            return Ok(SwitchMouseOutcome::Composited);
                        }
                        SessionViewerMouseAction::ShowAllShortcuts => {
                            self.show_all_shortcuts();
                            return Ok(SwitchMouseOutcome::Composited);
                        }
                        // A `tools` chip does what its follower does
                        // (SVSB-AREQ13): it opens the tool, or focuses the
                        // one already open, without the leader.
                        SessionViewerMouseAction::OpenWorkspaceTool(tool) => {
                            self.open_workspace_tool(tool, ToolOpening::OpenOrFocus);
                            return Ok(SwitchMouseOutcome::Composited);
                        }
                        // `N% ctx` opens the context breakdown (SVSB-AREQ3).
                        SessionViewerMouseAction::OpenContextBreakdown => {
                            self.open_context_popup();
                            return Ok(SwitchMouseOutcome::Composited);
                        }
                        // The cost and spending-rate segments open the cost
                        // popup (SVSB-AREQ6, SVSB-AREQ10).
                        SessionViewerMouseAction::OpenCostPopup => {
                            let at = anchor_index_of(
                                self.native_reg.zones(),
                                &StatusPopupKind::Cost,
                                hit.rect,
                            );
                            self.open_cost_popup_at(at);
                            return Ok(SwitchMouseOutcome::Composited);
                        }
                        // The runway segment opens the account popup
                        // (SVSB-AREQ7).
                        SessionViewerMouseAction::OpenAccountPopup => {
                            self.open_account_popup();
                            return Ok(SwitchMouseOutcome::Composited);
                        }
                        // The halts indicator opens the halts popup
                        // (SVSB-AREQ19).
                        SessionViewerMouseAction::OpenHaltsPopup => {
                            self.open_halts_popup();
                            return Ok(SwitchMouseOutcome::Composited);
                        }
                        // The leader-mode row's version item ends leader
                        // mode and opens the version popup (SVSB-AREQ12).
                        SessionViewerMouseAction::OpenVersionPopup => {
                            self.leader_pending = false;
                            self.open_version_popup();
                            return Ok(SwitchMouseOutcome::Composited);
                        }
                        // A contributed widget runs its plugin's action
                        // (SVSB-AREQ9).
                        SessionViewerMouseAction::ContributedWidget(index) => {
                            self.activate_contributed_widget(index);
                            return Ok(SwitchMouseOutcome::Composited);
                        }
                        _ => {}
                    }
                }
                Ok(SwitchMouseOutcome::Native)
            }
        }
    }

    // ── The live recorder's leader key, palette, inbox and mouse
    //    (`specs/ah-agent-record.md` §6.0.5) ──────────────────────────────

    /// Whether leader mode is active: the next key press is a follower
    /// (LRK-AREQ3).
    pub fn leader_pending(&self) -> bool {
        self.leader_pending
    }

    /// The open command palette, if any (LRK-AREQ4).
    pub fn palette(&self) -> Option<&CommandPalette> {
        self.palette.as_ref()
    }

    /// Name the leader as `form` in the status row's caption and the command
    /// palette (LRK-AREQ2): the recorder passes [`LeaderForm::detect`].
    pub fn set_leader_form(&mut self, form: LeaderForm) {
        self.leader_form = form;
        self.refresh_live_status();
    }

    /// Say whether the session runs inside Agent Harbor's own multiplexer
    /// (`ah_mux::tmux::is_in_ah_tmux`). Outside it New conversation is not
    /// offered: its status-row widget, its follower and its palette row are
    /// withheld, because the session it starts would open in Agent Harbor's
    /// own tmux, not in the operator's (`specs/Session-Viewer-Status-Bar.md`
    /// SVSB-AREQ18, the operator's decision of 2026-12-02).
    pub fn set_multiplexer_is_agent_harbors(&mut self, own: bool) {
        self.multiplexer_is_agent_harbors = own;
        self.refresh_live_status();
    }

    /// Whether New conversation is offered (SVSB-AREQ18): inside Agent
    /// Harbor's own multiplexer, while the session records filesystem
    /// snapshots (the command starts from the latest snapshot moment and does
    /// nothing without one).
    pub fn new_conversation_offered(&self) -> bool {
        self.multiplexer_is_agent_harbors && self.native.fs_snapshot_mode().records_changes()
    }

    /// Attach (or detach) the inbox order the viewer navigates (LRK-AREQ7).
    /// While one is attached `keys:inbox-next`/`keys:inbox-prev` act without
    /// the leader, the palette lists them and the status row shows `‹ N ›`.
    pub fn set_inbox_source(&mut self, source: Option<Box<dyn InboxSource>>) {
        self.inbox = source;
    }

    /// Open the workspace tools through `tools` (TWT-AREQ2): the port the
    /// followers `t`, `g`, `e`, the palette's "Open another …" and the
    /// status row's `tools` chips call, and what the leader-mode row and the
    /// chips ask which tools are configured (SVSB-AREQ13). Both the live
    /// recorder and the post-record viewer take one; until one is set every
    /// tool is unconfigured and no chip is shown.
    pub fn set_workspace_tools(&mut self, tools: Box<dyn WorkspaceTools>) {
        self.workspace_tools = tools;
        self.refresh_live_status();
    }

    /// Open `tool` as `opening` asks through the workspace tools port. A
    /// tool with no command configured is not handed to the port: the status
    /// row says it is not configured and names the key to set (TWT-AREQ2);
    /// so does a failure the port reports, and a tool that opened but whose
    /// pane could not be marked, which cannot be refocused. Each is said in
    /// the notice's place, in whichever view is shown, for the template
    /// notice's time.
    ///
    /// The followers `t`, `g`, `e`, the palette and a click on a `tools`
    /// chip of the status row (SVSB-AREQ13) all come here.
    ///
    /// A tool this viewer hosts itself (no external multiplexer) is focused
    /// by its key while its view is open, rather than opened again; the port
    /// finds the ones it placed in a multiplexer by their markers.
    fn open_workspace_tool(&mut self, tool: WorkspaceTool, opening: ToolOpening) {
        if opening == ToolOpening::OpenOrFocus {
            if let Some(id) = self.hosted_tool_view(tool) {
                self.show_hosted_view(&id);
                return;
            }
        }
        let result = crate::workspace_tools::open_workspace_tool(
            self.workspace_tools.as_mut(),
            tool,
            opening,
        );
        match result {
            Ok(ToolOpened::Placed) => {}
            Ok(ToolOpened::PlacedUnmarked) => {
                self.announce_notice(crate::workspace_tools::unmarked_tool_notice(tool));
            }
            Ok(ToolOpened::InViewer(hosted)) => {
                if let Err(error) = self.host_workspace_tool(hosted) {
                    self.announce_notice(error.to_string());
                }
            }
            Err(error) => self.announce_notice(error.to_string()),
        }
    }

    /// Say `notice` in the status row's notice place, in both views.
    fn announce_notice(&mut self, notice: String) {
        let now = std::time::Instant::now();
        self.native.status_template().announce_widget(notice.clone(), now);
        self.activity.status_template().announce_widget(notice, now);
    }

    /// The view of the newest hosted instance of `tool` whose view is still
    /// open, forgetting those whose views were closed.
    fn hosted_tool_view(&mut self, tool: WorkspaceTool) -> Option<String> {
        let compositor = &self.compositor;
        self.hosted_tools.retain(|(_, id)| compositor.hosted_pane(id).is_some());
        self.hosted_tools
            .iter()
            .rev()
            .find(|(hosted, _)| *hosted == tool)
            .map(|(_, id)| id.clone())
    }

    /// Whether keys go to a hosted view's live pane in the live recorder:
    /// one has the focus and the view switcher shows it (switching back to
    /// the agent's terminal or the Agent Activity view gives them back).
    fn hosted_view_takes_keys(&self) -> bool {
        self.compositor.has_interactive_focus()
            && matches!(self.switcher.current_view(), Some(ViewRef::Hosted(_)))
    }

    /// Bring the hosted view `id` to the front and give it the keys, and
    /// select it in the view switcher.
    fn show_hosted_view(&mut self, id: &str) {
        self.compositor.raise_view(id);
        self.switcher.select_view(&ViewRef::Hosted(id.to_string()));
    }

    /// Run a tool the port asked this viewer to host, in an interactive
    /// `ah-mux-ah` pane of its own: full screen (reached through the view
    /// switcher) or in the side split (TWT-AREQ2 "Where it opens"). The pane
    /// runs the port's command, whose exit closes the view (the loop's pump
    /// reaps it) or, on a failure, holds it until a key is pressed.
    fn host_workspace_tool(&mut self, hosted: HostedTool) -> Result<String, WorkspaceToolError> {
        self.hosted_tool_seq += 1;
        let id = format!(
            "tool:{}:{}",
            self.hosted_tool_seq,
            hosted.tool.marker_name()
        );
        let (cols, rows) = self.file_pane_dims();
        let mut pane = AhPane::new(id.clone(), cols, rows);
        let args = hosted.args.iter().map(std::ffi::OsString::from).collect::<Vec<_>>();
        pane.spawn_argv(std::ffi::OsStr::new(&hosted.program), &args, None, None)
            .map_err(|error| WorkspaceToolError::Failed {
                tool: hosted.tool,
                message: format!("could not start its pane: {error}"),
            })?;
        let id = self.host_interactive_view(id, hosted.title, pane, hosted.split_mode);
        self.hosted_tools.push((hosted.tool, id.clone()));
        // The tool opened is the view shown, as a tool opened in a new
        // multiplexer window is focused.
        self.show_hosted_view(&id);
        Ok(id)
    }

    /// Push the status row's shortcut additions onto both view models, which
    /// draw them: the `tools` chips of the configured workspace tools in
    /// every viewer (SVSB-AREQ13), and in the live recorder its leader-mode
    /// row (`LiveStatusRow`) and its shortcut widgets. Run before every
    /// frame, so the row follows what the port says is configured.
    fn refresh_live_status(&mut self) {
        let configured = self.workspace_tools.configured();
        if !self.live {
            // The post-record viewer has no leader: its chips carry no keys
            // (`Shell  Changes  Editor`) and are clicked. Only the chips are
            // replaced; the view's other shortcut widgets stay its own.
            let chips = crate::live_keys::keyless_tool_chips(&configured);
            let mut shortcuts = self.activity.status_shortcuts().clone();
            shortcuts.tools = chips.clone();
            self.activity.set_status_shortcuts(shortcuts);
            self.native.status_shortcuts.tools = chips;
            return;
        }
        let keymap = self.settings.keymap();
        self.native.live_status = Some(crate::view_model::session_viewer_model::LiveStatusRow {
            leader_followers: self.leader_pending.then(|| {
                leader_followers_offering(
                    &keymap,
                    self.activity.session_usage().account_popup_offered(),
                    &configured,
                )
            }),
            version_item: self.leader_pending.then(|| self.versions.item_version()),
        });
        // Both views of the live recorder show the same shortcut widgets
        // (SVSB-AREQ1, SVSB-AREQ14), the tools' chips by their followers
        // after the leader (SVSB-AREQ13).
        let mut shortcuts = live_status_shortcuts(
            &keymap,
            self.leader_form,
            self.inbox.as_ref().map(|inbox| inbox.count()),
        );
        shortcuts.tools = crate::live_keys::live_tool_chips(&keymap, &configured);
        // New conversation's widget only where the command can act
        // (SVSB-AREQ18).
        if !self.new_conversation_offered() {
            shortcuts.new = None;
        }
        self.activity.set_status_shortcuts(shortcuts.clone());
        self.native.status_shortcuts = shortcuts;
    }

    /// `New conversation` from its status-row widget (SVSB-AREQ14): the
    /// native view's instruction overlay, as `keys:draft-new-task` opens it,
    /// shown over the Agent Activity view first.
    fn new_conversation<S: TerminalModeSwitch>(&mut self, switch: &mut S) -> io::Result<()> {
        // The widget is not drawn where the command is not offered
        // (SVSB-AREQ18); a stale hit zone acts no more than the key would.
        if !self.new_conversation_offered() {
            return Ok(());
        }
        if self.active.is_activity() {
            self.set_active(ActiveUi::Native, switch)?;
        }
        let _ = self.native.run_operation(KeyboardOperation::NewConversation);
        Ok(())
    }

    /// `All shortcuts` from its status-row widget (SVSB-AREQ14): in the live
    /// recorder the command palette, which lists every command with its keys
    /// (LRK-AREQ4); elsewhere the active view's `?` help modal.
    fn show_all_shortcuts(&mut self) {
        if self.live {
            self.open_palette();
        } else if self.active.is_activity() {
            self.activity.open_shortcut_help();
        } else {
            self.native.show_shortcut_help = true;
        }
    }

    /// Take one inbox step on the attached source; without one the step is
    /// not offered and nothing happens.
    ///
    /// Under a navigator (an external multiplexer, the user's focus
    /// commands) the step first brings the item's own pane to the front:
    /// then this window keeps its session. It follows the item here only
    /// when no pane could be focused, and a command's failure is said in the
    /// status row (§ External focus commands).
    fn step_inbox(&mut self, step: InboxStep) -> LiveKeyOutcome {
        let Some(inbox) = self.inbox.as_mut() else {
            return LiveKeyOutcome::Consumed;
        };
        let target = self.navigator.as_ref().and_then(|_| inbox.target(step));
        if let (Some(navigator), Some(target)) = (self.navigator.as_ref(), target) {
            match navigator.focus(&target) {
                crate::external_focus::FocusOutcome::Focused => {
                    inbox.advance(step);
                    self.set_navigation_notice(None);
                    return LiveKeyOutcome::Inbox(step);
                }
                crate::external_focus::FocusOutcome::NotFocused { notice } => {
                    self.set_navigation_notice(notice);
                }
            }
        }
        if let Some(inbox) = self.inbox.as_mut() {
            inbox.step(step);
        }
        LiveKeyOutcome::Inbox(step)
    }

    /// Bring inbox items' own panes to the front before following them here
    /// (§ External focus commands); `None` follows every item here.
    pub fn set_pane_navigator(&mut self, navigator: Option<crate::external_focus::PaneNavigator>) {
        self.navigator = navigator;
    }

    /// Show `notice` (what the recorder did not type, a launch prompt or keys a
    /// data-consent dialog kept back, or none) on
    /// both views' status rows. Returns whether it changed, so the caller
    /// redraws only then.
    pub fn set_launch_prompt_notice(&mut self, notice: Option<&str>) -> bool {
        if self.native.launch_prompt_notice.as_deref() == notice {
            return false;
        }
        let notice = notice.map(str::to_string);
        self.native.launch_prompt_notice = notice.clone();
        self.activity.set_launch_prompt_notice(notice);
        true
    }

    /// The status-row notice of the last navigation step, if its focus
    /// command failed.
    fn set_navigation_notice(&mut self, notice: Option<String>) {
        self.native.navigation_notice = notice.clone();
        self.activity.set_navigation_notice(notice);
    }

    /// The inbox step `key` is bound to, while an inbox source is attached.
    fn inbox_step_for(
        &self,
        keymap: &crate::settings::KeymapConfig,
        key: &KeyEvent,
    ) -> Option<InboxStep> {
        self.inbox.as_ref()?;
        INBOX_STEPS.into_iter().find(|step| keymap.matches(step.operation(), key))
    }

    /// The live-recorder command `key` is bound to (a follower of the leader):
    /// a command of [`crate::live_keys::LIVE_RECORDER_COMMANDS`] or
    /// [`crate::live_keys::WORKSPACE_TOOL_COMMANDS`] by its own key or its
    /// mnemonic follower, or an inbox step while an inbox source is attached.
    fn live_command_for(
        &self,
        keymap: &crate::settings::KeymapConfig,
        key: &KeyEvent,
    ) -> Option<KeyboardOperation> {
        // The first command bound to the key decides, offered or not: the key
        // of a command the session does not offer (the recorded changes
        // without snapshots) does nothing rather than run the next command
        // whose binding it also matches (`Ctrl+Shift+S` would match the
        // search's `Ctrl+S`).
        session_commands()
            .find(|cmd| {
                keymap.matches(cmd.operation, key)
                    || cmd.mnemonic.is_some_and(|follower| keymap.matches(follower, key))
            })
            .map(|cmd| cmd.operation)
            .filter(|op| self.live_command_availability().offers(*op))
            .or_else(|| self.inbox_step_for(keymap, key).map(InboxStep::operation))
    }

    /// Which of the live recorder's conditional commands this session
    /// offers: the inbox steps while an inbox source is attached (LRK-AREQ7),
    /// the recorded changes while the session takes snapshots (SVSB-AREQ1).
    fn live_command_availability(&self) -> crate::live_keys::LiveCommandAvailability {
        crate::live_keys::LiveCommandAvailability {
            inbox: self.inbox.is_some(),
            recorded_changes: self.native.fs_snapshot_mode().records_changes(),
            account_popup: self.activity.session_usage().account_popup_offered(),
            new_conversation: self.new_conversation_offered(),
        }
    }

    /// Run a live-recorder command, from its follower key or the palette:
    /// what the session owns (the view toggle, the view switcher, the
    /// follower pane, inbox steps) runs here; everything else is handed to
    /// the recorder loop as [`LiveKeyOutcome::Operation`].
    fn run_live_command<S: TerminalModeSwitch>(
        &mut self,
        operation: KeyboardOperation,
        switch: &mut S,
    ) -> io::Result<LiveKeyOutcome> {
        Ok(match operation {
            KeyboardOperation::ToggleAgentActivityUi => {
                self.toggle(switch)?;
                LiveKeyOutcome::Toggled
            }
            KeyboardOperation::OpenViewSwitcher => {
                self.cycle_view_switcher(switch)?;
                LiveKeyOutcome::Consumed
            }
            KeyboardOperation::ShowExecutionFollower => {
                self.toggle_follower_pane();
                LiveKeyOutcome::Consumed
            }
            // The context breakdown popup (SVSB-AREQ3), the cost popup and
            // its checkbox (SVSB-AREQ6), over either view.
            KeyboardOperation::ShowContextBreakdown => {
                self.open_context_popup();
                LiveKeyOutcome::Consumed
            }
            KeyboardOperation::ShowCostBreakdown => {
                self.open_cost_popup();
                LiveKeyOutcome::Consumed
            }
            KeyboardOperation::ToggleRealCost => {
                self.toggle_real_cost();
                LiveKeyOutcome::Consumed
            }
            // The account popup (SVSB-AREQ7), over either view.
            KeyboardOperation::ShowAccountPopup => {
                self.open_account_popup();
                LiveKeyOutcome::Consumed
            }
            // The version popup (SVSB-AREQ12), over either view.
            KeyboardOperation::ShowVersionPopup => {
                self.open_version_popup();
                LiveKeyOutcome::Consumed
            }
            KeyboardOperation::InboxNext => self.step_inbox(InboxStep::Next),
            KeyboardOperation::InboxPrev => self.step_inbox(InboxStep::Prev),
            // The workspace tools (TWT-AREQ2), from either view: the port
            // opens them beside the session, so the view stays as it is and
            // nothing reaches the agent.
            KeyboardOperation::OpenWorkspaceTerminal
            | KeyboardOperation::OpenWorkspaceChanges
            | KeyboardOperation::OpenWorkspaceEditor
            | KeyboardOperation::OpenNewWorkspaceTerminal
            | KeyboardOperation::OpenNewWorkspaceChanges
            | KeyboardOperation::OpenNewWorkspaceEditor => {
                if let Some((tool, opening)) = WorkspaceTool::for_operation(operation) {
                    self.open_workspace_tool(tool, opening);
                }
                LiveKeyOutcome::Consumed
            }
            // Closing the session and focusing the dashboard act from either
            // view.
            KeyboardOperation::CloseSessionToDashboard | KeyboardOperation::FocusDashboard => {
                LiveKeyOutcome::Operation(operation)
            }
            other => {
                // The remaining commands are the native view's (scrolling,
                // search, snapshots, the instruction overlay); run from the
                // palette over the Agent Activity view, they show it first so
                // they do not act on a hidden view.
                if self.active.is_activity() {
                    self.set_active(ActiveUi::Native, switch)?;
                }
                LiveKeyOutcome::Operation(other)
            }
        })
    }

    fn open_palette(&mut self) {
        let entries = crate::live_keys::session_palette_entries(
            &self.settings.keymap(),
            self.live_command_availability(),
            self.leader_form,
        );
        self.palette = Some(CommandPalette::new(entries));
    }

    fn close_palette(&mut self) {
        self.palette = None;
        self.palette_rect = None;
    }

    /// The live recorder's key router (`specs/ah-agent-record.md` §6.0.5).
    ///
    /// In the native view every key is the agent's, returned as
    /// [`LiveKeyOutcome::Forward`] encoded for the agent's terminal
    /// (`app_cursor` is its DECCKM, `TermFeatures::app_cursor_1`), except:
    /// the leader (`keys:ah-leader`), which enters leader mode, and the key
    /// after it (LRK-AREQ3); the inbox keys while an inbox source is attached
    /// (LRK-AREQ7); and every key while the command palette is open
    /// (LRK-AREQ4). In the Agent Activity view keys are Agent Harbor's, as
    /// before: the toggle returns, `keys:close-session-to-dashboard` closes,
    /// and the leader works there too.
    ///
    /// The recorder's own overlays (the instruction overlay, a search, the
    /// recorded-changes modal) take keys before this router; the recorder
    /// loop routes those itself.
    pub fn handle_live_key<S: TerminalModeSwitch>(
        &mut self,
        key: KeyEvent,
        app_cursor: bool,
        switch: &mut S,
    ) -> io::Result<LiveKeyOutcome> {
        use ratatui::crossterm::event::KeyEventKind;
        // Only presses (and auto-repeats) act; a terminal reporting releases
        // must not run a command twice, and a release never reaches the agent.
        if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
            return Ok(LiveKeyOutcome::Consumed);
        }
        // The Session Analytics view takes every key, the leader included.
        if self.analytics.is_some() {
            self.handle_analytics_key(key);
            return Ok(LiveKeyOutcome::Consumed);
        }
        if self.account_switch.is_some() {
            self.handle_account_switch_key(key);
            return Ok(LiveKeyOutcome::Consumed);
        }
        if self.status_popup.is_some() {
            return Ok(self.handle_status_popup_key(key));
        }
        if self.palette.is_some() {
            return self.handle_palette_key(key, switch);
        }
        let keymap = self.settings.keymap();
        let is_leader = keymap.matches(KeyboardOperation::AhLeader, &key);
        // The leader acts on presses only (LRK-AREQ2): an auto-repeat of a
        // held leader neither enters leader mode, nor counts as the leader
        // again (which would write a 0x1E to the agent), nor reaches the
        // agent; leader mode, if on, stays on for the next press.
        if is_leader && key.kind == KeyEventKind::Repeat {
            return Ok(LiveKeyOutcome::Consumed);
        }
        if std::mem::take(&mut self.leader_pending) {
            return self.handle_follower(key, app_cursor, &keymap, switch);
        }
        if is_leader {
            self.leader_pending = true;
            return Ok(LiveKeyOutcome::Consumed);
        }
        // A workspace tool the viewer hosts, shown and focused, takes every
        // key but the leader (whose followers still switch views and run
        // commands); nothing reaches the agent meanwhile.
        if self.hosted_view_takes_keys() {
            if let Some(pane) = self.compositor.focused_interactive_pane_mut() {
                let _ = pane.send_key(&key);
                return Ok(LiveKeyOutcome::Consumed);
            }
        }
        match self.active {
            ActiveUi::Native => {
                if let Some(step) = self.inbox_step_for(&keymap, &key) {
                    return Ok(self.step_inbox(step));
                }
                Ok(forward_key(&key, app_cursor))
            }
            ActiveUi::Activity => self.handle_activity_key(key, &keymap, switch),
        }
    }

    /// The key after the leader (LRK-AREQ3): the leader again writes one
    /// leader to the agent, `Esc` cancels, `h` (`keys:open-command-palette`)
    /// or `?` opens the palette, a mnemonic follower (`c`, `$`, `Tab`, `t`,
    /// `g`, `e`) or a command's key (one of [`session_commands`], the tables
    /// the palette lists too) runs its command, any other key is discarded.
    ///
    /// In the Agent Activity view, where bare keys are already Agent Harbor's,
    /// the leader changes nothing: the follower acts as the bare key does
    /// there (leader `F4` returns to the agent's terminal like a bare `F4`,
    /// leader `F2` toggles the context sidebar, leader `PgUp` scrolls the
    /// Activity view, not the hidden native view), except that the palette
    /// keys and the mnemonic followers act as in the native view, and the
    /// leader again is dropped (keys there never reach the agent).
    fn handle_follower<S: TerminalModeSwitch>(
        &mut self,
        key: KeyEvent,
        app_cursor: bool,
        keymap: &crate::settings::KeymapConfig,
        switch: &mut S,
    ) -> io::Result<LiveKeyOutcome> {
        use ratatui::crossterm::event::{KeyCode, KeyModifiers};
        if keymap.matches(KeyboardOperation::AhLeader, &key) {
            if self.active.is_activity() {
                return Ok(LiveKeyOutcome::Consumed);
            }
            return Ok(forward_key(&key, app_cursor));
        }
        if key.code == KeyCode::Esc {
            return Ok(LiveKeyOutcome::Consumed);
        }
        // `keys:open-command-palette` (`h`) and `keys:show-help` (`?`; the
        // session viewer's help key is the literal `?`, typed with or without
        // Shift).
        if keymap.matches(KeyboardOperation::OpenCommandPalette, &key)
            || (key.code == KeyCode::Char('?')
                && !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT))
        {
            self.open_palette();
            return Ok(LiveKeyOutcome::Consumed);
        }
        // The mnemonic followers act the same over either view.
        let mnemonic = session_commands()
            .find(|cmd| cmd.mnemonic.is_some_and(|follower| keymap.matches(follower, &key)));
        if let Some(cmd) = mnemonic {
            return self.run_live_command(cmd.operation, switch);
        }
        // New conversation's post-leader key acts over either view, as its
        // widget says in both (SVSB-AREQ14), where it is offered at all
        // (SVSB-AREQ18); elsewhere the key is no follower.
        if keymap.matches(KeyboardOperation::NewConversation, &key)
            && self.new_conversation_offered()
        {
            return self.run_live_command(KeyboardOperation::NewConversation, switch);
        }
        if self.active.is_activity() {
            return self.handle_activity_key(key, keymap, switch);
        }
        match self.live_command_for(keymap, &key) {
            Some(operation) => self.run_live_command(operation, switch),
            None => Ok(LiveKeyOutcome::Consumed),
        }
    }

    /// A key in the live recorder's Agent Activity view, where keys are Agent
    /// Harbor's (§6.0.2): `keys:close-session-to-dashboard` closes the session
    /// from either view, everything else drives the Activity view (its toggle
    /// returns to the agent's terminal).
    fn handle_activity_key<S: TerminalModeSwitch>(
        &mut self,
        key: KeyEvent,
        keymap: &crate::settings::KeymapConfig,
        switch: &mut S,
    ) -> io::Result<LiveKeyOutcome> {
        if keymap.matches(KeyboardOperation::CloseSessionToDashboard, &key) {
            return Ok(LiveKeyOutcome::Operation(
                KeyboardOperation::CloseSessionToDashboard,
            ));
        }
        Ok(match self.handle_key(key, switch)? {
            SwitchKeyOutcome::Toggled => LiveKeyOutcome::Toggled,
            SwitchKeyOutcome::Activity(msg) => LiveKeyOutcome::Activity(msg),
            _ => LiveKeyOutcome::Consumed,
        })
    }

    /// A paste in the live recorder (LRK-AREQ3/4). While a status-row popup
    /// is open the paste is dropped (SVSB-AREQ11); while the command palette
    /// is open the pasted text goes into its search (one line: each line
    /// break or other control character becomes a space), and in leader mode a paste ends leader mode like any
    /// other follower and is discarded, being meant for Agent Harbor; in each
    /// case nothing reaches the agent and this returns `true`. Otherwise it
    /// returns `false` and the recorder handles the paste as before.
    pub fn handle_live_paste(&mut self, text: &str) -> bool {
        // An open status-row popup, or the Session Analytics view, takes every
        // key, so a paste reaches neither the agent nor anything else
        // (SVSB-AREQ11, "Focus").
        if self.status_popup.is_some() || self.analytics.is_some() {
            return true;
        }
        if let Some(palette) = self.palette.as_mut() {
            for c in text.chars() {
                palette.push_char(if c.is_control() { ' ' } else { c });
            }
            return true;
        }
        std::mem::take(&mut self.leader_pending)
    }

    /// Keys while the command palette is open (LRK-AREQ4): none reaches the
    /// agent.
    fn handle_palette_key<S: TerminalModeSwitch>(
        &mut self,
        key: KeyEvent,
        switch: &mut S,
    ) -> io::Result<LiveKeyOutcome> {
        use ratatui::crossterm::event::{KeyCode, KeyModifiers};
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let Some(palette) = self.palette.as_mut() else {
            return Ok(LiveKeyOutcome::Consumed);
        };
        match key.code {
            KeyCode::Esc => self.close_palette(),
            KeyCode::Enter => {
                let selected = palette.selected().map(|entry| entry.operation);
                self.close_palette();
                if let Some(operation) = selected {
                    return self.run_live_command(operation, switch);
                }
            }
            KeyCode::Up => palette.select_previous(),
            KeyCode::Down => palette.select_next(),
            KeyCode::Char('p') if ctrl => palette.select_previous(),
            KeyCode::Char('n') if ctrl => palette.select_next(),
            KeyCode::Backspace => palette.backspace(),
            KeyCode::Char(c) if !ctrl && !alt => palette.push_char(c),
            _ => {}
        }
        Ok(LiveKeyOutcome::Consumed)
    }

    /// The live recorder's mouse router (LRK-AREQ8). `tracking` is what the
    /// agent asked of the mouse (`AgentMouseTracking::from_terminal_state`;
    /// the default once it has exited).
    ///
    /// While the palette is open or the Agent Activity view is shown, every
    /// event is Agent Harbor's (a left click goes to
    /// [`Self::handle_mouse_click`]). In the native view, events over the
    /// status row are Agent Harbor's (the switch affordance, the leader
    /// caption, the inbox buttons); events over the agent's terminal are the
    /// agent's when it tracks the mouse, re-encoded in its encoding at
    /// agent-relative coordinates; anything else is
    /// [`LiveMouseOutcome::Native`].
    pub fn handle_live_mouse<S: TerminalModeSwitch>(
        &mut self,
        event: MouseEvent,
        tracking: AgentMouseTracking,
        switch: &mut S,
    ) -> io::Result<LiveMouseOutcome> {
        use ratatui::crossterm::event::{MouseButton, MouseEventKind};
        let left_click = matches!(event.kind, MouseEventKind::Down(MouseButton::Left));
        // The Session Analytics view takes every mouse event and has no
        // click target.
        if self.analytics.is_some() {
            return Ok(LiveMouseOutcome::Consumed);
        }
        if self.status_popup.is_some() || self.palette.is_some() || self.active.is_activity() {
            if left_click {
                if let SwitchMouseOutcome::Activity(Some(msg)) =
                    self.handle_mouse_click(event.column, event.row, switch)?
                {
                    return Ok(LiveMouseOutcome::Activity(msg));
                }
            }
            return Ok(LiveMouseOutcome::Consumed);
        }
        let status_row = self.last_area.y + self.last_area.height.saturating_sub(1);
        if self.last_area.height > 0 && event.row >= status_row {
            if left_click {
                self.handle_mouse_click(event.column, event.row, switch)?;
            }
            return Ok(LiveMouseOutcome::Consumed);
        }
        let (rows, cols) = self.native.recording_dims();
        let area = crate::live_mouse::agent_area(self.native.last_terminal_area, rows, cols);
        if tracking.is_tracking() {
            if let Some(bytes) = crate::live_mouse::encode_mouse_for_agent(&event, tracking, area) {
                return Ok(LiveMouseOutcome::Forward(bytes));
            }
            let over_agent = event.column >= area.x
                && event.column < area.x + area.width
                && event.row >= area.y
                && event.row < area.y + area.height;
            if over_agent {
                // A kind the agent's mode does not report.
                return Ok(LiveMouseOutcome::Consumed);
            }
        }
        Ok(LiveMouseOutcome::Native)
    }
}

/// A key written to the agent, encoded as the recorder encodes every key
/// ([`crate::terminal::key_event_to_bytes_with_features`]); a key with no
/// encoding (a bare modifier) is dropped.
fn forward_key(key: &KeyEvent, app_cursor: bool) -> LiveKeyOutcome {
    crate::terminal::key_event_to_bytes_with_features(key, app_cursor)
        .map_or(LiveKeyOutcome::Consumed, LiveKeyOutcome::Forward)
}

/// Draw the command palette (LRK-AREQ4) centred over `area`: a search field,
/// then one row per listed command, its name on the left and its keys on the
/// right, the selection highlighted (scrolled into view). Returns the rect
/// the palette occupies and its cursor: the hardware cursor marks the end of
/// the typed search (`specs/ah-agent-record.md` §6.0.6 CUR-AREQ3).
fn render_command_palette(
    frame: &mut ratatui::Frame<'_>,
    area: Rect,
    palette: &CommandPalette,
    theme: &Theme,
) -> (Rect, OverlayCursor) {
    use ratatui::style::{Modifier, Style};
    use ratatui::text::{Line, Span};
    use ratatui::widgets::Paragraph;

    let entries = palette.entries();
    let widest = |f: fn(&PaletteEntry) -> &str| {
        entries.iter().map(|e| f(e).chars().count()).max().unwrap_or(0) as u16
    };
    let name_width = widest(|e| e.name.as_str());
    let keys_width = widest(|e| e.keys.as_str());
    // Two borders, one column of padding on each side, a 3-column gap.
    let width = (name_width + keys_width + 7).max(36).min(area.width);
    // Two borders, the search field, one row per entry (one when empty).
    let rows = entries.len().max(1) as u16;
    let height = (rows + 3).min(area.height);
    let rect = centered_overlay_rect(area, width, height);
    let spec = ah_mux_ah::overlay::OverlayBoxSpec {
        border_style: Some(Style::default().fg(theme.accent)),
        background: Style::default().bg(theme.bg).fg(theme.text),
        title: Some(Line::from(" Agent Harbor commands ")),
        fill_background: true,
        ..ah_mux_ah::overlay::OverlayBoxSpec::new(rect)
    };
    let inner = ah_mux_ah::overlay::render_overlay_box(&spec, frame.buffer_mut());
    if inner.height == 0 || inner.width < 2 {
        return (rect, OverlayCursor::hidden());
    }
    let row_rect = |offset: u16| Rect {
        x: inner.x + 1,
        y: inner.y + offset,
        width: inner.width - 2,
        height: 1,
    };

    let search = Line::from(vec![
        Span::styled("\u{203a} ", Style::default().fg(theme.accent)),
        Span::styled(palette.query().to_string(), Style::default().fg(theme.text)),
    ]);
    let search_rect = row_rect(0);
    let typed = (search.width() as u16).min(search_rect.width.saturating_sub(1));
    let cursor = OverlayCursor::at(Position::new(search_rect.x + typed, search_rect.y));
    frame.render_widget(Paragraph::new(search), search_rect);

    let visible = inner.height.saturating_sub(1) as usize;
    if entries.is_empty() {
        if visible > 0 {
            let none = Span::styled("No matching command", Style::default().fg(theme.muted));
            frame.render_widget(Paragraph::new(Line::from(none)), row_rect(1));
        }
        return (rect, cursor);
    }
    let selected = palette.selected_index().unwrap_or(0);
    let first = selected.saturating_sub(visible.saturating_sub(1));
    let text_width = inner.width.saturating_sub(2) as usize;
    for (offset, (index, entry)) in entries.iter().enumerate().skip(first).take(visible).enumerate()
    {
        let keys_len = entry.keys.chars().count();
        let name: String =
            entry.name.chars().take(text_width.saturating_sub(keys_len + 1)).collect();
        let gap = text_width.saturating_sub(name.chars().count() + keys_len).max(1);
        let base = if index == selected {
            Style::default().bg(theme.accent).fg(theme.bg).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.text)
        };
        let keys_style = if index == selected {
            base
        } else {
            Style::default().fg(theme.muted)
        };
        let line = Line::from(vec![
            Span::styled(name, base),
            Span::styled(" ".repeat(gap), base),
            Span::styled(entry.keys.clone(), keys_style),
        ]);
        frame.render_widget(Paragraph::new(line), row_rect(offset as u16 + 1));
    }
    (rect, cursor)
}
