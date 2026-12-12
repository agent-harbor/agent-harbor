// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Drawing the terminal LLM traffic view: the exchange list with its lane
//! column, the detail pane and its tabs, the header and the status line
//! (`specs/LLM-Traffic-Visualizer.md` § "Terminal UI and command").

use std::collections::HashMap;

use ah_l10n::{t, tn};
use ah_llm_traffic::{ExchangeSummary, ThreadKind};
use chrono::TimeZone as _;
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Tabs};
use unicode_width::UnicodeWidthChar;

use super::app::{Focus, Tab, TrafficApp, part_lines};
use crate::l10n::tr;

/// Lane colours, cycled.
const LANE_COLORS: [Color; 6] = [
    Color::Cyan,
    Color::Magenta,
    Color::Yellow,
    Color::Green,
    Color::Blue,
    Color::LightRed,
];

fn lane_color(lane: u32) -> Color {
    LANE_COLORS[lane as usize % LANE_COLORS.len()]
}

/// One visible thread's lane and the rows it is active over.
struct LaneSpan<'a> {
    lane: u32,
    start: usize,
    end: usize,
    fork: Option<usize>,
    join: Option<usize>,
    thread_id: &'a str,
}

/// The lane column of each visible row: one `(glyph, lane)` per lane column.
///
/// `●` is an exchange on its thread's lane, `│` a thread that is active over
/// the row (between its fork and its join), `╮` where a thread forks off and
/// `╯` where it rejoins. Lanes are compacted to the ones the visible rows
/// use, in lane order.
pub fn lane_cells(app: &TrafficApp, visible: &[&ExchangeSummary]) -> Vec<Vec<(char, u32)>> {
    let row_of: HashMap<&str, usize> = visible
        .iter()
        .enumerate()
        .map(|(row, summary)| (summary.id.as_str(), row))
        .collect();
    // Each visible thread's lane and active row range.
    let mut spans: Vec<LaneSpan<'_>> = Vec::new();
    for thread in &app.threads {
        let rows: Vec<usize> = visible
            .iter()
            .enumerate()
            .filter(|(_, summary)| summary.thread_id == thread.id)
            .map(|(row, _)| row)
            .collect();
        let (Some(first), Some(last)) = (rows.first().copied(), rows.last().copied()) else {
            continue;
        };
        let fork = thread
            .fork_from
            .as_deref()
            .and_then(|id| row_of.get(id))
            .copied()
            .filter(|row| *row <= first);
        let join = thread
            .join_at
            .as_deref()
            .and_then(|id| row_of.get(id))
            .copied()
            .filter(|row| *row >= last);
        let start = if thread.kind == ThreadKind::Main {
            0
        } else {
            fork.unwrap_or(first)
        };
        let end = if thread.kind == ThreadKind::Main {
            visible.len().saturating_sub(1)
        } else {
            join.unwrap_or(last)
        };
        spans.push(LaneSpan {
            lane: thread.lane,
            start,
            end,
            fork,
            join,
            thread_id: thread.id.as_str(),
        });
    }
    let mut lanes: Vec<u32> = spans.iter().map(|span| span.lane).collect();
    lanes.sort_unstable();
    lanes.dedup();
    visible
        .iter()
        .enumerate()
        .map(|(row, summary)| {
            lanes
                .iter()
                .map(|lane| {
                    let mut glyph = ' ';
                    for span in &spans {
                        if span.lane != *lane || row < span.start || row > span.end {
                            continue;
                        }
                        let candidate = if summary.thread_id == span.thread_id {
                            '●'
                        } else if Some(row) == span.fork {
                            '╮'
                        } else if Some(row) == span.join {
                            '╯'
                        } else {
                            '│'
                        };
                        // An exchange dot wins over a rail sharing the lane.
                        if glyph == ' ' || candidate == '●' {
                            glyph = candidate;
                        }
                    }
                    (glyph, *lane)
                })
                .collect()
        })
        .collect()
}

/// `HH:MM:SS.mmm` at the app's offset.
pub fn clock(app: &TrafficApp, ms: Option<u64>) -> String {
    let Some(ms) = ms else {
        return "--:--:--.---".to_string();
    };
    app.utc_offset
        .timestamp_millis_opt(ms as i64)
        .single()
        .map(|time| time.format("%H:%M:%S%.3f").to_string())
        .unwrap_or_else(|| "--:--:--.---".to_string())
}

fn duration(ms: Option<u64>) -> String {
    match ms {
        None => "    -".to_string(),
        Some(ms) if ms < 10_000 => format!("{ms:>4}ms"),
        Some(ms) => format!("{:>5.1}s", ms as f64 / 1000.0),
    }
}

