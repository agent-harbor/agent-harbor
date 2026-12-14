// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The limits page's **View**: pure Ratatui drawing of a [`PageView`]
//! (`specs/Account-Limits-Dashboard.md` § "TUI limits page": "Columns and
//! order", "Bars in a terminal", "Narrow terminals", "Row detail", "The
//! fallback mark").
//!
//! Each account is two lines, as the WebUI's row is two lines high: the
//! account id, the 5h and Weekly bars with their words, the 5-hour reset, the
//! bankable resets and the Data cell; under them the provider and plan, the
//! ETA under each bar and the weekly reset. A bar is drawn with eighth-block
//! characters on a `░` track, the ideal-burn marker as `│` at the elapsed
//! share of the window, and the word (`under`, `over`, `full`) beside it,
//! colored by the same tone: color never says anything alone. No percentage
//! is printed in a row (AL44); the row detail has them.
//!
//! **Narrow terminals.** The table is fitted to the width in the WebUI's
//! collapse order ([`LAYOUTS`]): Data's source goes first, then Data, then
//! the provider and plan line; then the bars shorten and the ETAs take their
//! compact form. The account, the bars, the reset times and the bankable
//! count stay; an account id that still does not fit is cut with `…`.

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph, Widget},
};
use unicode_width::UnicodeWidthStr;

use super::view_model::{BarView, PageView, RowView, Tone};
use crate::l10n::tr;
use crate::theme::Theme;
use ah_l10n::t;

/// The page's key hint, in its last line.
/// Each key, then what it does; the keys are composed here, so a translation
/// names only the action.
pub fn key_hint() -> String {
    let hints = [
        (
            "\u{2191}\u{2193} j/k",
            crate::l10n::msg::tui::key_hint_move(),
        ),
        ("Enter", t!("details", ctx = "key hint")),
        ("s", t!("sort", ctx = "key hint")),
        ("Esc", t!("back", ctx = "key hint")),
    ];
    hints
        .iter()
        .map(|(key, action)| format!("{key} {}", tr(action)))
        .collect::<Vec<_>>()
        .join(" \u{b7} ")
}

/// The column headers, in the WebUI's order and words (AL44: "Resets in",
/// "Resets").
pub fn headers() -> [String; 6] {
    [
        tr(&t!(
            "Account",
            ctx = "column header",
            comment = "A column header: the account a row describes."
        )),
        tr(&t!(
            "5h limit",
            comment = "A column header: the 5-hour usage limit."
        )),
        tr(&t!(
            "Weekly limit",
            comment = "A column header: the weekly usage limit."
        )),
        tr(&t!(
            "Resets in",
            comment = "A column header: the time until the limits reset."
        )),
        tr(&t!(
            "Resets",
            comment = "A column header: the banked limit resets."
        )),
        tr(&t!(
            "Data",
            comment = "A column header: where the reading comes from."
        )),
    ]
}

/// The longest bar word (`under`, `reset`).
const WORD_WIDTH: usize = 5;

/// What a fitted table keeps, from widest to narrowest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    /// The provider and plan line under the account.
    pub plan: bool,
    /// The Data column.
    pub data: bool,
    /// Data's source.
    pub source: bool,
    /// The bar's track width, in cells.
    pub bar: usize,
    /// The space between columns.
    pub gap: usize,
    /// The ETAs' compact form.
    pub short_eta: bool,
}

/// The layouts in the WebUI's collapse order.
pub const LAYOUTS: [Layout; 5] = [
    Layout {
        plan: true,
        data: true,
        source: true,
        bar: 10,
        gap: 2,
        short_eta: false,
    },
    Layout {
        plan: true,
        data: true,
        source: false,
        bar: 10,
        gap: 2,
        short_eta: false,
    },
    Layout {
        plan: true,
        data: false,
        source: false,
        bar: 10,
        gap: 2,
        short_eta: false,
    },
    Layout {
        plan: false,
        data: false,
        source: false,
        bar: 10,
        gap: 2,
        short_eta: false,
    },
    Layout {
        plan: false,
        data: false,
        source: false,
        bar: 6,
        gap: 1,
        short_eta: true,
    },
];

