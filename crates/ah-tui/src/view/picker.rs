// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The picker renderer: draws a [`PickerViewModel`] in the modal or the inline
//! style (TPK-AREQ1 of `specs/TUI-PRD.md`, "Picker Dialog") and reports where
//! the mouse hit zones are.
//!
//! The renderer is a pure function of the view model, the theme and the
//! available area. It changes no state: the hit zones it found are returned as
//! a [`PickerLayout`], and the host feeds a click on one of them back to the
//! view model as [`PickerInput::Click`](crate::view_model::PickerInput).
//!
//! ## Look
//!
//! The modal style is the dialog the repository and branch selectors always
//! had (a rounded, shadowed frame with the title between `┤ ├`, the filter box
//! above a separator, the list, a centred key-hint footer), so the dashboard
//! goldens of those dialogs did not change when they became picker instances.
//! The inline style is the same dialog without title and shadow, placed so its
//! filter box lies exactly over the control that opened it
//! (`specs/TUI-PRD.md`, "Inline Selection Dialogs").
//!
//! A disabled row is drawn in the muted colour (`color:muted`) with its reason
//! after the label; when the highlight rests on it, the footer shows the whole
//! reason in place of the key hints (TPK-AREQ4).

use ratatui::prelude::*;
use ratatui::widgets::{Block, BorderType, Borders, Clear, Padding, Paragraph};
use unicode_width::UnicodeWidthStr;

use super::Theme;
use crate::view_model::{
    PickerFocus, PickerHit, PickerItem, PickerLoad, PickerRow, PickerSegment, PickerStyle,
    PickerTone, PickerViewModel, visible_window,
};

/// Modal dialog size, as the repository and branch dialogs had.
const MODAL_MAX_WIDTH: u16 = 70;
const MODAL_MAX_HEIGHT: u16 = 20;
/// Smallest dialog that still has a filter box, a row and a footer.
const MIN_DIALOG_WIDTH: u16 = 12;
const MIN_DIALOG_HEIGHT: u16 = 8;
/// The most list rows an inline dialog grows to.
const INLINE_MAX_ROWS: u16 = 8;
/// Narrowest inline dialog, so a short control still gets a usable box.
const INLINE_MIN_WIDTH: u16 = 32;

/// Where the dialog is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerPlacement {
    /// Centred in the area, with a shadow.
    Modal,
    /// Over the control at `anchor`, whose displayed value falls exactly where
    /// the filter box is drawn.
    Inline {
        /// The control's screen rectangle.
        anchor: Rect,
    },
}

impl PickerPlacement {
    /// The placement for a resolved style. An inline style without an anchor
    /// (the instance has no control to cover) is drawn as a modal.
    pub fn for_style(style: PickerStyle, anchor: Option<Rect>) -> Self {
        match (style, anchor) {
            (PickerStyle::Inline, Some(anchor)) => PickerPlacement::Inline { anchor },
            _ => PickerPlacement::Modal,
        }
    }
}

/// The mouse hit zones of a drawn dialog.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PickerLayout {
    /// The whole dialog (empty when the area was too small to draw one).
    pub dialog: Rect,
    /// The filter box.
    pub filter: Rect,
    /// The drawn rows with their index among the view model's rows.
    pub rows: Vec<(Rect, usize)>,
    /// The header action button, when the instance has one.
    pub header_action: Option<Rect>,
    /// The Confirm action, while the confirm step shows.
    pub confirm: Option<Rect>,
    /// The Back action, while the confirm step shows.
    pub back: Option<Rect>,
}

