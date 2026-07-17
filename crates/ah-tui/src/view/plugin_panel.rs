// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Compositing an experimental plugin's TUI frame into a host-allocated `Rect`.
//!
//! Agent Harbor owns the ratatui layout and allocates each plugin contribution a
//! `Rect`; the plugin renders the box content as an ANSI terminal frame. This
//! module runs a VT parser over that frame (via
//! [`ah_plugin_protocol::compositor`]) and blits the resulting screen grid into
//! the `Rect`, clipped to the box. Everything here is gated behind
//! `experimental.plugins`: when the framework is disabled the compositor is a
//! no-op and no plugin content is ever drawn.
//!
//! See `specs/Public/Plugin-Framework.md`.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;

/// Composite a plugin's ANSI terminal frame into `area` of `buf`.
///
/// When `enabled` is false (the default product), this draws nothing — the
/// plugin surface is never exposed. When true, the ANSI frame is VT-parsed into a
/// virtual terminal sized to `area` and composited into the box; a plugin can
/// never draw outside its `Rect`.
pub fn composite_plugin_tui_frame(
    enabled: bool,
    ansi: &[u8],
    area: Rect,
    buf: &mut Buffer,
    default_bg: Color,
) {
    if !enabled {
        return;
    }
    ah_plugin_protocol::compositor::composite_ansi_into_rect(ansi, area, buf, default_bg);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn esc(s: &str) -> Vec<u8> {
        s.replace('~', "\u{1b}").into_bytes()
    }

    #[test]
    fn disabled_flag_draws_nothing() {
        let area = Rect::new(0, 0, 20, 3);
        let mut buf = Buffer::empty(area);
        composite_plugin_tui_frame(
            false,
            &esc("~[1mHello~[0m Panel"),
            area,
            &mut buf,
            Color::Reset,
        );
        // Buffer remains blank because the framework is gated off.
        assert_eq!(buf[(0, 0)].symbol(), " ");
        assert_eq!(buf[(4, 0)].symbol(), " ");
    }

    #[test]
    fn enabled_flag_composites_ansi_into_rect() {
        let area = Rect::new(0, 0, 20, 3);
        let mut buf = Buffer::empty(area);
        composite_plugin_tui_frame(
            true,
            &esc("~[1mHello~[0m Panel"),
            area,
            &mut buf,
            Color::Reset,
        );

        let row0: String = (0..11).map(|c| buf[(c, 0)].symbol().to_string()).collect();
        assert_eq!(row0, "Hello Panel");
        // "Hello" is bold; the space after it is not.
        assert!(buf[(0, 0)].modifier.contains(ratatui::style::Modifier::BOLD));
        assert!(!buf[(5, 0)].modifier.contains(ratatui::style::Modifier::BOLD));
    }
}
