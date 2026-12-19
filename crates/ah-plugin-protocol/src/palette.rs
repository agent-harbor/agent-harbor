// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Palette parity for plugin TUI frames (`specs/Design-System/UI-Kit.md`
//! § "`ah-tui-kit`: the TUI side", Palette parity).
//!
//! A plugin's `renderTui` paints with the 16 ANSI colour indices only (the
//! `ah-tui-kit` tones, `specs/TUI-Color-Theme.md` TCT-AREQ2). The TUI's
//! compositor draws those indices in its own theme's roles, so a plugin's
//! "success" cell is the theme's success colour under every theme:
//!
//! - at the `truecolor` rung each index takes its role's colour;
//! - at `256` that colour reduced to the xterm 256-colour palette;
//! - at `16` the index passes through (the terminal's palette draws it);
//! - at `none` no cell carries a colour; the attributes stay (TCT-AREQ4).
//!
//! The TUI tells the plugin its rung and glyph set with the `theme`
//! contribution event, whose value is [`PluginTheme`].

use ratatui::style::Color;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::messages::{ContributionEventParams, EventPayload};

/// A rung of the TUI's colour fallback ladder (`specs/TUI-Color-Theme.md`
/// TCT-AREQ4), as the `theme` event names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ColorDepth {
    /// 24-bit colour: the theme's own colours.
    #[serde(rename = "truecolor")]
    TrueColor,
    /// The theme reduced to the xterm 256-colour palette.
    #[serde(rename = "256")]
    Ansi256,
    /// The terminal's own 16 colours.
    #[serde(rename = "16")]
    Ansi16,
    /// No colour at all: shape and attributes carry every state.
    #[serde(rename = "none")]
    None,
}

/// The glyph set the TUI draws with (TCT-AREQ4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Glyphs {
    Unicode,
    Ascii,
}

/// Whether the theme is dark or light.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeBase {
    Dark,
    Light,
}

impl ThemeBase {
    /// The base a theme name such as `contribution/open`'s `theme` names:
    /// `light` is light, anything else dark.
    pub fn from_name(name: &str) -> Self {
        if name.trim().eq_ignore_ascii_case("light") {
            Self::Light
        } else {
            Self::Dark
        }
    }

    /// `"dark"` or `"light"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
        }
    }
}

/// The value of the `theme` contribution event the TUI sends a panel:
/// `{ base, depth, glyphs }`, so `ah-tui-kit` picks ASCII glyphs when asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PluginTheme {
    pub base: ThemeBase,
    pub depth: ColorDepth,
    pub glyphs: Glyphs,
}

impl PluginTheme {
    /// The `theme` event's value as JSON.
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    /// The `contribution/event` telling `contribution_id` this theme
    /// (`type: "theme"`, `name: "theme"`, `value: { base, depth, glyphs }`).
    pub fn event(&self, contribution_id: impl Into<String>) -> ContributionEventParams {
        ContributionEventParams {
            contribution_id: contribution_id.into(),
            surface: "tui".to_string(),
            event: EventPayload {
                event_type: "theme".to_string(),
                name: Some("theme".to_string()),
                value: Some(self.to_value()),
                extra: Map::new(),
            },
            extra: Map::new(),
        }
    }
}

/// How the compositor draws the colours of a plugin frame: the rung, and the
/// theme colour each of the 16 ANSI indices stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FramePalette {
    /// The rung the TUI draws at.
    pub depth: ColorDepth,
    /// The colour a foreground of index `i` (0-15) is drawn in.
    pub fg: [Color; 16],
    /// The colour a background of index `i` (0-15) is drawn in.
    pub bg: [Color; 16],
    /// The colour of the terminal-default foreground (the theme's text).
    pub default_fg: Color,
}

impl FramePalette {
    /// A palette that draws `fg`/`bg` (the same table for both) at `depth`.
    pub fn new(depth: ColorDepth, fg: [Color; 16], bg: [Color; 16], default_fg: Color) -> Self {
        Self {
            depth,
            fg,
            bg,
            default_fg,
        }
    }

    /// The colour a parsed foreground is drawn in.
    pub fn map_fg(&self, color: vt100::Color) -> Color {
        match color {
            vt100::Color::Default => self.at_depth(self.default_fg, Color::Reset),
            other => self.map_color(other, &self.fg),
        }
    }