impl PickerLayout {
    /// The zone under a terminal position, if any.
    pub fn hit_at(&self, column: u16, row: u16) -> Option<PickerHit> {
        let inside = |rect: &Rect| {
            column >= rect.x
                && column < rect.x.saturating_add(rect.width)
                && row >= rect.y
                && row < rect.y.saturating_add(rect.height)
        };
        if let Some(rect) = &self.confirm {
            if inside(rect) {
                return Some(PickerHit::Confirm);
            }
        }
        if let Some(rect) = &self.back {
            if inside(rect) {
                return Some(PickerHit::Back);
            }
        }
        if let Some(rect) = &self.header_action {
            if inside(rect) {
                return Some(PickerHit::HeaderAction);
            }
        }
        if let Some((_, index)) = self.rows.iter().find(|(rect, _)| inside(rect)) {
            return Some(PickerHit::Row(*index));
        }
        inside(&self.filter).then_some(PickerHit::Filter)
    }
}

/// Draw the picker in `area` and return its hit zones.
pub fn render_picker(
    frame: &mut Frame,
    picker: &PickerViewModel,
    area: Rect,
    placement: PickerPlacement,
    theme: &Theme,
) -> PickerLayout {
    let footer_lines = footer_lines(picker, area, placement);
    let Some(dialog) = dialog_rect(picker, area, placement, footer_lines) else {
        return PickerLayout::default();
    };

    let block = match placement {
        PickerPlacement::Modal => {
            // Shadow, as every modal of the TUI has.
            let mut shadow_area = dialog;
            shadow_area.x += 1;
            shadow_area.y += 1;
            let shadow_area = shadow_area.intersection(area);
            let shadow = Block::default().style(Style::default().bg(theme.shadow));
            frame.render_widget(Clear, shadow_area);
            frame.render_widget(shadow, shadow_area);

            let title = Line::from(vec![
                Span::raw("┤").fg(theme.primary),
                Span::raw(format!(" {} ", picker.options().title))
                    .style(Style::default().fg(theme.text).add_modifier(Modifier::BOLD)),
                Span::raw("├").fg(theme.primary),
            ]);
            Block::default().title(title).title_alignment(Alignment::Left)
        }
        PickerPlacement::Inline { .. } => Block::default(),
    }
    .borders(Borders::ALL)
    .border_type(BorderType::Rounded)
    .border_style(Style::default().fg(theme.border_focused))
    .padding(Padding::new(1, 1, 0, 0))
    .style(Style::default().bg(theme.surface));

    frame.render_widget(Clear, dialog);
    let inner = block.inner(dialog);
    frame.render_widget(block, dialog);

    // Input section (the modal keeps a blank row above the filter box, the
    // inline dialog puts the box on the first row so it lies over the
    // control), list, footer.
    let input_height = match placement {
        PickerPlacement::Modal => 3,
        PickerPlacement::Inline { .. } => 2,
    };
    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(input_height),
            Constraint::Min(0),
            Constraint::Length(footer_lines),
        ])
        .split(inner);

    let mut layout = PickerLayout {
        dialog,
        ..PickerLayout::default()
    };
    render_filter_box(frame, picker, sections[0], input_height, theme, &mut layout);

    if picker.is_confirming() {
        render_confirm_step(frame, picker, sections[1], theme, &mut layout);
    } else {
        render_list(frame, picker, sections[1], theme, &mut layout);
    }
    render_footer(frame, picker, sections[2], theme);
    layout
}

/// How many rows the footer takes: the modal always reserves two (key hints on
/// the second), the inline dialog one, and a disabled highlight's reason may
/// need the room of two either way.
fn footer_lines(picker: &PickerViewModel, area: Rect, placement: PickerPlacement) -> u16 {
    let base = match placement {
        PickerPlacement::Modal => 2,
        PickerPlacement::Inline { .. } => 1,
    };
    if picker.is_confirming() {
        return base;
    }
    match picker.highlighted_disabled_reason() {
        Some(reason) => {
            let width = dialog_width(picker, area, placement).saturating_sub(4) as usize;
            (wrap_text(reason, width).len() as u16).clamp(1, 2).max(base)
        }
        None => base,
    }
}