/// The column widths of `layout` for `view`'s rows.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Columns {
    layout: Layout,
    account: usize,
    bar: usize,
    resets_in: usize,
    resets: usize,
    data: usize,
}

impl Columns {
    fn of(view: &PageView, layout: Layout) -> Self {
        let headers = headers();
        let widest = |cells: &mut dyn Iterator<Item = usize>, header: &str| {
            cells.max().unwrap_or(0).max(header.width())
        };
        let account = widest(
            &mut view.rows.iter().map(|row| {
                let plan = if layout.plan {
                    row.provider_plan.width()
                } else {
                    0
                };
                row.account_id.width().max(plan)
            }),
            &headers[0],
        );
        let eta_width = |bar: &BarView| match bar {
            BarView::Bar {
                eta: Some((long, short)),
                ..
            } => {
                if layout.short_eta {
                    short.width()
                } else {
                    long.width()
                }
            }
            // AL51: `reset at Oct 31, 09:30` is wider than a bar and its word.
            BarView::RolledOver { text } => text.width(),
            _ => 0,
        };
        let bar = (layout.bar + 1 + WORD_WIDTH)
            .max(
                view.rows
                    .iter()
                    .map(|row| eta_width(&row.five_hour).max(eta_width(&row.weekly)))
                    .max()
                    .unwrap_or(0),
            )
            .max(headers[1].width())
            .max(if layout.bar > 6 {
                headers[2].width()
            } else {
                0
            });
        let resets_in = widest(
            &mut view.rows.iter().map(|row| row.resets_in.0.width().max(row.resets_in.1.width())),
            &headers[3],
        );
        let resets = widest(
            &mut view.rows.iter().map(|row| row.resets.width()),
            &headers[4],
        );
        let data = if layout.data {
            widest(
                &mut view.rows.iter().map(|row| data_text(row, layout).width()),
                &headers[5],
            )
        } else {
            0
        };
        Self {
            layout,
            account,
            bar,
            resets_in,
            resets,
            data,
        }
    }

    /// The table's width: the selection marker and every column with the
    /// gaps between them.
    fn width(&self) -> usize {
        let columns = if self.layout.data { 6 } else { 5 };
        2 + self.account
            + 2 * self.bar
            + self.resets_in
            + self.resets
            + self.data
            + self.layout.gap * (columns - 1)
    }
}

/// Data with its source while the layout keeps it.
fn data_text(row: &RowView, layout: Layout) -> String {
    match (&row.data_source, layout.source) {
        (Some(source), true) => format!("{} · {source}", row.data),
        _ => row.data.clone(),
    }
}

/// The widest layout of [`LAYOUTS`] whose table fits `width` cells; the
/// narrowest, its account column cut to fit, when none does.
fn fit(view: &PageView, width: usize) -> Columns {
    for layout in LAYOUTS {
        let columns = Columns::of(view, layout);
        if columns.width() <= width {
            return columns;
        }
    }
    let mut narrowest = Columns::of(view, LAYOUTS[LAYOUTS.len() - 1]);
    let overflow = narrowest.width().saturating_sub(width);
    narrowest.account = narrowest.account.saturating_sub(overflow).max(6);
    narrowest
}

/// The layout the page uses at `width` columns of terminal (borders
/// included), for the tests of the collapse order.
pub fn layout_at(view: &PageView, width: u16) -> Layout {
    fit(view, usize::from(width).saturating_sub(2)).layout
}

fn tone_style(tone: Tone, theme: &Theme) -> Style {
    match tone {
        Tone::Normal => Style::default().fg(theme.text),
        Tone::Ok => Style::default().fg(theme.success),
        Tone::Warning => Style::default().fg(theme.warning),
        Tone::Limited => Style::default().fg(theme.error).add_modifier(Modifier::BOLD),
        Tone::Muted => Style::default().fg(theme.muted),
    }
}

