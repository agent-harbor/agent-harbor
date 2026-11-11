// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet Status View - Rendering components for fence and host summary display.
//!
//! This module provides the rendering functions for displaying fleet execution status
//! in the TUI, including:
//! - Fence synchronization status indicators
//! - Per-host execution summary table
//! - Session status and metadata
//!
//! The view is read-only and purely observational, following the M9 Observability
//! milestone requirements.
//!
//! # Architecture
//!
//! This view follows the TUI's MVVM pattern:
//! - **ViewModel**: `FleetStatusViewModel` from `view_model::fleet_status`
//! - **View**: This module - pure rendering functions
//!
//! # Usage
//!
//! ```ignore
//! use ah_tui::view::fleet_status_view::render_fleet_status;
//! use ah_tui::view_model::FleetStatusViewModel;
//!
//! let vm = FleetStatusViewModel::new("session-123");
//! render_fleet_status(frame, area, &vm, &theme);
//! ```

use crate::view::Theme;
#[cfg(test)]
use crate::view_model::fleet_status::OperatingSystemVM;
use crate::view_model::fleet_status::{
    FenceStateVM, FenceStatusVM, FleetStatusViewModel, HostStatusVM, HostSummaryVM, SessionStatusVM,
};
use ratatui::prelude::*;
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table, Wrap};

/// Minimum width required for the fleet status widget to render properly.
const MIN_WIDTH: u16 = 40;

/// Minimum height required for the fleet status widget to render properly.
const MIN_HEIGHT: u16 = 8;

/// Render the complete fleet status widget.
///
/// This is the main entry point for rendering fleet status in the TUI.
/// It displays fence status, session info, and a per-host summary table.
///
/// # Arguments
///
/// * `frame` - The Ratatui frame to render into
/// * `area` - The rectangular area to render within
/// * `vm` - The fleet status view model containing display data
/// * `theme` - The TUI theme for styling
pub fn render_fleet_status(
    frame: &mut Frame<'_>,
    area: Rect,
    vm: &FleetStatusViewModel,
    theme: &Theme,
) {
    // Check if we have enough space
    if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
        render_too_small_message(frame, area, theme);
        return;
    }

    // Create the outer block with title
    let title = format!(" Fleet Status: {} ", vm.session_id);
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    // Split the inner area vertically
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3), // Session status and fence
            Constraint::Length(1), // Separator
            Constraint::Min(4),    // Host summary table
        ])
        .split(inner);

    // Render each section
    render_status_header(frame, chunks[0], vm, theme);
    render_separator(frame, chunks[1], theme);
    render_host_table(frame, chunks[2], vm, theme);
}

/// Render a message when the area is too small.
fn render_too_small_message(frame: &mut Frame<'_>, area: Rect, theme: &Theme) {
    let message = Paragraph::new("Fleet status: area too small")
        .style(Style::default().fg(theme.muted))
        .alignment(Alignment::Center);
    frame.render_widget(message, area);
}

/// Render the status header with session status and fence indicator.
fn render_status_header(
    frame: &mut Frame<'_>,
    area: Rect,
    vm: &FleetStatusViewModel,
    theme: &Theme,
) {
    let chunks = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(area);

    // Left side: Session status
    render_session_status(frame, chunks[0], vm, theme);

    // Right side: Fence status
    render_fence_status(frame, chunks[1], &vm.fence_status, theme);
}

/// Render the session status section.
fn render_session_status(
    frame: &mut Frame<'_>,
    area: Rect,
    vm: &FleetStatusViewModel,
    theme: &Theme,
) {
    let status_color = session_status_color(&vm.session_status, theme);
    let indicator = vm.session_status.indicator();
    let label = vm.session_status.label();

    let lines = vec![
        Line::from(vec![
            Span::styled("Session: ", Style::default().fg(theme.muted)),
            Span::styled(indicator, Style::default().fg(status_color)),
            Span::raw(" "),
            Span::styled(label, Style::default().fg(status_color).bold()),
        ]),
        Line::from(vec![
            Span::styled("Leader: ", Style::default().fg(theme.muted)),
            Span::styled(&vm.fleet_info.leader, Style::default().fg(theme.text)),
        ]),
        Line::from(vec![
            Span::styled("Hosts: ", Style::default().fg(theme.muted)),
            Span::styled(
                format!(
                    "{} total, {} OK, {} failed",
                    vm.total_hosts(),
                    vm.success_count(),
                    vm.failure_count()
                ),
                Style::default().fg(theme.text),
            ),
        ]),
    ];

    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: true });
    frame.render_widget(paragraph, area);
}