fn dialog_width(_picker: &PickerViewModel, area: Rect, placement: PickerPlacement) -> u16 {
    match placement {
        PickerPlacement::Modal => MODAL_MAX_WIDTH.min(area.width.saturating_sub(4)),
        PickerPlacement::Inline { anchor } => {
            (anchor.width + 4).max(INLINE_MIN_WIDTH).min(area.width)
        }
    }
}

/// The dialog's rectangle, or `None` when the area is too small to draw one.
fn dialog_rect(
    picker: &PickerViewModel,
    area: Rect,
    placement: PickerPlacement,
    footer_lines: u16,
) -> Option<Rect> {
    let width = dialog_width(picker, area, placement);
    let rect = match placement {
        PickerPlacement::Modal => {
            let height = MODAL_MAX_HEIGHT.min(area.height.saturating_sub(4));
            Rect {
                x: area.x + (area.width - width) / 2,
                y: area.y + (area.height - height) / 2,
                width,
                height,
            }
        }
        PickerPlacement::Inline { anchor } => {
            // 2 borders + the filter box and its separator + the list + footer.
            let list_rows = (picker.rows().len() as u16).clamp(1, INLINE_MAX_ROWS);
            let height = (4 + list_rows + footer_lines).min(area.height);
            // The filter box is the dialog's first inner row (one border row
            // down) and starts after the border and the padding (two columns
            // in), so the control's value falls where the box's text starts.
            let mut x = anchor.x.saturating_sub(2);
            let mut y = anchor.y.saturating_sub(1);
            if x + width > area.x + area.width {
                x = (area.x + area.width).saturating_sub(width);
            }
            if y + height > area.y + area.height {
                y = (area.y + area.height).saturating_sub(height);
            }
            Rect {
                x: x.max(area.x),
                y: y.max(area.y),
                width,
                height,
            }
        }
    };
    (rect.width >= MIN_DIALOG_WIDTH && rect.height >= MIN_DIALOG_HEIGHT.min(area.height))
        .then_some(rect)
}

fn render_filter_box(
    frame: &mut Frame,
    picker: &PickerViewModel,
    section: Rect,
    input_height: u16,
    theme: &Theme,
    layout: &mut PickerLayout,
) {
    // The separator line under the filter box.
    let separator = Block::default()
        .borders(Borders::BOTTOM)
        .border_style(Style::default().fg(theme.border));
    frame.render_widget(separator, section);

    let button_label = picker.options().header_action.as_deref();
    let button_width = button_label.map_or(0, |label| label.width() as u16);
    let input_y = section.y + input_height - 2;

    // Leave room for the header action on the right.
    let reserved = if button_label.is_some() {
        button_width + 3
    } else {
        2
    };
    let input_area = Rect {
        x: section.x,
        y: input_y,
        width: section.width.saturating_sub(reserved),
        height: 1,
    };
    layout.filter = input_area;

    if let Some(label) = button_label {
        let button_area = Rect {
            x: section.x + section.width.saturating_sub(button_width + 1),
            y: input_y,
            width: button_width,
            height: 1,
        };
        let style = Style::default()
            .fg(theme.surface)
            .bg(theme.primary)
            .add_modifier(Modifier::BOLD);
        frame.render_widget(Paragraph::new(label).style(style), button_area);
        layout.header_action = Some(button_area);
    }

    let text = if picker.filter().is_empty() {
        Span::styled(
            picker.options().placeholder.as_str(),
            Style::default().fg(theme.muted),
        )
    } else if picker.focus() == PickerFocus::List || picker.is_confirming() {
        // Not editable now: shown, but out of the way.
        Span::styled(picker.filter(), Style::default().fg(theme.muted))
    } else {
        Span::styled(picker.filter(), Style::default().fg(theme.text))
    };
    frame.render_widget(Paragraph::new(text), input_area);

    // The cursor belongs to the filter box only while it has focus.
    if picker.focus() == PickerFocus::Filter && !picker.is_confirming() {
        let cursor_x = input_area.x + picker.filter().width() as u16;
        frame.set_cursor_position((cursor_x.min(input_area.right().saturating_sub(1)), input_y));
    }
}