/// `text` cut to `width` cells with `…`, then padded to it.
fn cell(text: &str, width: usize) -> String {
    let mut out = String::new();
    if text.width() <= width {
        out.push_str(text);
    } else {
        let mut used = 0;
        for ch in text.chars() {
            let w = UnicodeWidthStr::width(ch.encode_utf8(&mut [0; 4]) as &str);
            if used + w + 1 > width {
                break;
            }
            out.push(ch);
            used += w;
        }
        out.push('…');
    }
    let pad = width.saturating_sub(out.width());
    out.extend(std::iter::repeat_n(' ', pad));
    out
}

/// The eighth blocks of a partly filled cell.
const EIGHTHS: [&str; 8] = ["", "▏", "▎", "▍", "▌", "▋", "▊", "▉"];

/// A bar of `width` cells: the fill in eighth blocks on a `░` track, the
/// marker `│` at its position. Returns the fill and the rest as two spans'
/// texts, and the marker's index.
fn bar_cells(fill: Option<f64>, marker: Option<f64>, width: usize) -> Vec<(String, bool)> {
    let eighths = fill.map_or(0, |fill| {
        (fill.clamp(0.0, 1.0) * (width * 8) as f64).round() as usize
    });
    let mut cells: Vec<(String, bool)> = (0..width)
        .map(|index| {
            let full = eighths / 8;
            let text = if index < full {
                "█".to_string()
            } else if index == full && !eighths.is_multiple_of(8) {
                EIGHTHS[eighths % 8].to_string()
            } else {
                "░".to_string()
            };
            (
                text,
                index < full || (index == full && !eighths.is_multiple_of(8)),
            )
        })
        .collect();
    if let Some(marker) = marker {
        let index =
            ((marker.clamp(0.0, 1.0) * width as f64).floor() as usize).min(width.saturating_sub(1));
        cells[index] = ("│".to_string(), false);
    }
    cells
}

/// The first line of a bar cell: the bar and its word.
fn bar_spans(bar: &BarView, columns: &Columns, theme: &Theme) -> Vec<Span<'static>> {
    let width = columns.bar;
    match bar {
        BarView::Absent => vec![Span::styled(
            cell("-", width),
            tone_style(Tone::Muted, theme),
        )],
        BarView::NoData => vec![Span::styled(
            cell("—", width),
            tone_style(Tone::Muted, theme),
        )],
        // Milestone AL48: the cell adapts; the column and its width stay.
        BarView::NoFiveHourCap => vec![Span::styled(
            cell(ah_account_limits_hub::dense::NO_FIVE_HOUR_CAP, width),
            tone_style(Tone::Muted, theme),
        )],
        // Milestone AL51: a rolled-over window is its reset time, no bar.
        BarView::RolledOver { text } => {
            vec![Span::styled(
                cell(text, width),
                tone_style(Tone::Muted, theme),
            )]
        }
        BarView::Bar {
            fill,
            marker,
            word,
            tone,
            ..
        } => {
            let mut spans: Vec<Span<'static>> = bar_cells(*fill, *marker, columns.layout.bar)
                .into_iter()
                .map(|(text, filled)| {
                    let style = if text == "│" {
                        Style::default().fg(theme.text).add_modifier(Modifier::BOLD)
                    } else if filled {
                        tone_style(*tone, theme)
                    } else {
                        Style::default().fg(theme.dim_border)
                    };
                    Span::styled(text, style)
                })
                .collect();
            let rest = width.saturating_sub(columns.layout.bar);
            spans.push(Span::styled(
                cell(&format!(" {}", word.unwrap_or("")), rest),
                tone_style(*tone, theme),
            ));
            spans
        }
    }
}