/// Render the fence status section.
fn render_fence_status(frame: &mut Frame<'_>, area: Rect, fence: &FenceStatusVM, theme: &Theme) {
    let status_color = fence_state_color(&fence.state, theme);
    let indicator = fence.indicator();
    let label = fence.label();
    let duration = fence.format_duration();

    let mut lines = vec![
        Line::from(vec![
            Span::styled("Fence: ", Style::default().fg(theme.muted)),
            Span::styled(indicator, Style::default().fg(status_color)),
            Span::raw(" "),
            Span::styled(label, Style::default().fg(status_color).bold()),
        ]),
        Line::from(vec![
            Span::styled("Duration: ", Style::default().fg(theme.muted)),
            Span::styled(duration, Style::default().fg(theme.text)),
        ]),
    ];

    // Add lagging hosts info if any
    if fence.lagging_count > 0 {
        lines.push(Line::from(vec![
            Span::styled("Lagging: ", Style::default().fg(theme.muted)),
            Span::styled(
                format!("{} hosts", fence.lagging_count),
                Style::default().fg(theme.warning),
            ),
        ]));
    }

    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: true });
    frame.render_widget(paragraph, area);
}

/// Render a horizontal separator line.
fn render_separator(frame: &mut Frame<'_>, area: Rect, theme: &Theme) {
    let separator = "─".repeat(area.width as usize);
    let paragraph = Paragraph::new(separator).style(Style::default().fg(theme.dim_border));
    frame.render_widget(paragraph, area);
}

/// Render the per-host summary table.
fn render_host_table(frame: &mut Frame<'_>, area: Rect, vm: &FleetStatusViewModel, theme: &Theme) {
    if vm.host_summaries.is_empty() {
        let message = Paragraph::new("No hosts to display")
            .style(Style::default().fg(theme.muted))
            .alignment(Alignment::Center);
        frame.render_widget(message, area);
        return;
    }

    // Define column widths
    let widths = [
        Constraint::Length(3),  // Status indicator
        Constraint::Min(15),    // Host name
        Constraint::Length(7),  // OS
        Constraint::Length(10), // Status
        Constraint::Length(6),  // Exit code
        Constraint::Length(10), // Duration
    ];

    // Create header row
    let header = Row::new(vec![
        Cell::from(""),
        Cell::from("HOST").style(Style::default().fg(theme.muted).bold()),
        Cell::from("OS").style(Style::default().fg(theme.muted).bold()),
        Cell::from("STATUS").style(Style::default().fg(theme.muted).bold()),
        Cell::from("EXIT").style(Style::default().fg(theme.muted).bold()),
        Cell::from("DURATION").style(Style::default().fg(theme.muted).bold()),
    ])
    .height(1);

    // Create data rows
    let rows: Vec<Row> =
        vm.host_summaries.iter().map(|host| create_host_row(host, theme)).collect();

    let table = Table::new(rows, widths)
        .header(header)
        .row_highlight_style(Style::default().bg(theme.surface));

    frame.render_widget(table, area);
}

/// Create a table row for a single host summary.
fn create_host_row<'a>(host: &'a HostSummaryVM, theme: &Theme) -> Row<'a> {
    let status_color = host_status_color(&host.status, host.exit_code, theme);

    Row::new(vec![
        Cell::from(host.status_indicator()).style(Style::default().fg(status_color)),
        Cell::from(host.name.as_str()).style(Style::default().fg(theme.text)),
        Cell::from(host.os.abbrev()).style(Style::default().fg(theme.muted)),
        Cell::from(host.status.label()).style(Style::default().fg(status_color)),
        Cell::from(format!("{}", host.exit_code)).style(Style::default().fg(
            if host.exit_code == 0 {
                theme.success
            } else {
                theme.error
            },
        )),
        Cell::from(host.duration.as_str()).style(Style::default().fg(theme.muted)),
    ])
    .height(1)
}