    /// The colour a parsed background is drawn in; `default_bg` is the box's
    /// theme background, used for the terminal-default background.
    pub fn map_bg(&self, color: vt100::Color, default_bg: Color) -> Color {
        match color {
            vt100::Color::Default => self.at_depth(default_bg, default_bg),
            other => self.map_color(other, &self.bg),
        }
    }

    /// The box background at this rung (none: no colour).
    pub fn background(&self, default_bg: Color) -> Color {
        self.at_depth(default_bg, default_bg)
    }

    fn map_color(&self, color: vt100::Color, table: &[Color; 16]) -> Color {
        match (self.depth, color) {
            (ColorDepth::None, _) => Color::Reset,
            (ColorDepth::Ansi16, vt100::Color::Idx(i)) => Color::Indexed(i),
            (ColorDepth::Ansi16, vt100::Color::Rgb(r, g, b)) => Color::Rgb(r, g, b),
            (_, vt100::Color::Idx(i)) if i < 16 => reduce(self.depth, table[usize::from(i)]),
            (_, vt100::Color::Idx(i)) => Color::Indexed(i),
            (_, vt100::Color::Rgb(r, g, b)) => reduce(self.depth, Color::Rgb(r, g, b)),
            (_, vt100::Color::Default) => Color::Reset,
        }
    }

    /// A theme colour at this rung; `at_16` is what the `16` rung draws.
    fn at_depth(&self, color: Color, at_16: Color) -> Color {
        match self.depth {
            ColorDepth::None => Color::Reset,
            ColorDepth::Ansi16 => at_16,
            depth => reduce(depth, color),
        }
    }
}

/// `color` at `depth`: an RGB colour becomes its nearest xterm 256-colour
/// index at the `256` rung; every other colour is kept.
fn reduce(depth: ColorDepth, color: Color) -> Color {
    match (depth, color) {
        (ColorDepth::Ansi256, Color::Rgb(r, g, b)) => Color::Indexed(rgb_to_xterm256(r, g, b)),
        (_, c) => c,
    }
}

/// The xterm 256-colour palette's six cube levels.
const CUBE_LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];

