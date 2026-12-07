// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The confirmation a session viewer shows before it opens a popup that a link
//! from the operating system asked for, while
//! `intents.from-links.session-popup` is `ask` (`specs/Intents.md` § Deciding,
//! "Asking"; `specs/Handling-AH-URL-Scheme.md` § Intent delivery to session
//! viewers, "Confirmations from `os`").
//!
//! It is a status-row popup like the others (SVSB-AREQ11), so it closes on
//! `Esc` or an outside click and takes every key while it is open. Its text is
//! Agent Harbor's: the origin and the popup's name, which the daemon has
//! already validated as one of four, and nothing taken from the link. Cancel
//! is the default (`Enter`); the confirm action is `o` or a click on its row.
//! The hosting viewer holds the timing (the 500 ms arming, the 60 s timeout,
//! one at a time) in an [`ah_intents::confirm::OsConfirmationGate`].

use ah_core::dashboard_wire::ViewerPopup;
use ratatui::crossterm::event::KeyCode;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use crate::theme::Theme;
use crate::view::status_popup::{
    ContentKey, PopupAction, PopupBody, PopupContent, PopupRow, StatusPopup, StatusPopupKind,
};

/// The popup's width, borders included.
const WIDTH: u16 = 52;

/// The title in the popup's top border.
pub const LINK_CONFIRMATION_TITLE: &str = "Open from a link?";

/// How the origin is named (`specs/Intents.md` § Deciding, "Asking").
pub const OS_ORIGIN_WORDS: &str = "A link from a browser or another app";

/// The confirmation's own keys: `Enter` is Cancel, the default; `o` confirms.
pub const LINK_CONFIRMATION_KEYS: &[ContentKey] = &[
    ContentKey {
        code: KeyCode::Enter,
        action: PopupAction::CancelLink,
    },
    ContentKey {
        code: KeyCode::Char('o'),
        action: PopupAction::ConfirmLink,
    },
];

/// The popup's name as the confirmation words it.
fn popup_words(popup: ViewerPopup) -> &'static str {
    match popup {
        ViewerPopup::Cost => "cost popup",
        ViewerPopup::Context => "context breakdown",
        ViewerPopup::Account => "account popup",
        ViewerPopup::Version => "version popup",
    }
}

/// The confirmation for a link asking to open `popup`.
pub fn link_confirmation(popup: ViewerPopup) -> StatusPopup {
    StatusPopup::open(
        StatusPopupKind::LinkConfirmation { popup },
        LINK_CONFIRMATION_KEYS,
    )
}

/// The confirmation's rows: the origin and the action, then Cancel (the
/// default, highlighted) and the confirm row, each a click target.
pub fn link_confirmation_content(popup: ViewerPopup, theme: &Theme) -> PopupContent {
    let words = popup_words(popup);
    let text = |text: String| {
        PopupRow::text(Line::from(Span::styled(
            text,
            Style::default().fg(theme.text),
        )))
    };
    let rows = vec![
        text(OS_ORIGIN_WORDS.to_string()),
        text(format!("asks to open this session's {words}.")),
        PopupRow::text(Line::default()),
        PopupRow {
            line: Line::from(Span::styled(
                "[ Cancel ]  Enter",
                Style::default().fg(theme.accent).add_modifier(Modifier::BOLD),
            )),
            widget: None,
            target: Some(PopupAction::CancelLink),
        },
        PopupRow {
            line: Line::from(Span::styled(
                format!("[ Open the {words} ]  o"),
                Style::default().fg(theme.text),
            )),
            widget: None,
            target: Some(PopupAction::ConfirmLink),
        },
    ];
    PopupContent {
        title: LINK_CONFIRMATION_TITLE.to_string(),
        width: WIDTH,
        body: PopupBody::Rows(rows),
    }
}