fn render_list(
    frame: &mut Frame,
    picker: &PickerViewModel,
    area: Rect,
    theme: &Theme,
    layout: &mut PickerLayout,
) {
    let centered = |frame: &mut Frame, text: &str, color: Color| {
        let rect = Rect {
            x: area.x,
            y: area.y + area.height / 2,
            width: area.width,
            height: 1.min(area.height),
        };
        frame.render_widget(
            Paragraph::new(text.to_string())
                .style(Style::default().fg(color))
                .alignment(Alignment::Center),
            rect,
        );
    };

    match picker.load_state() {
        PickerLoad::Loading => return centered(frame, &picker.options().loading_text, theme.muted),
        PickerLoad::Failed(message) => return centered(frame, message, theme.error),
        PickerLoad::Ready => {}
    }
    if picker.rows().is_empty() {
        let text = if picker.items().is_empty() {
            &picker.options().empty_text
        } else {
            &picker.options().no_match_text
        };
        return centered(frame, text, theme.muted);
    }

    let (start, end) = visible_window(
        picker.rows().len(),
        area.height as usize,
        picker.highlight(),
    );
    for (offset, row_index) in (start..end).enumerate() {
        let rect = Rect {
            x: area.x,
            y: area.y + offset as u16,
            width: area.width,
            height: 1,
        };
        let row = &picker.rows()[row_index];
        render_row(
            frame,
            &picker.items()[row.item_index],
            row,
            row_index == picker.highlight(),
            rect,
            theme,
        );
        layout.rows.push((rect, row_index));
    }
}

/// Draw one row: the icon, the label with the matched characters highlighted,
/// the annotations and, for a disabled item, its reason, padded to the full
/// width so the highlighted row is a solid bar.
fn render_row(
    frame: &mut Frame,
    item: &PickerItem,
    row: &PickerRow,
    selected: bool,
    rect: Rect,
    theme: &Theme,
) {
    let disabled = !item.is_enabled();
    let base = match (selected, disabled) {
        (true, false) => {
            Style::default().fg(theme.bg).bg(theme.primary).add_modifier(Modifier::BOLD)
        }
        // The highlight rests on it, but it is still muted.
        (true, true) => Style::default().fg(theme.bg).bg(theme.primary).add_modifier(Modifier::DIM),
        (false, false) => Style::default().fg(theme.text),
        (false, true) => Style::default().fg(theme.muted),
    };
    // A segment's own colour, unless the row's state overrides it.
    let segment_style = |segment: &PickerSegment| -> Style {
        if selected || disabled {
            return base;
        }
        match segment.tone {
            PickerTone::Text => Style::default().fg(theme.text),
            PickerTone::Muted => Style::default().fg(theme.muted),
            PickerTone::Fixed(color) => Style::default().fg(color),
        }
    };

    let mut spans: Vec<Span> = Vec::new();
    if let Some(leading) = &item.leading {
        spans.push(Span::styled(
            format!("{} ", leading.text),
            segment_style(leading),
        ));
    }
    spans.extend(label_spans(&item.label, &row.label_ranges, base, selected));
    for segment in &item.trailing {
        spans.push(Span::styled(segment.text.clone(), segment_style(segment)));
    }
    if let Some(reason) = &item.disabled_reason {
        spans.push(Span::styled(format!("  {reason}"), base));
    }

    // A row wider than the dialog (an account with a long name, plan and
    // reason) ends in an ellipsis instead of being cut mid-word.
    let mut spans = clip_spans(spans, rect.width as usize, base);
    let used: usize = spans.iter().map(|s| s.content.width()).sum();
    if used < rect.width as usize {
        spans.push(Span::styled(" ".repeat(rect.width as usize - used), base));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), rect);
}

