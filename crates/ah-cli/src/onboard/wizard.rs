// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Interactive onboarding wizard built with `ratatui`.
//!
//! Presents a step-by-step wizard in a bordered modal with rounded corners.
//! The wizard guides the user through:
//!   1. Multiplexer selection (required, single-select)
//!   2. Agent selection (required, multi-select)
//!
//! Visual style follows a charm-style modal with muted values and icon+label format.

use super::config_writer::OnboardSelections;
use super::detection::{
    BrowserMigrationResult, DetectedAgent, DetectedBrowserProfile, DetectedMultiplexer,
};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::login::device_flow as ah_cli_device_flow;
use ah_core::onboard::connection::{PlatformConnectionStatus, VaultSyncSummary};
use ah_core::resident::{ModeStatus, ModeUnavailable, ResidentMode, ResidentModes};
use ah_credentials::CredentialsConfig;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyModifiers};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use ratatui::prelude::*;
use ratatui::widgets::*;
use std::io;
use tracing::{debug, info};

/// Everything a wizard run needs, resolved before it takes over the terminal.
///
/// Grouped rather than passed as eight positional arguments: the detection
/// results and the two fleet answers all have to be gathered up front anyway
/// (the probes touch the filesystem and may talk to a daemon), and a call site
/// with eight positions is one where two `Vec`s of the same shape can be
/// swapped without the compiler noticing.
pub struct WizardInputs {
    pub multiplexers: Vec<DetectedMultiplexer>,
    pub agents: Vec<DetectedAgent>,
    pub browser_profiles: Vec<DetectedBrowserProfile>,
    /// Whether this machine is signed in, and to what.
    pub connection: PlatformConnectionStatus,
    /// The resident modes and their availability.
    pub modes: ResidentModes,
    /// Where the session the connect step writes lives.
    pub credentials_dir: PathBuf,
    /// The credential store the connect step's vault pull materializes into,
    /// and the browser step's migration seals from.
    pub credentials: CredentialsConfig,
    /// Whether a previous run already asked about signing in and was skipped.
    ///
    /// User-Onboarding.md §Step 4: the wizard records the skip so it does not
    /// nag on the next run, and the option stays reachable via `ah login`.
    /// Asking again IS the nag.
    pub sign_in_previously_skipped: bool,
}

/// What a completed wizard run decided.
///
/// The mode answers are `None` when the step did not run — "not asked" and
/// "asked and declined" must stay distinguishable, because only the second is a
/// decision to act on. Applying `Some(false)` turns a mode off; applying a
/// `None` would switch off something the user was never shown.
#[derive(Debug, Clone)]
pub struct WizardOutcome {
    pub selections: OnboardSelections,
    /// The user's answer for each of [`ONBOARDING_MODES`], in that order.
    pub mode_answers: [Option<bool>; 2],
    /// Whether the user skipped signing in during this run.
    pub sign_in_skipped: bool,
    /// The server the user signed in to during this run, if they did.
    ///
    /// `None` when they were already signed in or chose to skip — in both
    /// cases this run has no new server to record.
    pub signed_in_to: Option<String>,
    /// Whether the browser step sealed migrated cookies into the vault, so
    /// the caller pushes them once the wizard has released the terminal.
    pub sealed_into_vault: bool,
}

// ---------------------------------------------------------------------------
// Wizard state
// ---------------------------------------------------------------------------

/// The overall wizard phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WizardPhase {
    /// Step 1: Choose a terminal multiplexer.
    Multiplexer,
    /// Step 2: Select one or more agents.
    Agents,
    /// Step 3: Migrate browser credentials (optional).
    BrowserMigration,
    /// Connect this computer to Agent Harbor (Fleet-Connect M5).
    ///
    /// Skipped when a platform session already exists: there is nothing to ask
    /// someone who is already signed in.
    Connect,
    /// How Agent Harbor should run on this computer (Fleet-Connect M5).
    ///
    /// Skipped only when BOTH of its checkboxes would be unavailable; one
    /// unavailable mode still renders, disabled, with the reason.
    RunModes,
    /// All steps complete — show success message.
    Complete,
}

/// The steps this run will actually show, in order.
///
/// Computed once, up front, from what detection found. Before this existed the
/// step count was a hardcoded `2` or `3` and each transition re-derived its own
/// skip condition, so adding a conditional step meant editing every hop and the
/// title arm. The plan is the single list both the numbering and the
/// forward/back transitions read, which is what makes "Step 3/4" mean the same
/// thing as the step that actually comes next.
#[derive(Debug, Clone, PartialEq, Eq)]
struct StepPlan {
    steps: Vec<WizardPhase>,
}

impl StepPlan {
    /// Decide which steps run.
    ///
    /// `Complete` is not a step: it is what follows the last one, and counting
    /// it would make every wizard claim one more step than it asks about.
    fn compute(
        has_browser_profiles: bool,
        connection: &PlatformConnectionStatus,
        modes: &ResidentModes,
        sign_in_previously_skipped: bool,
    ) -> Self {
        let mut steps = vec![WizardPhase::Multiplexer, WizardPhase::Agents];
        if has_browser_profiles {
            steps.push(WizardPhase::BrowserMigration);
        }
        // Asked once. A machine still signed out because the user said no is
        // not a machine that needs asking again.
        if !connection.signed_in && !sign_in_previously_skipped {
            steps.push(WizardPhase::Connect);
        }
        if modes.onboarding_step_has_a_question() {
            steps.push(WizardPhase::RunModes);
        }
        Self { steps }
    }

    fn len(&self) -> usize {
        self.steps.len()
    }

    /// The 1-based number shown to the user, or `None` for `Complete`.
    fn number_of(&self, phase: WizardPhase) -> Option<usize> {
        self.steps.iter().position(|p| *p == phase).map(|index| index + 1)
    }

    /// The step after `phase`, or `Complete` when it was the last one.
    fn next_after(&self, phase: WizardPhase) -> WizardPhase {
        match self.steps.iter().position(|p| *p == phase) {
            Some(index) => self.steps.get(index + 1).copied().unwrap_or(WizardPhase::Complete),
            None => WizardPhase::Complete,
        }
    }

    /// The step before `phase`, or `None` when it was the first.
    fn before(&self, phase: WizardPhase) -> Option<WizardPhase> {
        let index = self.steps.iter().position(|p| *p == phase)?;
        index.checked_sub(1).and_then(|prev| self.steps.get(prev).copied())
    }
}

/// Top-level wizard state holding detection results and user selections.
pub struct WizardState {
    phase: WizardPhase,

    // Multiplexer step state.
    multiplexers: Vec<DetectedMultiplexer>,
    mux_cursor: usize,
    mux_selected: Option<usize>,

    // Agent step state.
    agents: Vec<DetectedAgent>,
    agent_cursor: usize,
    agent_selected: Vec<bool>,

    // Browser migration step state.
    browser_profiles: Vec<DetectedBrowserProfile>,
    browser_cursor: usize,
    browser_selected: Vec<bool>,
    migration_results: Vec<BrowserMigrationResult>,

    // Fleet-Connect M5: the two remaining questions.
    plan: StepPlan,
    /// Which of [`CONNECT_CHOICES`] the cursor is on.
    connect_cursor: usize,
    /// Progress of an in-flight sign-in, shared with the task running it.
    connect: Arc<Mutex<ConnectProgress>>,
    /// `Some` while the user is typing a different server address.
    server_input: Option<String>,
    /// Set when the user chose to skip signing in, so a re-run does not nag.
    sign_in_skipped: bool,
    /// Where the session this step writes lives.
    credentials_dir: PathBuf,
    /// The credential store the vault pull and the cookie seal use.
    credentials: CredentialsConfig,
    /// Whether the browser step sealed the managed profile into the vault.
    sealed_into_vault: bool,
    connection: PlatformConnectionStatus,
    modes: ResidentModes,
    /// Which run-modes checkbox the cursor is on.
    modes_cursor: usize,
    /// The user's answer to each checkbox, defaulted on per the spec.
    modes_checked: [bool; 2],

    // Error message to show (e.g. "select at least one agent").
    error_message: Option<String>,

    // Whether the user cancelled (Esc/q from step 1).
    cancelled: bool,
}

impl WizardState {
    /// Move to the next step the plan says runs, or to `Complete`.
    ///
    /// Callers no longer decide what comes next: before this, each step
    /// re-derived its own successor and its own skip condition, which is how
    /// the browser step's "is it empty" test came to be written twice.
    fn advance(&mut self) {
        self.phase = self.plan.next_after(self.phase);
    }

    /// Move to the previous step, staying put on the first one.
    fn go_back(&mut self) {
        if let Some(previous) = self.plan.before(self.phase) {
            self.phase = previous;
        }
    }

