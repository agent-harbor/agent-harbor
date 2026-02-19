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
use super::detection::{DetectedAgent, DetectedMultiplexer};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyModifiers};
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use ratatui::prelude::*;
use ratatui::widgets::*;
use std::io;
use tracing::{debug, info};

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
    /// All steps complete — show success message.
    Complete,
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

    // Error message to show (e.g. "select at least one agent").
    error_message: Option<String>,

    // Whether the user cancelled (Esc/q from step 1).
    cancelled: bool,
}

impl WizardState {
    /// Create a new wizard state from detection results and optional defaults.
    ///
    /// `default_mux` and `default_agents` come from a previous `ah onboard` run
    /// and are used to pre-select values when re-running.
    pub fn new(
        multiplexers: Vec<DetectedMultiplexer>,
        agents: Vec<DetectedAgent>,
        default_mux: Option<&str>,
        default_agents: &[String],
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

        Self {
            phase: WizardPhase::Multiplexer,
            multiplexers,
            mux_cursor,
            mux_selected,
            agents,
            agent_cursor,
            agent_selected,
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
) -> io::Result<Option<OnboardSelections>> {
    info!("Starting onboarding wizard");

    let mut state = WizardState::new(multiplexers, agents, default_mux, default_agents);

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
) -> io::Result<Option<OnboardSelections>> {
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
                return Ok(Some(OnboardSelections {
                    multiplexer: mux_id,
                    agents: agent_ids,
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
                // Advance to agent step.
                state.phase = WizardPhase::Agents;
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
                state.phase = WizardPhase::Complete;
            }
        }
        KeyCode::Backspace => {
            // Allow going back to multiplexer step.
            state.phase = WizardPhase::Multiplexer;
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

/// Root render function that draws the outer modal border and delegates to
/// the current phase renderer.
fn render(frame: &mut Frame<'_>, state: &WizardState) {
    let area = frame.area();

    // Centre a modal of reasonable size.
    let modal_area = centered_rect(70, 80, area);

    // Clear the background.
    frame.render_widget(Clear, modal_area);

    // Outer block with rounded corners (charm-style).
    let title = match state.phase {
        WizardPhase::Multiplexer => " Onboarding — Step 1/2 (required) ",
        WizardPhase::Agents => " Onboarding — Step 2/2 (required) ",
        WizardPhase::Complete => " Onboarding — Complete ",
    };
    let outer_block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .title(title)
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

// ---- Completion screen ----------------------------------------------------

fn render_complete(frame: &mut Frame<'_>, area: Rect, state: &WizardState) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .margin(1)
        .constraints([
            Constraint::Length(3), // Success message
            Constraint::Length(1), // Blank
            Constraint::Length(3), // Summary: multiplexer
            Constraint::Length(1), // Blank
            Constraint::Min(3),    // Summary: agents
            Constraint::Length(1), // Blank
            Constraint::Length(3), // Next steps
            Constraint::Length(1), // Blank
            Constraint::Length(1), // Press any key
        ])
        .split(area);

    // Success message
    let success = Paragraph::new(vec![
        Line::from(""),
        Line::from(Span::styled(
            "You are all set! ✅",
            Style::default().fg(Color::Green).bold(),
        )),
    ]);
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
    frame.render_widget(next_steps, chunks[6]);

    // Press any key
    let press_key = Paragraph::new(Line::from(Span::styled(
        "Press any key to exit...",
        Style::default().fg(Color::DarkGray),
    )));
    frame.render_widget(press_key, chunks[8]);
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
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
        WizardState::new(muxes, agents, None, &[])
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

        let state = WizardState::new(muxes, agents, Some("zellij"), &["codex".to_string()]);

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

        let state = WizardState::new(muxes, agents, None, &["codex".to_string()]);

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

        let mut state = WizardState::new(muxes, agents, None, &[]);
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

        let mut state = WizardState::new(muxes, agents, None, &[]);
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
}
