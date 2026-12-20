// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Analytics screen rendering (Session-Analytics **M5**).
//!
//! Draws the [`AnalyticsViewModel`]'s selected-tier [`ah_analytics::AnalyticsView`]:
//! a scope tab strip (session / project / global) followed by the metric
//! sections — prevented halts, agent wait time, CPU/IO ratio, models, tokens,
//! snapshots + disk footprint, session activity, and the context-size heatmap
//! bucketed by agent role. Per `specs/Session-Analytics.md`
//! §"Analytics Screen" and `specs/TUI-PRD.md` (dashboard header entry).

use ah_analytics::{AnalyticsView, HeatmapSection};
use ratatui::{prelude::*, widgets::*};

use crate::theme::Theme;
use crate::view_model::analytics_model::{AnalyticsViewModel, prevented_halt_rows};

/// The heatmap shading ramp (low → high occupancy).
const HEATMAP_RAMP: [char; 5] = [' ', '░', '▒', '▓', '█'];

/// The height, in rows, of the experimental plugin panel band on the Analytics
/// screen (X7c): one row for the container's tab strip plus content rows.
const PLUGIN_PANEL_HEIGHT: u16 = 7;

/// Split the screen's inner area (inside its border) into its rows: the scope
/// tabs, a spacer and the metric sections, and, behind `experimental.plugins`,
/// the plugin panel band and the host status bar below them.
fn screen_chunks(inner: Rect, has_plugins: bool) -> std::rc::Rc<[Rect]> {
    if has_plugins {
        // Behind `experimental.plugins`: reserve a bottom band for the plugin
        // panel container plus a one-row host-managed status bar for the slot.
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1),                   // scope tabs
                Constraint::Length(1),                   // spacer
                Constraint::Min(1),                      // metric sections
                Constraint::Length(PLUGIN_PANEL_HEIGHT), // plugin panel container
                Constraint::Length(1),                   // host status bar (slot)
            ])
            .split(inner)
    } else {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(1), // scope tabs
                Constraint::Length(1), // spacer
                Constraint::Min(1),    // metric sections
            ])
            .split(inner)
    }
}

/// Render the Analytics screen into `area`.
///
/// Takes `&mut` because, when `experimental.plugins` is on, the plugin panel
/// container is repositioned to its host-allocated `Rect` at render time (the
/// same mutable-render pattern the dashboard uses for its per-frame layout
/// state). With the flag off (`plugin_surface` is `None`) the layout and drawing
/// are identical to before.
pub fn render_analytics_screen(
    frame: &mut Frame<'_>,
    view_model: &mut AnalyticsViewModel,
    area: Rect,
    theme: &Theme,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border))
        .title(Span::styled(
            " Analytics ",
            Style::default().fg(theme.primary).bold(),
        ));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let has_plugins = view_model.plugin_surface().is_some();
    let chunks = screen_chunks(inner, has_plugins);

    render_scope_tabs(frame, view_model, chunks[0], theme);
    if let Some(notice) = view_model.notice() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                notice,
                Style::default().fg(theme.muted),
            )))
            .wrap(ratatui::widgets::Wrap { trim: true }),
            chunks[2],
        );
    } else {
        render_sections(
            frame,
            view_model.current_view(),
            view_model.reclaimable_known(),
            chunks[2],
            theme,
        );
    }

    // Experimental Plugin Framework (X7c): composite the plugin panel container
    // into its host-allocated `Rect` (VT-parsing the streamed ANSI frame into
    // cells, drawing the container-owned tab strip, routing focus) and render the
    // host-placed slot in the status-bar location. This whole block is gated on
    // the presence of the surface, which only exists when `experimental.plugins`
    // is on.
    if has_plugins {
        let plugin_area = chunks[3];
        let status_area = chunks[4];
        let bg = theme.bg;
        // Palette parity (specs/Design-System/UI-Kit.md § ah-tui-kit): the
        // frame's 16 ANSI colours are drawn in this theme's roles at its
        // rung, and the plugin is told the theme (`{ base, depth, glyphs }`).
        let plugin_theme = crate::view::plugin_panel::plugin_theme(theme);
        let palette = crate::view::plugin_panel::plugin_frame_palette(theme, plugin_theme.depth);
        let surface = view_model.plugin_surface_mut().expect("surface present when has_plugins");
        // Reposition the container to its host-allocated Rect so the composited
        // box always lands inside the reserved band.
        surface.panels.place(plugin_area);
        surface.panels.set_theme(plugin_theme);
        surface.panels.render(true, frame.buffer_mut(), bg, &palette);
        if let Some(slot) = surface.status_slot.as_ref() {
            crate::view::plugin_panel::render_slot_into(
                slot,
                true,
                status_area,
                frame.buffer_mut(),
                palette.background(bg),
            );
        }
    }
}