    /// Create a new wizard state from detection results and optional defaults.
    ///
    /// `default_mux` and `default_agents` come from a previous `ah onboard` run
    /// and are used to pre-select values when re-running.
    pub fn new(inputs: WizardInputs, default_mux: Option<&str>, default_agents: &[String]) -> Self {
        let WizardInputs {
            multiplexers,
            agents,
            browser_profiles,
            connection,
            modes,
            credentials_dir,
            credentials,
            sign_in_previously_skipped,
        } = inputs;
        // Pre-select the default multiplexer if it exists and is available.
        let mux_selected =
            default_mux.and_then(|dm| multiplexers.iter().position(|m| m.id == dm && m.available));
        let mux_cursor = mux_selected.unwrap_or(0);

        // Pre-select default agents (only if they are selectable: installed + authenticated).
        let agent_selected: Vec<bool> = agents
            .iter()
            .map(|a| is_agent_selectable(a) && default_agents.contains(&a.id))
            .collect();

        // Place the initial cursor on the first selectable agent.
        let agent_cursor = agents.iter().position(is_agent_selectable).unwrap_or(0);

        let browser_selected = vec![false; browser_profiles.len()];

        // The migration step is offered only when some profile still has a
        // service the managed profile does not hold; otherwise vault sync
        // already covers every local session and the step is omitted.
        let plan = StepPlan::compute(
            browser_profiles.iter().any(DetectedBrowserProfile::has_unsynced_services),
            &connection,
            &modes,
            sign_in_previously_skipped,
        );

        // Both checkboxes are on by default (User-Onboarding.md): the
        // recommended answer is preselected, and an unavailable mode is never
        // preselected because it cannot be acted on.
        let modes_checked = [
            modes.autostart.available() && ResidentMode::Autostart.default_enabled(),
            modes.accept_remote_tasks.available()
                && ResidentMode::AcceptRemoteTasks.default_enabled(),
        ];
        // Start on a checkbox the user can actually toggle.
        let modes_cursor = usize::from(!modes.autostart.available());

        Self {
            phase: WizardPhase::Multiplexer,
            plan,
            connect_cursor: 0,
            connect: Arc::new(Mutex::new(ConnectProgress::Idle)),
            server_input: None,
            sign_in_skipped: false,
            credentials_dir,
            credentials,
            sealed_into_vault: false,
            connection,
            modes,
            modes_cursor,
            modes_checked,
            multiplexers,
            mux_cursor,
            mux_selected,
            agents,
            agent_cursor,
            agent_selected,
            browser_profiles,
            browser_cursor: 0,
            browser_selected,
            migration_results: Vec::new(),
            error_message: None,
            cancelled: false,
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// An agent is selectable in the wizard only when it is both installed and
/// authenticated. Agents that are installed but lack credentials are shown
/// as disabled with guidance to authenticate first.
fn is_agent_selectable(agent: &DetectedAgent) -> bool {
    agent.available && agent.authenticated
}

// ---------------------------------------------------------------------------
// Wizard runner
// ---------------------------------------------------------------------------

/// Run the interactive onboarding wizard and return the user's selections.
///
/// Returns `Ok(None)` if the user cancelled the wizard. Returns `Err` on
/// terminal I/O failures.
pub fn run_wizard(
    inputs: WizardInputs,
    default_mux: Option<&str>,
    default_agents: &[String],
) -> io::Result<Option<WizardOutcome>> {
    info!("Starting onboarding wizard");

    let mut state = WizardState::new(inputs, default_mux, default_agents);

    // Enter raw mode and set up the terminal.
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    crossterm::execute!(
        stdout,
        crossterm::terminal::EnterAlternateScreen,
        crossterm::event::EnableMouseCapture
    )?;
    let backend = ratatui::backend::CrosstermBackend::new(stdout);
    let mut terminal = ratatui::Terminal::new(backend)?;

    // Main event loop.
    let result = run_event_loop(&mut terminal, &mut state);

    // Restore terminal.
    disable_raw_mode()?;
    crossterm::execute!(
        terminal.backend_mut(),
        crossterm::event::DisableMouseCapture,
        crossterm::terminal::LeaveAlternateScreen
    )?;
    terminal.show_cursor()?;

    result
}

/// The core event loop: render → poll → handle input → repeat.
fn run_event_loop(
    terminal: &mut ratatui::Terminal<ratatui::backend::CrosstermBackend<io::Stdout>>,
    state: &mut WizardState,
) -> io::Result<Option<WizardOutcome>> {
    // Repaint only when something changed.
    //
    // The loop polls so a sign-in in flight can notice the server's answer,
    // and an unconditional draw on every poll would repaint eight times a
    // second forever. That burns CPU for nothing, and it makes the pty output
    // never go idle, which hangs any test tooling that drains to idle — the
    // e2e runs for this wizard deadlocked on exactly that.
    let mut needs_redraw = true;
    let mut last_progress = state.connect.lock().expect("connect progress").clone();

    loop {
        if needs_redraw {
            terminal.draw(|frame| render(frame, state))?;
            needs_redraw = false;
        }

        if state.cancelled {
            return Ok(None);
        }

        if state.phase == WizardPhase::Complete {
            // Wait for the user to press any key to exit the completion screen.
            if let Event::Key(_) = event::read()? {
                let mux_idx = state.mux_selected.expect("multiplexer must be selected");
                let mux_id = state.multiplexers[mux_idx].id.clone();
                let agent_ids: Vec<String> = state
                    .agents
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| state.agent_selected[*i])
                    .map(|(_, a)| a.id.clone())
                    .collect();
                // A step that never ran contributes no answer; see
                // [`WizardOutcome::mode_answers`].
                //
                // A checkbox the user could not act on contributes no answer
                // either. It rendered disabled precisely because the machine
                // cannot honour it, so reporting `Some(false)` for it would
                // send onboarding off to switch OFF a mode that was never
                // available — work that cannot succeed and that the user never
                // asked for.
                let asked = state.plan.number_of(WizardPhase::RunModes).is_some();
                let answer = |index: usize, mode: ResidentMode| {
                    (asked && state.modes.get(mode).available())
                        .then_some(state.modes_checked[index])
                };
                let mode_answers = [
                    answer(0, ResidentMode::Autostart),
                    answer(1, ResidentMode::AcceptRemoteTasks),
                ];
                // Only a sign-in that happened during THIS run names a server
                // to record; a skip and an already-signed-in machine both name
                // nothing.
                let signed_in_to = (state.connection.signed_in
                    && !state.sign_in_skipped
                    && state.plan.number_of(WizardPhase::Connect).is_some())
                .then(|| state.connection.server.clone());

                return Ok(Some(WizardOutcome {
                    selections: OnboardSelections {
                        multiplexer: mux_id,
                        agents: agent_ids,
                    },
                    mode_answers,
                    sign_in_skipped: state.sign_in_skipped,
                    signed_in_to,
                    sealed_into_vault: state.sealed_into_vault,
                }));
            }
            continue;
        }

        // Poll rather than block: a sign-in in flight has to keep its code on
        // screen and notice when the server answers. A blocking read would
        // freeze the last frame until the user pressed something.
        if event::poll(std::time::Duration::from_millis(120))? {
            if let Event::Key(key) = event::read()? {
                handle_key(state, key);
                needs_redraw = true;
            }
        }
        if state.phase == WizardPhase::Connect {
            // A grant that moved on — a code to show, an approval, a failure —
            // is the other thing worth a repaint.
            let progress = state.connect.lock().expect("connect progress").clone();
            if progress != last_progress {
                last_progress = progress;
                needs_redraw = true;
            }
            let before = state.phase;
            settle_connect(state);
            if state.phase != before {
                needs_redraw = true;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Input handling
// ---------------------------------------------------------------------------

/// Dispatch a key press to the appropriate phase handler.
fn handle_key(state: &mut WizardState, key: KeyEvent) {
    // Global cancel: Esc or Ctrl-C from any step.
    if key.code == KeyCode::Esc
        || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL))
    {
        state.cancelled = true;
        return;
    }

    match state.phase {
        WizardPhase::Multiplexer => handle_mux_key(state, key),
        WizardPhase::Agents => handle_agent_key(state, key),
        WizardPhase::BrowserMigration => handle_browser_key(state, key),
        WizardPhase::Connect => handle_connect_key(state, key),
        WizardPhase::RunModes => handle_run_modes_key(state, key),
        WizardPhase::Complete => {} // handled in event loop
    }
}

/// Handle keys during the multiplexer selection step (single-select with Enter).
fn handle_mux_key(state: &mut WizardState, key: KeyEvent) {
    state.error_message = None;

    let available_count = state.multiplexers.iter().filter(|m| m.available).count();
    if available_count == 0 {
        return; // Nothing to navigate.
    }

    match key.code {
        KeyCode::Up | KeyCode::Char('k') => {
            // Move cursor up, wrapping through available items only.
            loop {
                state.mux_cursor = if state.mux_cursor == 0 {
                    state.multiplexers.len() - 1
                } else {
                    state.mux_cursor - 1
                };
                if state.multiplexers[state.mux_cursor].available {
                    break;
                }
            }
        }
        KeyCode::Down | KeyCode::Char('j') => loop {
            state.mux_cursor = (state.mux_cursor + 1) % state.multiplexers.len();
            if state.multiplexers[state.mux_cursor].available {
                break;
            }
        },
        KeyCode::Enter | KeyCode::Char(' ') => {
            if state.multiplexers[state.mux_cursor].available {
                state.mux_selected = Some(state.mux_cursor);
                debug!(
                    selected = %state.multiplexers[state.mux_cursor].id,
                    "Multiplexer selected"
                );
                state.advance();
            }
        }
        _ => {}
    }
}

/// Handle keys during the agent selection step (multi-select with Space, confirm with Enter).
///
/// Only agents that are both installed *and* authenticated are selectable.
/// Unauthenticated agents are shown but greyed out with guidance.
fn handle_agent_key(state: &mut WizardState, key: KeyEvent) {
    state.error_message = None;

    let selectable_count = state.agents.iter().filter(|a| is_agent_selectable(a)).count();
    if selectable_count == 0 {
        return;
    }

    match key.code {
        KeyCode::Up | KeyCode::Char('k') => loop {
            state.agent_cursor = if state.agent_cursor == 0 {
                state.agents.len() - 1
            } else {
                state.agent_cursor - 1
            };
            if is_agent_selectable(&state.agents[state.agent_cursor]) {
                break;
            }
        },
        KeyCode::Down | KeyCode::Char('j') => loop {
            state.agent_cursor = (state.agent_cursor + 1) % state.agents.len();
            if is_agent_selectable(&state.agents[state.agent_cursor]) {
                break;
            }
        },
        KeyCode::Char(' ') => {
            // Toggle selection — only allowed for selectable (authenticated) agents.
            if is_agent_selectable(&state.agents[state.agent_cursor]) {
                let idx = state.agent_cursor;
                state.agent_selected[idx] = !state.agent_selected[idx];
            }
        }
        KeyCode::Enter => {
            let selected_count = state
                .agent_selected
                .iter()
                .enumerate()
                .filter(|(i, s)| **s && is_agent_selectable(&state.agents[*i]))
                .count();
            if selected_count == 0 {
                // Re-prompt: at least one agent is required.
                state.error_message =
                    Some("Please select at least one agent (use Space to toggle)".to_string());
            } else {
                debug!(count = selected_count, "Agents confirmed");
                state.advance();
            }
        }
        KeyCode::Backspace => {
            state.go_back();
        }
        _ => {}
    }
}

/// Handle keys during the browser migration step (multi-select with Space, confirm with Enter).
///
/// This step is optional — the user can press Enter with no selection to skip
/// or select profiles to migrate cookies from.
fn handle_browser_key(state: &mut WizardState, key: KeyEvent) {
    state.error_message = None;

    match key.code {
        KeyCode::Up | KeyCode::Char('k') => {
            if !state.browser_profiles.is_empty() {
                state.browser_cursor = if state.browser_cursor == 0 {
                    state.browser_profiles.len() - 1
                } else {
                    state.browser_cursor - 1
                };
            }
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if !state.browser_profiles.is_empty() {
                state.browser_cursor = (state.browser_cursor + 1) % state.browser_profiles.len();
            }
        }
        KeyCode::Char(' ') => {
            if !state.browser_profiles.is_empty() {
                let idx = state.browser_cursor;
                state.browser_selected[idx] = !state.browser_selected[idx];
            }
        }
        KeyCode::Enter => {
            // Run migration for selected profiles
            let selected_paths: Vec<_> = state
                .browser_profiles
                .iter()
                .enumerate()
                .filter(|(i, _)| state.browser_selected[*i])
                .map(|(_, p)| p.profile_path.clone())
                .collect();

            for path in &selected_paths {
                // The migrated cookies are sealed into the vault as well; the
                // push waits until the wizard has released the terminal.
                match crate::onboard::backend::migrate_browser_cookies_and_seal(
                    &state.credentials,
                    path,
                ) {
                    Ok((result, sealed)) => {
                        debug!(
                            source = %result.source,
                            written = result.cookies_written,
                            sealed,
                            "Browser cookie migration succeeded"
                        );
                        state.sealed_into_vault |= sealed;
                        state.migration_results.push(result);
                    }
                    Err(e) => {
                        debug!(error = %e, "Browser cookie migration failed");
                        state.migration_results.push(BrowserMigrationResult {
                            source: path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("unknown")
                                .to_string(),
                            cookies_written: 0,
                            cookies_skipped: 0,
                            warnings: vec![format!("Migration failed: {e}")],
                        });
                    }
                }
            }
            state.advance();
        }
        KeyCode::Backspace => {
            state.go_back();
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

/// The modal's title: this step's own number out of the steps that will run.
///
/// Both halves come from [`StepPlan`], so a skipped step cannot leave a gap in
/// the numbering or inflate the total.
fn step_title(state: &WizardState) -> String {
    let total = state.plan.len();
    let label = |phase: WizardPhase, kind: &str| match state.plan.number_of(phase) {
        Some(number) => format!(" Onboarding — Step {number}/{total} ({kind}) "),
        // A phase absent from the plan is never rendered. If one ever is, say
        // so plainly rather than inventing a number for it.
        None => " Onboarding ".to_string(),
    };
    match state.phase {
        WizardPhase::Multiplexer => label(WizardPhase::Multiplexer, "required"),
        WizardPhase::Agents => label(WizardPhase::Agents, "required"),
        WizardPhase::BrowserMigration => label(WizardPhase::BrowserMigration, "optional"),
        WizardPhase::Connect => label(WizardPhase::Connect, "optional"),
        WizardPhase::RunModes => label(WizardPhase::RunModes, "optional"),
        WizardPhase::Complete => " Onboarding — Complete ".to_string(),
    }
}

/// Root render function that draws the outer modal border and delegates to
/// the current phase renderer.
fn render(frame: &mut Frame<'_>, state: &WizardState) {
    let area = frame.area();

    // Centre a modal of reasonable size.
    let modal_area = centered_rect(70, 80, area);

    // Clear the background.
    frame.render_widget(Clear, modal_area);

    // Outer block with rounded corners (charm-style).
    let title = step_title(state);
    let outer_block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .title(title.as_str())
        .title_alignment(Alignment::Center)
        .padding(Padding::uniform(1))
        .style(Style::default().fg(Color::White));

    let inner = outer_block.inner(modal_area);
    frame.render_widget(outer_block, modal_area);

    // Split the inner area into a logo region at the top and the step content below.
    // The logo occupies 8 lines (1 blank + 5 logo rows + 1 version + 1 blank).
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(LOGO_HEIGHT),
            Constraint::Min(1), // Remaining space for the step content.
        ])
        .split(inner);

    render_logo(frame, chunks[0]);

    match state.phase {
        WizardPhase::Multiplexer => render_mux_step(frame, chunks[1], state),
        WizardPhase::Agents => render_agent_step(frame, chunks[1], state),
        WizardPhase::BrowserMigration => render_browser_step(frame, chunks[1], state),
        WizardPhase::Connect => render_connect_step(frame, chunks[1], state),
        WizardPhase::RunModes => render_run_modes_step(frame, chunks[1], state),
        WizardPhase::Complete => render_complete(frame, chunks[1], state),
    }
}

/// Height (in terminal rows) consumed by the logo block.
const LOGO_HEIGHT: u16 = 8;

/// Render the Agent Harbor ASCII logo with the branded color gradient.
///
/// Uses the same RGB palette as the TUI dashboard header
/// (`crates/ah-tui/src/view/header.rs`) so the branding is consistent.
fn render_logo(frame: &mut Frame<'_>, area: Rect) {
    // RGB gradient matching the TUI header logo.
    let c1 = Color::Rgb(118, 198, 250);
    let c2 = Color::Rgb(117, 251, 246);
    let c3 = Color::Rgb(129, 201, 250);
    let c4 = Color::Rgb(148, 204, 249);
    let c5 = Color::Rgb(105, 194, 249);
    let c6 = Color::Rgb(121, 199, 249);
    let c7 = Color::Rgb(163, 207, 250);
    let c8 = Color::Rgb(187, 211, 250);
    let c9 = Color::Rgb(134, 202, 249);
    let c10 = Color::Rgb(155, 205, 250);
    let c11 = Color::Rgb(180, 210, 250);
    let c12 = Color::Rgb(171, 209, 250);
    let text_color = Color::Rgb(252, 255, 254);

    let version = env!("CARGO_PKG_VERSION");
    let version_line = match option_env!("GIT_SHA") {
        Some(sha) if !sha.is_empty() => format!("  v{version} ({sha})"),
        _ => format!("  v{version}"),
    };

    let logo_lines = vec![
        Line::from(""),
        Line::from(vec![
            Span::raw("    "),
            Span::styled("⬤", Style::default().fg(c1)),
        ]),
        Line::from(vec![
            Span::raw("  "),
            Span::styled("⬤", Style::default().fg(c2)),
            Span::raw(" "),
            Span::styled("⬤", Style::default().fg(c3)),
            Span::raw(" "),
            Span::styled("⬤", Style::default().fg(c4)),
            Span::raw("    "),
            Span::styled("agent", Style::default().fg(text_color).bold()),
        ]),
        Line::from(vec![
            Span::styled("⬤", Style::default().fg(c5)),
            Span::raw(" "),
            Span::styled("⬤", Style::default().fg(c6)),
            Span::raw("   "),
            Span::styled("⬤", Style::default().fg(c7)),
            Span::raw(" "),
            Span::styled("⬤", Style::default().fg(c8)),
            Span::raw("  "),
            Span::styled("harbor", Style::default().fg(text_color).bold()),
        ]),
        Line::from(vec![
            Span::raw("  "),
            Span::styled("⬤", Style::default().fg(c9)),
            Span::raw(" "),
            Span::styled("⬤", Style::default().fg(c10)),
            Span::raw(" "),
            Span::styled("⬤", Style::default().fg(c11)),
        ]),
        Line::from(vec![
            Span::raw("    "),
            Span::styled("⬤", Style::default().fg(c12)),
        ]),
        Line::from(Span::raw("")),
        Line::from(Span::styled(
            version_line,
            Style::default().fg(Color::DarkGray),
        )),
    ];

    let logo = Paragraph::new(logo_lines).style(Style::default()).alignment(Alignment::Left);
    frame.render_widget(logo, area);
}

/// Calculate a centred rectangle that is `percent_x`% wide and `percent_y`% tall.
fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1])[1]
}

// ---- Step 1: Multiplexer selection ----------------------------------------

fn render_mux_step(frame: &mut Frame<'_>, area: Rect, state: &WizardState) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .margin(1)
        .constraints([
            Constraint::Length(3), // Header / description
            Constraint::Length(1), // Blank separator
            Constraint::Min(5),    // List
            Constraint::Length(1), // Blank separator
            Constraint::Length(2), // Help / error
        ])
        .split(area);

    // Description
    let desc = Paragraph::new(vec![
        Line::from(Span::styled(
            "Choose a terminal multiplexer",
            Style::default().fg(Color::White).bold(),
        )),
        Line::from(""),
        Line::from(Span::styled(
            "Select the multiplexer to use with Agent Harbor.",
            Style::default().fg(Color::DarkGray),
        )),
    ]);
    frame.render_widget(desc, chunks[0]);

    // Multiplexer list
    let items: Vec<Line<'_>> = state
        .multiplexers
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let cursor = if i == state.mux_cursor { "❯ " } else { "  " };
            let selected_indicator = if state.mux_selected == Some(i) {
                "◉ "
            } else {
                "○ "
            };
            let version_str =
                m.version.as_deref().map(|v| format!(" (v{})", v)).unwrap_or_default();

            if m.available {
                let is_highlighted = i == state.mux_cursor;
                let style = if is_highlighted {
                    Style::default().fg(Color::Cyan).bold()
                } else {
                    Style::default().fg(Color::White)
                };
                Line::from(vec![
                    Span::styled(cursor, style),
                    Span::styled(selected_indicator, style),
                    Span::styled(&m.display_name, style),
                    Span::styled(version_str, Style::default().fg(Color::DarkGray)),
                ])
            } else {
                Line::from(vec![
                    Span::styled("  ", Style::default().fg(Color::DarkGray)),
                    Span::styled("  ", Style::default().fg(Color::DarkGray)),
                    Span::styled(
                        format!("{} (not installed)", m.display_name),
                        Style::default().fg(Color::DarkGray),
                    ),
                ])
            }
        })
        .collect();

