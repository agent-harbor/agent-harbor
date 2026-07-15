// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Rendering for the sudo-broker approval dialog (M4).
//!
//! Renders a [`SudoApprovalViewModel`] as a centered modal overlay, mirroring
//! the per-session `OutputModal` overlay style in [`agent_session_view`]. The
//! body shows the request summary
//!
//! > The agent requested to run `<cmd>` as <run_as> in order to: '<reason>'
//!
//! followed by a password field (only when the broker is unarmed) and the three
//! action buttons. The view is pure: it takes a `Frame`, the view model, an
//! `area`, and the `Theme`, so it renders headlessly under
//! `ratatui::backend::TestBackend`.
//!
//! [`agent_session_view`]: super::agent_session_view

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::prelude::Stylize;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Padding, Paragraph, Wrap};

use super::Theme;
use crate::view_model::sudo_approval_model::{
    SudoApprovalAction, SudoApprovalFocus, SudoApprovalViewModel,
};

/// Render the sudo approval dialog as a centered overlay within `area`.
pub fn render_sudo_approval(
    frame: &mut Frame,
    vm: &SudoApprovalViewModel,
    area: Rect,
    theme: &Theme,
) {
    // Centered modal sized to a comfortable fraction of the viewport.
    let modal_w = ((area.width as f32 * 0.7) as u16)
        .clamp(40, 96)
        .min(area.width.saturating_sub(2));
    let modal_h = 12u16.min(area.height.saturating_sub(2)).max(7);
    // Positioning shared with every other centered modal (M3 consolidation).
    let modal_area = ah_mux_ah::overlay::centered_overlay_rect(area, modal_w, modal_h);

    // Drop shadow for visual consistency with other modals.
    let mut shadow_area = modal_area;
    shadow_area.x = shadow_area.x.saturating_add(1);
    shadow_area.y = shadow_area.y.saturating_add(1);
    let shadow = Block::default().style(Style::default().bg(theme.shadow));
    frame.render_widget(Clear, shadow_area);
    frame.render_widget(shadow, shadow_area);

    let title_line = Line::from(vec![
        Span::raw("┤").fg(theme.primary),
        Span::styled(
            " Privileged command request ",
            Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
        ),
        Span::raw("├").fg(theme.primary),
    ]);

    // Draw the modal box (Clear + rounded bordered titled block) through the
    // shared overlay-box primitive so the overlay mechanics live once (M3);
    // the dialog content is drawn into the returned inner rect below.
    let box_spec = ah_mux_ah::overlay::OverlayBoxSpec {
        borders: Borders::ALL,
        border_set: Some(ratatui::symbols::border::ROUNDED),
        border_style: Some(Style::default().fg(theme.warning)),
        background: Style::default().bg(theme.surface),
        title: Some(title_line),
        title_alignment: Some(Alignment::Left),
        padding: Padding::new(1, 1, 0, 0),
        ..ah_mux_ah::overlay::OverlayBoxSpec::new(modal_area)
    };
    let inner = ah_mux_ah::overlay::render_overlay_box(&box_spec, frame.buffer_mut());

    // The request summary, wrapped across the available width.
    let summary = Paragraph::new(Line::from(vec![Span::styled(
        vm.summary_line(),
        Style::default().fg(theme.text),
    )]))
    .wrap(Wrap { trim: true });

    // Reserve the bottom two rows for the password field (when shown) and the
    // action button row; everything above is the wrapped summary.
    let action_h = 1u16;
    let password_h = if vm.needs_password() { 2u16 } else { 0u16 };
    let summary_h = inner.height.saturating_sub(action_h + password_h);

    let summary_area = Rect {
        x: inner.x,
        y: inner.y,
        width: inner.width,
        height: summary_h,
    };
    frame.render_widget(summary, summary_area);

    // Password field (only when the broker is not yet armed).
    if vm.needs_password() {
        let pw_y = inner.y + summary_h;
        let focused = vm.focus() == SudoApprovalFocus::Password;
        let label_style = if focused {
            Style::default().fg(theme.primary).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.muted)
        };
        let masked: String = "*".repeat(vm.password().chars().count());
        let cursor = if focused { "_" } else { "" };
        let pw_line = Line::from(vec![
            Span::styled("Password: ", label_style),
            Span::styled(
                format!("{}{}", masked, cursor),
                Style::default().fg(theme.text),
            ),
        ]);
        frame.render_widget(
            Paragraph::new(pw_line),
            Rect {
                x: inner.x,
                y: pw_y,
                width: inner.width,
                height: 1,
            },
        );
    }

    // Action button row pinned to the bottom of the inner area.
    let buttons_y = inner.y + inner.height.saturating_sub(1);
    let mut spans: Vec<Span> = Vec::new();
    for (i, action) in SudoApprovalAction::ORDER.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw("  "));
        }
        let focused = vm.focus() == SudoApprovalFocus::Action(*action);
        let style = if focused {
            Style::default().bg(theme.primary).fg(theme.bg).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme.text)
        };
        spans.push(Span::styled(format!("[ {} ]", action.label()), style));
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)).alignment(Alignment::Center),
        Rect {
            x: inner.x,
            y: buttons_y,
            width: inner.width,
            height: 1,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_sudo_broker::{PeerIdentity, SudoApprovalRequest};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn request(armed: bool) -> SudoApprovalRequest {
        SudoApprovalRequest {
            id: 7,
            session_id: "sess".to_string(),
            requester: PeerIdentity {
                uid: Some(1000),
                gid: Some(1000),
                sid: None,
            },
            command: "systemctl restart docker".to_string(),
            reason: Some("docker is wedged".to_string()),
            cwd: "/work".to_string(),
            run_as: "root".to_string(),
            armed,
        }
    }

    fn render_to_string(vm: &SudoApprovalViewModel, w: u16, h: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        let theme = Theme::default();
        terminal
            .draw(|f| {
                let area = f.area();
                render_sudo_approval(f, vm, area, &theme);
            })
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        let mut out = String::new();
        for y in 0..buffer.area().height {
            for x in 0..buffer.area().width {
                if let Some(cell) = buffer.cell((x, y)) {
                    out.push_str(cell.symbol());
                }
            }
            out.push('\n');
        }
        out
    }

    /// Collapse the rendered buffer into a single whitespace-normalized line,
    /// dropping box-drawing/decoration glyphs, so substring assertions are
    /// robust to where the text wraps across the modal's width.
    fn normalized(text: &str) -> String {
        let cleaned: String = text
            .chars()
            .map(|c| {
                if "│╭╮╰╯─┤├".contains(c) {
                    ' '
                } else {
                    c
                }
            })
            .collect();
        cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// M4 verification: the modal renders the command, the run-as identity, and
    /// the reason text.
    #[test]
    fn test_tui_renders_sudo_request_with_reason() {
        let vm = SudoApprovalViewModel::new(request(true));
        let raw = render_to_string(&vm, 80, 14);
        let text = normalized(&raw);
        assert!(
            text.contains("systemctl restart docker"),
            "command must be shown; got:\n{raw}"
        );
        assert!(
            text.contains("as root"),
            "run-as identity must be shown; got:\n{raw}"
        );
        assert!(
            text.contains("docker is wedged"),
            "reason text must be shown; got:\n{raw}"
        );
        // The whole specified framing line must be present.
        assert!(
            text.contains(
                "The agent requested to run `systemctl restart docker` as root in order to: 'docker is wedged'"
            ),
            "full request framing must be shown; got:\n{raw}"
        );
        // The three actions must be offered.
        assert!(text.contains("Approve"), "Approve action missing:\n{raw}");
        assert!(
            text.contains("Approve for session"),
            "Approve for session action missing:\n{raw}"
        );
        assert!(text.contains("Deny"), "Deny action missing:\n{raw}");
    }

    /// M4 verification: typing a password into the unarmed dialog and selecting
    /// Approve yields an approve decision carrying the entered credential;
    /// an armed request needs no password.
    #[test]
    fn test_tui_password_entry_arms_then_approves() {
        // --- unarmed: password field is rendered, masked, and drives the
        //     decision through the real view model + render path. ---
        let mut vm = SudoApprovalViewModel::new(request(false));
        assert!(vm.needs_password());

        // The password field is visible before any input.
        let text = render_to_string(&vm, 80, 14);
        assert!(
            text.contains("Password:"),
            "password field missing:\n{text}"
        );

        // Drive real key events through the view model.
        let typestr = |vm: &mut SudoApprovalViewModel, s: &str| {
            for ch in s.chars() {
                let out = vm.handle_key(KeyEvent::new(KeyCode::Char(ch), KeyModifiers::empty()));
                assert!(out.is_none(), "typing must not produce a decision");
            }
        };
        typestr(&mut vm, "s3cr3t");

        // The field renders masked (asterisks), never the plaintext.
        let text = render_to_string(&vm, 80, 14);
        assert!(
            text.contains("******"),
            "password must render masked:\n{text}"
        );
        assert!(
            !text.contains("s3cr3t"),
            "plaintext password must never be rendered:\n{text}"
        );

        // Enter on the password field advances to Approve (does not submit).
        assert!(vm.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty())).is_none());
        // Approve now produces an allow carrying the entered credential.
        let outcome = vm
            .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()))
            .expect("approve produces a decision");
        assert!(outcome.decision.is_allow(), "must be an approve decision");
        assert_eq!(
            outcome.credential.as_deref(),
            Some("s3cr3t"),
            "approve must carry the entered credential (arms the broker)"
        );

        // --- armed: no password field; Approve is a single action. ---
        let mut armed = SudoApprovalViewModel::new(request(true));
        assert!(!armed.needs_password());
        let armed_text = render_to_string(&armed, 80, 14);
        assert!(
            !armed_text.contains("Password:"),
            "armed request must not show a password field:\n{armed_text}"
        );
        let outcome = armed
            .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()))
            .expect("armed approve");
        assert!(outcome.decision.is_allow());
        assert_eq!(
            outcome.credential, None,
            "armed approve carries no credential"
        );
    }
}