/// `spans` cut to `width` columns; when something was cut, the last column is
/// an ellipsis in `ellipsis_style`.
fn clip_spans(
    spans: Vec<Span<'static>>,
    width: usize,
    ellipsis_style: Style,
) -> Vec<Span<'static>> {
    let total: usize = spans.iter().map(|s| s.content.width()).sum();
    if total <= width {
        return spans;
    }
    // Leave the last column for the ellipsis.
    let keep = width.saturating_sub(1);
    let mut clipped = Vec::new();
    let mut used = 0;
    for span in spans {
        if used >= keep {
            break;
        }
        let mut text = String::new();
        for c in span.content.chars() {
            let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
            if used + w > keep {
                break;
            }
            text.push(c);
            used += w;
        }
        let whole = text.len() == span.content.len();
        clipped.push(Span::styled(text, span.style));
        if !whole {
            break;
        }
    }
    if width > 0 {
        clipped.push(Span::styled("\u{2026}", ellipsis_style));
    }
    clipped
}

/// The label split at the matched ranges: matched characters bold yellow (and
/// underlined on the highlighted row, whose colours are already inverted),
/// the rest in the row's base style.
pub(crate) fn label_spans(
    label: &str,
    ranges: &[(usize, usize)],
    base: Style,
    selected: bool,
) -> Vec<Span<'static>> {
    let highlight = if selected {
        base.add_modifier(Modifier::UNDERLINED)
    } else {
        base.fg(Color::Yellow).add_modifier(Modifier::BOLD)
    };
    let mut spans = Vec::new();
    let mut cursor = 0;
    for &(start, end) in ranges {
        // Ranges come from the matcher, but a view model built by hand could
        // hold any: skip what does not fit this label.
        if start < cursor || end > label.len() || start >= end {
            continue;
        }
        if !label.is_char_boundary(start) || !label.is_char_boundary(end) {
            continue;
        }
        if start > cursor {
            spans.push(Span::styled(label[cursor..start].to_string(), base));
        }
        spans.push(Span::styled(label[start..end].to_string(), highlight));
        cursor = end;
    }
    if cursor < label.len() {
        spans.push(Span::styled(label[cursor..].to_string(), base));
    }
    spans
}

/// The confirm step (TPK-AREQ5): the chosen item's name, the instance's text
/// for it, and the Confirm and Back actions.
fn render_confirm_step(
    frame: &mut Frame,
    picker: &PickerViewModel,
    area: Rect,
    theme: &Theme,
    layout: &mut PickerLayout,
) {
    let Some(item) = picker.confirming_item() else {
        return;
    };
    let mut lines: Vec<Line> = vec![
        Line::from(Span::styled(
            item.label.clone(),
            Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
        )),
        Line::default(),
    ];
    if let Some(text) = &item.confirm_text {
        for line in text.lines() {
            for wrapped in wrap_text(line, area.width as usize) {
                lines.push(Line::from(Span::styled(
                    wrapped,
                    Style::default().fg(theme.text),
                )));
            }
        }
    }
    // The buttons take the last row; the text gets the rest.
    let text_height = area.height.saturating_sub(2);
    lines.truncate(text_height as usize);
    frame.render_widget(
        Paragraph::new(lines),
        Rect {
            height: text_height,
            ..area
        },
    );

    let confirm_label = " Confirm ";
    let back_label = " Back ";
    let buttons_y = area.y + area.height.saturating_sub(1);
    let confirm = Rect {
        x: area.x,
        y: buttons_y,
        width: confirm_label.width() as u16,
        height: 1,
    };
    let back = Rect {
        x: confirm.x + confirm.width + 2,
        y: buttons_y,
        width: back_label.width() as u16,
        height: 1,
    };
    let confirm_style = Style::default()
        .fg(theme.surface)
        .bg(theme.primary)
        .add_modifier(Modifier::BOLD);
    let back_style = Style::default().fg(theme.text).bg(theme.border);
    frame.render_widget(Paragraph::new(confirm_label).style(confirm_style), confirm);
    frame.render_widget(Paragraph::new(back_label).style(back_style), back);
    layout.confirm = Some(confirm);
    layout.back = Some(back);
}

