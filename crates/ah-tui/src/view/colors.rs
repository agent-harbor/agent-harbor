// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Color manipulation utilities for UI rendering

use ratatui::style::Color;

/// Brightens a color by converting to a lighter variant
///
/// For named colors, this maps to their "Light" variants (e.g., Red -> LightRed).
/// For RGB colors, this increases brightness by approximately 40%.
///
/// # Examples
///
/// ```ignore
/// use ratatui::style::Color;
/// use ah_tui::view::colors::brighten_color;
///
/// let bright_red = brighten_color(Color::Red);
/// assert_eq!(bright_red, Color::LightRed);
/// ```
pub fn brighten_color(color: Color) -> Color {
    match color {
        Color::Black => Color::Gray,
        Color::Red => Color::LightRed,
        Color::Green => Color::LightGreen,
        Color::Yellow => Color::LightYellow,
        Color::Blue => Color::LightBlue,
        Color::Magenta => Color::LightMagenta,
        Color::Cyan => Color::LightCyan,
        Color::Gray => Color::White,
        Color::DarkGray => Color::Gray,
        Color::White => Color::White,
        Color::Rgb(r, g, b) => {
            // Increase brightness by ~40% while avoiding overflow
            let brighten = |c: u8| -> u8 {
                let brightened = (c as u16 * 140) / 100;
                brightened.min(255) as u8
            };
            Color::Rgb(brighten(r), brighten(g), brighten(b))
        }
        // For indexed and already-light colors, return as-is
        other => other,
    }
}
