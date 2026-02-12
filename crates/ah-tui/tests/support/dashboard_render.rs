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
///
/// Includes real-world sizes observed in production dashboards:
/// - `(160, 40)` – common 1080p tmux split
/// - `(188, 45)` – full 4K tmux pane (the live dashboard size that exposed artifacts)
#[allow(dead_code)]
pub const DASHBOARD_VIEWPORTS: &[(u16, u16)] =
    &[(80, 24), (100, 28), (120, 32), (160, 40), (188, 45)];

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

/// A persistent terminal wrapper that keeps its internal double-buffer across
/// multiple `draw()` calls, exercising ratatui's diff mechanism.
///
/// The real dashboard event loop uses a single `Terminal` for its entire
/// lifetime — every `draw()` after the first only re-sends cells that changed
/// between frames.  Creating a fresh `Terminal` per render (as the simpler
/// helpers above do) bypasses this diff logic entirely, so bugs where stale
/// cells survive a partial frame update are invisible.
///
/// Use [`PersistentTerminal::draw`] to render, and [`PersistentTerminal::buffer`]
/// to obtain the current buffer for invariant checks.
#[allow(dead_code)]
pub struct PersistentTerminal {
    terminal: Terminal<TestBackend>,
    cache: ViewCache,
}

#[allow(dead_code)]
impl PersistentTerminal {
    /// Create a new persistent terminal with the given viewport dimensions.
    pub fn new(width: u16, height: u16) -> Self {
        let terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
        Self {
            terminal,
            cache: ViewCache::default(),
        }
    }

    /// Draw the dashboard into the persistent terminal, exercising the
    /// buffer diff path on all calls after the first.
    pub fn draw(&mut self, view_model: &mut ViewModel, theme: &Theme) {
        let cache = &mut self.cache;
        let mut hits = HitTestRegistry::<MouseAction>::new();
        self.terminal
            .draw(|f| render(f, view_model, cache, &mut hits, theme))
            .expect("render");
    }

    /// Return a snapshot of the current terminal buffer.
    pub fn buffer(&self) -> Buffer {
        self.terminal.backend().buffer().clone()
    }

    /// Return the viewport width.
    pub fn width(&self) -> u16 {
        self.terminal.size().expect("size").width
    }

    /// Return the viewport height.
    pub fn height(&self) -> u16 {
        self.terminal.size().expect("size").height
    }

    /// Clear the terminal's internal diff buffers so the next `draw()` call
    /// performs a full redraw instead of a differential update.
    ///
    /// This is necessary when the rendering theme changes between frames:
    /// ratatui's diff algorithm compares cells (symbol + style) between the
    /// previous and current buffers.  Border symbols like "│" remain identical
    /// across themes but their styles differ.  Without clearing, the diff may
    /// skip these style-only changes, leaving stale cells in the `TestBackend`
    /// buffer and causing border-integrity assertion failures.
    pub fn clear(&mut self) {
        self.terminal.clear().expect("clear");
    }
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