    let list = Paragraph::new(items);
    frame.render_widget(list, chunks[2]);

    // Help text / error
    let help = if let Some(ref err) = state.error_message {
        Line::from(Span::styled(err.as_str(), Style::default().fg(Color::Red)))
    } else {
        Line::from(vec![
            Span::styled("↑/↓", Style::default().fg(Color::Cyan)),
            Span::styled(" navigate  ", Style::default().fg(Color::DarkGray)),
            Span::styled("Enter", Style::default().fg(Color::Cyan)),
            Span::styled(" select  ", Style::default().fg(Color::DarkGray)),
            Span::styled("Esc", Style::default().fg(Color::Cyan)),
            Span::styled(" cancel", Style::default().fg(Color::DarkGray)),
        ])
    };
    frame.render_widget(Paragraph::new(help), chunks[4]);
}

// ---- Step 2: Agent selection ----------------------------------------------

fn render_agent_step(frame: &mut Frame<'_>, area: Rect, state: &WizardState) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .margin(1)
        .constraints([
            Constraint::Length(3), // Header
            Constraint::Length(1), // Blank
            Constraint::Min(5),    // List
            Constraint::Length(1), // Blank
            Constraint::Length(2), // Help / error
        ])
        .split(area);

    // Description
    let desc = Paragraph::new(vec![
        Line::from(Span::styled(
            "Set up your coding agents",
            Style::default().fg(Color::White).bold(),
        )),
        Line::from(""),
        Line::from(Span::styled(
            "Select one or more agents to use with Agent Harbor.",
            Style::default().fg(Color::DarkGray),
        )),
    ]);
    frame.render_widget(desc, chunks[0]);

    // Agent list — three visual states:
    //   1. Selectable (installed + authenticated): full interaction
    //   2. Installed but not authenticated: greyed out with hint
    //   3. Not installed: greyed out
    let items: Vec<Line<'_>> = state
        .agents
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let version_str =
                a.version.as_deref().map(|v| format!(" (v{})", v)).unwrap_or_default();

            if is_agent_selectable(a) {
                // Selectable: installed + authenticated.
                let cursor = if i == state.agent_cursor {
                    "❯ "
                } else {
                    "  "
                };
                let is_selected = state.agent_selected[i];
                let checkbox = if is_selected { "☑ " } else { "☐ " };

                // Selected agents are green+bold per spec.
                let style = if is_selected {
                    Style::default().fg(Color::Green).bold()
                } else if i == state.agent_cursor {
                    Style::default().fg(Color::Cyan).bold()
                } else {
                    Style::default().fg(Color::White)
                };

                let cursor_style = if i == state.agent_cursor {
                    Style::default().fg(Color::Cyan).bold()
                } else if is_selected {
                    Style::default().fg(Color::Green).bold()
                } else {
                    Style::default().fg(Color::White)
                };

                Line::from(vec![
                    Span::styled(cursor, cursor_style),
                    Span::styled(checkbox, style),
                    Span::styled(&a.display_name, style),
                    Span::styled(version_str, Style::default().fg(Color::DarkGray)),
                    Span::styled(" ✓ authenticated", Style::default().fg(Color::Green)),
                ])
            } else if a.available {
                // Installed but NOT authenticated — disabled with hint.
                let dim = Style::default().fg(Color::DarkGray);
                Line::from(vec![
                    Span::styled("  ", dim),
                    Span::styled("  ", dim),
                    Span::styled(&a.display_name, dim),
                    Span::styled(version_str, dim),
                    Span::styled(" ✗ not authenticated", Style::default().fg(Color::Yellow)),
                ])
            } else {
                // Not installed.
                let dim = Style::default().fg(Color::DarkGray);
                Line::from(vec![
                    Span::styled("  ", dim),
                    Span::styled("  ", dim),
                    Span::styled(format!("{} (not installed)", a.display_name), dim),
                ])
            }
        })
        .collect();

    let list = Paragraph::new(items);
    frame.render_widget(list, chunks[2]);

    // Help text / error
    let help = if let Some(ref err) = state.error_message {
        Line::from(Span::styled(err.as_str(), Style::default().fg(Color::Red)))
    } else {
        Line::from(vec![
            Span::styled("↑/↓", Style::default().fg(Color::Cyan)),
            Span::styled(" navigate  ", Style::default().fg(Color::DarkGray)),
            Span::styled("Space", Style::default().fg(Color::Cyan)),
            Span::styled(" toggle  ", Style::default().fg(Color::DarkGray)),
            Span::styled("Enter", Style::default().fg(Color::Cyan)),
            Span::styled(" confirm  ", Style::default().fg(Color::DarkGray)),
            Span::styled("Backspace", Style::default().fg(Color::Cyan)),
            Span::styled(" back", Style::default().fg(Color::DarkGray)),
        ])
    };
    frame.render_widget(Paragraph::new(help), chunks[4]);
}

// ---- Step: connect this computer to Agent Harbor ---------------------------
//
// Fleet-Connect M5. Sign in, use a different server, or skip — and skipping is
// a first-class answer that leaves a fully working local install.

/// How far an in-flight sign-in has got.
///
/// Shared with the task driving the flow, because the device grant has to
/// display a code and then wait: the wizard owns the screen, so the flow
/// reports progress here instead of printing over it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ConnectProgress {
    /// Nothing started yet.
    Idle,
    /// The grant has been requested but the server has not answered.
    Starting,
    /// The human has to visit a URL and type a code.
    AwaitingApproval {
        verification_uri: String,
        /// The pre-filled link, when the server offered one.
        verification_uri_complete: Option<String>,
        user_code: String,
    },
    /// Signed in; `account` is whatever the token could be read for, and
    /// `vault_sync` is what the vault pull right after sign-in brought down.
    Succeeded {
        account: Option<String>,
        vault_sync: Option<VaultSyncSummary>,
    },
    /// The flow failed. Not fatal: the step can be retried or skipped.
    Failed(String),
}

/// The choices on the connect step, in the order they are shown.
const CONNECT_CHOICES: [&str; 3] = ["Sign in", "Use a different server", "Skip for now"];

/// Reports the device-grant prompt into the wizard's shared progress.
struct WizardReporter {
    progress: Arc<Mutex<ConnectProgress>>,
}

