// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The halts popup's content (`specs/Session-Viewer-Status-Bar.md`
//! SVSB-AREQ19, § Halts popup), which the shared status-row popup draws
//! (SVSB-AREQ11) above the halts indicator.
//!
//! Its rows come from the published prevented-halts level only
//! (`specs/Prevented-Halts-Metric.md` PHM-AREQ1, § "Publication of the
//! leaves"): the non-zero leaves the session's host published with the count,
//! as the view model holds them
//! ([`crate::view_model::session_indicators::SessionIndicatorsViewModel::halts_leaves`]).
//! Their names, their groups, the group names and the group notes come from
//! the one table in code,
//! [`ah_analytics::prevented_halts::leaf`] (§ "Leaf counters and their
//! names"). Nothing here counts, and nothing here spells a leaf's name: the
//! popup only lays the table's text out.
//!
//! The rows, top to bottom:
//!
//! - one row per non-zero leaf, `<count> × <name>`, in the order of the leaf
//!   table ([`leaf::LEAVES`]);
//! - a source's group heading (its [`leaf::LeafGroup::name`]) before its first
//!   leaf only when two or more of that source's leaves are non-zero (rule
//!   "Groups"); the leaves under a heading are indented by two columns, so
//!   a leaf of a following source without a heading does not read as one of
//!   them;
//! - the group's note, when the table gives it one (the stalled commands'
//!   group has one), whenever one of the group's leaves is non-zero: right
//!   under the heading when the group is headed, otherwise right under its
//!   one leaf's row (operator-side decision 2026-12-06: a lone stall row
//!   needs the explanation most); muted, indented by two columns and wrapped
//!   to the popup's width;
//! - `Nothing has been needed yet` alone when no leaf is non-zero;
//! - last, `Open analytics`, the popup's click target, also run by `Enter`
//!   ([`PopupAction::OpenAnalytics`]): it closes the popup and emits the
//!   Session Analytics deep-link
//!   (`SessionViewerNavIntent::OpenAnalyticsForSession`), which no recorder
//!   or viewer host hands on to an analytics view yet.
//!
//! A published key the table does not hold (one a newer host counts) is
//! listed after the table's leaves, in the order published, under its key:
//! the count is still shown, so the rows add up to the indicator, and no name
//! is made up for it.

use ratatui::crossterm::event::KeyCode;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use ah_analytics::prevented_halts::leaf;

use crate::theme::Theme;
use crate::view::status_popup::{
    ContentKey, PopupAction, PopupBody, PopupContent, PopupRow, StatusPopup, StatusPopupKind,
};
use crate::view::version_popup::cut;

/// The popup's title in its top border (§ Halts popup).
pub const HALTS_POPUP_TITLE: &str = "Halts prevented";

/// The popup's width, borders included, when the screen allows it: room for
/// the longest leaf row of the table, indented under its heading, with a
/// four-digit count.
pub const HALTS_POPUP_WIDTH: u16 = 60;

/// The one row of a session with no prevented halts (§ Halts popup).
pub const NOTHING_NEEDED_ROW: &str = "Nothing has been needed yet";

/// The last row, which opens the Session Analytics session view
/// (§ Halts popup).
pub const OPEN_ANALYTICS_ROW: &str = "Open analytics";

/// How far the leaves and the note under a group heading are indented.
const HEADED_INDENT: &str = "  ";

/// The popup's own key besides the shared popup's: `Enter` runs
/// `Open analytics` wherever the popup is scrolled to (§ Halts popup).
pub const HALTS_POPUP_KEYS: &[ContentKey] = &[ContentKey {
    code: KeyCode::Enter,
    action: PopupAction::OpenAnalytics,
}];

/// The halts popup as a status-row popup (SVSB-AREQ11), anchored to the halts
/// indicator while the row draws it, and at the status row's right end
/// otherwise.
pub fn halts_popup() -> StatusPopup {
    StatusPopup::open(StatusPopupKind::Halts, HALTS_POPUP_KEYS)
}