fn tokens(value: Option<u64>) -> String {
    match value {
        None => "-".to_string(),
        Some(value) if value >= 10_000 => format!("{}k", value / 1000),
        Some(value) => value.to_string(),
    }
}

/// Break `text` into lines of at most `width` columns.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(8);
    let mut out = Vec::new();
    let mut line = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let ch = if ch == '\t' { ' ' } else { ch };
        let w = ch.width().unwrap_or(0);
        if used + w > width {
            out.push(std::mem::take(&mut line));
            used = 0;
        }
        line.push(ch);
        used += w;
    }
    out.push(line);
    out
}

fn list_lines(app: &TrafficApp, height: usize) -> (Vec<Line<'static>>, usize) {
    let visible = app.visible();
    let cells = lane_cells(app, &visible);
    let selected = app.selected_index();
    // Keep the selection in view.
    let first = match selected {
        Some(row) if row >= height => row + 1 - height,
        _ => 0,
    };
    let lines = visible
        .iter()
        .enumerate()
        .skip(first)
        .take(height)
        .map(|(row, summary)| {
            let mut spans: Vec<Span<'static>> = cells[row]
                .iter()
                .map(|(glyph, lane)| {
                    Span::styled(glyph.to_string(), Style::default().fg(lane_color(*lane)))
                })
                .collect();
            let label = app.thread_of(summary).map_or("?", |thread| thread.label.as_str());
            let state_style = match summary.state {
                ah_llm_traffic::ExchangeState::Complete => Style::default().fg(Color::Green),
                ah_llm_traffic::ExchangeState::Partial => Style::default().fg(Color::Yellow),
                _ => Style::default().fg(Color::Red),
            };
            let tools = summary
                .tool_calls
                .iter()
                .map(|call| call.name.as_str())
                .collect::<Vec<_>>()
                .join(",");
            spans.push(Span::raw(format!(
                " {} ",
                clock(app, summary.started_at_ms)
            )));
            spans.push(Span::styled(
                format!("{label:<11.11} "),
                Style::default().add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::raw(format!(
                "{:<18.18} ",
                summary.model.as_deref().unwrap_or("-")
            )));
            spans.push(Span::styled(
                format!("{:<5.14} ", TrafficApp::state_label(summary)),
                state_style,
            ));
            spans.push(Span::raw(format!("{} ", duration(summary.duration_ms))));
            spans.push(Span::raw(format!(
                "{:>5}/{:<5} ",
                tokens(summary.usage.input_tokens),
                tokens(summary.usage.output_tokens)
            )));
            if !tools.is_empty() {
                spans.push(Span::styled(
                    format!("[{tools}] "),
                    Style::default().fg(Color::Cyan),
                ));
            }
            spans.push(Span::styled(
                summary.preview.clone(),
                Style::default().fg(Color::Gray),
            ));
            let mut line = Line::from(spans);
            if Some(row) == selected {
                line = line.style(Style::default().add_modifier(Modifier::REVERSED));
            }
            line
        })
        .collect();
    (lines, visible.len())
}

fn detail_lines(app: &TrafficApp, width: usize, height: usize) -> Vec<Line<'static>> {
    let Some(summary) = app.selected_summary() else {
        return vec![Line::raw(tr(&t!("No exchange selected.")))];
    };
    let Some(detail) = app.details.get(&summary.id) else {
        return vec![Line::raw(tr(&t!("Loading…")))];
    };
    let mut lines: Vec<Line<'static>> = Vec::new();
    match app.tab {
        Tab::Conversation => {
            let mut cursor_line = 0;
            for (index, section) in app.sections().iter().enumerate() {
                let collapsed = app.is_collapsed(section);
                let marker = if section.lines.is_empty() {
                    "·"
                } else if collapsed {
                    "▸"
                } else {
                    "▾"
                };
                let mut style = Style::default().add_modifier(Modifier::BOLD);
                if index == app.section_cursor && app.focus == Focus::Detail {
                    style = style.add_modifier(Modifier::REVERSED);
                    cursor_line = lines.len();
                }
                lines.push(Line::styled(format!("{marker} {}", section.title), style));
                if !collapsed {
                    for line in &section.lines {
                        for wrapped in wrap(line, width.saturating_sub(2)) {
                            lines.push(Line::raw(format!("  {wrapped}")));
                        }
                    }
                }
            }
            // Scroll so the cursor's section header is in view.
            let skip = cursor_line.saturating_sub(height.saturating_sub(1) / 2);
            return lines.into_iter().skip(skip).collect();
        }
        Tab::Request | Tab::Response => {
            let raw = if app.tab == Tab::Request {
                part_lines(detail.request.as_ref(), t!("No request was captured."))
            } else {
                part_lines(detail.response.as_ref(), t!("No response was captured."))
            };
            for line in raw {
                for wrapped in wrap(&line, width) {
                    lines.push(Line::raw(wrapped));
                }
            }
        }
        Tab::Terminal => {
            lines.push(Line::styled(
                tr(&t!(
                    "terminal at {$time}",
                    time = clock(app, summary.started_at_ms),
                    comment = "time is a clock time (12:03:04.567)."
                )),
                Style::default().add_modifier(Modifier::BOLD),
            ));
            match app.terminals.get(&summary.id) {
                None => lines.push(Line::raw(tr(&t!("Loading the terminal…")))),
                Some(Err(error)) => {
                    lines.push(Line::styled(error.clone(), Style::default().fg(Color::Red)))
                }
                Some(Ok(grid)) => {
                    let mut wrapped: Vec<String> =
                        grid.iter().flat_map(|line| wrap(line, width)).collect();
                    // The screen is at the bottom: show the last lines that fit,
                    // and scroll up from there.
                    let fit = height.saturating_sub(1);
                    // Never scroll past the oldest line.
                    let scroll = app.scroll.min(wrapped.len().saturating_sub(fit));
                    let end = wrapped.len() - scroll;
                    let start = end.saturating_sub(fit);
                    wrapped = wrapped[start..end].to_vec();
                    lines.extend(wrapped.into_iter().map(Line::raw));
                }
            }
            return lines;
        }
        Tab::Timing => {
            // The field names are labels; each value is data.
            let rows = [
                (t!("exchange"), summary.id.clone()),
                (
                    t!("thread"),
                    app.thread_of(summary).map_or("?".to_string(), |t| t.label.clone()),
                ),
                (t!("started"), clock(app, summary.started_at_ms)),
                (t!("responded"), clock(app, summary.responded_at_ms)),
                (t!("ended"), clock(app, summary.ended_at_ms)),
                (
                    t!("duration"),
                    duration(summary.duration_ms).trim().to_string(),
                ),
                (
                    t!("precision"),
                    format!("{:?}", summary.timing_precision).to_lowercase(),
                ),
                (
                    t!("account"),
                    summary.account.clone().unwrap_or_else(|| "-".to_string()),
                ),
                (
                    t!("route"),
                    format!(
                        "{} {} ({})",
                        summary.method, summary.route, summary.transport
                    ),
                ),
                (t!("api"), summary.api.as_str().to_string()),
                (
                    t!("tokens"),
                    tr(&t!(
                        "in {$input} · out {$output} · cache read {$cache_read} · cache write {$cache_write} · reasoning {$reasoning}",
                        input = tokens(summary.usage.input_tokens),
                        output = tokens(summary.usage.output_tokens),
                        cache_read = tokens(summary.usage.cache_read_tokens),
                        cache_write = tokens(summary.usage.cache_write_tokens),
                        reasoning = tokens(summary.usage.reasoning_tokens),
                        comment = "Token counts of one exchange, already formatted (12k)."
                    )),
                ),
                (t!("redactions"), summary.redactions.to_string()),
                (
                    t!("timeline"),
                    app.timeline_url().unwrap_or_else(|| "-".to_string()),
                ),
            ];
            for (name, value) in rows {
                let name = tr(&name);
                for wrapped in wrap(&format!("{name:<11}{value}"), width) {
                    lines.push(Line::raw(wrapped));
                }
            }
        }
    }
    lines.into_iter().skip(app.scroll).collect()
}