impl ah_cli_device_flow::DeviceFlowReporter for WizardReporter {
    fn prompt(&self, resp: &ah_cli_device_flow::DeviceCodeResponse) {
        if let Ok(mut progress) = self.progress.lock() {
            *progress = ConnectProgress::AwaitingApproval {
                verification_uri: resp.verification_uri.clone(),
                verification_uri_complete: resp.verification_uri_complete.clone(),
                user_code: resp.user_code.clone(),
            };
        }
    }
}

/// Start a sign-in against `server` on the runtime, reporting into `progress`.
///
/// Spawned rather than awaited because the wizard's loop is synchronous: it
/// keeps drawing (and keeps the code on screen) while the grant is pending.
fn spawn_sign_in(
    progress: Arc<Mutex<ConnectProgress>>,
    server: String,
    credentials_dir: PathBuf,
    credentials: CredentialsConfig,
) {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        if let Ok(mut slot) = progress.lock() {
            *slot = ConnectProgress::Failed("no async runtime available".to_owned());
        }
        return;
    };

    if let Ok(mut slot) = progress.lock() {
        *slot = ConnectProgress::Starting;
    }

    let shared = Arc::clone(&progress);
    handle.spawn(async move {
        let reporter = WizardReporter {
            progress: Arc::clone(&shared),
        };
        let device_name = ah_device_id::resolve_device_name(None);
        // The browser flow is not offered from inside the wizard: it owns the
        // terminal, and a PKCE redirect would land behind the alternate screen
        // with nothing telling the user where it went. The device grant shows
        // the user exactly what to do, on screen, which is what this step needs.
        let outcome =
            crate::login::sign_in(&server, device_name, &credentials_dir, false, &reporter).await;
        let progress = match outcome {
            Ok(_) => {
                let token = crate::login::session::SessionStore::load(
                    &crate::login::session::SessionStore::path_in(&credentials_dir),
                )
                .ok()
                .and_then(|store| store.get(&server).map(|e| e.access_token.clone()));
                let account =
                    token.as_deref().and_then(crate::onboard::backend::account_from_access_token);
                // Pull the account's vault before the wizard asks about
                // credentials, so what is already synced is not asked about
                // again. A failed pull is reported in the summary, never as a
                // failed sign-in.
                let vault_sync = match token {
                    Some(token) => Some(
                        crate::onboard::backend::sync_account_vault_after_sign_in(
                            &credentials,
                            &server,
                            &token,
                        )
                        .await,
                    ),
                    None => None,
                };
                ConnectProgress::Succeeded {
                    account,
                    vault_sync,
                }
            }
            Err(error) => ConnectProgress::Failed(format!("{error:#}")),
        };
        if let Ok(mut slot) = shared.lock() {
            *slot = progress;
        }
    });
}

/// Handle keys on the connect step.
fn handle_connect_key(state: &mut WizardState, key: KeyEvent) {
    state.error_message = None;

    // Editing a server address swallows the keys it needs, including Esc,
    // which cancels the edit rather than the whole wizard.
    if let Some(buffer) = state.server_input.as_mut() {
        match key.code {
            KeyCode::Char(c) => buffer.push(c),
            KeyCode::Backspace => {
                buffer.pop();
            }
            KeyCode::Enter => {
                let server = buffer.trim().to_owned();
                if server.is_empty() {
                    state.error_message = Some("Enter a server address, or press Esc".to_owned());
                    return;
                }
                state.server_input = None;
                state.connection.server = server.clone();
                spawn_sign_in(
                    Arc::clone(&state.connect),
                    server,
                    state.credentials_dir.clone(),
                    state.credentials.clone(),
                );
            }
            _ => {}
        }
        return;
    }

    // A sign-in in flight owns the step until it resolves; the only way out is
    // the global cancel, which the dispatcher handles before this runs.
    let in_flight = matches!(
        &*state.connect.lock().expect("connect progress"),
        ConnectProgress::Starting | ConnectProgress::AwaitingApproval { .. }
    );
    if in_flight {
        return;
    }

    match key.code {
        KeyCode::Up | KeyCode::Char('k') => {
            state.connect_cursor = if state.connect_cursor == 0 {
                CONNECT_CHOICES.len() - 1
            } else {
                state.connect_cursor - 1
            };
        }
        KeyCode::Down | KeyCode::Char('j') => {
            state.connect_cursor = (state.connect_cursor + 1) % CONNECT_CHOICES.len();
        }
        KeyCode::Enter => match state.connect_cursor {
            0 => spawn_sign_in(
                Arc::clone(&state.connect),
                state.connection.server.clone(),
                state.credentials_dir.clone(),
                state.credentials.clone(),
            ),
            1 => state.server_input = Some(state.connection.server.clone()),
            _ => {
                // Skipping is recorded, not penalized: a re-run should not nag,
                // and every local feature keeps working.
                state.sign_in_skipped = true;
                state.advance();
            }
        },
        KeyCode::Backspace => state.go_back(),
        _ => {}
    }
}

/// Fold a finished sign-in into the wizard's own state.
///
/// Called from the event loop rather than the spawned task so that all state
/// mutation stays on one thread; the task only ever writes its progress.
fn settle_connect(state: &mut WizardState) {
    let finished = {
        let progress = state.connect.lock().expect("connect progress");
        match &*progress {
            ConnectProgress::Succeeded {
                account,
                vault_sync,
            } => Some((account.clone(), vault_sync.clone())),
            _ => None,
        }
    };
    if let Some((account, vault_sync)) = finished {
        state.connection.signed_in = true;
        state.connection.account = account;
        state.connection.vault_sync = vault_sync;

        // The modes were probed before the wizard started, when this machine
        // was signed out — so remote-tasks came back `not-signed-in`. The user
        // has just fixed that, in this very run, and a step that still told
        // them to "sign in to enable" would be asking for something they had
        // already done. `NotSignedIn` is the one reason a sign-in can clear,
        // so it is the only one cleared here.
        if state.modes.accept_remote_tasks.unavailable_reason == Some(ModeUnavailable::NotSignedIn)
        {
            let enabled = ResidentMode::AcceptRemoteTasks.default_enabled();
            state.modes.accept_remote_tasks = ModeStatus::enabled(false);
            state.modes_checked[1] = enabled;
        }

        state.advance();
    }
}

/// Render the connect step.
fn render_connect_step(frame: &mut Frame<'_>, area: Rect, state: &WizardState) {
    let mut lines = vec![
        Line::from(Span::styled(
            "Connect this computer to Agent Harbor",
            Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
    ];

    if let Some(buffer) = &state.server_input {
        lines.push(Line::from(Span::styled(
            "Server address:",
            Style::default().fg(Color::White),
        )));
        lines.push(Line::from(Span::styled(
            format!("  {buffer}_"),
            Style::default().fg(Color::Cyan),
        )));
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Enter to sign in there   Esc to go back",
            Style::default().fg(Color::DarkGray),
        )));
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
        return;
    }

    let progress = state.connect.lock().expect("connect progress").clone();
    match progress {
        ConnectProgress::AwaitingApproval {
            verification_uri,
            verification_uri_complete,
            user_code,
        } => {
            lines.push(Line::from(Span::styled(
                "Open this address on any device:",
                Style::default().fg(Color::White),
            )));
            lines.push(Line::from(Span::styled(
                format!("  {verification_uri}"),
                Style::default().fg(Color::Cyan),
            )));
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "and enter this code:",
                Style::default().fg(Color::White),
            )));
            lines.push(Line::from(Span::styled(
                format!("  {user_code}"),
                Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD),
            )));
            if let Some(complete) = verification_uri_complete {
                lines.push(Line::from(""));
                lines.push(Line::from(Span::styled(
                    format!("  (or open the pre-filled link: {complete})"),
                    Style::default().fg(Color::DarkGray),
                )));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "Waiting for approval...",
                Style::default().fg(Color::Gray),
            )));
        }
        ConnectProgress::Starting => {
            lines.push(Line::from(Span::styled(
                "Contacting the server...",
                Style::default().fg(Color::Gray),
            )));
        }
        other => {
            if let ConnectProgress::Failed(error) = &other {
                lines.push(Line::from(Span::styled(
                    format!("Sign-in did not complete: {error}"),
                    Style::default().fg(Color::Red),
                )));
                lines.push(Line::from(Span::styled(
                    "You can try again, or skip — skipping costs you nothing local.",
                    Style::default().fg(Color::Gray),
                )));
                lines.push(Line::from(""));
            } else {
                lines.push(Line::from(Span::styled(
                    format!("Server: {}", state.connection.server),
                    Style::default().fg(Color::Gray),
                )));
                lines.push(Line::from(Span::styled(
                    "Signing in lets you reach this machine from anywhere.                      Skipping keeps everything local and working.",
                    Style::default().fg(Color::Gray),
                )));
                lines.push(Line::from(""));
            }

            for (index, choice) in CONNECT_CHOICES.iter().enumerate() {
                let selected = index == state.connect_cursor;
                let style = if selected {
                    Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(Color::White)
                };
                lines.push(Line::from(Span::styled(
                    format!("{} {choice}", if selected { ">" } else { " " }),
                    style,
                )));
            }
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                "↑/↓ move   Enter choose   Backspace back",
                Style::default().fg(Color::DarkGray),
            )));
        }
    }

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}

// ---- Step: how Agent Harbor should run on this computer --------------------
//
// Fleet-Connect M5. Two checkboxes on one screen, both checked by default. An
// unavailable mode renders DISABLED with its reason rather than being hidden:
// a control that vanishes teaches the user nothing, while a greyed one with
// "Sign in to enable" tells them exactly what would make it work.

/// The two modes onboarding asks about, in the order they are shown.
const ONBOARDING_MODES: [ResidentMode; 2] =
    [ResidentMode::Autostart, ResidentMode::AcceptRemoteTasks];

/// The checkbox label for each mode — the user's words, not the mechanism's.
///
/// User-Onboarding.md makes this normative for the second one: the user is the
/// actor, the owner-only scope is named in the same breath, and the mechanism
/// (enrollment, QUIC, executors) is never surfaced.
fn mode_label(mode: ResidentMode) -> &'static str {
    match mode {
        ResidentMode::Autostart => "Start Agent Harbor automatically when this computer starts",
        ResidentMode::AcceptRemoteTasks => "Let me start tasks on this computer from anywhere",
        ResidentMode::QuickLaunchShortcuts => "Quick-launch shortcuts",
        ResidentMode::AlwaysOnVoice => "Always-on voice",
    }
}

/// The sentence under each checkbox.
fn mode_help(mode: ResidentMode) -> &'static str {
    match mode {
        ResidentMode::Autostart => "With this off, every `ah` command still starts it on demand.",
        ResidentMode::AcceptRemoteTasks => {
            "Only you can start tasks here. Turning this off keeps everything else working."
        }
        _ => "",
    }
}

/// Handle keys on the run-modes step.
fn handle_run_modes_key(state: &mut WizardState, key: KeyEvent) {
    state.error_message = None;

    // Navigation only lands on checkboxes the user can act on; an unavailable
    // one is shown, but stepping onto it would let Space appear to do nothing.
    let available: Vec<usize> = ONBOARDING_MODES
        .iter()
        .enumerate()
        .filter(|(_, mode)| state.modes.get(**mode).available())
        .map(|(index, _)| index)
        .collect();

    match key.code {
        KeyCode::Up | KeyCode::Char('k') => {
            if let Some(position) = available.iter().position(|i| *i == state.modes_cursor) {
                let previous = if position == 0 {
                    available.len() - 1
                } else {
                    position - 1
                };
                state.modes_cursor = available[previous];
            }
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if let Some(position) = available.iter().position(|i| *i == state.modes_cursor) {
                state.modes_cursor = available[(position + 1) % available.len()];
            }
        }
        KeyCode::Char(' ') => {
            if available.contains(&state.modes_cursor) {
                state.modes_checked[state.modes_cursor] = !state.modes_checked[state.modes_cursor];
            }
        }
        KeyCode::Enter => state.advance(),
        KeyCode::Backspace => state.go_back(),
        _ => {}
    }
}

