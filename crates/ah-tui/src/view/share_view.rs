// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Rendering for the **Share popup** (Session-Sharing **M12**,
//! `Agent-Activity-TUI-PRD.md` §"Share Popup").
//!
//! Renders a [`ShareModalViewModel`] as a centered modal overlay, mirroring the
//! sudo-broker approval dialog overlay style. The main page shows the mode /
//! scope / TTL selectors, a Copy-link and Manage button, and the last minted
//! permalink; the Manage page lists the active links with per-link Revoke. The
//! view is pure — it takes a `Frame`, the view model, an `area`, and the
//! `Theme` — so it renders headlessly under `ratatui::backend::TestBackend`.

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::prelude::Stylize;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Borders, Clear, Padding, Paragraph, Wrap};

use super::Theme;
use crate::view_model::share_modal::{ShareField, ShareModalViewModel, SharePage};
use ah_rest_api_contract::sharing::{ShareMode, ShareScope};

fn mode_label(mode: ShareMode) -> &'static str {
    match mode {
        ShareMode::View => "View only",
        ShareMode::Suggest => "Can suggest",
        ShareMode::Drive => "Can drive",
    }
}

fn scope_label(scope: ShareScope) -> &'static str {
    match scope {
        ShareScope::AnyoneWithLink => "Anyone with the link",
        ShareScope::SignedIn => "Signed-in users",
        ShareScope::OrgMembers => "People in the org",
    }
}

/// Render the Share popup as a centered overlay within `area`.
pub fn render_share_popup(frame: &mut Frame, vm: &ShareModalViewModel, area: Rect, theme: &Theme) {
    let modal_w = ((area.width as f32 * 0.7) as u16)
        .clamp(44, 96)
        .min(area.width.saturating_sub(2));
    let modal_h = 14u16.min(area.height.saturating_sub(2)).max(8);
    let modal_area = ah_mux_ah::overlay::centered_overlay_rect(area, modal_w, modal_h);

    let mut shadow_area = modal_area;
    shadow_area.x = shadow_area.x.saturating_add(1);
    shadow_area.y = shadow_area.y.saturating_add(1);
    frame.render_widget(Clear, shadow_area);
    frame.render_widget(
        ratatui::widgets::Block::default().style(Style::default().bg(theme.shadow)),
        shadow_area,
    );

    let title_line = Line::from(vec![
        Span::raw("┤").fg(theme.primary),
        Span::styled(
            " Share session ",
            Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
        ),
        Span::raw("├").fg(theme.primary),
    ]);

    let box_spec = ah_mux_ah::overlay::OverlayBoxSpec {
        borders: Borders::ALL,
        border_set: Some(ratatui::symbols::border::ROUNDED),
        border_style: Some(Style::default().fg(theme.primary)),
        background: Style::default().bg(theme.surface),
        title: Some(title_line),
        title_alignment: Some(Alignment::Left),
        padding: Padding::new(1, 1, 0, 0),
        ..ah_mux_ah::overlay::OverlayBoxSpec::new(modal_area)
    };
    let inner = ah_mux_ah::overlay::render_overlay_box(&box_spec, frame.buffer_mut());

    match vm.page() {
        SharePage::Main => render_main(frame, vm, inner, theme),
        SharePage::Manage => render_manage(frame, vm, inner, theme),
    }
}

fn field_style(theme: &Theme, focused: bool) -> Style {
    if focused {
        Style::default().bg(theme.primary).fg(theme.bg).add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.text)
    }
}

fn render_main(frame: &mut Frame, vm: &ShareModalViewModel, inner: Rect, theme: &Theme) {
    let mut lines: Vec<Line> = Vec::new();

    lines.push(Line::from(vec![
        Span::styled("Mode:  ", Style::default().fg(theme.muted)),
        Span::styled(
            format!(" {} ", mode_label(vm.mode())),
            field_style(theme, vm.focus() == ShareField::Mode),
        ),
    ]));
    lines.push(Line::from(vec![
        Span::styled("Scope: ", Style::default().fg(theme.muted)),
        Span::styled(
            format!(" {} ", scope_label(vm.scope())),
            field_style(theme, vm.focus() == ShareField::Scope),
        ),
    ]));
    lines.push(Line::from(vec![
        Span::styled("TTL:   ", Style::default().fg(theme.muted)),
        Span::styled(
            format!(" {} ", vm.ttl().label()),
            field_style(theme, vm.focus() == ShareField::Ttl),
        ),
    ]));
    lines.push(Line::from(vec![
        Span::styled(
            " Copy link ",
            field_style(theme, vm.focus() == ShareField::Copy),
        ),
        Span::raw("  "),
        Span::styled(
            " Manage ",
            field_style(theme, vm.focus() == ShareField::Manage),
        ),
    ]));

    if let Some(permalink) = vm.last_permalink() {
        lines.push(Line::from(vec![Span::styled(
            format!("Link: {permalink}"),
            Style::default().fg(theme.success),
        )]));
    }
    if let Some(status) = vm.status() {
        lines.push(Line::from(vec![Span::styled(
            status.to_string(),
            Style::default().fg(theme.warning),
        )]));
    }
    if vm.is_shared() {
        lines.push(Line::from(vec![Span::styled(
            format!("shared · {} viewer(s)", vm.viewer_count()),
            Style::default().fg(theme.primary),
        )]));
    }
    lines.push(Line::from(vec![Span::styled(
        "←/→ change · Tab next · Enter Copy/Manage · Esc close",
        Style::default().fg(theme.muted),
    )]));

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
}

fn render_manage(frame: &mut Frame, vm: &ShareModalViewModel, inner: Rect, theme: &Theme) {
    let mut lines: Vec<Line> = Vec::new();
    lines.push(Line::from(vec![Span::styled(
        "Active links (↑/↓ select · Enter/d revoke · Esc back)",
        Style::default().fg(theme.muted),
    )]));
    if vm.links().is_empty() {
        lines.push(Line::from(vec![Span::styled(
            "  (no active links)",
            Style::default().fg(theme.muted),
        )]));
    } else {
        for (i, grant) in vm.links().iter().enumerate() {
            let selected = i == vm.manage_selected();
            let marker = if selected { "▶ " } else { "  " };
            let expiry = match grant.expires_at {
                Some(ts) => format!("expires {ts}"),
                None => "no expiry".to_string(),
            };
            lines.push(Line::from(vec![Span::styled(
                format!(
                    "{marker}{} {} {} {}",
                    grant.id,
                    grant.mode.as_str(),
                    scope_label(grant.scope),
                    expiry
                ),
                field_style(theme, selected),
            )]));
        }
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
}