fn render_footer(frame: &mut Frame, picker: &PickerViewModel, area: Rect, theme: &Theme) {
    if area.height == 0 {
        return;
    }
    let key = |text: &str| {
        Span::styled(
            text.to_string(),
            Style::default().fg(theme.primary).add_modifier(Modifier::BOLD),
        )
    };
    let label = |text: String| Span::styled(text, Style::default().fg(theme.text));

    // A disabled highlight: its whole reason in place of the key hints.
    if !picker.is_confirming() {
        if let Some(reason) = picker.highlighted_disabled_reason() {
            let wrapped = wrap_text(reason, area.width as usize);
            let shown = wrapped.len().min(area.height as usize);
            let top = area.y + area.height - shown as u16;
            let lines: Vec<Line> = wrapped
                .into_iter()
                .take(shown)
                .map(|line| Line::from(Span::styled(line, Style::default().fg(theme.warning))))
                .collect();
            let rect = Rect {
                y: top,
                height: shown as u16,
                ..area
            };
            frame.render_widget(Paragraph::new(lines).alignment(Alignment::Center), rect);
            return;
        }
    }

    let hints: Vec<(String, String)> = if picker.is_confirming() {
        vec![
            ("Enter".into(), "Confirm".into()),
            ("Esc".into(), "Back".into()),
        ]
    } else {
        let mut hints = vec![
            ("↑/↓".to_string(), "Navigate".to_string()),
            ("Enter".to_string(), "Select".to_string()),
        ];
        hints.extend(picker.options().extra_hints.iter().cloned());
        hints.push(("Esc".to_string(), "Cancel".to_string()));
        hints
    };
    let last = hints.len() - 1;
    let mut spans = Vec::new();
    for (index, (hint_key, action)) in hints.iter().enumerate() {
        spans.push(key(hint_key));
        spans.push(label(format!(
            " {action}{}",
            if index == last { "" } else { "  " }
        )));
    }
    // The hints sit on the footer's last row.
    let rect = Rect {
        y: area.y + area.height - 1,
        height: 1,
        ..area
    };
    frame.render_widget(
        Paragraph::new(Line::from(spans)).alignment(Alignment::Center),
        rect,
    );
}

/// Word-wrap `text` to `max_width` columns (a word longer than a line is left
/// whole and clipped by the widget).
fn wrap_text(text: &str, max_width: usize) -> Vec<String> {
    if max_width == 0 {
        return vec![text.to_string()];
    }
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        if current.is_empty() {
            current = word.to_string();
        } else if current.width() + 1 + word.width() <= max_width {
            current.push(' ');
            current.push_str(word);
        } else {
            lines.push(std::mem::take(&mut current));
            current = word.to_string();
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_text_breaks_at_word_boundaries() {
        assert_eq!(
            wrap_text("5-hour limit, resets in 1h12m", 14),
            vec!["5-hour limit,", "resets in", "1h12m"]
        );
        assert_eq!(wrap_text("short", 40), vec!["short"]);
        assert!(wrap_text("", 10).is_empty());
    }

    #[test]
    fn label_spans_skip_ranges_that_do_not_fit_the_label() {
        let base = Style::default();
        let spans = label_spans("héllo", &[(1, 3), (4, 99), (2, 3)], base, false);
        // (1,3) is "é" (two bytes); (4,99) is out of bounds; (2,3) splits "é".
        let text: String = spans.iter().map(|s| s.content.to_string()).collect();
        assert_eq!(text, "héllo");
        assert_eq!(spans.len(), 3);
    }

    #[test]
    fn inline_style_without_an_anchor_is_drawn_as_a_modal() {
        assert_eq!(
            PickerPlacement::for_style(PickerStyle::Inline, None),
            PickerPlacement::Modal
        );
    }
}
