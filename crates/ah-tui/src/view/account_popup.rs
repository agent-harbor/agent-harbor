// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The account popup's content (`specs/Session-Viewer-Status-Bar.md`
//! § Account popup, SVSB-AREQ7), which the shared status-row popup draws
//! (SVSB-AREQ11): the rows of [`account_popup_rows`] as styled lines, headings
//! bold, each value right-aligned like the other popups' figures, notes
//! muted. It supplies its title and rows only: the frame, the placement, the
//! closing, the focus and the scrolling are the shared popup's. It has no keys
//! and no click targets of its own (the Switch Account button is M7b's).

use crate::theme::Theme;
use crate::view::status_popup::{PopupBody, PopupContent, PopupRow, StatusPopup, StatusPopupKind};
use crate::view::version_popup::row_line;
use crate::view_model::account_popup::account_popup_rows;
use crate::view_model::context_breakdown::SessionUsage;

/// The popup's title in its top border.
pub const ACCOUNT_POPUP_TITLE: &str = "Account";

/// The popup's width, borders included, when the screen allows it.
pub const ACCOUNT_POPUP_WIDTH: u16 = 64;

/// The account popup as a status-row popup (SVSB-AREQ11), anchored to the
/// runway segment while the row draws it, and at the status row's right end
/// otherwise.
pub fn account_popup() -> StatusPopup {
    StatusPopup::open(StatusPopupKind::Account, &[])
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
    let rows = account_popup_rows(usage.current_account(), &usage.account().view(), now_ms)
        .iter()
        .map(|row| PopupRow::text(row_line(row, width, theme)))
        .collect();
    PopupContent {
        title: ACCOUNT_POPUP_TITLE.to_string(),
        width: ACCOUNT_POPUP_WIDTH,
        body: PopupBody::Rows(rows),
    }
}
