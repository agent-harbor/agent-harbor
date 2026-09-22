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
    detect_browser_profiles, migrate_browser_cookies,
};
use ah_core::onboard::connection::PlatformConnectionStatus;
use ah_core::resident::{ModeUnavailable, ResidentMode, ResidentModes};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyModifiers};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use ratatui::prelude::*;
use ratatui::widgets::*;
use std::io;
use tracing::{debug, info};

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
    fn compute(has_browser_profiles: bool, modes: &ResidentModes) -> Self {
        let mut steps = vec![WizardPhase::Multiplexer, WizardPhase::Agents];
        if has_browser_profiles {
            steps.push(WizardPhase::BrowserMigration);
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
    pub fn new(
        multiplexers: Vec<DetectedMultiplexer>,
        agents: Vec<DetectedAgent>,
        browser_profiles: Vec<DetectedBrowserProfile>,
        default_mux: Option<&str>,
        default_agents: &[String],
        connection: PlatformConnectionStatus,
        modes: ResidentModes,
    ) -> Self {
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

        let plan = StepPlan::compute(!browser_profiles.is_empty(), &modes);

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
    multiplexers: Vec<DetectedMultiplexer>,
    agents: Vec<DetectedAgent>,
    default_mux: Option<&str>,
    default_agents: &[String],
    connection: PlatformConnectionStatus,
    modes: ResidentModes,
) -> io::Result<Option<WizardOutcome>> {
    info!("Starting onboarding wizard");

    let browser_profiles = detect_browser_profiles();
    let mut state = WizardState::new(
        multiplexers,
        agents,
        browser_profiles,
        default_mux,
        default_agents,
        connection,
        modes,
    );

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
    loop {
        terminal.draw(|frame| render(frame, state))?;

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
                let asked = state.plan.number_of(WizardPhase::RunModes).is_some();
                let mode_answers = [
                    asked.then_some(state.modes_checked[0]),
                    asked.then_some(state.modes_checked[1]),
                ];
                return Ok(Some(WizardOutcome {
                    selections: OnboardSelections {
                        multiplexer: mux_id,
                        agents: agent_ids,
                    },
                    mode_answers,
                }));
            }
            continue;
        }

        if let Event::Key(key) = event::read()? {
            handle_key(state, key);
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
                match migrate_browser_cookies(path) {
                    Ok(result) => {
                        debug!(
                            source = %result.source,
                            written = result.cookies_written,
                            "Browser cookie migration succeeded"
                        );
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
        }]
    }

    fn sample_browser_profiles() -> Vec<DetectedBrowserProfile> {
        vec![DetectedBrowserProfile {
            browser_name: "chrome".into(),
            profile_name: "Default".into(),
            profile_path: std::path::PathBuf::from("/tmp/profile"),
            services: vec![],
        }]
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
            },
            DetectedAgent {
                id: "codex".into(),
                display_name: "Codex".into(),
                version: None,
                available: true,
                authenticated: false,
            },
            DetectedAgent {
                id: "copilot".into(),
                display_name: "Copilot".into(),
                version: None,
                available: false,
                authenticated: false,
            },
        ];
        WizardState::new(
            muxes,
            agents,
            vec![],
            None,
            &[],
            quiet_fleet().0,
            quiet_fleet().1,
        )
    }

    #[test]
    fn test_wizard_initial_state() {
        let state = test_state();
        assert_eq!(state.phase, WizardPhase::Multiplexer);
        assert!(state.mux_selected.is_none());
        assert!(!state.cancelled);
    }

    #[test]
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
    fn test_wizard_cancel() {
        let mut state = test_state();
        handle_key(&mut state, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(state.cancelled);
    }

    #[test]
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
            },
            DetectedAgent {
                id: "gemini".into(),
                display_name: "Gemini".into(),
                version: None,
                available: true,
                authenticated: true,
            },
        ];

        let state = WizardState::new(
            muxes,
            agents,
            vec![],
            Some("zellij"),
            &["codex".to_string()],
            quiet_fleet().0,
            quiet_fleet().1,
        );

        // Multiplexer should be pre-selected to zellij (index 1).
        assert_eq!(state.mux_selected, Some(1));
        assert_eq!(state.mux_cursor, 1);

        // Codex should be pre-selected (authenticated + in defaults).
        assert!(state.agent_selected[0]); // codex
        assert!(!state.agent_selected[1]); // gemini — not in defaults
    }

    #[test]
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
            },
            DetectedAgent {
                id: "gemini".into(),
                display_name: "Gemini".into(),
                version: None,
                available: true,
                authenticated: true,
            },
        ];

        let state = WizardState::new(
            muxes,
            agents,
            vec![],
            None,
            &["codex".to_string()],
            quiet_fleet().0,
            quiet_fleet().1,
        );

        // Codex should NOT be pre-selected because it's not authenticated.
        assert!(!state.agent_selected[0]);
        // Cursor should land on gemini (first selectable).
        assert_eq!(state.agent_cursor, 1);
    }

    #[test]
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
            },
            DetectedAgent {
                id: "codex".into(),
                display_name: "Codex".into(),
                version: None,
                available: true,
                authenticated: false, // should be skipped
            },
            DetectedAgent {
                id: "gemini".into(),
                display_name: "Gemini".into(),
                version: None,
                available: true,
                authenticated: true,
            },
        ];

        let mut state = WizardState::new(
            muxes,
            agents,
            vec![],
            None,
            &[],
            quiet_fleet().0,
            quiet_fleet().1,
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
        }];

        let mut state = WizardState::new(
            muxes,
            agents,
            vec![],
            None,
            &[],
            quiet_fleet().0,
            quiet_fleet().1,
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
                    },
                    ServiceCookieStatus {
                        service: "Claude".into(),
                        has_cookies: true,
                    },
                    ServiceCookieStatus {
                        service: "Gemini".into(),
                        has_cookies: false,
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
                }],
            },
        ];
        WizardState::new(
            muxes,
            agents,
            browsers,
            None,
            &[],
            quiet_fleet().0,
            quiet_fleet().1,
        )
    }

    // ---- Browser migration step tests ----------------------------------------

    #[test]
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
    fn test_wizard_browser_cancel_from_browser_step() {
        let mut state = test_state_with_browsers();
        state.phase = WizardPhase::BrowserMigration;

        handle_key(&mut state, KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(state.cancelled);
    }

    #[test]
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
    fn test_wizard_render_does_not_panic() {
        // Smoke test: ensure render functions don't panic with a TestBackend.
        let state = test_state();
        let backend = ratatui::backend::TestBackend::new(80, 40);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(frame, &state)).unwrap();
    }

    #[test]
    fn test_wizard_render_agents_does_not_panic() {
        let mut state = test_state();
        state.phase = WizardPhase::Agents;
        state.mux_selected = Some(0);
        let backend = ratatui::backend::TestBackend::new(80, 40);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(frame, &state)).unwrap();
    }

    #[test]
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
        let mut state = WizardState::new(muxes, agents, vec![], None, &[], connection, modes);
        state.phase = WizardPhase::RunModes;
        state
    }

    #[test]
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
    fn test_onboard_step_count_adapts_to_skipped_steps() {
        // Already signed in, no modes on offer, no browser profiles: the two
        // required steps and nothing else.
        let state = {
            let (muxes, agents) = (sample_muxes(), sample_agents());
            WizardState::new(
                muxes,
                agents,
                vec![],
                None,
                &[],
                quiet_fleet().0,
                quiet_fleet().1,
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
                muxes,
                agents,
                sample_browser_profiles(),
                None,
                &[],
                connection,
                both_modes_on_offer(),
            )
        };
        assert_eq!(state.plan.len(), 4);
        assert_eq!(state.plan.number_of(WizardPhase::BrowserMigration), Some(3));
        assert_eq!(state.plan.number_of(WizardPhase::RunModes), Some(4));
    }

    #[test]
    fn the_title_reports_the_step_out_of_the_steps_that_run() {
        // Three plan shapes, because a title test that only ever sees one
        // total cannot tell a computed total from a hardcoded one — the first
        // version of this test passed with `let total = 3`.
        let two = {
            let (muxes, agents) = (sample_muxes(), sample_agents());
            WizardState::new(
                muxes,
                agents,
                vec![],
                None,
                &[],
                quiet_fleet().0,
                quiet_fleet().1,
            )
        };
        let three = modes_state(both_modes_on_offer());
        let four = {
            let (muxes, agents) = (sample_muxes(), sample_agents());
            let mut connection =
                PlatformConnectionStatus::signed_out("agent-harbor.com", "test-machine");
            connection.signed_in = true;
            WizardState::new(
                muxes,
                agents,
                sample_browser_profiles(),
                None,
                &[],
                connection,
                both_modes_on_offer(),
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
    fn test_onboard_reports_denied_enrollment_without_failing() {
        use ah_core::onboard::connection::EnrollmentSummary;

        let (muxes, agents) = (sample_muxes(), sample_agents());
        let mut connection =
            PlatformConnectionStatus::signed_out("agent-harbor.com", "test-machine");
        connection.signed_in = true;
        connection.enrollment = EnrollmentSummary::denied("executor.self_enroll withheld");

        let mut state = WizardState::new(
            muxes,
            agents,
            vec![],
            None,
            &[],
            connection,
            both_modes_on_offer(),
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
    fn a_machine_with_nothing_to_say_about_the_fleet_says_nothing() {
        // Signed out: no fleet line at all, rather than a reassuring guess.
        let state = {
            let (muxes, agents) = (sample_muxes(), sample_agents());
            let connection =
                PlatformConnectionStatus::signed_out("agent-harbor.com", "test-machine");
            WizardState::new(
                muxes,
                agents,
                vec![],
                None,
                &[],
                connection,
                no_modes_on_offer(),
            )
        };
        assert!(state.connection.fleet_summary().is_none());

        let backend = ratatui::backend::TestBackend::new(100, 40);
        let mut terminal = ratatui::Terminal::new(backend).unwrap();
        terminal.draw(|f| render_complete(f, f.area(), &state)).unwrap();
    }

    #[test]
    fn a_skipped_run_modes_step_reports_no_answer_rather_than_a_decline() {
        // "Not asked" and "asked and declined" must stay distinguishable:
        // applying a decline the user never made would switch off a mode they
        // were never shown.
        let mut skipped = {
            let (muxes, agents) = (sample_muxes(), sample_agents());
            WizardState::new(
                muxes,
                agents,
                vec![],
                None,
                &[],
                quiet_fleet().0,
                quiet_fleet().1,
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
}