/// Render the run-modes step.
fn render_run_modes_step(frame: &mut Frame<'_>, area: Rect, state: &WizardState) {
    let mut lines = vec![
        Line::from(Span::styled(
            "How should Agent Harbor run on this computer?",
            Style::default().fg(Color::White).add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
    ];

    for (index, mode) in ONBOARDING_MODES.iter().enumerate() {
        let status = state.modes.get(*mode);
        let available = status.available();
        let checked = state.modes_checked[index];
        let on_cursor = state.modes_cursor == index && available;

        // A disabled checkbox is drawn as an empty box in a dim style, never
        // as a checked one: it must not look like something is switched on.
        let box_glyph = if !available {
            "[ ]"
        } else if checked {
            "[x]"
        } else {
            "[ ]"
        };
        let style = if !available {
            Style::default().fg(Color::DarkGray)
        } else if on_cursor {
            Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(Color::White)
        };
        let marker = if on_cursor { "> " } else { "  " };

        lines.push(Line::from(vec![
            Span::styled(marker, style),
            Span::styled(format!("{box_glyph} {}", mode_label(*mode)), style),
        ]));

        // The reason replaces the help text when the mode cannot be used: it is
        // the more useful sentence, and showing both would bury it.
        let detail = match &status.unavailable_reason {
            Some(reason) => unavailable_hint(reason),
            None => mode_help(*mode).to_string(),
        };
        if !detail.is_empty() {
            lines.push(Line::from(Span::styled(
                format!("      {detail}"),
                Style::default().fg(if available {
                    Color::Gray
                } else {
                    Color::DarkGray
                }),
            )));
        }
        lines.push(Line::from(""));
    }

    lines.push(Line::from(Span::styled(
        "Both are optional. Skipping costs you nothing you cannot switch on later.",
        Style::default().fg(Color::Gray),
    )));
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "↑/↓ move   Space toggle   Enter confirm   Backspace back",
        Style::default().fg(Color::DarkGray),
    )));

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}

/// The short reason shown under a disabled checkbox.
///
/// Deliberately not [`ModeUnavailable::message`]: that is the CLI's fuller
/// sentence, and the checkbox needs the few words that fit under it. Both come
/// from the same enum, so they cannot disagree about *why*.
fn unavailable_hint(reason: &ModeUnavailable) -> String {
    match reason {
        ModeUnavailable::NotSignedIn => "Sign in to enable".to_string(),
        ModeUnavailable::UnsupportedPlatform => "Not available on this system".to_string(),
        ModeUnavailable::Unmanaged => "Not available in this installation".to_string(),
        ModeUnavailable::PolicyDenied { .. } => "Not allowed by your organization".to_string(),
    }
}

// ---- Step 3: Browser credential migration ---------------------------------

fn render_browser_step(frame: &mut Frame<'_>, area: Rect, state: &WizardState) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .margin(1)
        .constraints([
            Constraint::Length(3), // Header
            Constraint::Length(1), // Blank
            Constraint::Min(5),    // List
            Constraint::Length(1), // Blank
            Constraint::Length(2), // Help / error
        ])
        .split(area);

    // Description
    let desc = Paragraph::new(vec![
        Line::from(Span::styled(
            "Import browser credentials",
            Style::default().fg(Color::White).bold(),
        )),
        Line::from(""),
        Line::from(Span::styled(
            "Select browser profiles to migrate AI service cookies from.",
            Style::default().fg(Color::DarkGray),
        )),
    ]);
    frame.render_widget(desc, chunks[0]);

    // Browser profile list with service indicators
    let items: Vec<Line<'_>> = state
        .browser_profiles
        .iter()
        .enumerate()
        .map(|(i, profile)| {
            let cursor = if i == state.browser_cursor {
                "❯ "
            } else {
                "  "
            };
            let checkbox = if state.browser_selected[i] {
                "☑ "
            } else {
                "☐ "
            };

            // Build service tags (e.g. "ChatGPT, Claude")
            let active_services: Vec<&str> = profile
                .services
                .iter()
                .filter(|s| s.has_cookies)
                .map(|s| s.service.as_str())
                .collect();
            let services_str = active_services.join(", ");

            let is_selected = state.browser_selected[i];
            let is_highlighted = i == state.browser_cursor;

            let style = if is_selected {
                Style::default().fg(Color::Green).bold()
            } else if is_highlighted {
                Style::default().fg(Color::Cyan).bold()
            } else {
                Style::default().fg(Color::White)
            };

            let cursor_style = if is_highlighted {
                Style::default().fg(Color::Cyan).bold()
            } else if is_selected {
                Style::default().fg(Color::Green).bold()
            } else {
                Style::default().fg(Color::White)
            };

            Line::from(vec![
                Span::styled(cursor, cursor_style),
                Span::styled(checkbox, style),
                Span::styled(
                    format!("{} / {}", profile.browser_name, profile.profile_name),
                    style,
                ),
                Span::styled(
                    format!("  [{services_str}]"),
                    Style::default().fg(Color::DarkGray),
                ),
            ])
        })
        .collect();

    let list = Paragraph::new(items);
    frame.render_widget(list, chunks[2]);

    // Help text
    let help = if let Some(ref err) = state.error_message {
        Line::from(Span::styled(err.as_str(), Style::default().fg(Color::Red)))
    } else {
        Line::from(vec![
            Span::styled("↑/↓", Style::default().fg(Color::Cyan)),
            Span::styled(" navigate  ", Style::default().fg(Color::DarkGray)),
            Span::styled("Space", Style::default().fg(Color::Cyan)),
            Span::styled(" toggle  ", Style::default().fg(Color::DarkGray)),
            Span::styled("Enter", Style::default().fg(Color::Cyan)),
            Span::styled(" confirm/skip  ", Style::default().fg(Color::DarkGray)),
            Span::styled("Backspace", Style::default().fg(Color::Cyan)),
            Span::styled(" back", Style::default().fg(Color::DarkGray)),
        ])
    };
    frame.render_widget(Paragraph::new(help), chunks[4]);
}

// ---- Completion screen ----------------------------------------------------