fn render_scope_tabs(
    frame: &mut Frame<'_>,
    view_model: &AnalyticsViewModel,
    area: Rect,
    theme: &Theme,
) {
    let mut spans: Vec<Span> = Vec::new();
    for (idx, tier) in view_model.tiers().into_iter().enumerate() {
        if idx > 0 {
            spans.push(Span::styled("  ", Style::default().fg(theme.muted)));
        }
        let selected = idx == view_model.selected_index();
        let style = if selected {
            Style::default().fg(theme.primary).bold().underlined()
        } else {
            Style::default().fg(theme.muted)
        };
        spans.push(Span::styled(tier.label(), style));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_sections(
    frame: &mut Frame<'_>,
    view: &AnalyticsView,
    reclaimable_known: bool,
    area: Rect,
    theme: &Theme,
) {
    let mut lines: Vec<Line> = Vec::new();

    // Prevented halts.
    section_header(&mut lines, "Halts prevented", theme);
    lines.push(metric_line(
        "total",
        &view.prevented_halts.total.to_string(),
        theme,
    ));
    for row in prevented_halt_rows(&view.prevented_halts) {
        lines.push(metric_line(
            &format!("  {}", row.label),
            &row.value.to_string(),
            theme,
        ));
    }

    // Agent wait time.
    section_header(&mut lines, "Agent wait time", theme);
    lines.push(metric_line(
        "total",
        &format!("{} ms", view.wait_time.total_ms),
        theme,
    ));
    for cat in &view.wait_time.by_category {
        lines.push(metric_line(
            &format!("  {}", cat.label),
            &format!("{} ms", cat.value),
            theme,
        ));
    }

    // CPU / IO ratio.
    section_header(&mut lines, "CPU / IO ratio", theme);
    let ratio = view
        .cpu_io
        .cpu_to_io_ratio
        .map(|r| format!("{r:.2}"))
        .unwrap_or_else(|| "—".to_string());
    lines.push(metric_line("cpu/io", &ratio, theme));
    for row in &view.cpu_io.by_command {
        lines.push(metric_line(
            &format!("  {}", row.command),
            &format!("{}µs · {}B", row.cpu_time_us, row.io_bytes),
            theme,
        ));
    }

    // Models used.
    section_header(&mut lines, "Models used", theme);
    if view.models.is_empty() {
        lines.push(metric_line("  (none)", "", theme));
    }
    for model in &view.models {
        lines.push(metric_line(
            &format!("  {}", model.label),
            &model.value.to_string(),
            theme,
        ));
    }

    // Tokens.
    section_header(&mut lines, "Tokens", theme);
    lines.push(metric_line("input", &view.tokens.input.to_string(), theme));
    lines.push(metric_line(
        "output",
        &view.tokens.output.to_string(),
        theme,
    ));
    lines.push(metric_line(
        "cached",
        &view.tokens.cached.to_string(),
        theme,
    ));
    lines.push(metric_line(
        "total",
        &view.tokens.total().to_string(),
        theme,
    ));

    // Snapshots + disk footprint.
    section_header(&mut lines, "Changes recorded", theme);
    lines.push(metric_line(
        "snapshots",
        &view.snapshots.snapshot_count.to_string(),
        theme,
    ));
    lines.push(metric_line(
        "disk",
        &if reclaimable_known {
            format!(
                "{} MB nominal · {} MB reclaimable",
                view.snapshots.total_nominal_bytes / (1024 * 1024),
                view.snapshots.total_reclaimable_bytes / (1024 * 1024)
            )
        } else {
            format!(
                "{} MB nominal · reclaimable unknown",
                view.snapshots.total_nominal_bytes / (1024 * 1024)
            )
        },
        theme,
    ));

    // Session activity + human response.
    section_header(&mut lines, "Session activity", theme);
    lines.push(metric_line(
        "non-idle",
        &format!("{} ms", view.activity.non_idle_ms),
        theme,
    ));
    lines.push(metric_line(
        "avg turn",
        &opt_ms(view.activity.avg_turn_ms),
        theme,
    ));
    lines.push(metric_line(
        "avg idle",
        &opt_ms(view.activity.avg_idle_ms),
        theme,
    ));
    lines.push(metric_line(
        "avg human response",
        &opt_ms(view.human_response.avg_response_ms),
        theme,
    ));

    // Context heatmap (role × time).
    section_header(&mut lines, "Context heatmap (role × time)", theme);
    render_heatmap_lines(&mut lines, &view.context_heatmap, theme);

    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    frame.render_widget(paragraph, area);
}

fn render_heatmap_lines(lines: &mut Vec<Line>, heatmap: &HeatmapSection, theme: &Theme) {
    if heatmap.roles.is_empty() {
        lines.push(Line::from(Span::styled(
            "  (no context-occupancy samples)",
            Style::default().fg(theme.muted),
        )));
        return;
    }
    for role in &heatmap.roles {
        let mut spans: Vec<Span> = vec![Span::styled(
            format!("  {role:<16}"),
            Style::default().fg(theme.text),
        )];
        for cell in heatmap.cells_for_role(role) {
            spans.push(Span::styled(
                heatmap_glyph(cell.occupancy).to_string(),
                Style::default().fg(theme.primary),
            ));
        }
        lines.push(Line::from(spans));
    }
}

/// Map an occupancy value to a shading glyph. Occupancy percent is a fraction in
/// `[0, 1]`; absolute-token values (window unknown) are softly capped.
fn heatmap_glyph(occupancy: f64) -> char {
    let intensity = if occupancy <= 1.0 {
        occupancy.max(0.0)
    } else {
        (occupancy / 200_000.0).min(1.0)
    };
    let idx = ((intensity * (HEATMAP_RAMP.len() as f64 - 1.0)).round() as usize)
        .min(HEATMAP_RAMP.len() - 1);
    HEATMAP_RAMP[idx]
}

fn opt_ms(value: Option<f64>) -> String {
    match value {
        Some(v) => format!("{} ms", v.round() as i64),
        None => "—".to_string(),
    }
}

fn section_header(lines: &mut Vec<Line>, title: &str, theme: &Theme) {
    if !lines.is_empty() {
        lines.push(Line::from(""));
    }
    lines.push(Line::from(Span::styled(
        title.to_string(),
        Style::default().fg(theme.accent).bold(),
    )));
}

fn metric_line<'a>(label: &str, value: &str, theme: &Theme) -> Line<'a> {
    // Labels share a 20-column field; a longer one (a prevented-halt leaf name
    // from `ah_analytics::prevented_halts::leaf`) keeps one space before its
    // value.
    let label = if label.chars().count() < 20 {
        format!("{label:<20}")
    } else {
        format!("{label} ")
    };
    Line::from(vec![
        Span::styled(label, Style::default().fg(theme.muted)),
        Span::styled(value.to_string(), Style::default().fg(theme.text)),
    ])
}
