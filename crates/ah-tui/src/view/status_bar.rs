// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unified session-viewer status bar (footer) shared by the native
//! `SessionViewer` view (`view/session_viewer.rs`) and the Agent Activity view
//! (`view/agent_session_view.rs`).
//!
//! Both views render the *identical* spine so the footer is stable across a
//! runtime UI switch (Session-Viewer-UI-Extensions M2):
//!
//! ```text
//!  ⛨ N halts prevented • ◳ N changes recorded · S MB          Context: N%   <slot>
//! ```
//!
//! - **Left-docked** — the session-health indicators
//!   ([`SessionIndicatorsViewModel`]): prevented-halts and recorded-changes+disk.
//! - **Right-docked** — the live `Context: N%` token-usage metric, then the
//!   switch-affordance *slot* (the clickable "Switch to <Agent> TUI" label, the
//!   passive ` <Agent> (ACP) ` label, or nothing).
//!
//! View-specific overlays that replace this base state (the native
//! exit-confirmation prompt, the Activity search footer, the fork tooltip) are
//! handled by the callers; this module renders the default/base bar only.
//!
//! The vi-style `EDITING`/`SEARCH`/`NORMAL` mode text and the inline shortcut
//! chips (`F1 Dashboard  F2 Context  Alt+↑↓ Select  Ctrl+↑↓ Fork`) were removed
//! from the bar; the shortcuts now live in the `?` help modal.

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::theme::Theme;
use crate::view_model::session_indicators::SessionIndicatorsViewModel;

/// Single-column gutter kept on both edges of the footer (matches the Agent
/// Activity view's `CONTENT_MARGIN_X`).
pub const FOOTER_MARGIN_X: u16 = 1;

/// Threshold-based color for the `Context: N%` figure, shared with the context
/// sidebar's usage line:
/// - `< 80%` → normal text; `80–94%` → warning; `>= 95%` → error.
pub fn context_color(pct: u8, theme: &Theme) -> Color {
    if pct >= 95 {
        theme.error
    } else if pct >= 80 {
        theme.warning
    } else {
        theme.text
    }
}

/// Render the unified footer spine into `area`.
///
/// Draws the left health group and the right `Context: N%` + affordance slot,
/// reserving the slot's width up-front so the health/context text never overlaps
/// it. A conditional scroll indicator (from `indicators.scroll`) is docked just
/// left of `Context: N%`.
///
/// Returns the slot [`Rect`] **only when it is clickable** (the interactive
/// switch affordance), so the caller can register its view-specific `SwitchUi`
/// hit zone. The passive ACP label is drawn but returns `None` (no hit zone),
/// exactly as before.
pub fn render_unified_status_bar(
    frame: &mut Frame<'_>,
    area: Rect,
    theme: &Theme,
    indicators: &SessionIndicatorsViewModel,
    context_percent: Option<u8>,
    slot_label: &str,
    slot_clickable: bool,
) -> Option<Rect> {
    let margin = FOOTER_MARGIN_X;

    // Reserve the right-docked affordance slot (switch label / passive ACP
    // label). Its width plus a one-column gutter is carved off the far-right
    // edge before the spine is laid out.
    let mut footer_area = area;
    let slot_width = slot_label.chars().count() as u16;
    let slot_rect = if !slot_label.is_empty() && footer_area.width > slot_width + margin + 1 {
        let rect = Rect {
            x: footer_area.x + footer_area.width - slot_width - margin,
            y: footer_area.y,
            width: slot_width,
            height: 1,
        };
        footer_area.width -= slot_width + margin;
        Some(rect)
    } else {
        None
    };

    let inner = footer_area.width as usize;

    // Left health group: ⛨ halts • ◳ changes · disk.
    let halts_color = if indicators.halts_prevented > 0 {
        theme.success
    } else {
        theme.muted
    };
    let bullet = " \u{2022} ";
    let left: Vec<Span> = vec![
        Span::raw(" ".repeat(margin as usize)),
        Span::styled(indicators.halts_label(), Style::default().fg(halts_color)),
        Span::styled(bullet.to_string(), Style::default().fg(theme.border)),
        Span::styled(indicators.changes_label(), Style::default().fg(theme.text)),
    ];
    let left_width = Line::from(left.clone()).width();

    // Right group: optional scroll indicator, then Context: N%.
    let mut right: Vec<Span> = Vec::new();
    if let Some(scroll) = indicators.scroll {
        right.push(Span::styled(
            scroll.label(),
            Style::default().fg(theme.muted),
        ));
        right.push(Span::raw("   "));
    }
    if let Some(pct) = context_percent {
        right.push(Span::styled(
            format!("Context: {pct}%"),
            Style::default().fg(context_color(pct, theme)),
        ));
    }
    let right_width = Line::from(right.clone()).width();

    // Flexible spacer right-aligns the right group, leaving a trailing gutter.
    let content = left_width + right_width + margin as usize;
    let spacer = inner.saturating_sub(content).max(1);

    let mut spans = left;
    spans.push(Span::raw(" ".repeat(spacer)));
    spans.extend(right);
    spans.push(Span::raw(" ".repeat(margin as usize)));

    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.bg)),
        footer_area,
    );

    // Draw the affordance slot. The interactive switch affordance uses the accent
    // color; the passive ACP label is muted so it reads as informational.
    if let Some(rect) = slot_rect {
        let style = if slot_clickable {
            Style::default().fg(theme.accent).bg(theme.bg)
        } else {
            Style::default().fg(theme.muted).bg(theme.bg)
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(slot_label.to_string(), style))),
            rect,
        );
    }

    // Only the interactive switch affordance registers a hit zone.
    if slot_clickable { slot_rect } else { None }
}