/// Draw the whole view.
pub fn draw(frame: &mut Frame<'_>, app: &TrafficApp) {
    let area = frame.area();
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .split(area);

    let total = app.all.len();
    let shown = app.visible().len();
    let mut header = vec![
        Span::styled(
            format!(" {} ", tr(&t!("LLM traffic"))),
            Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED),
        ),
        Span::raw(format!(
            " {}  {}",
            app.session_id,
            [
                tr(&t!("{$shown}/{$total} exchanges")),
                // English keeps one form, as it did before localization.
                tr(&tn!(
                    "{$count} threads",
                    "{$count} threads",
                    count = app.threads.len()
                )),
            ]
            .join("  ")
        )),
        Span::raw(if app.live {
            format!("  {}", tr(&t!("live", comment = "The session is running.")))
        } else {
            String::new()
        }),
    ];
    if !app.captured {
        header.push(Span::styled(
            format!(
                "  {}",
                tr(&t!(
                    "metadata only: set [monitoring] record-llm-traffic-in-ahr = true for bodies",
                    comment = "[monitoring] record-llm-traffic-in-ahr = true is a configuration setting; keep it as is."
                ))
            ),
            Style::default().fg(Color::Yellow),
        ));
    }
    if let Some(cap) = &app.cap {
        header.push(Span::styled(
            format!(
                "  {}",
                tr(&t!("capture stopped at {$max} bytes", max = cap.max_bytes))
            ),
            Style::default().fg(Color::Red),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(header)), rows[0]);

    let panes = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(rows[1]);
    draw_list(frame, app, panes[0]);
    draw_detail(frame, app, panes[1]);

    let status = match &app.input {
        Some(input) => Line::from(vec![
            Span::styled("/", Style::default().fg(Color::Cyan)),
            Span::raw(input.clone()),
        ]),
        None => {
            let mut filters = Vec::new();
            if let Some(q) = &app.filter.q {
                filters.push(format!("q={q}"));
            }
            if app.filter.errors {
                filters.push(tr(&t!("errors", comment = "A filter: errors only.")));
            }
            if !app.filter.inference {
                filters.push(tr(&t!("all traffic")));
            }
            if let Some(thread) = &app.filter.thread {
                let label =
                    app.threads.iter().find(|t| &t.id == thread).map_or("?", |t| t.label.as_str());
                filters.push(tr(&t!(
                    "thread={$label}",
                    comment = "A filter: the thread whose label follows."
                )));
            }
            let help = key_hints();
            let left = if filters.is_empty() {
                String::new()
            } else {
                format!("[{}] ", filters.join(" "))
            };
            let message = if app.status.is_empty() {
                String::new()
            } else {
                format!("{}  ", app.status)
            };
            Line::raw(format!("{left}{message}{help}"))
        }
    };
    frame.render_widget(
        Paragraph::new(status).style(Style::default().fg(Color::DarkGray)),
        rows[2],
    );
}