/// The second line of a bar cell: the ETA.
fn eta_span(bar: &BarView, columns: &Columns, theme: &Theme) -> Span<'static> {
    match bar {
        BarView::Bar {
            eta: Some((long, short)),
            eta_tone,
            ..
        } => Span::styled(
            cell(
                if columns.layout.short_eta {
                    short
                } else {
                    long
                },
                columns.bar,
            ),
            tone_style(*eta_tone, theme),
        ),
        _ => Span::raw(cell("", columns.bar)),
    }
}

fn gap(columns: &Columns) -> Span<'static> {
    Span::raw(" ".repeat(columns.layout.gap))
}

fn header_line(columns: &Columns, theme: &Theme) -> Line<'static> {
    let style = Style::default().fg(theme.muted).add_modifier(Modifier::BOLD);
    let headers = headers();
    let weekly = super::view_model::weekly_word();
    let mut spans = vec![
        Span::raw("  "),
        Span::styled(cell(&headers[0], columns.account), style),
        gap(columns),
        Span::styled(cell(&headers[1], columns.bar), style),
        gap(columns),
        Span::styled(
            cell(
                if columns.layout.bar > 6 {
                    &headers[2]
                } else {
                    &weekly
                },
                columns.bar,
            ),
            style,
        ),
        gap(columns),
        Span::styled(cell(&headers[3], columns.resets_in), style),
        gap(columns),
        Span::styled(cell(&headers[4], columns.resets), style),
    ];
    if columns.layout.data {
        spans.push(gap(columns));
        spans.push(Span::styled(cell(&headers[5], columns.data), style));
    }
    Line::from(spans)
}

fn row_lines(
    row: &RowView,
    selected: bool,
    columns: &Columns,
    theme: &Theme,
) -> [Line<'static>; 2] {
    let account_style = if selected {
        Style::default()
            .fg(theme.primary)
            .add_modifier(Modifier::BOLD | Modifier::REVERSED)
    } else {
        Style::default().fg(theme.text).add_modifier(Modifier::BOLD)
    };
    let mut first = vec![
        Span::styled(
            if selected { "▶ " } else { "  " },
            Style::default().fg(theme.primary),
        ),
        Span::styled(cell(&row.account_id, columns.account), account_style),
        gap(columns),
    ];
    first.extend(bar_spans(&row.five_hour, columns, theme));
    first.push(gap(columns));
    first.extend(bar_spans(&row.weekly, columns, theme));
    first.push(gap(columns));
    first.push(Span::styled(
        cell(&row.resets_in.0, columns.resets_in),
        Style::default().fg(theme.text),
    ));
    first.push(gap(columns));
    first.push(Span::styled(
        cell(&row.resets, columns.resets),
        Style::default().fg(theme.text),
    ));
    if columns.layout.data {
        first.push(gap(columns));
        first.push(Span::styled(
            cell(&data_text(row, columns.layout), columns.data),
            tone_style(row.data_tone, theme),
        ));
    }
    let second = vec![
        Span::raw("  "),
        Span::styled(
            cell(
                if columns.layout.plan {
                    &row.provider_plan
                } else {
                    ""
                },
                columns.account,
            ),
            tone_style(Tone::Muted, theme),
        ),
        gap(columns),
        eta_span(&row.five_hour, columns, theme),
        gap(columns),
        eta_span(&row.weekly, columns, theme),
        gap(columns),
        Span::styled(
            cell(&row.resets_in.1, columns.resets_in),
            Style::default().fg(theme.text),
        ),
    ];
    [trimmed(first), trimmed(second)]
}