/// One line of the popup, before it is styled and fitted to a width.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HaltsPopupLine {
    /// A source's group heading: the table's group name.
    Heading(&'static str),
    /// The table's note for the group headed just above, or for the group of
    /// the lone leaf just above.
    Note(&'static str),
    /// A non-zero leaf: `<count> × <name>`.
    Leaf {
        /// Episodes the host published in the leaf.
        count: u64,
        /// The table's name of the leaf, or its key when the table does not
        /// hold it.
        name: String,
        /// Whether a group heading heads it (it is then indented).
        headed: bool,
    },
    /// `Nothing has been needed yet`: no leaf is non-zero.
    Nothing,
    /// `Open analytics`, the last line.
    OpenAnalytics,
}

/// The popup's lines for the published `leaves` (§ Halts popup; see the
/// module documentation for the rules).
pub fn halts_popup_lines(
    leaves: &[ah_domain_types::PreventedHaltLeafCount],
) -> Vec<HaltsPopupLine> {
    let shown: Vec<&ah_domain_types::PreventedHaltLeafCount> =
        leaves.iter().filter(|entry| entry.count > 0).collect();
    // The table's leaves in its order; a key it does not hold after them, in
    // the order published (a stable sort keeps that order).
    let mut ordered = shown.clone();
    ordered.sort_by_key(|entry| leaf::order_of(&entry.leaf).unwrap_or(usize::MAX));
    // How many shown leaves each group has: a group is headed at two.
    let members = |group: &str| {
        shown
            .iter()
            .filter(|entry| leaf::find(&entry.leaf).is_some_and(|l| l.group == group))
            .count()
    };
    let mut lines = Vec::new();
    let mut headed: Vec<&'static str> = Vec::new();
    for entry in ordered {
        let group = leaf::group_of(&entry.leaf).filter(|group| members(group.key) >= 2);
        if let Some(group) = group {
            if !headed.contains(&group.key) {
                headed.push(group.key);
                lines.push(HaltsPopupLine::Heading(group.name));
                if let Some(note) = group.note {
                    lines.push(HaltsPopupLine::Note(note));
                }
            }
        }
        lines.push(HaltsPopupLine::Leaf {
            count: entry.count,
            name: leaf::name_of(&entry.leaf).unwrap_or(entry.leaf.as_str()).to_string(),
            headed: group.is_some(),
        });
        // A group's only non-zero leaf has no heading to carry the group's
        // note, so the note follows the leaf's row (a lone stalled command
        // needs the explanation most).
        if group.is_none() {
            if let Some(note) = leaf::group_of(&entry.leaf).and_then(|group| group.note) {
                lines.push(HaltsPopupLine::Note(note));
            }
        }
    }
    if lines.is_empty() {
        lines.push(HaltsPopupLine::Nothing);
    }
    lines.push(HaltsPopupLine::OpenAnalytics);
    lines
}

/// `text` wrapped at word boundaries into lines at most `width` columns wide;
/// a word wider than that is cut with `…`.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        let word = cut(word, width);
        let needed = if current.is_empty() {
            word.width()
        } else {
            current.width() + 1 + word.width()
        };
        if needed > width && !current.is_empty() {
            lines.push(std::mem::take(&mut current));
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(&word);
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

/// The halts popup's content on a screen `screen_width` columns wide, from
/// the published `leaves`: the lines of [`halts_popup_lines`], headings bold,
/// the note muted, each row cut with `…` to the content's width.
pub fn halts_popup_content(
    leaves: &[ah_domain_types::PreventedHaltLeafCount],
    screen_width: u16,
    theme: &Theme,
) -> PopupContent {
    let width = PopupContent::row_width_on(HALTS_POPUP_WIDTH, screen_width);
    let text = Style::default().fg(theme.text);
    let mut rows = Vec::new();
    for line in halts_popup_lines(leaves) {
        match line {
            HaltsPopupLine::Heading(name) => rows.push(PopupRow::text(Line::from(Span::styled(
                cut(name, width),
                text.add_modifier(Modifier::BOLD),
            )))),
            HaltsPopupLine::Note(note) => {
                let room = width.saturating_sub(HEADED_INDENT.len());
                rows.extend(wrap(note, room).into_iter().map(|part| {
                    PopupRow::text(Line::from(Span::styled(
                        format!("{HEADED_INDENT}{part}"),
                        Style::default().fg(theme.muted),
                    )))
                }));
            }
            HaltsPopupLine::Leaf {
                count,
                name,
                headed,
            } => {
                let indent = if headed { HEADED_INDENT } else { "" };
                rows.push(PopupRow::text(Line::from(Span::styled(
                    cut(&format!("{indent}{count} \u{d7} {name}"), width),
                    text,
                ))));
            }
            HaltsPopupLine::Nothing => rows.push(PopupRow::text(Line::from(Span::styled(
                cut(NOTHING_NEEDED_ROW, width),
                Style::default().fg(theme.muted),
            )))),
            HaltsPopupLine::OpenAnalytics => rows.push(PopupRow {
                line: Line::from(Span::styled(
                    cut(OPEN_ANALYTICS_ROW, width),
                    Style::default().fg(theme.accent).add_modifier(Modifier::BOLD),
                )),
                widget: None,
                target: Some(PopupAction::OpenAnalytics),
            }),
        }
    }
    PopupContent {
        title: HALTS_POPUP_TITLE.to_string(),
        width: HALTS_POPUP_WIDTH,
        body: PopupBody::Rows(rows),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The note wraps at word boundaries within the room it gets, and a word
    /// wider than the room is cut rather than overflowing.
    #[test]
    fn the_note_wraps_within_its_room() {
        assert_eq!(wrap("aa bb cc", 5), vec!["aa bb", "cc"]);
        assert_eq!(wrap("abcdefgh ij", 4), vec!["abc\u{2026}", "ij"]);
        assert!(wrap("", 10).is_empty());
    }
}