/// The status row's key hints: each key, then what it does. The keys are
/// composed here, so a translation names only the action.
fn key_hints() -> String {
    let hints = [
        ("j/k", crate::l10n::msg::tui::key_hint_move()),
        ("\u{23ce}", t!("detail", ctx = "key hint")),
        ("1-5", t!("tabs", ctx = "key hint")),
        ("space", t!("fold", ctx = "key hint")),
        ("r", t!("reread terminal", ctx = "key hint")),
        ("/", t!("search", ctx = "key hint")),
        ("e", t!("errors", ctx = "key hint")),
        ("a", t!("all", ctx = "key hint")),
        ("t", t!("thread", ctx = "key hint")),
        ("f", t!("follow", ctx = "key hint")),
        ("o", t!("timeline", ctx = "key hint")),
        ("q", t!("quit", ctx = "key hint")),
    ];
    hints
        .iter()
        .map(|(key, action)| format!("{key} {}", tr(action)))
        .collect::<Vec<_>>()
        .join("  ")
}

fn draw_list(frame: &mut Frame<'_>, app: &TrafficApp, area: Rect) {
    let block = Block::default()
        .borders(Borders::ALL)
        .title(format!(" {} ", tr(&t!("Exchanges"))))
        .border_style(if app.focus == Focus::List {
            Style::default().fg(Color::Cyan)
        } else {
            Style::default()
        });
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let (lines, count) = list_lines(app, inner.height as usize);
    if count == 0 {
        let message = tr(&if app.all.is_empty() {
            t!("No LLM traffic recorded for this session yet.")
        } else {
            t!("No exchange matches the filter.")
        });
        frame.render_widget(Paragraph::new(message), inner);
        return;
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_detail(frame: &mut Frame<'_>, app: &TrafficApp, area: Rect) {
    let block = Block::default()
        .borders(Borders::ALL)
        .title(format!(" {} ", tr(&t!("Detail"))))
        .border_style(if app.focus == Focus::Detail {
            Style::default().fg(Color::Cyan)
        } else {
            Style::default()
        });
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let parts = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(1)])
        .split(inner);
    let selected = Tab::ALL.iter().position(|tab| *tab == app.tab).unwrap_or(0);
    let titles: Vec<String> = Tab::ALL
        .iter()
        .enumerate()
        .map(|(index, tab)| format!("{} {}", index + 1, tab.title()))
        .collect();
    frame.render_widget(
        Tabs::new(titles)
            .select(selected)
            .highlight_style(Style::default().add_modifier(Modifier::BOLD | Modifier::UNDERLINED)),
        parts[0],
    );
    let lines = detail_lines(app, parts[1].width as usize, parts[1].height as usize);
    frame.render_widget(Paragraph::new(lines), parts[1]);
}
