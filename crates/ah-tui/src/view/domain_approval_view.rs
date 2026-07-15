// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Rendering for the egress-broker domain-approval dialog (EG1).
//!
//! Renders a [`DomainApprovalViewModel`] as a centered modal overlay, mirroring
//! the sudo-approval overlay ([`sudo_approval_view`]). The body shows the request
//! summary
//!
//! > The agent requested network access to `<host>` in order to: '<reason>'
//!
//! followed by the three action buttons. Unlike the sudo dialog there is NO
//! password field — a domain grant needs no OS credential. The view is pure: it
//! takes a `Frame`, the view model, an `area`, and the `Theme`, so it renders
//! headlessly under `ratatui::backend::TestBackend`.
//!
//! [`sudo_approval_view`]: super::sudo_approval_view

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::prelude::Stylize;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Padding, Paragraph, Wrap};

use super::Theme;
use crate::view_model::domain_approval_model::{DomainApprovalAction, DomainApprovalViewModel};

/// Render the domain approval dialog as a centered overlay within `area`.
pub fn render_domain_approval(
    frame: &mut Frame,
    vm: &DomainApprovalViewModel,
    area: Rect,
    theme: &Theme,
) {
    // Centered modal sized to a comfortable fraction of the viewport.
    let modal_w = ((area.width as f32 * 0.7) as u16)
        .clamp(40, 96)
        .min(area.width.saturating_sub(2));
    let modal_h = 10u16.min(area.height.saturating_sub(2)).max(7);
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
            " Network access request ",
            Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
        ),
        Span::raw("├").fg(theme.primary),
    ]);

    // Draw the modal box through the shared overlay-box primitive so the overlay
    // mechanics live once (M3); the dialog content is drawn into the returned
    // inner rect below.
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

    // Reserve the bottom row for the action button row; everything above is the
    // wrapped summary.
    let action_h = 1u16;
    let summary_h = inner.height.saturating_sub(action_h);

    let summary_area = Rect {
        x: inner.x,
        y: inner.y,
        width: inner.width,
        height: summary_h,
    };
    frame.render_widget(summary, summary_area);

    // Action button row pinned to the bottom of the inner area.
    let buttons_y = inner.y + inner.height.saturating_sub(1);
    let mut spans: Vec<Span> = Vec::new();
    for (i, action) in DomainApprovalAction::ORDER.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw("  "));
        }
        let focused = vm.focus() == *action;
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
    use ah_egress_broker::{Decision, DomainApprovalRequest, PeerIdentity};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn request() -> DomainApprovalRequest {
        DomainApprovalRequest {
            id: 7,
            session_id: "sess".to_string(),
            requester: PeerIdentity {
                uid: Some(1000),
                gid: Some(1000),
                sid: None,
            },
            host: "api.example.com".to_string(),
            reason: Some("fetch the SDK".to_string()),
            cwd: "/work".to_string(),
        }
    }

    fn render_to_string(vm: &DomainApprovalViewModel, w: u16, h: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
        let theme = Theme::default();
        terminal
            .draw(|f| {
                let area = f.area();
                render_domain_approval(f, vm, area, &theme);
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
    /// dropping box-drawing/decoration glyphs, so substring assertions are robust
    /// to where the text wraps across the modal's width.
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

    /// EG1 verification: the modal renders the host + reason summary and the
    /// three actions, and Approve / Deny / Esc produce the right outcome.
    #[test]
    fn verify_domain_approval_tui_renders_and_decides() {
        use crate::view_model::domain_approval_model::DomainApprovalViewModel;

        let vm = DomainApprovalViewModel::new(request());
        let raw = render_to_string(&vm, 80, 12);
        let text = normalized(&raw);
        assert!(
            text.contains("api.example.com"),
            "host must be shown; got:\n{raw}"
        );
        assert!(
            text.contains("fetch the SDK"),
            "reason must be shown; got:\n{raw}"
        );
        // The whole specified framing line must be present.
        assert!(
            text.contains(
                "The agent requested network access to `api.example.com` in order to: 'fetch the SDK'"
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
        // No password field — a domain grant needs no credential.
        assert!(
            !text.contains("Password"),
            "domain dialog must NOT show a password field:\n{raw}"
        );

        // Approve (default focus) → allow, no credential.
        let mut vm = DomainApprovalViewModel::new(request());
        let outcome = vm
            .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()))
            .expect("approve");
        assert_eq!(outcome.decision, Decision::Allow);
        assert_eq!(outcome.credential, None);

        // Deny (Tab twice) → deny.
        let mut vm = DomainApprovalViewModel::new(request());
        vm.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty()));
        vm.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::empty()));
        let outcome = vm
            .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()))
            .expect("deny");
        assert_eq!(outcome.decision, Decision::Deny);

        // Esc → fail-safe deny.
        let mut vm = DomainApprovalViewModel::new(request());
        let outcome = vm
            .handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::empty()))
            .expect("esc denies");
        assert_eq!(outcome.decision, Decision::Deny);
    }
}