/// `spans` as a line, its trailing blanks removed (so a golden frame has no
/// trailing spaces that depend on padding).
fn trimmed(mut spans: Vec<Span<'static>>) -> Line<'static> {
    while let Some(last) = spans.last_mut() {
        let kept = last.content.trim_end().to_string();
        if kept.is_empty() {
            spans.pop();
        } else {
            last.content = kept.into();
            break;
        }
    }
    Line::from(spans)
}

/// Draw the page `view` into `area` of `buffer`.
pub fn render_page(view: &PageView, area: Rect, buffer: &mut Buffer, theme: &Theme) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme.border))
        .style(Style::default().bg(theme.bg))
        .title(Span::styled(
            format!(" {} ", tr(&t!("Account limits"))),
            Style::default().fg(theme.primary).add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(area);
    block.render(area, buffer);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    let width = usize::from(inner.width);
    let columns = fit(view, width);

    let mut lines: Vec<Line<'static>> = Vec::new();
    // The header: the view line, warning style plus words for a local copy.
    let (prefix, style) = if view.view_line.warning {
        (
            "⚠ ",
            Style::default().fg(theme.warning).add_modifier(Modifier::BOLD),
        )
    } else {
        ("", Style::default().fg(theme.muted))
    };
    let view_text = format!("{prefix}{}", view.view_line.text);
    let room = width.saturating_sub(view.order_label.width() + 2);
    if view_text.width() <= room {
        let pad = width.saturating_sub(view_text.width() + view.order_label.width());
        lines.push(Line::from(vec![
            Span::styled(view_text, style),
            Span::raw(" ".repeat(pad)),
            Span::styled(view.order_label.clone(), Style::default().fg(theme.muted)),
        ]));
    } else {
        // The view line never loses its words to the sort label: the label
        // moves to its own line.
        for chunk in wrap(&view_text, width) {
            lines.push(Line::from(Span::styled(chunk, style)));
        }
        lines.push(Line::from(Span::styled(
            view.order_label.clone(),
            Style::default().fg(theme.muted),
        )));
    }
    let header_rows = lines.len();
    lines.push(header_line(&columns, theme));

    let mut body: Vec<Line<'static>> = Vec::new();
    let mut selected_span = (0, 0);
    if let Some(notice) = &view.notice {
        for chunk in wrap(notice, width) {
            body.push(Line::from(Span::styled(
                chunk,
                Style::default().fg(theme.text),
            )));
        }
    } else {
        for (index, row) in view.rows.iter().enumerate() {
            let selected = view.selected == Some(index);
            let start = body.len();
            body.extend(row_lines(row, selected, &columns, theme));
            if let Some((open, detail)) = &view.detail {
                if *open == index {
                    for line in detail {
                        for chunk in wrap(&line.text, width.saturating_sub(4)) {
                            body.push(Line::from(vec![
                                Span::raw("    "),
                                Span::styled(chunk, tone_style(line.tone, theme)),
                            ]));
                        }
                    }
                }
            }
            if selected {
                selected_span = (start, body.len());
            }
        }
    }

    // The body scrolls so the selected row (and its open detail, as much as
    // fits) stays in view; the last line is the key hint.
    let height = usize::from(inner.height);
    let visible = height.saturating_sub(header_rows + 2);
    let offset = if selected_span.1 > visible {
        (selected_span.1 - visible).min(selected_span.0)
    } else {
        0
    };
    lines.extend(body.into_iter().skip(offset).take(visible));
    while lines.len() + 1 < height {
        lines.push(Line::raw(""));
    }
    lines.truncate(height.saturating_sub(1));
    lines.push(Line::from(Span::styled(
        cell(&key_hint(), width).trim_end().to_string(),
        Style::default().fg(theme.muted),
    )));
    Paragraph::new(lines).render(inner, buffer);
}

/// `text` in lines of at most `width` cells, broken at spaces where it can.
fn wrap(text: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return Vec::new();
    }
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split(' ') {
        let candidate = if line.is_empty() {
            word.to_string()
        } else {
            format!("{line} {word}")
        };
        if candidate.width() <= width {
            line = candidate;
            continue;
        }
        if !line.is_empty() {
            lines.push(std::mem::take(&mut line));
        }
        if word.width() <= width {
            line = word.to_string();
        } else {
            lines.push(cell(word, width).trim_end().to_string());
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}