fn render_complete(frame: &mut Frame<'_>, area: Rect, state: &WizardState) {
    let has_migration = !state.migration_results.is_empty();
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .margin(1)
        .constraints([
            // The fleet line is one wrapped sentence when there is one to show.
            Constraint::Length(if state.connection.fleet_summary().is_some() {
                5
            } else {
                3
            }),
            Constraint::Length(1),                                 // Blank
            Constraint::Length(3),                                 // Summary: multiplexer
            Constraint::Length(1),                                 // Blank
            Constraint::Min(3),                                    // Summary: agents
            Constraint::Length(1),                                 // Blank
            Constraint::Length(if has_migration { 4 } else { 0 }), // Summary: migration
            Constraint::Length(if has_migration { 1 } else { 0 }), // Blank
            Constraint::Length(3),                                 // Next steps
            Constraint::Length(1),                                 // Blank
            Constraint::Length(1),                                 // Press any key
        ])
        .split(area);

    // Success message.
    //
    // The fleet line reports the enrollment outcome the DAEMON produced — it
    // never asks the user to enroll, because enrollment is not something they
    // perform. A machine with nothing truthful to say about the fleet says
    // nothing rather than guessing.
    let mut success_lines = vec![
        Line::from(""),
        Line::from(Span::styled(
            "You are all set! ✅",
            Style::default().fg(Color::Green).bold(),
        )),
    ];
    if let Some(fleet) = state.connection.fleet_summary() {
        success_lines.push(Line::from(Span::styled(
            format!("   {fleet}"),
            Style::default().fg(Color::Gray),
        )));
    }
    let success = Paragraph::new(success_lines).wrap(Wrap { trim: false });
    frame.render_widget(success, chunks[0]);

    // Selected multiplexer
    let mux_name = state
        .mux_selected
        .map(|i| state.multiplexers[i].display_name.as_str())
        .unwrap_or("(none)");
    let mux_summary = Paragraph::new(vec![
        Line::from(Span::styled(
            "   Multiplexer",
            Style::default().fg(Color::White).bold(),
        )),
        Line::from(vec![
            Span::raw("      "),
            Span::styled(mux_name, Style::default().fg(Color::DarkGray)),
        ]),
    ]);
    frame.render_widget(mux_summary, chunks[2]);

    // Selected agents
    let selected_agents: Vec<&DetectedAgent> = state
        .agents
        .iter()
        .enumerate()
        .filter(|(i, _)| state.agent_selected[*i])
        .map(|(_, a)| a)
        .collect();
    let mut agent_lines = vec![Line::from(Span::styled(
        "   Agents",
        Style::default().fg(Color::White).bold(),
    ))];
    for agent in &selected_agents {
        agent_lines.push(Line::from(vec![
            Span::raw("      "),
            Span::styled(
                agent.display_name.as_str(),
                Style::default().fg(Color::DarkGray),
            ),
        ]));
    }
    let agent_summary = Paragraph::new(agent_lines);
    frame.render_widget(agent_summary, chunks[4]);

    // Migration results (if any)
    if has_migration {
        let total_written: usize = state.migration_results.iter().map(|r| r.cookies_written).sum();
        let total_skipped: usize = state.migration_results.iter().map(|r| r.cookies_skipped).sum();
        let mut migration_lines = vec![Line::from(Span::styled(
            "   Browser Credentials",
            Style::default().fg(Color::White).bold(),
        ))];
        migration_lines.push(Line::from(vec![
            Span::raw("      "),
            Span::styled(
                format!(
                    "{} cookies migrated, {} skipped",
                    total_written, total_skipped
                ),
                Style::default().fg(Color::DarkGray),
            ),
        ]));
        for result in &state.migration_results {
            if !result.warnings.is_empty() {
                for warning in &result.warnings {
                    migration_lines.push(Line::from(vec![
                        Span::raw("      "),
                        Span::styled(warning.as_str(), Style::default().fg(Color::Yellow)),
                    ]));
                }
            }
        }
        let migration_summary = Paragraph::new(migration_lines);
        frame.render_widget(migration_summary, chunks[6]);
    }

    // Next steps
    let next_steps = Paragraph::new(vec![
        Line::from(Span::styled(
            "Next steps:",
            Style::default().fg(Color::White).bold(),
        )),
        Line::from(vec![
            Span::raw("   Run "),
            Span::styled("`ah tui`", Style::default().fg(Color::Cyan).bold()),
        ]),
    ]);
    frame.render_widget(next_steps, chunks[8]);

    // Press any key
    let press_key = Paragraph::new(Line::from(Span::styled(
        "Press any key to exit...",
        Style::default().fg(Color::DarkGray),
    )));
    frame.render_widget(press_key, chunks[10]);
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    /// Inputs for a test wizard.
    ///
    /// The multiplexers and agents are passed in rather than defaulted: several
    /// tests build a *specific* fixture (an unauthenticated agent, a second
    /// multiplexer to pre-select), and defaulting them here would quietly
    /// change what those tests exercise.
    fn inputs(
        multiplexers: Vec<DetectedMultiplexer>,
        agents: Vec<DetectedAgent>,
        connection: PlatformConnectionStatus,
        modes: ResidentModes,
        browser_profiles: Vec<DetectedBrowserProfile>,
    ) -> WizardInputs {
        WizardInputs {
            multiplexers,
            agents,
            browser_profiles,
            connection,
            modes,
            credentials_dir: test_credentials_dir(),
            credentials: CredentialsConfig {
                storage_path: Some(test_credentials_dir()),
                ..CredentialsConfig::default()
            },
            sign_in_previously_skipped: false,
        }
    }

    /// Where a test wizard would write a session. No test signs in, so this
    /// path is never created — it exists to satisfy the constructor.
    fn test_credentials_dir() -> PathBuf {
        PathBuf::from("/nonexistent/ah-onboard-test")
    }

    fn sample_muxes() -> Vec<DetectedMultiplexer> {
        vec![DetectedMultiplexer {
            id: "tmux".into(),
            display_name: "tmux".into(),
            version: None,
            available: true,
        }]
    }

    fn sample_agents() -> Vec<DetectedAgent> {
        vec![DetectedAgent {
            id: "codex".into(),
            display_name: "Codex".into(),
            version: None,
            available: true,
            authenticated: true,
            already_synced: false,
            credential_source: ah_core::onboard::CredentialSource::SystemImportable,
        }]
    }

    /// One browser profile with a ChatGPT session the managed profile does not
    /// hold yet. Detection only reports profiles with a session to offer, so
    /// the fixture must have one too; otherwise the migration step is rightly
    /// omitted and the step plan under test would not be the real one.
    fn sample_browser_profiles() -> Vec<DetectedBrowserProfile> {
        vec![DetectedBrowserProfile {
            browser_name: "chrome".into(),
            profile_name: "Default".into(),
            profile_path: std::path::PathBuf::from("/tmp/profile"),
            services: vec![ServiceCookieStatus {
                service: "ChatGPT".into(),
                has_cookies: true,
                already_synced: false,
            }],
        }]
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_browser_step_is_omitted_when_vault_sync_covers_every_session() {
        // Every local session is already in the managed profile, so there is
        // nothing to migrate and the step must not be offered.
        let synced = vec![DetectedBrowserProfile {
            browser_name: "chrome".into(),
            profile_name: "Default".into(),
            profile_path: std::path::PathBuf::from("/tmp/profile"),
            services: vec![ServiceCookieStatus {
                service: "ChatGPT".into(),
                has_cookies: true,
                already_synced: true,
            }],
        }];
        let (muxes, agents) = (sample_muxes(), sample_agents());
        let mut connection =
            PlatformConnectionStatus::signed_out("agent-harbor.com", "test-machine");
        connection.signed_in = true;
        let state = WizardState::new(
            inputs(muxes, agents, connection, both_modes_on_offer(), synced),
            None,
            &[],
        );
        assert_eq!(state.plan.number_of(WizardPhase::BrowserMigration), None);
        assert_eq!(
            state.plan.len(),
            3,
            "agents, run-modes and the mux step only"
        );
    }

    use ah_core::resident::ModeStatus;

    /// A machine that asks neither fleet question: signed in, no mode available.
    ///
    /// The steps that existed before Fleet-Connect M5 are unchanged by it, so
    /// their tests describe that machine rather than restating both answers.
    fn quiet_fleet() -> (PlatformConnectionStatus, ResidentModes) {
        let mut connection =
            PlatformConnectionStatus::signed_out("agent-harbor.com", "test-machine");
        connection.signed_in = true;
        (connection, no_modes_on_offer())
    }

    fn no_modes_on_offer() -> ResidentModes {
        let off = || ModeStatus::unavailable(ModeUnavailable::UnsupportedPlatform);
        ResidentModes {
            autostart: off(),
            accept_remote_tasks: off(),
            quick_launch_shortcuts: off(),
            always_on_voice: off(),
        }
    }

    /// Both checkboxes offered and switchable.
    fn both_modes_on_offer() -> ResidentModes {
        ResidentModes {
            autostart: ModeStatus::enabled(false),
            accept_remote_tasks: ModeStatus::enabled(false),
            quick_launch_shortcuts: ModeStatus::unavailable(ModeUnavailable::Unmanaged),
            always_on_voice: ModeStatus::unavailable(ModeUnavailable::Unmanaged),
        }
    }
    use super::super::detection::ServiceCookieStatus;
    use super::*;

    /// Build a minimal WizardState for unit tests without requiring terminal I/O.
    fn test_state() -> WizardState {
        let muxes = vec![
            DetectedMultiplexer {
                id: "tmux".into(),
                display_name: "tmux".into(),
                version: Some("3.4".into()),
                available: true,
            },
            DetectedMultiplexer {
                id: "zellij".into(),
                display_name: "Zellij".into(),
                version: None,
                available: false,
            },
            DetectedMultiplexer {
                id: "screen".into(),
                display_name: "GNU Screen".into(),
                version: Some("4.9.1".into()),
                available: true,
            },
        ];
        let agents = vec![
            DetectedAgent {
                id: "claude-code".into(),
                display_name: "Claude Code".into(),
                version: Some("1.0".into()),
                available: true,
                authenticated: true,
                already_synced: false,
                credential_source: ah_core::onboard::CredentialSource::SystemImportable,
            },
            DetectedAgent {
                id: "codex".into(),
                display_name: "Codex".into(),
                version: None,
                available: true,
                authenticated: false,
                already_synced: false,
                credential_source: ah_core::onboard::CredentialSource::None,
            },
            DetectedAgent {
                id: "copilot".into(),
                display_name: "Copilot".into(),
                version: None,
                available: false,
                authenticated: false,
                already_synced: false,
                credential_source: ah_core::onboard::CredentialSource::None,
            },
        ];
        WizardState::new(
            inputs(muxes, agents, quiet_fleet().0, quiet_fleet().1, vec![]),
            None,
            &[],
        )
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_wizard_initial_state() {
        let state = test_state();
        assert_eq!(state.phase, WizardPhase::Multiplexer);
        assert!(state.mux_selected.is_none());
        assert!(!state.cancelled);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_wizard_mux_navigation_skips_unavailable() {
        let mut state = test_state();
        // Cursor should start at 0 (tmux, available).
        assert_eq!(state.mux_cursor, 0);

        // Press Down → should skip zellij (unavailable) and land on screen (idx 2).
        handle_mux_key(&mut state, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(state.mux_cursor, 2);

        // Press Down again → should wrap to tmux (idx 0).
        handle_mux_key(&mut state, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(state.mux_cursor, 0);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_wizard_mux_select_and_advance() {
        let mut state = test_state();
        // Select tmux.
        handle_mux_key(
            &mut state,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        );
        assert_eq!(state.mux_selected, Some(0));
        assert_eq!(state.phase, WizardPhase::Agents);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_wizard_agent_toggle_and_confirm() {
        let mut state = test_state();
        state.phase = WizardPhase::Agents;
        state.mux_selected = Some(0);

        // Toggle first agent (claude-code) ON.
        handle_agent_key(
            &mut state,
            KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
        );
        assert!(state.agent_selected[0]);

        // Confirm.
        handle_agent_key(
            &mut state,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        );
        assert_eq!(state.phase, WizardPhase::Complete);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_wizard_agent_confirm_with_no_selection_shows_error() {
        let mut state = test_state();
        state.phase = WizardPhase::Agents;

        // Try to confirm without selecting any agent.
        handle_agent_key(
            &mut state,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        );
        assert_eq!(state.phase, WizardPhase::Agents); // Should not advance.
        assert!(state.error_message.is_some());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_wizard_cancel() {
        let mut state = test_state();
        handle_key(&mut state, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(state.cancelled);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_wizard_backspace_returns_to_mux_step() {
        let mut state = test_state();
        state.phase = WizardPhase::Agents;
        handle_agent_key(
            &mut state,
            KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
        );
        assert_eq!(state.phase, WizardPhase::Multiplexer);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_wizard_preselects_defaults() {
        let muxes = vec![
            DetectedMultiplexer {
                id: "tmux".into(),
                display_name: "tmux".into(),
                version: None,
                available: true,
            },
            DetectedMultiplexer {
                id: "zellij".into(),
                display_name: "Zellij".into(),
                version: None,
                available: true,
            },
        ];
        let agents = vec![
            DetectedAgent {
                id: "codex".into(),
                display_name: "Codex".into(),
                version: None,
                available: true,
                authenticated: true, // must be authenticated to be pre-selectable
                already_synced: false,
                credential_source: ah_core::onboard::CredentialSource::SystemImportable,
            },
            DetectedAgent {
                id: "gemini".into(),
                display_name: "Gemini".into(),
                version: None,
                available: true,
                authenticated: true,
                already_synced: false,
                credential_source: ah_core::onboard::CredentialSource::SystemImportable,
            },
        ];

        let state = WizardState::new(
            inputs(muxes, agents, quiet_fleet().0, quiet_fleet().1, vec![]),
            Some("zellij"),
            &["codex".to_string()],
        );

        // Multiplexer should be pre-selected to zellij (index 1).
        assert_eq!(state.mux_selected, Some(1));
        assert_eq!(state.mux_cursor, 1);

        // Codex should be pre-selected (authenticated + in defaults).
        assert!(state.agent_selected[0]); // codex
        assert!(!state.agent_selected[1]); // gemini — not in defaults
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_wizard_unauthenticated_agent_not_preselected() {
        let muxes = vec![DetectedMultiplexer {
            id: "tmux".into(),
            display_name: "tmux".into(),
            version: None,
            available: true,
        }];
        let agents = vec![
            DetectedAgent {
                id: "codex".into(),
                display_name: "Codex".into(),
                version: None,
                available: true,
                authenticated: false, // installed but NOT authenticated
                already_synced: false,
                credential_source: ah_core::onboard::CredentialSource::None,
            },
            DetectedAgent {
                id: "gemini".into(),
                display_name: "Gemini".into(),
                version: None,
                available: true,
                authenticated: true,
                already_synced: false,
                credential_source: ah_core::onboard::CredentialSource::SystemImportable,
            },
        ];

        let state = WizardState::new(
            inputs(muxes, agents, quiet_fleet().0, quiet_fleet().1, vec![]),
            None,
            &["codex".to_string()],
        );

        // Codex should NOT be pre-selected because it's not authenticated.
        assert!(!state.agent_selected[0]);
        // Cursor should land on gemini (first selectable).
        assert_eq!(state.agent_cursor, 1);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_wizard_agent_navigation_skips_unauthenticated() {
        let muxes = vec![DetectedMultiplexer {
            id: "tmux".into(),
            display_name: "tmux".into(),
            version: None,
            available: true,
        }];
        let agents = vec![
            DetectedAgent {
                id: "claude-code".into(),
                display_name: "Claude Code".into(),
                version: None,
                available: true,
                authenticated: true,
                already_synced: false,
                credential_source: ah_core::onboard::CredentialSource::SystemImportable,
            },
            DetectedAgent {
                id: "codex".into(),
                display_name: "Codex".into(),
                version: None,
                available: true,
                authenticated: false, // should be skipped
                already_synced: false,
                credential_source: ah_core::onboard::CredentialSource::None,
            },
            DetectedAgent {
                id: "gemini".into(),
                display_name: "Gemini".into(),
                version: None,
                available: true,
                authenticated: true,
                already_synced: false,
                credential_source: ah_core::onboard::CredentialSource::SystemImportable,
            },
        ];

        let mut state = WizardState::new(
            inputs(muxes, agents, quiet_fleet().0, quiet_fleet().1, vec![]),
            None,
            &[],
        );
        state.phase = WizardPhase::Agents;

        // Cursor starts at claude-code (index 0).
        assert_eq!(state.agent_cursor, 0);

        // Press Down → should skip codex (unauthenticated) and land on gemini (idx 2).
        handle_agent_key(&mut state, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(state.agent_cursor, 2);

        // Press Down again → should wrap to claude-code (idx 0).
        handle_agent_key(&mut state, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(state.agent_cursor, 0);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_wizard_toggle_unauthenticated_agent_does_nothing() {
        let muxes = vec![DetectedMultiplexer {
            id: "tmux".into(),
            display_name: "tmux".into(),
            version: None,
            available: true,
        }];
        let agents = vec![DetectedAgent {
            id: "codex".into(),
            display_name: "Codex".into(),
            version: None,
            available: true,
            authenticated: false,
            already_synced: false,
            credential_source: ah_core::onboard::CredentialSource::None,
        }];

        let mut state = WizardState::new(
            inputs(muxes, agents, quiet_fleet().0, quiet_fleet().1, vec![]),
            None,
            &[],
        );
        state.phase = WizardPhase::Agents;
        // Force cursor onto the unauthenticated agent.
        state.agent_cursor = 0;

        // Space should have no effect.
        handle_agent_key(
            &mut state,
            KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
        );
        assert!(!state.agent_selected[0]);
    }

    /// Build a WizardState that includes browser profiles for testing Step 3.
    fn test_state_with_browsers() -> WizardState {
        let muxes = vec![DetectedMultiplexer {
            id: "tmux".into(),
            display_name: "tmux".into(),
            version: Some("3.4".into()),
            available: true,
        }];
        let agents = vec![DetectedAgent {
            id: "claude-code".into(),
            display_name: "Claude Code".into(),
            version: Some("1.0".into()),
            available: true,
            authenticated: true,
            already_synced: false,
            credential_source: ah_core::onboard::CredentialSource::SystemImportable,
        }];
        let browsers = vec![
            DetectedBrowserProfile {
                browser_name: "Google Chrome".into(),
                profile_name: "Default".into(),
                profile_path: "/tmp/fake-chrome/Default".into(),
                services: vec![
                    ServiceCookieStatus {
                        service: "ChatGPT".into(),
                        has_cookies: true,
                        already_synced: false,
                    },
                    ServiceCookieStatus {
                        service: "Claude".into(),
                        has_cookies: true,
                        already_synced: false,
                    },
                    ServiceCookieStatus {
                        service: "Gemini".into(),
                        has_cookies: false,
                        already_synced: false,
                    },
                ],
            },
            DetectedBrowserProfile {
                browser_name: "Firefox".into(),
                profile_name: "default-release".into(),
                profile_path: "/tmp/fake-firefox/default-release".into(),
                services: vec![ServiceCookieStatus {
                    service: "Gemini".into(),
                    has_cookies: true,
                    already_synced: false,
                }],
            },
        ];
        WizardState::new(
            inputs(muxes, agents, quiet_fleet().0, quiet_fleet().1, browsers),
            None,
            &[],
        )
    }

    // ---- Browser migration step tests ----------------------------------------

    #[test]
    #[serial_test::parallel(env)]
    fn test_wizard_agents_advance_to_browser_migration_when_profiles_exist() {
        let mut state = test_state_with_browsers();
        state.phase = WizardPhase::Agents;
        state.mux_selected = Some(0);

        // Toggle agent ON.
        handle_agent_key(
            &mut state,
            KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
        );
        assert!(state.agent_selected[0]);

        // Confirm — should advance to BrowserMigration (not Complete).
        handle_agent_key(
            &mut state,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        );
        assert_eq!(state.phase, WizardPhase::BrowserMigration);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_wizard_agents_advance_to_complete_when_no_profiles() {
        // test_state() has no browser profiles, so agents → Complete directly.
        let mut state = test_state();
        state.phase = WizardPhase::Agents;
        state.mux_selected = Some(0);

        handle_agent_key(
            &mut state,
            KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
        );
        handle_agent_key(
            &mut state,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        );
        assert_eq!(state.phase, WizardPhase::Complete);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_wizard_browser_navigation() {
        let mut state = test_state_with_browsers();
        state.phase = WizardPhase::BrowserMigration;

        // Cursor starts at 0.
        assert_eq!(state.browser_cursor, 0);

        // Down → index 1.
        handle_browser_key(&mut state, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(state.browser_cursor, 1);

        // Down → wraps to 0.
        handle_browser_key(&mut state, KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(state.browser_cursor, 0);

        // Up → wraps to 1.
        handle_browser_key(&mut state, KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
        assert_eq!(state.browser_cursor, 1);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_wizard_browser_toggle() {
        let mut state = test_state_with_browsers();
        state.phase = WizardPhase::BrowserMigration;

        assert!(!state.browser_selected[0]);
        assert!(!state.browser_selected[1]);

        // Toggle first profile ON.
        handle_browser_key(
            &mut state,
            KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
        );
        assert!(state.browser_selected[0]);

        // Toggle it OFF.
        handle_browser_key(
            &mut state,
            KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
        );
        assert!(!state.browser_selected[0]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_wizard_browser_skip_with_no_selection() {
        let mut state = test_state_with_browsers();
        state.phase = WizardPhase::BrowserMigration;

        // Enter with nothing selected → skip, advance to Complete.
        handle_browser_key(
            &mut state,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        );
        assert_eq!(state.phase, WizardPhase::Complete);
        // No migration was attempted.
        assert!(state.migration_results.is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_wizard_browser_backspace_returns_to_agents() {
        let mut state = test_state_with_browsers();
        state.phase = WizardPhase::BrowserMigration;

        handle_browser_key(
            &mut state,
            KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
        );
        assert_eq!(state.phase, WizardPhase::Agents);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_wizard_browser_confirm_with_selection_advances_to_complete() {
        let mut state = test_state_with_browsers();
        state.phase = WizardPhase::BrowserMigration;

        // Select the first profile.
        handle_browser_key(
            &mut state,
            KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE),
        );
        assert!(state.browser_selected[0]);

        // Confirm — will attempt migration (which will fail on fake paths,
        // but the handler catches errors and records them as results).
        handle_browser_key(
            &mut state,
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        );
        assert_eq!(state.phase, WizardPhase::Complete);
        // A result was recorded (even if it failed due to fake path).
        assert_eq!(state.migration_results.len(), 1);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_wizard_browser_cancel_from_browser_step() {
        let mut state = test_state_with_browsers();
        state.phase = WizardPhase::BrowserMigration;

        handle_key(&mut state, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(state.cancelled);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_wizard_step_titles_dynamic_count() {
        // With no browser profiles, step count should be 2.
        let state = test_state();
        assert!(state.browser_profiles.is_empty());
        // total_steps would be 2

        // With browser profiles, step count should be 3.
        let state = test_state_with_browsers();
        assert!(!state.browser_profiles.is_empty());
        // total_steps would be 3
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_wizard_render_does_not_panic() {
        // Smoke test: ensure render functions don't panic with a TestBackend.
        let state = test_state();
        let backend = ratatui::backend::TestBackend::new(80, 40);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(frame, &state)).unwrap();
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_wizard_render_agents_does_not_panic() {
        let mut state = test_state();
        state.phase = WizardPhase::Agents;
        state.mux_selected = Some(0);
        let backend = ratatui::backend::TestBackend::new(80, 40);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(frame, &state)).unwrap();
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_wizard_render_complete_does_not_panic() {
        let mut state = test_state();
        state.phase = WizardPhase::Complete;
        state.mux_selected = Some(0);
        state.agent_selected[0] = true;
        let backend = ratatui::backend::TestBackend::new(80, 40);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(frame, &state)).unwrap();
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_wizard_render_browser_step_does_not_panic() {
        let mut state = test_state_with_browsers();
        state.phase = WizardPhase::BrowserMigration;
        state.mux_selected = Some(0);
        state.agent_selected[0] = true;
        let backend = ratatui::backend::TestBackend::new(80, 40);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(frame, &state)).unwrap();
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_wizard_render_complete_with_migration_results_does_not_panic() {
        let mut state = test_state_with_browsers();
        state.phase = WizardPhase::Complete;
        state.mux_selected = Some(0);
        state.agent_selected[0] = true;
        state.migration_results = vec![BrowserMigrationResult {
            source: "Default".into(),
            cookies_written: 12,
            cookies_skipped: 3,
            warnings: vec!["Some cookies were expired".into()],
        }];
        let backend = ratatui::backend::TestBackend::new(80, 40);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(frame, &state)).unwrap();
    }

    // ---- Fleet-Connect M5: the run-modes step ------------------------------

    fn modes_state(modes: ResidentModes) -> WizardState {
        let (muxes, agents) = (sample_muxes(), sample_agents());
        let mut connection =
            PlatformConnectionStatus::signed_out("agent-harbor.com", "test-machine");
        connection.signed_in = true;
        let mut state =
            WizardState::new(inputs(muxes, agents, connection, modes, vec![]), None, &[]);
        state.phase = WizardPhase::RunModes;
        state
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_onboard_renders_unavailable_modes_as_disabled() {
        // Sign-in skipped: remote-tasks is shown, disabled, with the reason
        // that tells the user what would make it work — never hidden.
        let mut modes = both_modes_on_offer();
        modes.accept_remote_tasks = ModeStatus::unavailable(ModeUnavailable::NotSignedIn);
        let state = modes_state(modes);
        assert!(
            state.plan.number_of(WizardPhase::RunModes).is_some(),
            "one unavailable mode must not skip the step"
        );
        assert!(
            !state.modes_checked[1],
            "an unavailable mode is never preselected — it cannot be acted on"
        );
        assert!(
            state.modes_checked[0],
            "the available one keeps its recommended default"
        );
        assert_eq!(
            unavailable_hint(&ModeUnavailable::NotSignedIn),
            "Sign in to enable"
        );

        // Autostart unsupported: the other checkbox renders disabled instead.
        let mut modes = both_modes_on_offer();
        modes.autostart = ModeStatus::unavailable(ModeUnavailable::UnsupportedPlatform);
        let state = modes_state(modes);
        assert!(state.plan.number_of(WizardPhase::RunModes).is_some());
        assert!(!state.modes_checked[0]);
        assert_eq!(
            state.modes_cursor, 1,
            "the cursor must start on a checkbox that can actually be toggled"
        );
        assert_eq!(
            unavailable_hint(&ModeUnavailable::UnsupportedPlatform),
            "Not available on this system"
        );

        // Only when BOTH are unavailable does the step disappear.
        let state = modes_state(no_modes_on_offer());
        assert!(
            state.plan.number_of(WizardPhase::RunModes).is_none(),
            "the step is skipped only when neither checkbox can be acted on"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_onboard_step_count_adapts_to_skipped_steps() {
        // Already signed in, no modes on offer, no browser profiles: the two
        // required steps and nothing else.
        let state = {
            let (muxes, agents) = (sample_muxes(), sample_agents());
            WizardState::new(
                inputs(muxes, agents, quiet_fleet().0, quiet_fleet().1, vec![]),
                None,
                &[],
            )
        };
        assert_eq!(state.plan.len(), 2);
        assert_eq!(state.plan.number_of(WizardPhase::Multiplexer), Some(1));
        assert_eq!(state.plan.number_of(WizardPhase::Agents), Some(2));

        // Add the run-modes question: it becomes step 3 of 3.
        let state = modes_state(both_modes_on_offer());
        assert_eq!(state.plan.len(), 3);
        assert_eq!(state.plan.number_of(WizardPhase::RunModes), Some(3));

        // Add browser profiles too: run-modes moves to 4 of 4 without anyone
        // renumbering it by hand.
        let state = {
            let (muxes, agents) = (sample_muxes(), sample_agents());
            let mut connection =
                PlatformConnectionStatus::signed_out("agent-harbor.com", "test-machine");
            connection.signed_in = true;
            WizardState::new(
                inputs(
                    muxes,
                    agents,
                    connection,
                    both_modes_on_offer(),
                    sample_browser_profiles(),
                ),
                None,
                &[],
            )
        };
        assert_eq!(state.plan.len(), 4);
        assert_eq!(state.plan.number_of(WizardPhase::BrowserMigration), Some(3));
        assert_eq!(state.plan.number_of(WizardPhase::RunModes), Some(4));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_title_reports_the_step_out_of_the_steps_that_run() {
        // Three plan shapes, because a title test that only ever sees one
        // total cannot tell a computed total from a hardcoded one — the first
        // version of this test passed with `let total = 3`.
        let two = {
            let (muxes, agents) = (sample_muxes(), sample_agents());
            WizardState::new(
                inputs(muxes, agents, quiet_fleet().0, quiet_fleet().1, vec![]),
                None,
                &[],
            )
        };
        let three = modes_state(both_modes_on_offer());
        let four = {
            let (muxes, agents) = (sample_muxes(), sample_agents());
            let mut connection =
                PlatformConnectionStatus::signed_out("agent-harbor.com", "test-machine");
            connection.signed_in = true;
            WizardState::new(
                inputs(
                    muxes,
                    agents,
                    connection,
                    both_modes_on_offer(),
                    sample_browser_profiles(),
                ),
                None,
                &[],
            )
        };

        for (mut state, total) in [(two, 2), (three, 3), (four, 4)] {
            state.phase = WizardPhase::Multiplexer;
            let title = step_title(&state);
            assert!(title.contains(&format!("Step 1/{total}")), "got {title:?}");

            state.phase = *state.plan.steps.last().unwrap();
            let title = step_title(&state);
            assert!(
                title.contains(&format!("Step {total}/{total}")),
                "the last step must be numbered last; got {title:?}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn advancing_past_the_last_step_completes_rather_than_wrapping() {
        let mut state = modes_state(both_modes_on_offer());
        state.advance();
        assert_eq!(state.phase, WizardPhase::Complete);

        // And going back from the first step stays put rather than escaping
        // the wizard through the front.
        state.phase = WizardPhase::Multiplexer;
        state.go_back();
        assert_eq!(state.phase, WizardPhase::Multiplexer);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn both_checkboxes_are_on_by_default_and_space_toggles_them() {
        let mut state = modes_state(both_modes_on_offer());
        assert_eq!(
            state.modes_checked,
            [true, true],
            "the recommended answer is preselected"
        );

        handle_run_modes_key(&mut state, KeyEvent::from(KeyCode::Char(' ')));
        assert_eq!(state.modes_checked, [false, true]);

        handle_run_modes_key(&mut state, KeyEvent::from(KeyCode::Down));
        handle_run_modes_key(&mut state, KeyEvent::from(KeyCode::Char(' ')));
        assert_eq!(
            state.modes_checked,
            [false, false],
            "declining both is a supported answer, not an error"
        );

        // Confirming with both off still moves on: skipping is never penalized.
        handle_run_modes_key(&mut state, KeyEvent::from(KeyCode::Enter));
        assert_eq!(state.phase, WizardPhase::Complete);
        assert!(state.error_message.is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_cursor_never_lands_on_a_checkbox_that_cannot_be_toggled() {
        let mut modes = both_modes_on_offer();
        modes.accept_remote_tasks = ModeStatus::unavailable(ModeUnavailable::NotSignedIn);
        let mut state = modes_state(modes);
        assert_eq!(state.modes_cursor, 0);

        // Down from the only available checkbox stays on it rather than moving
        // onto a disabled one where Space would appear to do nothing.
        handle_run_modes_key(&mut state, KeyEvent::from(KeyCode::Down));
        assert_eq!(state.modes_cursor, 0);
        handle_run_modes_key(&mut state, KeyEvent::from(KeyCode::Char(' ')));
        assert!(!state.modes_checked[0]);
        assert!(
            !state.modes_checked[1],
            "the disabled mode stays off whatever the cursor does"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_onboard_reports_denied_enrollment_without_failing() {
        use ah_core::onboard::connection::EnrollmentSummary;

        let (muxes, agents) = (sample_muxes(), sample_agents());
        let mut connection =
            PlatformConnectionStatus::signed_out("agent-harbor.com", "test-machine");
        connection.signed_in = true;
        connection.enrollment = EnrollmentSummary::denied("executor.self_enroll withheld");

        let mut state = WizardState::new(
            inputs(muxes, agents, connection, both_modes_on_offer(), vec![]),
            None,
            &[],
        );

        // The wizard completes: a refusal is an outcome to report, not a step
        // that failed.
        state.phase = WizardPhase::RunModes;
        handle_run_modes_key(&mut state, KeyEvent::from(KeyCode::Enter));
        assert_eq!(state.phase, WizardPhase::Complete);
        assert!(
            state.error_message.is_none(),
            "a denied enrollment is not an error state"
        );
        assert!(!state.cancelled);

        // And the panel says so plainly, while still recording the sign-in.
        let line = state.connection.fleet_summary().expect("a denied machine still reports");
        assert!(line.contains("cannot join the fleet"), "got {line:?}");
        assert!(state.connection.signed_in, "the sign-in itself succeeded");

        // Rendering it must not panic on the taller success panel.
        let backend = ratatui::backend::TestBackend::new(100, 40);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| render_complete(f, f.area(), &state)).unwrap();
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_machine_with_nothing_to_say_about_the_fleet_says_nothing() {
        // Signed out: no fleet line at all, rather than a reassuring guess.
        let state = {
            let (muxes, agents) = (sample_muxes(), sample_agents());
            let connection =
                PlatformConnectionStatus::signed_out("agent-harbor.com", "test-machine");
            WizardState::new(
                inputs(muxes, agents, connection, no_modes_on_offer(), vec![]),
                None,
                &[],
            )
        };
        assert!(state.connection.fleet_summary().is_none());

        let backend = ratatui::backend::TestBackend::new(100, 40);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| render_complete(f, f.area(), &state)).unwrap();
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_skipped_run_modes_step_reports_no_answer_rather_than_a_decline() {
        // "Not asked" and "asked and declined" must stay distinguishable:
        // applying a decline the user never made would switch off a mode they
        // were never shown.
        let mut skipped = {
            let (muxes, agents) = (sample_muxes(), sample_agents());
            WizardState::new(
                inputs(muxes, agents, quiet_fleet().0, quiet_fleet().1, vec![]),
                None,
                &[],
            )
        };
        assert!(skipped.plan.number_of(WizardPhase::RunModes).is_none());
        let asked = skipped.plan.number_of(WizardPhase::RunModes).is_some();
        assert_eq!(
            [
                asked.then_some(skipped.modes_checked[0]),
                asked.then_some(skipped.modes_checked[1])
            ],
            [None, None],
            "a step that never ran contributes no answer"
        );
        skipped.phase = WizardPhase::Complete;

        // Whereas a run step that the user declined reports Some(false).
        let mut declined = modes_state(both_modes_on_offer());
        handle_run_modes_key(&mut declined, KeyEvent::from(KeyCode::Char(' ')));
        handle_run_modes_key(&mut declined, KeyEvent::from(KeyCode::Down));
        handle_run_modes_key(&mut declined, KeyEvent::from(KeyCode::Char(' ')));
        let asked = declined.plan.number_of(WizardPhase::RunModes).is_some();
        assert_eq!(
            [
                asked.then_some(declined.modes_checked[0]),
                asked.then_some(declined.modes_checked[1])
            ],
            [Some(false), Some(false)],
            "declining both is an answer, and a different one from not being asked"
        );
    }

    // ---- Fleet-Connect M5: the connect step --------------------------------

    fn signed_out_state() -> WizardState {
        let (muxes, agents) = (sample_muxes(), sample_agents());
        let connection = PlatformConnectionStatus::signed_out("agent-harbor.com", "test-machine");
        let mut state = WizardState::new(
            inputs(muxes, agents, connection, both_modes_on_offer(), vec![]),
            None,
            &[],
        );
        state.phase = WizardPhase::Connect;
        state
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_signed_out_machine_is_asked_to_connect_and_a_signed_in_one_is_not() {
        let state = signed_out_state();
        assert_eq!(
            state.plan.number_of(WizardPhase::Connect),
            Some(3),
            "a signed-out machine gets the connect step"
        );

        // Already signed in: nothing to ask, so the step is not in the plan and
        // does not inflate the count.
        let signed_in = modes_state(both_modes_on_offer());
        assert_eq!(signed_in.plan.number_of(WizardPhase::Connect), None);
        assert_eq!(signed_in.plan.len(), 3);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn skipping_sign_in_is_recorded_and_moves_on() {
        let mut state = signed_out_state();
        // Third choice is "Skip for now".
        handle_connect_key(&mut state, KeyEvent::from(KeyCode::Down));
        handle_connect_key(&mut state, KeyEvent::from(KeyCode::Down));
        assert_eq!(CONNECT_CHOICES[state.connect_cursor], "Skip for now");

        handle_connect_key(&mut state, KeyEvent::from(KeyCode::Enter));
        assert!(
            state.sign_in_skipped,
            "the skip is recorded so a re-run does not nag"
        );
        assert_eq!(
            state.phase,
            WizardPhase::RunModes,
            "and the wizard moves on"
        );
        assert!(state.error_message.is_none(), "skipping is not an error");
        assert!(
            !state.cancelled,
            "skipping sign-in is not cancelling onboarding"
        );
        assert!(!state.connection.signed_in);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn choosing_a_different_server_edits_it_without_leaving_the_step() {
        let mut state = signed_out_state();
        handle_connect_key(&mut state, KeyEvent::from(KeyCode::Down));
        assert_eq!(
            CONNECT_CHOICES[state.connect_cursor],
            "Use a different server"
        );

        handle_connect_key(&mut state, KeyEvent::from(KeyCode::Enter));
        assert_eq!(
            state.server_input.as_deref(),
            Some("agent-harbor.com"),
            "the field starts from the current server rather than empty"
        );

        // Typing edits the buffer; the step does not advance underneath it.
        for c in ".test".chars() {
            handle_connect_key(&mut state, KeyEvent::from(KeyCode::Char(c)));
        }
        assert_eq!(state.server_input.as_deref(), Some("agent-harbor.com.test"));
        handle_connect_key(&mut state, KeyEvent::from(KeyCode::Backspace));
        assert_eq!(state.server_input.as_deref(), Some("agent-harbor.com.tes"));
        assert_eq!(state.phase, WizardPhase::Connect);

        // An empty address is refused rather than silently signing in nowhere.
        state.server_input = Some(String::new());
        handle_connect_key(&mut state, KeyEvent::from(KeyCode::Enter));
        assert!(state.error_message.is_some());
        assert!(
            state.server_input.is_some(),
            "the field stays open to be corrected"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_sign_in_in_flight_owns_the_step() {
        let mut state = signed_out_state();
        *state.connect.lock().unwrap() = ConnectProgress::AwaitingApproval {
            verification_uri: "https://example.test/device".into(),
            verification_uri_complete: None,
            user_code: "ABCD-EFGH".into(),
        };

        // Navigation and choosing are inert while the grant is pending; only
        // the global cancel gets out, and that is handled before this runs.
        let before = state.connect_cursor;
        handle_connect_key(&mut state, KeyEvent::from(KeyCode::Down));
        handle_connect_key(&mut state, KeyEvent::from(KeyCode::Enter));
        assert_eq!(state.connect_cursor, before);
        assert_eq!(state.phase, WizardPhase::Connect);
        assert!(!state.sign_in_skipped);

        // The code is on screen rather than printed past the alternate screen.
        let backend = ratatui::backend::TestBackend::new(100, 40);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| render_connect_step(f, f.area(), &state)).unwrap();
        let rendered = terminal.backend().to_string();
        assert!(
            rendered.contains("ABCD-EFGH"),
            "the user code must be visible"
        );
        assert!(
            rendered.contains("example.test"),
            "so must the verification URL"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_completed_sign_in_advances_and_records_the_account() {
        let mut state = signed_out_state();
        *state.connect.lock().unwrap() = ConnectProgress::Succeeded {
            account: Some("user@example.com".into()),
            vault_sync: None,
        };

        settle_connect(&mut state);
        assert!(state.connection.signed_in);
        assert_eq!(
            state.connection.account.as_deref(),
            Some("user@example.com")
        );
        assert_eq!(state.phase, WizardPhase::RunModes);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_failed_sign_in_offers_the_choices_again_rather_than_ending_onboarding() {
        let mut state = signed_out_state();
        *state.connect.lock().unwrap() = ConnectProgress::Failed("network unreachable".into());

        // Not fatal, not advanced, and still skippable.
        settle_connect(&mut state);
        assert_eq!(state.phase, WizardPhase::Connect);
        assert!(!state.cancelled);

        let backend = ratatui::backend::TestBackend::new(100, 40);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| render_connect_step(f, f.area(), &state)).unwrap();
        let rendered = terminal.backend().to_string();
        assert!(
            rendered.contains("did not complete"),
            "the failure is reported plainly"
        );
        assert!(rendered.contains("Skip"), "and skipping is still offered");

        handle_connect_key(&mut state, KeyEvent::from(KeyCode::Down));
        handle_connect_key(&mut state, KeyEvent::from(KeyCode::Down));
        handle_connect_key(&mut state, KeyEvent::from(KeyCode::Enter));
        assert!(state.sign_in_skipped);
        assert_eq!(state.phase, WizardPhase::RunModes);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_recorded_skip_stops_the_next_run_asking_again() {
        let connection = PlatformConnectionStatus::signed_out("agent-harbor.com", "test-machine");
        let mut base = inputs(
            sample_muxes(),
            sample_agents(),
            connection,
            both_modes_on_offer(),
            vec![],
        );

        // First run: still signed out and never asked, so the step runs.
        let first = WizardState::new(base, None, &[]);
        assert_eq!(first.plan.number_of(WizardPhase::Connect), Some(3));

        // Next run, having skipped: still signed out, but asking again is the
        // nag the recorded skip exists to prevent.
        base = inputs(
            sample_muxes(),
            sample_agents(),
            PlatformConnectionStatus::signed_out("agent-harbor.com", "test-machine"),
            both_modes_on_offer(),
            vec![],
        );
        base.sign_in_previously_skipped = true;
        let second = WizardState::new(base, None, &[]);
        assert_eq!(
            second.plan.number_of(WizardPhase::Connect),
            None,
            "a recorded skip must not be asked about again"
        );
        assert_eq!(second.plan.len(), 3, "and the step count shrinks with it");
        assert_eq!(second.plan.number_of(WizardPhase::RunModes), Some(3));
    }
}
