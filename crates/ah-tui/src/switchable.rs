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

use ah_domain_types::AgentUiStyle;
use ratatui::Terminal;
use ratatui::backend::Backend;
use ratatui::crossterm::event::KeyEvent;

use crate::settings::{KeyboardOperation, Settings};
use crate::terminal::TerminalConfig;
use crate::theme::Theme;
use crate::view::HitTestRegistry;
use crate::view::agent_session_view::render_agent_session;
use crate::view::session_viewer::render_session_viewer;
use crate::view_model::agent_session_model::{
    ACTIVITY_NAV_MODE, AgentSessionMouseAction, AgentSessionMsg, AgentSessionViewModel,
};
use crate::view_model::session_viewer_model::{
    SESSION_VIEWER_MODE, SessionViewerMouseAction, SessionViewerViewModel,
};

/// Footer affordance label shown by the native SessionViewer — clicking it (or
/// pressing the bound key) flips to the Agent Activity UI.
pub const SWITCH_LABEL_TO_ACTIVITY: &str = " \u{21C4} Activity (F4) ";
/// Footer affordance label shown by the Agent Activity UI — clicking it (or
/// pressing the bound key) flips to the native SessionViewer.
pub const SWITCH_LABEL_TO_NATIVE: &str = " \u{21C4} Native (F4) ";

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

/// Outcome of dispatching a mouse click through [`SwitchableSession::handle_mouse_click`].
#[derive(Debug)]
pub enum SwitchMouseOutcome {
    Toggled,
    Activity(Option<AgentSessionMsg>),
    Native,
    Ignored,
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
    ) -> Self {
        // Both views advertise the runtime switch affordance in their footer —
        // only enabled here, so standalone renders keep their original footer.
        native.show_switch_affordance = true;
        activity.set_show_switch_affordance(true);
        let modes = TerminalModes::from_config(match active {
            ActiveUi::Native => &native_config,
            ActiveUi::Activity => &activity_config,
        });
        Self {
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
        }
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
        self.activity.handle_session_event(event)
    }

    /// Feed raw PTY bytes into the native viewer's shared vt100 [`TerminalState`]
    /// — regardless of which UI is active, so the hidden native model keeps
    /// following the recording while the Activity UI is shown.
    pub fn feed_pty_bytes(&mut self, bytes: &[u8]) {
        self.native.recording_terminal_state.borrow_mut().process_data(bytes);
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
        self.active = self.active.toggled();
        let target = self.target_modes();
        reconfigure_terminal(switch, &mut self.modes, &target)
    }

    /// Render the active UI, repopulating its hit-test registry (which now
    /// carries the footer switch zone).
    pub fn render<B: Backend>(&mut self, terminal: &mut Terminal<B>) -> io::Result<()> {
        match self.active {
            ActiveUi::Activity => {
                self.activity_reg.clear();
                let reg = &mut self.activity_reg;
                let vm = &self.activity;
                let theme = &self.theme;
                terminal.draw(|f| render_agent_session(f, vm, theme, Some(reg)))?;
            }
            ActiveUi::Native => {
                self.native_reg.clear();
                let reg = &mut self.native_reg;
                let vm = &mut self.native;
                let theme = &self.theme;
                terminal.draw(|f| render_session_viewer(f, vm, reg, theme))?;
            }
        }
        Ok(())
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

    /// Dispatch a key event. The toggle binding — resolved through the active
    /// model's minor-mode table — flips the UI and reconfigures the terminal;
    /// otherwise the key is forwarded to the active model.
    pub fn handle_key<S: TerminalModeSwitch>(
        &mut self,
        key: KeyEvent,
        switch: &mut S,
    ) -> io::Result<SwitchKeyOutcome> {
        if self.key_resolves_toggle(key) {
            self.toggle(switch)?;
            return Ok(SwitchKeyOutcome::Toggled);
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
        use ratatui::crossterm::event::KeyCode;
        let viewport = self.native.display_rows() as usize;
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
        match self.active {
            ActiveUi::Activity => {
                if let Some(hit) = self.activity_reg.hit_test(col, row) {
                    if hit.action == AgentSessionMouseAction::SwitchUi {
                        self.toggle(switch)?;
                        return Ok(SwitchMouseOutcome::Toggled);
                    }
                    let msg = self.activity.handle_mouse_action(hit.action);
                    return Ok(SwitchMouseOutcome::Activity(msg));
                }
                Ok(SwitchMouseOutcome::Ignored)
            }
            ActiveUi::Native => {
                if let Some(hit) = self.native_reg.hit_test(col, row) {
                    if matches!(hit.action, SessionViewerMouseAction::SwitchUi) {
                        self.toggle(switch)?;
                        return Ok(SwitchMouseOutcome::Toggled);
                    }
                }
                Ok(SwitchMouseOutcome::Native)
            }
        }
    }
}
