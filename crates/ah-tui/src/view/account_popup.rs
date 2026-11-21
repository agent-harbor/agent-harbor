// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The account popup's content (`specs/Session-Viewer-Status-Bar.md`
//! § Account popup, SVSB-AREQ7), which the shared status-row popup draws
//! (SVSB-AREQ11): the rows of [`account_popup_rows`] as styled lines, headings
//! bold, each value right-aligned like the other popups' figures, notes
//! muted. It supplies its title, its rows and its own key and click target
//! only: the frame, the placement, the closing, the focus and the scrolling
//! are the shared popup's.
//!
//! The first row is the **Switch Account** button
//! ([`crate::view_model::account_popup::switch_button`]): a click on it, or
//! `Enter`, runs [`PopupAction::SwitchAccount`], which the hosting viewer
//! answers by opening the account picker
//! ([`crate::view_model::account_switch`]). For a session launched with a
//! named account the button is drawn muted with its reason (`pinned`) and
//! has no target. Under it the notes of the operator's switch
//! ([`switch_note_rows`]) say what became of it.

use ratatui::crossterm::event::KeyCode;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::theme::Theme;
use crate::view::status_popup::{
    ContentKey, PopupAction, PopupBody, PopupContent, PopupRow, StatusPopup, StatusPopupKind,
};
use crate::view::version_popup::row_line;
use crate::view_model::account_popup::{
    SWITCH_BUTTON_LABEL, SwitchButton, account_popup_rows, switch_button, switch_note_rows,
};
use crate::view_model::context_breakdown::SessionUsage;

/// The popup's title in its top border.
pub const ACCOUNT_POPUP_TITLE: &str = "Account";

/// The popup's width, borders included, when the screen allows it.
pub const ACCOUNT_POPUP_WIDTH: u16 = 64;

/// The popup's own key besides the shared popup's: `Enter` presses the
/// Switch Account button wherever the popup is scrolled to (`[status:proposed]`
/// in § Account popup, as the cost popup's `Enter` is).
pub const ACCOUNT_POPUP_KEYS: &[ContentKey] = &[ContentKey {
    code: KeyCode::Enter,
    action: PopupAction::SwitchAccount,
}];

/// The account popup as a status-row popup (SVSB-AREQ11), anchored to the
/// runway segment while the row draws it, and at the status row's right end
/// otherwise.
pub fn account_popup() -> StatusPopup {
    StatusPopup::open(StatusPopupKind::Account, ACCOUNT_POPUP_KEYS)
}

/// The button's row: the label at the left and, while it is disabled, the
/// reason at the right, both muted, with no click target.
fn button_row(button: SwitchButton, width: usize, theme: &Theme) -> PopupRow {
    match button {
        SwitchButton::Enabled => PopupRow {
            line: Line::from(Span::styled(
                SWITCH_BUTTON_LABEL,
                Style::default().fg(theme.accent).add_modifier(Modifier::BOLD),
            )),
            widget: None,
            target: Some(PopupAction::SwitchAccount),
        },
        SwitchButton::Disabled(reason) => {
            let gap = width.saturating_sub(SWITCH_BUTTON_LABEL.width() + reason.width()).max(1);
            PopupRow::text(Line::from(vec![
                Span::styled(SWITCH_BUTTON_LABEL, Style::default().fg(theme.muted)),
                Span::raw(" ".repeat(gap)),
                Span::styled(reason, Style::default().fg(theme.muted)),
            ]))
        }
    }
}

/// The account popup's content on a screen `screen_width` columns wide, from
/// what the hub served of the session's account (`usage`).
pub fn account_popup_content(
    usage: &SessionUsage,
    screen_width: u16,
    theme: &Theme,
) -> PopupContent {
    let width = PopupContent::row_width_on(ACCOUNT_POPUP_WIDTH, screen_width);
    let now_ms = i64::try_from(usage.now_ms()).unwrap_or(i64::MAX);
    let view = usage.account().view();
    let account = usage.current_account();
    let text = |row: &_| PopupRow::text(row_line(row, width, theme));
    let mut rows: Vec<PopupRow> = switch_button(account, &view)
        .map(|button| button_row(button, width, theme))
        .into_iter()
        .collect();
    rows.extend(switch_note_rows(&view.switch).iter().map(text));
    rows.extend(account_popup_rows(account, &view, now_ms).iter().map(text));
    PopupContent {
        title: ACCOUNT_POPUP_TITLE.to_string(),
        width: ACCOUNT_POPUP_WIDTH,
        body: PopupBody::Rows(rows),
    }
}