/// The nearest xterm 256-colour index (16-255) to an RGB colour: the nearest
/// of the 6x6x6 cube (16-231) and of the 24-step grey ramp (232-255,
/// `8 + 10 * n`), by squared distance. The 16 system colours are never
/// chosen, since the terminal's palette may redefine them.
/// <https://en.wikipedia.org/wiki/ANSI_escape_code#8-bit>
pub fn rgb_to_xterm256(r: u8, g: u8, b: u8) -> u8 {
    let nearest_level = |v: u8| -> usize {
        CUBE_LEVELS
            .iter()
            .enumerate()
            .min_by_key(|(_, level)| (i32::from(**level) - i32::from(v)).abs())
            .map(|(i, _)| i)
            .unwrap_or(0)
    };
    let dist = |a: (u8, u8, u8)| -> i32 {
        let d = |x: u8, y: u8| (i32::from(x) - i32::from(y)).pow(2);
        d(a.0, r) + d(a.1, g) + d(a.2, b)
    };
    let (ri, gi, bi) = (nearest_level(r), nearest_level(g), nearest_level(b));
    let cube = (CUBE_LEVELS[ri], CUBE_LEVELS[gi], CUBE_LEVELS[bi]);
    let cube_index = 16 + 36 * ri + 6 * gi + bi;

    let mean = (u32::from(r) + u32::from(g) + u32::from(b)) / 3;
    let step = (mean.saturating_sub(8) + 5) / 10;
    let grey_step = step.min(23);
    let grey_value = (8 + 10 * grey_step) as u8;
    let grey_index = 232 + grey_step as usize;

    let chosen = if dist((grey_value, grey_value, grey_value)) < dist(cube) {
        grey_index
    } else {
        cube_index
    };
    chosen as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb_to_xterm256_hits_cube_and_grey_entries() {
        assert_eq!(rgb_to_xterm256(0, 0, 0), 16);
        assert_eq!(rgb_to_xterm256(255, 255, 255), 231);
        assert_eq!(rgb_to_xterm256(255, 0, 0), 196);
        assert_eq!(rgb_to_xterm256(0, 255, 0), 46);
        assert_eq!(rgb_to_xterm256(0, 0, 255), 21);
        assert_eq!(rgb_to_xterm256(95, 135, 175), 16 + 36 + 6 * 2 + 3);
        // Greys between cube levels go to the ramp.
        assert_eq!(rgb_to_xterm256(128, 128, 128), 244);
        assert_eq!(rgb_to_xterm256(8, 8, 8), 232);
        assert_eq!(rgb_to_xterm256(238, 238, 238), 255);
        // Never a system colour.
        for v in [0u8, 1, 50, 127, 200, 254, 255] {
            assert!(rgb_to_xterm256(v, v / 2, 255 - v) >= 16);
        }
    }

    #[test]
    fn plugin_theme_event_has_the_documented_shape() {
        let theme = PluginTheme {
            base: ThemeBase::Light,
            depth: ColorDepth::Ansi256,
            glyphs: Glyphs::Ascii,
        };
        let ev = theme.event("p:c");
        assert_eq!(ev.contribution_id, "p:c");
        assert_eq!(ev.surface, "tui");
        assert_eq!(ev.event.event_type, "theme");
        assert_eq!(ev.event.name.as_deref(), Some("theme"));
        assert_eq!(
            ev.event.value,
            Some(serde_json::json!({ "base": "light", "depth": "256", "glyphs": "ascii" }))
        );
        for (depth, name) in [
            (ColorDepth::TrueColor, "truecolor"),
            (ColorDepth::Ansi256, "256"),
            (ColorDepth::Ansi16, "16"),
            (ColorDepth::None, "none"),
        ] {
            assert_eq!(
                serde_json::to_value(depth).unwrap(),
                Value::String(name.into())
            );
        }
        let back: PluginTheme = serde_json::from_value(theme.to_value()).unwrap();
        assert_eq!(back, theme);
    }

    fn palette(depth: ColorDepth) -> FramePalette {
        let mut table = [Color::Rgb(1, 1, 1); 16];
        table[2] = Color::Rgb(95, 168, 60);
        FramePalette::new(depth, table, table, Color::Rgb(238, 232, 213))
    }

    #[test]
    fn each_rung_maps_index_rgb_and_default_colours() {
        let green = vt100::Color::Idx(2);
        let rgb = vt100::Color::Rgb(255, 0, 0);
        let p = palette(ColorDepth::TrueColor);
        assert_eq!(p.map_fg(green), Color::Rgb(95, 168, 60));
        assert_eq!(p.map_fg(rgb), Color::Rgb(255, 0, 0));
        assert_eq!(p.map_fg(vt100::Color::Idx(100)), Color::Indexed(100));
        assert_eq!(p.map_fg(vt100::Color::Default), Color::Rgb(238, 232, 213));
        assert_eq!(
            p.map_bg(vt100::Color::Default, Color::Rgb(0, 33, 43)),
            Color::Rgb(0, 33, 43)
        );

        let p = palette(ColorDepth::Ansi256);
        assert_eq!(
            p.map_fg(green),
            Color::Indexed(rgb_to_xterm256(95, 168, 60))
        );
        assert_eq!(p.map_fg(rgb), Color::Indexed(196));
        assert_eq!(
            p.map_bg(vt100::Color::Default, Color::Rgb(0, 0, 0)),
            Color::Indexed(16)
        );

        let p = palette(ColorDepth::Ansi16);
        assert_eq!(p.map_fg(green), Color::Indexed(2));
        assert_eq!(p.map_fg(vt100::Color::Default), Color::Reset);
        assert_eq!(p.map_bg(vt100::Color::Default, Color::Reset), Color::Reset);

        let p = palette(ColorDepth::None);
        for c in [green, rgb, vt100::Color::Idx(100), vt100::Color::Default] {
            assert_eq!(p.map_fg(c), Color::Reset);
            assert_eq!(p.map_bg(c, Color::Rgb(0, 33, 43)), Color::Reset);
        }
        assert_eq!(p.background(Color::Rgb(0, 33, 43)), Color::Reset);
    }
}
