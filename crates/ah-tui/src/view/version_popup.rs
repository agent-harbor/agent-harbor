// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The version popup's content (`specs/Session-Viewer-Status-Bar.md`
//! § Version popup, SVSB-AREQ12), which the shared status-row popup draws
//! (SVSB-AREQ11): the rows of [`VersionPopupModel::rows`] as styled lines,
//! headings bold, each value right-aligned like the other popups' figures,
//! notes muted. It has no keys and no click targets of its own.

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::theme::Theme;
use crate::view::status_popup::{PopupBody, PopupContent, PopupRow, StatusPopup, StatusPopupKind};
use crate::view_model::context_breakdown::SessionUsage;
use crate::view_model::version_popup::{VersionPopupModel, VersionRow};

/// The popup's title in its top border.
pub const VERSION_POPUP_TITLE: &str = "Versions";

/// The popup's width, borders included, when the screen allows it.
pub const VERSION_POPUP_WIDTH: u16 = 64;

/// The version popup as a status-row popup (SVSB-AREQ11). It is anchored to
/// the version item, which leader mode alone draws; a click on the item ends
/// leader mode, so the popup sits at the status row's right end
/// (§ The shared status-row popup, "The anchor").
pub fn version_popup() -> StatusPopup {
    StatusPopup::open(StatusPopupKind::Version, &[])
}

/// `text` cut to `max` columns at its end, with `…` when it was longer. The
/// halts popup cuts its rows the same way ([`crate::view::halts_popup`]).
pub(crate) fn cut(text: &str, max: usize) -> String {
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

/// One row as a line `width` columns wide. A figure keeps its value whole
/// when it fits, cutting its label first. The account popup draws its rows
/// the same way ([`crate::view::account_popup`]).
pub(crate) fn row_line(row: &VersionRow, width: usize, theme: &Theme) -> Line<'static> {
    match row {
        VersionRow::Heading(label) => Line::from(Span::styled(
            cut(label, width),
            Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
        )),
        VersionRow::Note(text) => Line::from(Span::styled(
            cut(text, width),
            Style::default().fg(theme.muted),
        )),
        VersionRow::Figure { label, value } => {
            let value = cut(value, width);
            let label = cut(label, width.saturating_sub(value.width() + 1));
            let gap = width.saturating_sub(label.width() + value.width()).max(1);
            Line::from(vec![
                Span::styled(label, Style::default().fg(theme.muted)),
                Span::raw(" ".repeat(gap)),
                Span::styled(value, Style::default().fg(theme.text)),
            ])
        }
    }
}

/// The version popup's content on a screen `screen_width` columns wide, from
/// `model` and the view's usage source `usage`.
pub fn version_popup_content(
    model: &VersionPopupModel,
    usage: &SessionUsage,
    screen_width: u16,
    theme: &Theme,
) -> PopupContent {
    let width = PopupContent::row_width_on(VERSION_POPUP_WIDTH, screen_width);
    let rows = model
        .rows(usage)
        .iter()
        .map(|row| PopupRow::text(row_line(row, width, theme)))
        .collect();
    PopupContent {
        title: VERSION_POPUP_TITLE.to_string(),
        width: VERSION_POPUP_WIDTH,
        body: PopupBody::Rows(rows),
    }
}
