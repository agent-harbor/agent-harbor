// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared dashboard rendering helpers for integration tests.
//!
//! Provides a single source of truth for rendering the full dashboard into a
//! [`ratatui::buffer::Buffer`], avoiding duplication across snapshot, hit-zone,
//! and soak test files.

use ah_tui::theme::Theme;
use ah_tui::view::{HitTestRegistry, ViewCache, render};
use ah_tui::view_model::{MouseAction, ViewModel};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;

/// Standard viewport dimensions exercised by rendering tests.
/// Each tuple is `(width, height)`.
#[allow(dead_code)]
pub const DASHBOARD_VIEWPORTS: &[(u16, u16)] = &[(80, 24), (100, 28), (120, 32)];

/// Render the dashboard into a [`Buffer`] using a fresh [`ViewCache`].
///
/// This is the simplest form: every call creates a new cache and hit registry,
/// which mirrors the first frame of a fresh TUI session.
#[allow(dead_code)]
pub fn render_dashboard_buffer(
    view_model: &mut ViewModel,
    width: u16,
    height: u16,
    theme: &Theme,
) -> Buffer {
    let mut cache = ViewCache::default();
    render_dashboard_buffer_with_cache(view_model, width, height, theme, &mut cache)
}

/// Render the dashboard into a [`Buffer`], reusing an existing [`ViewCache`].
///
/// Callers that render multiple times in sequence (e.g. soak tests) should
/// pass the **same** cache across renders to match the real event-loop
/// behaviour where cached widget state accumulates.
#[allow(dead_code)]
pub fn render_dashboard_buffer_with_cache(
    view_model: &mut ViewModel,
    width: u16,
    height: u16,
    theme: &Theme,
    cache: &mut ViewCache,
) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
    let mut hits = HitTestRegistry::<MouseAction>::new();

    terminal
        .draw(|f| render(f, view_model, cache, &mut hits, theme))
        .expect("render");

    terminal.backend().buffer().clone()
}

/// Wrap the buffer contents in a Unicode box-drawing frame for human-readable
/// snapshot output. Each cell is reduced to its first `char`.
#[allow(dead_code)]
pub fn framed_ascii(buffer: &Buffer) -> String {
    let w = buffer.area().width as usize;
    let h = buffer.area().height as usize;
    let mut ascii = String::new();
    ascii.push('\u{2554}'); // '╔'
    ascii.push_str(&"\u{2550}".repeat(w)); // '═'
    ascii.push('\u{2557}'); // '╗'
    ascii.push('\n');
    for y in 0..h {
        ascii.push('\u{2551}'); // '║'
        for x in 0..w {
            let cell = buffer.cell((x as u16, y as u16)).expect("cell in bounds");
            ascii.push(cell.symbol().chars().next().unwrap_or(' '));
        }
        ascii.push('\u{2551}'); // '║'
        ascii.push('\n');
    }
    ascii.push('\u{255a}'); // '╚'
    ascii.push_str(&"\u{2550}".repeat(w)); // '═'
    ascii.push('\u{255d}'); // '╝'
    ascii
}
