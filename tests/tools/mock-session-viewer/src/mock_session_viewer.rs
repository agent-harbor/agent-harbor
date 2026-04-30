// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mock session viewer for testing snapshot indicator placement.
//!
//! Renders a simplified session viewer layout with:
//! - A 2-character gutter column on the left
//! - A main content area showing numbered lines
//! - A status bar at the bottom showing `Snapshots: N`
//!
//! Every `--snapshot-interval` milliseconds, the snapshot counter increments
//! and a `▶` indicator appears at a new gutter line (lines 5, 12, 19, ...).
//!
//! Supports `AH_TUI_MINIMAL_TERMINAL=1` to disable kitty keyboard protocol
//! for PTY-based integration testing.

use crossterm::{
    event::{self, Event, KeyCode, KeyModifiers},
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{
    Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Direction, Layout, Rect},
    style::{Color, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};
use std::io;
use std::time::Duration;

/// Lines at which snapshot indicators appear (0-based content lines).
/// Each new snapshot adds an indicator at the next position in this sequence.
const INDICATOR_LINES: [usize; 10] = [5, 12, 19, 26, 33, 40, 47, 54, 61, 68];

struct App {
    snapshot_count: usize,
    /// Which content lines have a `▶` indicator in the gutter.
    indicators: Vec<usize>,
}

impl App {
    fn new() -> Self {
        Self {
            snapshot_count: 0,
            indicators: Vec::new(),
        }
    }

    fn add_snapshot(&mut self) {
        if self.snapshot_count < INDICATOR_LINES.len() {
            self.indicators.push(INDICATOR_LINES[self.snapshot_count]);
        }
        self.snapshot_count += 1;
    }
}

fn ui(frame: &mut ratatui::Frame, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(1),    // main area
            Constraint::Length(1), // status bar
        ])
        .split(frame.area());

    render_main_area(frame, chunks[0], app);
    render_status_bar(frame, chunks[1], app);
}

fn render_main_area(frame: &mut ratatui::Frame, area: Rect, app: &App) {
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(2), // gutter
            Constraint::Min(1),    // content
        ])
        .split(area);

    // Render gutter
    let content_height = chunks[0].height as usize;
    let mut gutter_lines: Vec<Line> = Vec::with_capacity(content_height);
    for row in 0..content_height {
        if app.indicators.contains(&row) {
            gutter_lines.push(Line::from(Span::styled(
                "▶ ",
                Style::default().fg(Color::Yellow),
            )));
        } else {
            gutter_lines.push(Line::from("  "));
        }
    }
    let gutter = Paragraph::new(gutter_lines);
    frame.render_widget(gutter, chunks[0]);

    // Render content lines
    let mut content_lines: Vec<Line> = Vec::with_capacity(content_height);
    for row in 0..content_height {
        content_lines.push(Line::from(format!(
            "Line {:>3}: sample content here",
            row + 1
        )));
    }
    let content = Paragraph::new(content_lines).block(Block::default().borders(Borders::LEFT));
    frame.render_widget(content, chunks[1]);
}

fn render_status_bar(frame: &mut ratatui::Frame, area: Rect, app: &App) {
    let status = Paragraph::new(Line::from(vec![
        Span::styled(
            format!(" Snapshots: {} ", app.snapshot_count),
            Style::default().fg(Color::White).bg(Color::DarkGray),
        ),
        Span::styled(
            "  ESC/Ctrl+C to exit",
            Style::default().fg(Color::Gray).bg(Color::DarkGray),
        ),
    ]))
    .style(Style::default().bg(Color::DarkGray));
    frame.render_widget(status, area);
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Parse arguments
    let args: Vec<String> = std::env::args().collect();
    let mut snapshot_interval_ms: u64 = 2000;
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--snapshot-interval" {
            i += 1;
            if i < args.len() {
                snapshot_interval_ms = args[i].parse().unwrap_or(2000);
            }
        }
        i += 1;
    }

    let minimal_terminal = std::env::var("AH_TUI_MINIMAL_TERMINAL").is_ok();

    // Setup terminal
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen)?;

    // Only enable mouse capture and kitty protocol when not in minimal mode
    if !minimal_terminal {
        execute!(
            stdout,
            crossterm::event::EnableMouseCapture,
            crossterm::event::PushKeyboardEnhancementFlags(
                crossterm::event::KeyboardEnhancementFlags::REPORT_EVENT_TYPES
            )
        )?;
    }

    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let mut app = App::new();
    let snapshot_interval = Duration::from_millis(snapshot_interval_ms);
    let mut last_snapshot = tokio::time::Instant::now();

    // Initial render
    terminal.draw(|f| ui(f, &app))?;

    loop {
        // Check for snapshot interval
        if last_snapshot.elapsed() >= snapshot_interval {
            app.add_snapshot();
            last_snapshot = tokio::time::Instant::now();
            terminal.draw(|f| ui(f, &app))?;
        }

        // Poll for events with a short timeout
        if event::poll(Duration::from_millis(50))? {
            if let Event::Key(key) = event::read()? {
                match key.code {
                    KeyCode::Esc => break,
                    KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => break,
                    _ => {}
                }
            }
        }

        // Redraw periodically
        terminal.draw(|f| ui(f, &app))?;
    }

    // Restore terminal
    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen)?;

    if !minimal_terminal {
        execute!(
            terminal.backend_mut(),
            crossterm::event::DisableMouseCapture
        )?;
    }

    Ok(())
}
