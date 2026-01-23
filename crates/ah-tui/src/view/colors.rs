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

/// Blend the primary color with the surface background to produce a
/// softer selection highlight that keeps text readable.
///
/// This approximates a 35% overlay of `primary` on top of `surface`
/// for RGB colors and falls back to `primary` for named colors.
pub fn blended_selection_bg(primary: Color, surface: Color) -> Color {
    match (primary, surface) {
        (Color::Rgb(pr, pg, pb), Color::Rgb(sr, sg, sb)) => {
            // Simple integer blend: mix = primary * 0.35 + surface * 0.65
            let mix = |p: u8, s: u8| -> u8 {
                let p = p as u16;
                let s = s as u16;
                let value = (p * 35 + s * 65) / 100;
                value.min(255) as u8
            };

            Color::Rgb(mix(pr, sr), mix(pg, sg), mix(pb, sb))
        }
        _ => primary,
    }
}
