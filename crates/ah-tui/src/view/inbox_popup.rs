// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The inbox list's content (`specs/Session-Viewer-Status-Bar.md`
//! SVSB-AREQ14, operator decision Q1 of 2026-11-21: "TUI inbox bell opens an
//! inbox list"), which the shared status-row popup draws (SVSB-AREQ11) as a
//! list: one row per item waiting on the operator, in the inbox source's
//! order, its kind (`Question`, `Approval`, `Feedback`, …) in the muted color
//! and the waiting session's title after it. Each row's target goes to its
//! item ([`PopupAction::OpenInboxItem`]); the arrows move the highlight,
//! `Enter` goes to the highlighted item and `Esc` closes, as the WebUI bell's
//! popup does.

use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::live_keys::InboxListItem;
use crate::theme::Theme;
use crate::view::status_popup::{PopupAction, PopupBody, PopupContent, PopupRow};

/// The popup's title in its top border.
pub const INBOX_POPUP_TITLE: &str = "Inbox";

/// The popup's width, borders included, when the screen allows it.
pub const INBOX_POPUP_WIDTH: u16 = 60;

/// The row of an empty inbox.
pub const INBOX_EMPTY_ROW: &str = "Nothing waits on you";

/// `text` cut to `max` columns at its end, with `…` when it was longer.
fn cut(text: &str, max: usize) -> String {
    if text.width() <= max {
        return text.to_string();
    }
    let mut kept = String::new();
    let mut used = 1; // the ellipsis
    for c in text.chars() {
        let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if used + w > max {
            break;
        }
        used += w;
        kept.push(c);
    }
    kept.push('\u{2026}');
    kept
}

/// The inbox list's content on a screen `screen_width` columns wide: one row
/// per item of `items`, the kinds in one column as wide as the widest, the
/// titles cut to the room left. An empty inbox has one row saying so, with
/// no target.
pub fn inbox_popup_content(
    items: &[InboxListItem],
    screen_width: u16,
    theme: &Theme,
) -> PopupContent {
    let width = PopupContent::row_width_on(INBOX_POPUP_WIDTH, screen_width);
    let kind_width = items.iter().map(|item| item.kind.width()).max().unwrap_or(0).min(width / 3);
    let rows = if items.is_empty() {
        vec![PopupRow::text(Line::from(Span::styled(
            cut(INBOX_EMPTY_ROW, width),
            Style::default().fg(theme.muted),
        )))]
    } else {
        items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let kind = cut(&item.kind, kind_width);
                let pad = kind_width.saturating_sub(kind.width());
                let title = cut(&item.title, width.saturating_sub(kind_width + 2));
                let used = kind_width + 2 + title.width();
                PopupRow {
                    line: Line::from(vec![
                        Span::styled(
                            format!("{kind}{}  ", " ".repeat(pad)),
                            Style::default().fg(theme.muted),
                        ),
                        Span::styled(title, Style::default().fg(theme.text)),
                        // The row is as wide as the list, so the highlight
                        // spans it.
                        Span::raw(" ".repeat(width.saturating_sub(used))),
                    ]),
                    widget: None,
                    target: Some(PopupAction::OpenInboxItem(index)),
                }
            })
            .collect()
    };
    PopupContent {
        title: format!("{INBOX_POPUP_TITLE} ({})", items.len()),
        width: INBOX_POPUP_WIDTH,
        body: PopupBody::Rows(rows),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(kind: &str, title: &str) -> InboxListItem {
        InboxListItem {
            kind: kind.to_string(),
            title: title.to_string(),
        }
    }

    fn text(row: &PopupRow) -> String {
        row.line.spans.iter().map(|span| span.content.as_ref()).collect()
    }

    /// One row per item in the source's order, the kinds in one column, each
    /// row going to its item; the title counts the items.
    #[test]
    fn one_row_per_item_each_going_to_it() {
        let theme = Theme::default();
        let content = inbox_popup_content(
            &[
                item("Question", "Fix the CI signing"),
                item("Approval", "Rotate the keys"),
                item("Feedback", "Which login flow?"),
            ],
            120,
            &theme,
        );
        assert_eq!(content.title, "Inbox (3)");
        let PopupBody::Rows(rows) = content.body else {
            panic!("rows");
        };
        let texts: Vec<String> = rows.iter().map(text).collect();
        assert!(
            texts[0].starts_with("Question  Fix the CI signing"),
            "{texts:?}"
        );
        assert!(
            texts[1].starts_with("Approval  Rotate the keys"),
            "{texts:?}"
        );
        assert!(
            texts[2].starts_with("Feedback  Which login flow?"),
            "{texts:?}"
        );
        let width = PopupContent::row_width(INBOX_POPUP_WIDTH);
        assert!(texts.iter().all(|t| t.width() == width), "{texts:?}");
        let targets: Vec<_> = rows.iter().map(|row| row.target).collect();
        assert_eq!(
            targets,
            vec![
                Some(PopupAction::OpenInboxItem(0)),
                Some(PopupAction::OpenInboxItem(1)),
                Some(PopupAction::OpenInboxItem(2)),
            ]
        );
    }

    /// An empty inbox says so, with nothing to go to.
    #[test]
    fn an_empty_inbox_says_so() {
        let content = inbox_popup_content(&[], 120, &Theme::default());
        let PopupBody::Rows(rows) = content.body else {
            panic!("rows");
        };
        assert_eq!(rows.len(), 1);
        assert_eq!(text(&rows[0]), INBOX_EMPTY_ROW);
        assert_eq!(rows[0].target, None);
    }

    /// A long title is cut with an ellipsis on a narrow screen.
    #[test]
    fn a_long_title_is_cut() {
        let content =
            inbox_popup_content(&[item("Question", &"x".repeat(200))], 40, &Theme::default());
        let PopupBody::Rows(rows) = content.body else {
            panic!("rows");
        };
        let row = text(&rows[0]);
        assert!(row.contains('\u{2026}'), "{row:?}");
        assert!(row.width() <= PopupContent::row_width_on(INBOX_POPUP_WIDTH, 40));
    }
}