/// Get the color for a session status.
fn session_status_color(status: &SessionStatusVM, theme: &Theme) -> Color {
    match status {
        SessionStatusVM::Completed => theme.success,
        SessionStatusVM::Failed | SessionStatusVM::Cancelled => theme.error,
        SessionStatusVM::Running
        | SessionStatusVM::Provisioning
        | SessionStatusVM::Pausing
        | SessionStatusVM::Resuming
        | SessionStatusVM::Stopping => theme.warning,
        // `Finished` is a successful-looking end on the display: the work
        // stopped and nothing is claimed to have gone wrong.
        SessionStatusVM::Finished => theme.success,
        SessionStatusVM::Paused
        | SessionStatusVM::Stopped
        | SessionStatusVM::Interrupted
        | SessionStatusVM::Reclaimed => theme.muted,
        SessionStatusVM::Queued | SessionStatusVM::Unknown => theme.text,
    }
}

/// Get the color for a fence state.
fn fence_state_color(state: &FenceStateVM, theme: &Theme) -> Color {
    match state {
        FenceStateVM::Completed => theme.success,
        FenceStateVM::Failed | FenceStateVM::Timeout => theme.error,
        FenceStateVM::InProgress => theme.warning,
        FenceStateVM::Pending => theme.muted,
    }
}

/// Get the color for a host status.
fn host_status_color(status: &HostStatusVM, exit_code: i32, theme: &Theme) -> Color {
    match status {
        HostStatusVM::Completed if exit_code == 0 => theme.success,
        HostStatusVM::Completed => theme.error,
        HostStatusVM::Failed => theme.error,
        HostStatusVM::Running => theme.warning,
        HostStatusVM::Pending | HostStatusVM::Unknown => theme.muted,
    }
}

/// Render a compact fence status indicator (for embedding in other views).
///
/// This renders just the fence indicator with state label, suitable for
/// embedding in headers or status bars.
///
/// # Arguments
///
/// * `frame` - The Ratatui frame to render into
/// * `area` - The rectangular area to render within (should be 1 line tall)
/// * `fence` - The fence status to render
/// * `theme` - The TUI theme for styling
pub fn render_fence_indicator(
    frame: &mut Frame<'_>,
    area: Rect,
    fence: &FenceStatusVM,
    theme: &Theme,
) {
    let status_color = fence_state_color(&fence.state, theme);
    let indicator = fence.indicator();
    let label = fence.label();

    let line = Line::from(vec![
        Span::styled("Fence: ", Style::default().fg(theme.muted)),
        Span::styled(indicator, Style::default().fg(status_color)),
        Span::raw(" "),
        Span::styled(label, Style::default().fg(status_color)),
    ]);

    let paragraph = Paragraph::new(line);
    frame.render_widget(paragraph, area);
}

/// Render a compact host summary count (for embedding in other views).
///
/// This renders a one-line summary like "3/4 hosts OK" suitable for
/// embedding in headers or status bars.
///
/// # Arguments
///
/// * `frame` - The Ratatui frame to render into
/// * `area` - The rectangular area to render within (should be 1 line tall)
/// * `vm` - The fleet status view model
/// * `theme` - The TUI theme for styling
pub fn render_host_summary_compact(
    frame: &mut Frame<'_>,
    area: Rect,
    vm: &FleetStatusViewModel,
    theme: &Theme,
) {
    let total = vm.total_hosts();
    let success = vm.success_count();
    let has_failures = vm.has_failures();

    let summary_color = if has_failures {
        theme.warning
    } else if total > 0 && success == total {
        theme.success
    } else {
        theme.muted
    };

    let line = Line::from(vec![
        Span::styled("Hosts: ", Style::default().fg(theme.muted)),
        Span::styled(
            format!("{}/{} OK", success, total),
            Style::default().fg(summary_color),
        ),
    ]);

    let paragraph = Paragraph::new(line);
    frame.render_widget(paragraph, area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    /// Create a test theme for unit tests.
    fn test_theme() -> Theme {
        Theme::default()
    }

    /// Create a test view model with sample data.
    fn test_view_model() -> FleetStatusViewModel {
        let mut vm = FleetStatusViewModel::new("test-session-123");
        vm.session_status = SessionStatusVM::Running;
        vm.fleet_info.leader = "leader-host".to_string();
        vm.fleet_info.follower_count = 2;
        vm.host_summaries = vec![
            HostSummaryVM {
                name: "linux-vm".to_string(),
                os: OperatingSystemVM::Linux,
                status: HostStatusVM::Completed,
                exit_code: 0,
                duration: "10s".to_string(),
                duration_secs: Some(10),
                health: "healthy".to_string(),
            },
            HostSummaryVM {
                name: "mac-vm".to_string(),
                os: OperatingSystemVM::Macos,
                status: HostStatusVM::Running,
                exit_code: 0,
                duration: "-".to_string(),
                duration_secs: None,
                health: "healthy".to_string(),
            },
        ];
        vm.fence_status = FenceStatusVM {
            state: FenceStateVM::InProgress,
            fence_id: Some("fence-1".to_string()),
            lagging_count: 0,
            lagging_hosts: vec![],
            started_at: None,
            completed_at: None,
        };
        vm
    }

    /// Tests that render_fleet_status doesn't panic with valid input.
    #[test]
    fn test_render_fleet_status_no_panic() {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let theme = test_theme();
        let vm = test_view_model();

        terminal
            .draw(|frame| {
                render_fleet_status(frame, frame.area(), &vm, &theme);
            })
            .unwrap();
    }

    /// Tests that render_fleet_status handles small areas gracefully.
    #[test]
    fn test_render_fleet_status_small_area() {
        let backend = TestBackend::new(20, 5);
        let mut terminal = Terminal::new(backend).unwrap();
        let theme = test_theme();
        let vm = test_view_model();

        terminal
            .draw(|frame| {
                render_fleet_status(frame, frame.area(), &vm, &theme);
            })
            .unwrap();
    }

    /// Tests that render_fleet_status handles empty host summaries.
    #[test]
    fn test_render_fleet_status_empty_hosts() {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let theme = test_theme();
        let mut vm = FleetStatusViewModel::new("empty-session");
        vm.host_summaries = vec![];

        terminal
            .draw(|frame| {
                render_fleet_status(frame, frame.area(), &vm, &theme);
            })
            .unwrap();
    }

    /// Tests that fence indicator renders correctly.
    #[test]
    fn test_render_fence_indicator() {
        let backend = TestBackend::new(40, 1);
        let mut terminal = Terminal::new(backend).unwrap();
        let theme = test_theme();
        let fence = FenceStatusVM {
            state: FenceStateVM::Completed,
            fence_id: Some("fence-1".to_string()),
            lagging_count: 0,
            lagging_hosts: vec![],
            started_at: None,
            completed_at: None,
        };

        terminal
            .draw(|frame| {
                render_fence_indicator(frame, frame.area(), &fence, &theme);
            })
            .unwrap();
    }

    /// Tests that compact host summary renders correctly.
    #[test]
    fn test_render_host_summary_compact() {
        let backend = TestBackend::new(40, 1);
        let mut terminal = Terminal::new(backend).unwrap();
        let theme = test_theme();
        let vm = test_view_model();

        terminal
            .draw(|frame| {
                render_host_summary_compact(frame, frame.area(), &vm, &theme);
            })
            .unwrap();
    }

    /// Tests session status color mapping.
    #[test]
    fn test_session_status_colors() {
        let theme = test_theme();

        // Running states should be warning color
        assert_eq!(
            session_status_color(&SessionStatusVM::Running, &theme),
            theme.warning
        );

        // Completed should be success color
        assert_eq!(
            session_status_color(&SessionStatusVM::Completed, &theme),
            theme.success
        );

        // Failed should be error color
        assert_eq!(
            session_status_color(&SessionStatusVM::Failed, &theme),
            theme.error
        );
    }

    /// Tests fence state color mapping.
    #[test]
    fn test_fence_state_colors() {
        let theme = test_theme();

        assert_eq!(
            fence_state_color(&FenceStateVM::Completed, &theme),
            theme.success
        );
        assert_eq!(
            fence_state_color(&FenceStateVM::Failed, &theme),
            theme.error
        );
        assert_eq!(
            fence_state_color(&FenceStateVM::InProgress, &theme),
            theme.warning
        );
        assert_eq!(
            fence_state_color(&FenceStateVM::Pending, &theme),
            theme.muted
        );
    }

    /// Tests host status color mapping with exit codes.
    #[test]
    fn test_host_status_colors() {
        let theme = test_theme();

        // Completed with exit 0 should be success
        assert_eq!(
            host_status_color(&HostStatusVM::Completed, 0, &theme),
            theme.success
        );

        // Completed with non-zero exit should be error
        assert_eq!(
            host_status_color(&HostStatusVM::Completed, 1, &theme),
            theme.error
        );

        // Failed should always be error
        assert_eq!(
            host_status_color(&HostStatusVM::Failed, 0, &theme),
            theme.error
        );

        // Running should be warning
        assert_eq!(
            host_status_color(&HostStatusVM::Running, 0, &theme),
            theme.warning
        );
    }
}
