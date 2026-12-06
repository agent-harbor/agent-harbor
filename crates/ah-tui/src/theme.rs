// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared TUI theme definition and loading helpers.
//!
//! The theme maps semantic color roles (see specs/TUI-Color-Theme.md)
//! to concrete Ratatui colors. All view modules should receive a `Theme`
//! instance that is resolved once from configuration to avoid ad-hoc defaults.

use crate::tui_config::TuiConfig;
use ratatui::{
    prelude::Stylize,
    style::{Color, Modifier, Style},
};
use serde::Deserialize;
use std::collections::HashMap;
use std::{fs, path::Path};
use thiserror::Error;

/// Errors while loading or parsing custom theme definitions.
#[derive(Debug, Error)]
pub enum ThemeLoadError {
    #[error("failed to read theme file {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to parse theme file {path}: {source}")]
    ParseToml {
        path: String,
        #[source]
        source: toml::de::Error,
    },
    #[error("invalid color for field '{field}': {details}")]
    InvalidColor { field: String, details: String },
    #[error(
        "unknown theme {name:?}: name a bundled theme (catppuccin-mocha, solarized-dark, \
         solarized-light, high-contrast, terminal, terminal-dark, terminal-light) or a TOML file"
    )]
    UnknownTheme { name: String },
}

/// A single frame of a spinner animation
#[derive(Debug, Clone, PartialEq)]
pub struct SpinnerFrame {
    pub text: String,
    pub duration: Option<u64>,
}

/// A complete spinner definition ready for rendering
#[derive(Debug, Clone, PartialEq)]
pub struct Spinner {
    pub frames: Vec<SpinnerFrame>,
    pub interval: u64,
    pub color: Color,
}

impl Spinner {
    /// Calculate the maximum visual width of the spinner across all frames.
    /// This ignores ANSI codes and inline color tags.
    pub fn max_width(&self) -> usize {
        self.frames
            .iter()
            .map(|f| visual_len(&strip_color_tags(&f.text)))
            .max()
            .unwrap_or(0)
    }

    /// Get the current frame based on the elapsed time since the spinner started.
    pub fn current_frame(&self, elapsed: std::time::Duration) -> &SpinnerFrame {
        if self.frames.is_empty() {
            // Should not happen for a valid spinner, but handle gracefully
            static EMPTY_FRAME: SpinnerFrame = SpinnerFrame {
                text: String::new(),
                duration: None,
            };
            return &EMPTY_FRAME;
        }

        let elapsed_ms = elapsed.as_millis() as u64;
        let mut current_time = 0;

        // Calculate total cycle duration
        let total_duration: u64 =
            self.frames.iter().map(|f| f.duration.unwrap_or(self.interval)).sum();

        if total_duration == 0 {
            return &self.frames[0];
        }

        let cycle_time = elapsed_ms % total_duration;

        for frame in &self.frames {
            let duration = frame.duration.unwrap_or(self.interval);
            if current_time + duration > cycle_time {
                return frame;
            }
            current_time += duration;
        }

        // Fallback to last frame (shouldn't be reached due to modulo)
        self.frames.last().unwrap()
    }
}

// Helper to strip inline color tags like {error}
fn strip_color_tags(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '{' {
            // fast forward to '}'
            for inner in chars.by_ref() {
                if inner == '}' {
                    break;
                }
            }
        } else {
            output.push(c);
        }
    }
    output
}

// Simple visual length (char count for now, could use unicode-width)
fn visual_len(s: &str) -> usize {
    s.chars().count()
}

/// Charm-inspired theme with cohesive colors and styling
#[derive(Debug, Clone)]
pub struct Theme {
    pub bg: Color,
    pub surface: Color,
    /// The selected card's band (`specs/Agent-Activity-TUI-PRD.md` AAT-AREQ1).
    pub surface_selected: Color,
    /// Chips, the Hero Card, the docked bars.
    pub surface_raised: Color,
    /// A card that blocks on the user (an agent question).
    pub surface_attention: Color,
    pub text: Color,
    pub muted: Color,
    pub primary: Color,
    pub accent: Color,
    pub success: Color,
    pub warning: Color,
    pub error: Color,
    pub border: Color,
    pub border_focused: Color,

    // Extended fields from TUI-Color-Theme.md
    pub dim_text: Color,
    pub dim_border: Color,
    pub dim_error: Color,
    pub code_bg: Color,
    pub code_header_bg: Color,
    pub command_bg: Color,
    pub output_bg: Color,
    pub tooltip_bg: Color,
    pub tooltip_text: Color,
    pub gutter_stderr_bg: Color,
    pub gutter_stderr_fg: Color,

    // Shadow color for modal overlays
    pub shadow: Color,

    // Diff visualization colors (M4)
    // Background colors for entire diff lines
    pub diff_add_bg: Color,    // Background for added lines (+)
    pub diff_remove_bg: Color, // Background for removed lines (-)
    // Highlight colors for changed characters within diff lines (brighter versions)
    pub diff_add_hl: Color,    // Highlight for changed chars in added lines
    pub diff_remove_hl: Color, // Highlight for changed chars in removed lines

    // Search highlighting colors (M11)
    // Used to highlight matching text in cards when search is active
    pub search_match_bg: Color,         // Background for matching text
    pub search_match_fg: Color,         // Foreground for matching text
    pub search_current_match_bg: Color, // Background for current/focused match
    pub search_current_match_fg: Color, // Foreground for current/focused match

    // Brand logo colors — the cyan-blue gradient used for the ASCII/image logo.
    // These are the 12 circle colors in the diamond pattern, numbered top-to-bottom,
    // left-to-right. See specs/Brand-Style-Guide.md for the full logo spec.
    pub logo_gradient: [Color; 12],
    /// Near-white color used for the "agent harbor" text next to the logo diamond.
    pub logo_text: Color,
    /// Character used for the logo diamond dots.
    ///
    /// Defaults to `"⬤"` (U+2B24, BLACK LARGE CIRCLE) which renders well on most
    /// terminals. Kitty renders this glyph with incorrect width, so production
    /// code detects kitty and overrides to `"●"` (U+25CF, BLACK CIRCLE) via
    /// [`Theme::apply_terminal_quirks`].
    ///
    /// Tests always use the default `"⬤"` because `Theme::default()` never reads
    /// environment variables — this keeps snapshot output deterministic regardless
    /// of which terminal the developer uses to run tests.
    pub logo_dot: &'static str,

    // Spinners
    pub spinners: HashMap<String, Spinner>,

    /// Whether this theme paints only with the terminal's own palette
    /// (`terminal`, `specs/TUI-Color-Theme.md` TCT-AREQ2): every role is an
    /// ANSI index 0-15 or the default colours, and the dim roles are
    /// [`TERMINAL_DIM`], which [`Theme::finish_frame`] turns into the default
    /// foreground with the dim attribute.
    pub terminal_palette: bool,

    /// How the Agent Activity view draws its cards
    /// (`specs/Agent-Activity-TUI-PRD.md` AAT-AREQ3): bands of background
    /// colour (the default) or outlined boxes.
    pub activity_card_style: ActivityCardStyle,
}

/// The Agent Activity view's card styles (AAT-AREQ3). Both show the same
/// information; the style decides only the chrome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActivityCardStyle {
    /// Cards are bands of background colour, separated by a row of the base
    /// colour; no box-drawing character (AAT-AREQ1).
    #[default]
    Bands,
    /// Each card is outlined by a rounded box on the base colour.
    Outlined,
}

impl ActivityCardStyle {
    /// The style a `[tui] activity-card-style` / `--card-style` value names.
    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim() {
            "bands" => Some(Self::Bands),
            "outlined" => Some(Self::Outlined),
            _ => None,
        }
    }
}

/// The colour the `terminal` themes give their dim roles (`muted`,
/// `dim_text`, `border`): a stand-in that [`Theme::finish_frame`] replaces
/// with the terminal's default foreground and the dim attribute, so the
/// 227 places that style text with `fg(theme.muted)` need no attribute of
/// their own. An index outside the 16 colours, so it is never a real role.
pub const TERMINAL_DIM: Color = Color::Indexed(244);

/// The bundled themes, by the names `[tui] theme` and `--theme` accept
/// (`specs/TUI-Color-Theme.md` TCT-AREQ1).
pub const BUNDLED_THEMES: &[&str] = &[
    "catppuccin-mocha",
    "solarized-dark",
    "solarized-light",
    "high-contrast",
    "terminal",
    "terminal-dark",
    "terminal-light",
];

/// Whether the terminal's background is dark or light: the mapping the
/// `terminal` theme uses (TCT-AREQ2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalBackground {
    Dark,
    Light,
}

/// How plain `terminal` learns the terminal's background (TCT-AREQ2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundProbe {
    /// Ask the terminal (OSC 11, a 100 ms wait), then `COLORFGBG`, else dark.
    Query,
    /// `COLORFGBG`, else dark: no query is written (`--frozen`, tests).
    Environment,
}

impl Default for Theme {
    fn default() -> Self {
        let mut spinners = HashMap::new();
        spinners.insert(
            "awaiting_confirmation".to_string(),
            Spinner {
                frames: vec!["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"]
                    .into_iter()
                    .map(|s| SpinnerFrame {
                        text: s.to_string(),
                        duration: None,
                    })
                    .collect(),
                interval: 80,
                color: Color::Rgb(153, 153, 153), // muted
            },
        );
        spinners.insert(
            "idle_pause".to_string(),
            Spinner {
                frames: vec![SpinnerFrame {
                    text: "⏸".to_string(),
                    duration: None,
                }],
                interval: 600,
                color: Color::Rgb(255, 165, 0), // warning
            },
        );

        Self {
            // Colors aligned with the Agent Harbor TUI dashboard mockup palette.
            bg: Color::Rgb(19, 18, 27),      // #13121b
            surface: Color::Rgb(30, 29, 46), // #1e1d2e
            surface_selected: Color::Rgb(0x2B, 0x2C, 0x40),
            surface_raised: Color::Rgb(0x31, 0x32, 0x44),
            surface_attention: Color::Rgb(0x2E, 0x26, 0x30),
            text: Color::Rgb(232, 232, 232),           // #e8e8e8
            muted: Color::Rgb(153, 153, 153),          // #999
            primary: Color::Rgb(121, 151, 220),        // #7997dc
            accent: Color::Rgb(136, 192, 208),         // #88c0d0
            success: Color::Rgb(0, 172, 72),           // #00ac48
            warning: Color::Rgb(255, 165, 0),          // #ffa500
            error: Color::Rgb(255, 77, 77),            // #ff4d4d
            border: Color::Rgb(42, 42, 42),            // #2a2a2a
            border_focused: Color::Rgb(136, 192, 208), // accent for focus

            dim_text: Color::Rgb(102, 102, 102), // #666
            dim_border: Color::Rgb(37, 36, 56),  // #252438
            dim_error: Color::Rgb(120, 50, 60),  // muted red

            code_bg: Color::Rgb(15, 14, 22),        // #0f0e16
            code_header_bg: Color::Rgb(30, 29, 46), // #1e1d2e
            command_bg: Color::Rgb(25, 24, 41),     // #191829
            output_bg: Color::Rgb(19, 18, 27),      // #13121b

            tooltip_bg: Color::Rgb(25, 24, 41),      // #191829
            tooltip_text: Color::Rgb(232, 232, 232), // #e8e8e8

            gutter_stderr_bg: Color::Rgb(255, 77, 77), // error
            gutter_stderr_fg: Color::Rgb(19, 18, 27),  // bg

            shadow: Color::Rgb(10, 10, 18), // subtle shadow

            // Diff visualization colors tuned for the darker palette.
            diff_add_bg: Color::Rgb(20, 60, 40),
            diff_remove_bg: Color::Rgb(70, 25, 35),
            diff_add_hl: Color::Rgb(35, 95, 60),
            diff_remove_hl: Color::Rgb(120, 40, 55),

            // Search highlighting colors
            search_match_bg: Color::Rgb(80, 70, 30),
            search_match_fg: Color::Rgb(232, 232, 232),
            search_current_match_bg: Color::Rgb(140, 110, 40),
            search_current_match_fg: Color::Rgb(19, 18, 27),

            // Brand logo gradient — cyan-blue diamond pattern
            // See specs/Brand-Style-Guide.md for position descriptions.
            logo_gradient: [
                Color::Rgb(118, 198, 250), // c1  - top
                Color::Rgb(117, 251, 246), // c2  - row 2 left
                Color::Rgb(129, 201, 250), // c3  - row 2 center
                Color::Rgb(148, 204, 249), // c4  - row 2 right
                Color::Rgb(105, 194, 249), // c5  - row 3 left
                Color::Rgb(121, 199, 249), // c6  - row 3 center-left
                Color::Rgb(163, 207, 250), // c7  - row 3 center-right
                Color::Rgb(187, 211, 250), // c8  - row 3 right
                Color::Rgb(134, 202, 249), // c9  - row 4 left
                Color::Rgb(155, 205, 250), // c10 - row 4 center
                Color::Rgb(180, 210, 250), // c11 - row 4 right
                Color::Rgb(171, 209, 250), // c12 - bottom
            ],
            logo_text: Color::Rgb(252, 255, 254), // near-white for "agent harbor" text
            logo_dot: "⬤", // U+2B24 — overridden to "●" for kitty via apply_terminal_quirks()

            spinners,
            terminal_palette: false,
            activity_card_style: ActivityCardStyle::Bands,
        }
    }
}

impl Theme {
    /// High-contrast palette tuned for accessibility (Tailwind-inspired).
    pub fn high_contrast() -> Self {
        // High contrast uses same spinners for now, but could override if needed
        let default = Self::default();
        Self {
            bg: Color::Rgb(3, 7, 18),                  // slate-950
            surface: Color::Rgb(15, 23, 42),           // slate-900
            surface_selected: Color::Rgb(30, 41, 59),  // slate-800
            surface_raised: Color::Rgb(51, 65, 85),    // slate-700
            surface_attention: Color::Rgb(69, 26, 3),  // amber-950
            text: Color::Rgb(226, 232, 240),           // slate-200
            muted: Color::Rgb(148, 163, 184),          // slate-400
            primary: Color::Rgb(59, 130, 246),         // blue-500
            accent: Color::Rgb(34, 197, 94),           // green-500
            success: Color::Rgb(34, 197, 94),          // green-500
            warning: Color::Rgb(249, 115, 22),         // orange-500
            error: Color::Rgb(239, 68, 68),            // red-500
            border: Color::Rgb(30, 41, 59),            // slate-800
            border_focused: Color::Rgb(59, 130, 246),  // blue-500
            dim_text: Color::Rgb(100, 116, 139),       // slate-500
            dim_border: Color::Rgb(51, 65, 85),        // slate-700
            dim_error: Color::Rgb(127, 29, 29),        // red-800
            code_bg: Color::Rgb(15, 23, 42),           // slate-900
            code_header_bg: Color::Rgb(30, 41, 59),    // slate-800
            command_bg: Color::Rgb(15, 23, 42),        // slate-900
            output_bg: Color::Rgb(3, 7, 18),           // slate-950
            tooltip_bg: Color::Rgb(30, 41, 59),        // slate-800
            tooltip_text: Color::Rgb(226, 232, 240),   // slate-200
            gutter_stderr_bg: Color::Rgb(239, 68, 68), // red-500
            gutter_stderr_fg: Color::Rgb(3, 7, 18),    // slate-950

            shadow: Color::Rgb(0, 0, 0), // black shadow for high contrast

            // Diff visualization colors for high contrast
            // Using Tailwind-inspired green and red with better contrast
            diff_add_bg: Color::Rgb(20, 83, 45),     // green-800
            diff_remove_bg: Color::Rgb(127, 29, 29), // red-800
            diff_add_hl: Color::Rgb(34, 197, 94),    // green-500 (brighter)
            diff_remove_hl: Color::Rgb(239, 68, 68), // red-500 (brighter)

            // Search highlighting colors for high contrast
            // Using bright yellow/amber for maximum visibility
            search_match_bg: Color::Rgb(161, 98, 7), // amber-600
            search_match_fg: Color::Rgb(3, 7, 18),   // slate-950 (dark for contrast)
            search_current_match_bg: Color::Rgb(245, 158, 11), // amber-400 (brighter)
            search_current_match_fg: Color::Rgb(3, 7, 18), // slate-950 (dark for contrast)

            // High contrast uses the same logo gradient (it's brand identity)
            logo_gradient: default.logo_gradient,
            logo_text: Color::Rgb(226, 232, 240), // slate-200 for consistency
            logo_dot: default.logo_dot,

            spinners: default.spinners,
            terminal_palette: false,
            activity_card_style: ActivityCardStyle::Bands,
        }
    }

    /// The Catppuccin Mocha theme, the default (`catppuccin-mocha`).
    pub fn catppuccin_mocha() -> Self {
        Self::default()
    }

    /// The WebUI's `solar-dark` theme (`solarized-dark`), from its tokens
    /// ([`SOLAR_DARK_TOKENS`], `specs/TUI-Color-Theme.md` TCT-AREQ1).
    pub fn solarized_dark() -> Self {
        Self::from_webui_tokens(SOLAR_DARK_TOKENS, TerminalBackground::Dark)
    }

    /// The WebUI's `solar-light` theme (`solarized-light`), from its tokens
    /// ([`SOLAR_LIGHT_TOKENS`]).
    pub fn solarized_light() -> Self {
        Self::from_webui_tokens(SOLAR_LIGHT_TOKENS, TerminalBackground::Light)
    }

    /// A theme from a WebUI theme's tokens: each role of [`WEBUI_TOKEN_ROLES`]
    /// takes its token's value, and the roles the WebUI has no token for are
    /// mixed from those (a dimmed role is its colour towards the page).
    fn from_webui_tokens(tokens: &[(&str, &str)], background: TerminalBackground) -> Self {
        let token = |name: &str| -> Color {
            let value = tokens
                .iter()
                .find(|(token, _)| *token == name)
                .map(|(_, value)| *value)
                .unwrap_or_else(|| panic!("the WebUI token table has no {name}"));
            parse_hex(value, name).unwrap_or_else(|error| panic!("{error}"))
        };
        let mut theme = Self::default();
        for (role, name) in WEBUI_TOKEN_ROLES {
            theme.set_role(role, token(name));
        }
        let base = theme.bg;
        let ink = match background {
            TerminalBackground::Dark => Color::Rgb(0, 0, 0),
            TerminalBackground::Light => Color::Rgb(0x58, 0x6e, 0x75),
        };
        theme.surface_attention = mix(token("--status-waiting"), theme.surface, 0.16);
        theme.dim_text = mix(theme.muted, base, 0.6);
        theme.dim_border = mix(theme.border, base, 0.5);
        theme.dim_error = mix(theme.error, base, 0.45);
        theme.code_header_bg = theme.surface_raised;
        theme.command_bg = theme.surface;
        theme.output_bg = base;
        theme.tooltip_bg = theme.surface_raised;
        theme.tooltip_text = theme.text;
        theme.gutter_stderr_bg = theme.error;
        theme.gutter_stderr_fg = base;
        theme.shadow = mix(ink, base, 0.4);
        theme.diff_add_bg = mix(theme.success, base, 0.2);
        theme.diff_remove_bg = mix(theme.error, base, 0.2);
        theme.diff_add_hl = mix(theme.success, base, 0.4);
        theme.diff_remove_hl = mix(theme.error, base, 0.4);
        theme.search_match_bg = mix(theme.warning, base, 0.35);
        theme.search_match_fg = theme.text;
        theme.search_current_match_bg = theme.warning;
        theme.search_current_match_fg = base;
        theme.logo_text = theme.text;
        theme.with_role_spinners()
    }

    /// The `terminal` theme with its dark or light mapping
    /// (`specs/TUI-Color-Theme.md` TCT-AREQ2): every role is an ANSI colour
    /// 0-15, the default colours ([`Color::Reset`]) or [`TERMINAL_DIM`].
    pub fn terminal(background: TerminalBackground) -> Self {
        let dark = background == TerminalBackground::Dark;
        let surface = if dark { Color::Black } else { Color::Gray };
        let raised = if dark { Color::DarkGray } else { Color::White };
        let mut theme = Self {
            bg: Color::Reset,
            surface,
            surface_selected: raised,
            surface_raised: raised,
            surface_attention: raised,
            text: Color::Reset,
            muted: TERMINAL_DIM,
            primary: Color::Blue,
            accent: Color::Green,
            success: Color::Green,
            warning: Color::Yellow,
            error: Color::Red,
            border: TERMINAL_DIM,
            border_focused: Color::Blue,
            // Text the reader reads stays the default foreground on a light
            // background, where the dim attribute is too faint; only the
            // secondary labels (`muted`) and the chrome are dim there.
            dim_text: if dark { TERMINAL_DIM } else { Color::Reset },
            dim_border: TERMINAL_DIM,
            dim_error: Color::Red,
            code_bg: Color::Reset,
            code_header_bg: surface,
            command_bg: Color::Reset,
            output_bg: Color::Reset,
            tooltip_bg: raised,
            tooltip_text: Color::Reset,
            gutter_stderr_bg: Color::Red,
            gutter_stderr_fg: Color::Black,
            shadow: if dark { Color::Black } else { Color::Gray },
            diff_add_bg: Color::Reset,
            diff_remove_bg: Color::Reset,
            diff_add_hl: Color::Green,
            diff_remove_hl: Color::Red,
            search_match_bg: Color::Yellow,
            search_match_fg: Color::Black,
            search_current_match_bg: Color::LightYellow,
            search_current_match_fg: Color::Black,
            logo_gradient: [
                Color::LightCyan,
                Color::Cyan,
                Color::LightCyan,
                Color::LightBlue,
                Color::Cyan,
                Color::LightCyan,
                Color::LightBlue,
                Color::Blue,
                Color::LightCyan,
                Color::LightBlue,
                Color::Blue,
                Color::LightBlue,
            ],
            logo_text: Color::Reset,
            logo_dot: "⬤",
            spinners: HashMap::new(),
            terminal_palette: true,
            activity_card_style: ActivityCardStyle::Bands,
        };
        theme.spinners = Self::default().spinners;
        theme.with_role_spinners()
    }

    /// The default spinners, coloured from this theme's roles rather than
    /// the default palette's.
    fn with_role_spinners(mut self) -> Self {
        if let Some(spinner) = self.spinners.get_mut("awaiting_confirmation") {
            spinner.color = self.muted;
        }
        if let Some(spinner) = self.spinners.get_mut("idle_pause") {
            spinner.color = self.warning;
        }
        self
    }

    /// Set one colour role by the name [`Theme::get_color`] reads.
    fn set_role(&mut self, role: &str, color: Color) {
        let slot = match role {
            "base" => &mut self.bg,
            "surface" => &mut self.surface,
            "surface_selected" => &mut self.surface_selected,
            "surface_raised" => &mut self.surface_raised,
            "code_bg" => &mut self.code_bg,
            "text" => &mut self.text,
            "muted" => &mut self.muted,
            "border" => &mut self.border,
            "border_focused" => &mut self.border_focused,
            "primary" => &mut self.primary,
            "accent" => &mut self.accent,
            "success" => &mut self.success,
            "warning" => &mut self.warning,
            "error" => &mut self.error,
            other => panic!("no theme role {other}"),
        };
        *slot = color;
    }

    /// The bundled theme `name` names (TCT-AREQ1), or `None`. Plain
    /// `terminal` learns the terminal's background through `probe`.
    pub fn bundled(name: &str, probe: BackgroundProbe) -> Option<Self> {
        Some(match name {
            "catppuccin-mocha" => Self::catppuccin_mocha(),
            "solarized-dark" => Self::solarized_dark(),
            "solarized-light" => Self::solarized_light(),
            "high-contrast" => Self::high_contrast(),
            "terminal" => Self::terminal(detect_terminal_background(probe)),
            "terminal-dark" => Self::terminal(TerminalBackground::Dark),
            "terminal-light" => Self::terminal(TerminalBackground::Light),
            _ => return None,
        })
    }

    /// The theme `choice` names: a bundled theme by name, or a TOML file whose
    /// roles override the default theme (the high-contrast one when
    /// `high_contrast`). Without a choice, the default or high-contrast theme.
    /// A choice that is neither a bundled name nor a readable file is an
    /// error naming the bundled themes. No terminal quirk is applied.
    pub fn resolve(
        choice: Option<&str>,
        high_contrast: bool,
        probe: BackgroundProbe,
    ) -> Result<Self, ThemeLoadError> {
        let base = || {
            if high_contrast {
                Theme::high_contrast()
            } else {
                Theme::default()
            }
        };
        let Some(choice) = choice.map(str::trim).filter(|choice| !choice.is_empty()) else {
            return Ok(base());
        };
        if let Some(theme) = Self::bundled(choice, probe) {
            return Ok(theme);
        }
        let path = Path::new(choice);
        if !path.exists() && !choice.contains(['/', '\\', '.']) {
            return Err(ThemeLoadError::UnknownTheme {
                name: choice.to_string(),
            });
        }
        base().merge_overrides_from_file(path)
    }

    /// Resolve a theme from configuration: `[tui] theme` names a bundled
    /// theme or a TOML file (TCT-AREQ1), and `high_contrast` picks the
    /// high-contrast palette when no theme is named or as a file's base.
    ///
    /// This is the standard production entry point. It applies terminal quirks
    /// (e.g. kitty logo-dot override) so that the rendered UI matches the
    /// current terminal's capabilities. Test code should use [`Theme::default()`]
    /// directly to keep snapshot output deterministic.
    pub fn from_tui_config(config: &TuiConfig) -> Result<Self, ThemeLoadError> {
        let mut theme = Self::resolve(
            config.theme.as_deref(),
            config.high_contrast.unwrap_or(false),
            BackgroundProbe::Query,
        )?;
        if let Some(style) = config.activity_card_style.as_deref() {
            theme.activity_card_style = ActivityCardStyle::from_name(style).ok_or_else(|| {
                ThemeLoadError::InvalidColor {
                    field: "activity-card-style".to_string(),
                    details: format!("{style:?}: expected \"bands\" or \"outlined\""),
                }
            })?;
        }
        theme.apply_terminal_quirks();
        Ok(theme)
    }

    /// Finish a frame drawn with this theme: under a `terminal` theme every
    /// cell coloured [`TERMINAL_DIM`] becomes the default foreground with the
    /// dim attribute (and the default background where it was a
    /// background), so the frame carries ANSI colours 0-15 and the default
    /// colours only (TCT-AREQ2). Every other theme leaves the frame as it is.
    pub fn finish_frame(&self, buffer: &mut ratatui::buffer::Buffer) {
        if !self.terminal_palette {
            return;
        }
        for cell in buffer.content.iter_mut() {
            if cell.fg == TERMINAL_DIM {
                cell.fg = Color::Reset;
                cell.modifier.insert(Modifier::DIM);
            }
            if cell.bg == TERMINAL_DIM {
                cell.bg = Color::Reset;
            }
        }
    }

    /// Adjust theme fields to work around terminal-specific rendering quirks.
    ///
    /// Currently handles:
    /// - **Kitty**: The `⬤` (U+2B24) glyph renders with incorrect cell width in
    ///   kitty, so we swap it for `●` (U+25CF) which kitty handles correctly.
    ///   We require *both* `TERM=xterm-kitty` *and* `KITTY_WINDOW_ID` to be set
    ///   so that subprocesses that merely inherit `TERM` (CI, tests) are not
    ///   affected.
    ///
    /// This method is intentionally **not** called by [`Theme::default()`] so
    /// that test snapshots stay deterministic regardless of the developer's
    /// terminal emulator.
    pub fn apply_terminal_quirks(&mut self) {
        let in_kitty = std::env::var("TERM").is_ok_and(|term| term.contains("kitty"))
            && std::env::var("KITTY_WINDOW_ID").is_ok();
        if in_kitty {
            self.logo_dot = "●"; // U+25CF — narrower glyph that kitty sizes correctly
        }
    }

    /// Merge overrides from an external TOML file on top of the current theme.
    pub fn merge_overrides_from_file<P: AsRef<Path>>(
        self,
        path: P,
    ) -> Result<Self, ThemeLoadError> {
        let path_ref = path.as_ref();
        let raw = fs::read_to_string(path_ref).map_err(|source| ThemeLoadError::Io {
            path: path_ref.display().to_string(),
            source,
        })?;
        let overrides: ThemeOverrides =
            toml::from_str(&raw).map_err(|source| ThemeLoadError::ParseToml {
                path: path_ref.display().to_string(),
                source,
            })?;
        self.apply_overrides(overrides)
    }

    fn apply_overrides(self, overrides: ThemeOverrides) -> Result<Self, ThemeLoadError> {
        let mut theme = self;
        let apply = |target: &mut Color,
                     value: Option<ColorValue>,
                     field: &str|
         -> Result<(), ThemeLoadError> {
            if let Some(v) = value {
                *target = parse_color(v, field)?;
            }
            Ok(())
        };

        apply(&mut theme.bg, overrides.base, "base")?;
        apply(&mut theme.surface, overrides.surface, "surface")?;
        apply(
            &mut theme.surface_selected,
            overrides.surface_selected,
            "surface-selected",
        )?;
        apply(
            &mut theme.surface_raised,
            overrides.surface_raised,
            "surface-raised",
        )?;
        apply(
            &mut theme.surface_attention,
            overrides.surface_attention,
            "surface-attention",
        )?;
        apply(&mut theme.text, overrides.text, "text")?;
        apply(&mut theme.muted, overrides.muted, "muted")?;
        apply(&mut theme.primary, overrides.primary, "primary")?;
        apply(&mut theme.accent, overrides.accent, "accent")?;
        apply(&mut theme.success, overrides.success, "success")?;
        apply(&mut theme.warning, overrides.warning, "warning")?;
        apply(&mut theme.error, overrides.error, "error")?;
        apply(&mut theme.border, overrides.border, "border")?;
        apply(
            &mut theme.border_focused,
            overrides.border_focused,
            "border-focused",
        )?;
        apply(&mut theme.dim_text, overrides.dim_text, "dim-text")?;
        apply(&mut theme.dim_border, overrides.dim_border, "dim-border")?;
        apply(&mut theme.dim_error, overrides.dim_error, "dim-error")?;
        apply(&mut theme.code_bg, overrides.code_bg, "code-bg")?;
        apply(
            &mut theme.code_header_bg,
            overrides.code_header_bg,
            "code-header-bg",
        )?;
        apply(&mut theme.command_bg, overrides.command_bg, "command-bg")?;
        apply(&mut theme.output_bg, overrides.output_bg, "output-bg")?;
        apply(&mut theme.tooltip_bg, overrides.tooltip_bg, "tooltip-bg")?;
        apply(
            &mut theme.tooltip_text,
            overrides.tooltip_text,
            "tooltip-text",
        )?;
        apply(
            &mut theme.gutter_stderr_bg,
            overrides.gutter_stderr_bg,
            "gutter-stderr-bg",
        )?;
        apply(
            &mut theme.gutter_stderr_fg,
            overrides.gutter_stderr_fg,
            "gutter-stderr-fg",
        )?;
        apply(&mut theme.shadow, overrides.shadow, "shadow")?;
        // Diff visualization colors
        apply(&mut theme.diff_add_bg, overrides.diff_add_bg, "diff-add-bg")?;
        apply(
            &mut theme.diff_remove_bg,
            overrides.diff_remove_bg,
            "diff-remove-bg",
        )?;
        apply(&mut theme.diff_add_hl, overrides.diff_add_hl, "diff-add-hl")?;
        apply(
            &mut theme.diff_remove_hl,
            overrides.diff_remove_hl,
            "diff-remove-hl",
        )?;

        // Brand logo colors
        apply(&mut theme.logo_text, overrides.logo_text, "logo-text")?;
        if let Some(gradient) = overrides.logo_gradient {
            if gradient.len() != 12 {
                return Err(ThemeLoadError::InvalidColor {
                    field: "logo-gradient".to_string(),
                    details: format!("expected exactly 12 colors, got {}", gradient.len()),
                });
            }
            for (i, val) in gradient.into_iter().enumerate() {
                theme.logo_gradient[i] = parse_color(val, &format!("logo-gradient[{}]", i))?;
            }
        }

        // Apply spinner overrides
        if let Some(spinner_overrides) = overrides.spinners {
            let mut sequences = HashMap::new();
            if let Some(seqs) = spinner_overrides.sequences {
                for (name, val) in seqs {
                    let frames: Vec<SpinnerFrame> = match val {
                        SpinnerSequenceValue::Simple(strs) => strs
                            .into_iter()
                            .map(|s| SpinnerFrame {
                                text: s,
                                duration: None,
                            })
                            .collect(),
                        SpinnerSequenceValue::Complex(frames) => frames
                            .into_iter()
                            .map(|f| SpinnerFrame {
                                text: f.text,
                                duration: f.duration,
                            })
                            .collect(),
                    };
                    sequences.insert(name, frames);
                }
            }

            if let Some(defs) = spinner_overrides.definitions {
                for (name, def) in defs {
                    let frames = sequences.get(&def.sequence).ok_or_else(|| {
                        ThemeLoadError::InvalidColor {
                            field: format!("spinners.definitions.{}", name),
                            details: format!("unknown sequence '{}'", def.sequence),
                        }
                    })?;

                    let color = theme.get_color(&def.color).ok_or_else(|| {
                        ThemeLoadError::InvalidColor {
                            field: format!("spinners.definitions.{}", name),
                            details: format!("unknown color role '{}'", def.color),
                        }
                    })?;

                    theme.spinners.insert(
                        name,
                        Spinner {
                            frames: frames.clone(),
                            interval: def.interval,
                            color,
                        },
                    );
                }
            }
        }

        Ok(theme)
    }

    pub fn get_color(&self, role: &str) -> Option<Color> {
        match role.to_lowercase().as_str() {
            "base" => Some(self.bg),
            "surface" => Some(self.surface),
            "surface-selected" | "surface_selected" => Some(self.surface_selected),
            "surface-raised" | "surface_raised" => Some(self.surface_raised),
            "surface-attention" | "surface_attention" => Some(self.surface_attention),
            "text" => Some(self.text),
            "muted" => Some(self.muted),
            "primary" => Some(self.primary),
            "accent" => Some(self.accent),
            "success" => Some(self.success),
            "warning" => Some(self.warning),
            "error" => Some(self.error),
            "border" => Some(self.border),
            "border-focused" | "border_focused" => Some(self.border_focused),
            "dim-text" | "dim_text" => Some(self.dim_text),
            "dim-border" | "dim_border" => Some(self.dim_border),
            "dim-error" | "dim_error" => Some(self.dim_error),
            "code-bg" | "code_bg" => Some(self.code_bg),
            "code-header-bg" | "code_header_bg" => Some(self.code_header_bg),
            "command-bg" | "command_bg" => Some(self.command_bg),
            "output-bg" | "output_bg" => Some(self.output_bg),
            "tooltip-bg" | "tooltip_bg" => Some(self.tooltip_bg),
            "tooltip-text" | "tooltip_text" => Some(self.tooltip_text),
            "gutter-stderr-bg" | "gutter_stderr_bg" => Some(self.gutter_stderr_bg),
            "gutter-stderr-fg" | "gutter_stderr_fg" => Some(self.gutter_stderr_fg),
            "shadow" => Some(self.shadow),
            // Diff visualization colors
            "diff-add-bg" | "diff_add_bg" => Some(self.diff_add_bg),
            "diff-remove-bg" | "diff_remove_bg" => Some(self.diff_remove_bg),
            "diff-add-hl" | "diff_add_hl" => Some(self.diff_add_hl),
            "diff-remove-hl" | "diff_remove_hl" => Some(self.diff_remove_hl),
            // Search highlighting colors
            "search-match-bg" | "search_match_bg" => Some(self.search_match_bg),
            "search-match-fg" | "search_match_fg" => Some(self.search_match_fg),
            "search-current-match-bg" | "search_current_match_bg" => {
                Some(self.search_current_match_bg)
            }
            "search-current-match-fg" | "search_current_match_fg" => {
                Some(self.search_current_match_fg)
            }
            // Brand logo colors
            "logo-text" | "logo_text" => Some(self.logo_text),
            _ => None,
        }
    }

    /// Create a card block with Charm-style rounded borders and padding
    pub fn card_block(&self, title: &str) -> ratatui::widgets::Block<'_> {
        let title_line = ratatui::text::Line::from(vec![
            ratatui::text::Span::raw("┤").fg(self.border),
            ratatui::text::Span::raw(format!(" {} ", title))
                .style(Style::default().fg(self.text).add_modifier(Modifier::BOLD)),
            ratatui::text::Span::raw("├").fg(self.border),
        ]);

        ratatui::widgets::Block::default()
            .title(title_line)
            .title_alignment(ratatui::layout::Alignment::Left)
            .borders(ratatui::widgets::Borders::ALL)
            .border_type(ratatui::widgets::BorderType::Rounded)
            .border_style(Style::default().fg(self.border))
            .padding(ratatui::widgets::Padding::new(1, 1, 1, 1))
            .style(Style::default().bg(self.bg))
    }

    /// Create a card block with a right-aligned button in the title area
    pub fn card_block_with_button(
        &self,
        title: &str,
        button_text: &str,
        button_focused: bool,
    ) -> ratatui::widgets::Block<'_> {
        let button_style = if button_focused {
            Style::default().fg(self.bg).bg(self.error).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(self.error).bg(self.bg).add_modifier(Modifier::BOLD)
        };

        let title_line = ratatui::text::Line::from(vec![
            ratatui::text::Span::raw("┤").fg(self.border),
            ratatui::text::Span::raw(format!(" {} ", title))
                .style(Style::default().fg(self.text).add_modifier(Modifier::BOLD)),
            ratatui::text::Span::raw("├").fg(self.border),
            ratatui::text::Span::raw(" ".repeat(15)), // Spacer to push button to right
            ratatui::text::Span::styled(format!(" {} ", button_text), button_style),
        ]);

        ratatui::widgets::Block::default()
            .title(title_line)
            .title_alignment(ratatui::layout::Alignment::Left)
            .borders(ratatui::widgets::Borders::ALL)
            .border_type(ratatui::widgets::BorderType::Rounded)
            .border_style(Style::default().fg(self.border))
            .padding(ratatui::widgets::Padding::new(2, 2, 1, 1))
            .style(Style::default().bg(self.bg))
    }

    /// Style for primary elements
    pub fn primary_style(&self) -> Style {
        Style::default().fg(self.primary).add_modifier(Modifier::BOLD)
    }

    /// Style for focused elements
    pub fn focused_style(&self) -> Style {
        Style::default().fg(self.bg).bg(self.primary).add_modifier(Modifier::BOLD)
    }

    /// Style for text elements
    pub fn text_style(&self) -> Style {
        Style::default().fg(self.text)
    }

    /// Style for muted elements
    pub fn muted_style(&self) -> Style {
        Style::default().fg(self.muted)
    }

    /// Style for success elements
    pub fn success_style(&self) -> Style {
        Style::default().fg(self.success)
    }

    /// Style for warning elements
    pub fn warning_style(&self) -> Style {
        Style::default().fg(self.warning)
    }

    /// Style for error elements
    pub fn error_style(&self) -> Style {
        Style::default().fg(self.error)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case")]
struct ThemeOverrides {
    base: Option<ColorValue>,
    surface: Option<ColorValue>,
    surface_selected: Option<ColorValue>,
    surface_raised: Option<ColorValue>,
    surface_attention: Option<ColorValue>,
    text: Option<ColorValue>,
    muted: Option<ColorValue>,
    primary: Option<ColorValue>,
    accent: Option<ColorValue>,
    success: Option<ColorValue>,
    warning: Option<ColorValue>,
    error: Option<ColorValue>,
    border: Option<ColorValue>,
    border_focused: Option<ColorValue>,
    dim_text: Option<ColorValue>,
    dim_border: Option<ColorValue>,
    dim_error: Option<ColorValue>,
    code_bg: Option<ColorValue>,
    code_header_bg: Option<ColorValue>,
    command_bg: Option<ColorValue>,
    output_bg: Option<ColorValue>,
    tooltip_bg: Option<ColorValue>,
    tooltip_text: Option<ColorValue>,
    gutter_stderr_bg: Option<ColorValue>,
    gutter_stderr_fg: Option<ColorValue>,
    shadow: Option<ColorValue>,
    // Diff visualization colors
    diff_add_bg: Option<ColorValue>,
    diff_remove_bg: Option<ColorValue>,
    diff_add_hl: Option<ColorValue>,
    diff_remove_hl: Option<ColorValue>,
    // Brand logo colors
    logo_text: Option<ColorValue>,
    logo_gradient: Option<Vec<ColorValue>>,
    spinners: Option<SpinnerOverrides>,
}

#[derive(Debug, Deserialize)]
struct SpinnerOverrides {
    sequences: Option<HashMap<String, SpinnerSequenceValue>>,
    definitions: Option<HashMap<String, SpinnerDefinitionValue>>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum SpinnerSequenceValue {
    Simple(Vec<String>),
    Complex(Vec<SpinnerFrameValue>),
}

#[derive(Debug, Deserialize)]
struct SpinnerFrameValue {
    text: String,
    duration: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct SpinnerDefinitionValue {
    sequence: String,
    interval: u64,
    color: String,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(untagged)]
enum ColorValue {
    Hex(String),
    Rgb { r: u8, g: u8, b: u8 },
    Array(Vec<u8>),
}

fn parse_color(value: ColorValue, field: &str) -> Result<Color, ThemeLoadError> {
    match value {
        ColorValue::Hex(s) => parse_hex(&s, field),
        ColorValue::Rgb { r, g, b } => Ok(Color::Rgb(r, g, b)),
        ColorValue::Array(vals) => {
            if vals.len() == 3 {
                Ok(Color::Rgb(vals[0], vals[1], vals[2]))
            } else {
                Err(ThemeLoadError::InvalidColor {
                    field: field.to_string(),
                    details: format!("expected [r,g,b], got length {}", vals.len()),
                })
            }
        }
    }
}

fn parse_hex(hex: &str, field: &str) -> Result<Color, ThemeLoadError> {
    let cleaned = hex.trim_start_matches('#');
    if cleaned.len() != 6 {
        return Err(ThemeLoadError::InvalidColor {
            field: field.to_string(),
            details: format!("hex color must be 6 characters, got {}", cleaned.len()),
        });
    }
    let r = u8::from_str_radix(&cleaned[0..2], 16).map_err(|e| ThemeLoadError::InvalidColor {
        field: field.to_string(),
        details: format!("invalid red component: {}", e),
    })?;
    let g = u8::from_str_radix(&cleaned[2..4], 16).map_err(|e| ThemeLoadError::InvalidColor {
        field: field.to_string(),
        details: format!("invalid green component: {}", e),
    })?;
    let b = u8::from_str_radix(&cleaned[4..6], 16).map_err(|e| ThemeLoadError::InvalidColor {
        field: field.to_string(),
        details: format!("invalid blue component: {}", e),
    })?;

    Ok(Color::Rgb(r, g, b))
}

/// The roles a WebUI theme's tokens set, as `(role, token)`
/// (`specs/TUI-Color-Theme.md` TCT-AREQ1). The other roles are mixed from
/// these ([`Theme::solarized_dark`]).
pub const WEBUI_TOKEN_ROLES: &[(&str, &str)] = &[
    ("base", "--surface-page"),
    ("surface", "--surface-card"),
    ("surface_selected", "--surface-hover"),
    ("surface_raised", "--surface-elevated"),
    ("code_bg", "--surface-inset"),
    ("text", "--text-primary"),
    ("muted", "--text-muted"),
    ("border", "--border-default"),
    ("primary", "--status-active"),
    ("border_focused", "--status-active"),
    ("accent", "--status-success"),
    ("success", "--status-success"),
    ("warning", "--status-warning"),
    ("error", "--status-error"),
];

/// The WebUI's `solar-dark` tokens (`webui/app/src/app.css`,
/// `[data-theme='solar-dark']`) the `solarized-dark` theme is made from. A
/// test compares them with app.css, so the two cannot drift.
pub const SOLAR_DARK_TOKENS: &[(&str, &str)] = &[
    ("--surface-page", "#00212b"),
    ("--surface-card", "#002630"),
    ("--surface-hover", "#073642"),
    ("--surface-elevated", "#032f3b"),
    ("--surface-inset", "#001c24"),
    ("--text-primary", "#eee8d5"),
    ("--text-muted", "#8fa1a3"),
    ("--border-default", "#0d4351"),
    ("--status-active", "#268bd2"),
    ("--status-success", "#5fa83c"),
    ("--status-warning", "#e7782f"),
    ("--status-error", "#e8504c"),
    ("--status-waiting", "#b58900"),
];

/// The WebUI's `solar-light` tokens (`[data-theme='solar-light']`), as
/// [`SOLAR_DARK_TOKENS`].
pub const SOLAR_LIGHT_TOKENS: &[(&str, &str)] = &[
    ("--surface-page", "#fdf6e3"),
    ("--surface-card", "#f6efdb"),
    ("--surface-hover", "#eee8d5"),
    ("--surface-elevated", "#fbf4e1"),
    ("--surface-inset", "#f3ecd7"),
    ("--text-primary", "#073642"),
    ("--text-muted", "#53686f"),
    ("--border-default", "#e4ddc8"),
    ("--status-active", "#2888dd"),
    ("--status-success", "#3d7f2a"),
    ("--status-warning", "#b25a00"),
    ("--status-error", "#c8283a"),
    ("--status-waiting", "#977a00"),
];

/// `a` mixed into `b`: `weight` of `a`, the rest `b` (RGB colours; any other
/// colour is `a`).
fn mix(a: Color, b: Color, weight: f32) -> Color {
    match (a, b) {
        (Color::Rgb(ar, ag, ab), Color::Rgb(br, bg, bb)) => {
            let channel = |x: u8, y: u8| -> u8 {
                (x as f32 * weight + y as f32 * (1.0 - weight)).round().clamp(0.0, 255.0) as u8
            };
            Color::Rgb(channel(ar, br), channel(ag, bg), channel(ab, bb))
        }
        _ => a,
    }
}

/// The terminal's background for plain `terminal` (TCT-AREQ2): the reply to
/// an OSC 11 query when `probe` allows one and it comes within 100 ms, else
/// `COLORFGBG`, else dark.
pub fn detect_terminal_background(probe: BackgroundProbe) -> TerminalBackground {
    if probe == BackgroundProbe::Query {
        if let Some(background) = query_terminal_background(std::time::Duration::from_millis(100)) {
            return background;
        }
    }
    std::env::var("COLORFGBG")
        .ok()
        .and_then(|value| background_from_colorfgbg(&value))
        .unwrap_or(TerminalBackground::Dark)
}

/// The background `COLORFGBG` (`fg;bg` or `fg;default;bg`) names: its last
/// field is an ANSI index, light for 7 and 9-15, dark for the others; `None`
/// when that field is not a number.
pub fn background_from_colorfgbg(value: &str) -> Option<TerminalBackground> {
    let index: u8 = value.rsplit(';').next()?.trim().parse().ok()?;
    Some(if index == 7 || (9..=15).contains(&index) {
        TerminalBackground::Light
    } else {
        TerminalBackground::Dark
    })
}

/// The background an OSC 11 reply (`ESC ] 11 ; rgb:RRRR/GGGG/BBBB` ended by
/// BEL or ST) reports: light when its relative luminance is above one half.
pub fn background_from_osc11_reply(reply: &[u8]) -> Option<TerminalBackground> {
    let text = String::from_utf8_lossy(reply);
    let start = text.find("rgb:")? + 4;
    let body: String = text[start..]
        .chars()
        .take_while(|c| c.is_ascii_hexdigit() || *c == '/')
        .collect();
    let mut channels = body.split('/').map(|hex| {
        let value = u32::from_str_radix(hex, 16).ok()?;
        let max = (1u32 << (4 * hex.len().clamp(1, 4))) - 1;
        Some(value as f32 / max as f32)
    });
    let (r, g, b) = (channels.next()??, channels.next()??, channels.next()??);
    let luminance = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    Some(if luminance > 0.5 {
        TerminalBackground::Light
    } else {
        TerminalBackground::Dark
    })
}

/// Ask the terminal for its background colour (OSC 11) and wait up to
/// `timeout` for the reply. `None` when stdin or stdout is not a terminal,
/// the terminal does not answer in time, or the answer does not parse.
#[cfg(unix)]
fn query_terminal_background(timeout: std::time::Duration) -> Option<TerminalBackground> {
    use std::io::Write;
    // SAFETY: isatty only inspects the descriptors.
    if unsafe { libc::isatty(0) } != 1 || unsafe { libc::isatty(1) } != 1 {
        return None;
    }
    let was_raw = crossterm::terminal::is_raw_mode_enabled().unwrap_or(false);
    if !was_raw && crossterm::terminal::enable_raw_mode().is_err() {
        return None;
    }
    let mut stdout = std::io::stdout();
    let wrote = stdout.write_all(b"\x1b]11;?\x1b\\").and_then(|()| stdout.flush()).is_ok();
    let mut reply = Vec::new();
    if wrote {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break;
            }
            let mut poll = libc::pollfd {
                fd: 0,
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid pollfd for the duration of the call.
            let ready = unsafe { libc::poll(&mut poll, 1, left.as_millis() as libc::c_int) };
            if ready <= 0 {
                break;
            }
            let mut chunk = [0u8; 64];
            // SAFETY: reads into a local buffer of the given length.
            let n = unsafe { libc::read(0, chunk.as_mut_ptr().cast(), chunk.len()) };
            if n <= 0 {
                break;
            }
            reply.extend_from_slice(&chunk[..n as usize]);
            if reply.ends_with(b"\x07") || reply.ends_with(b"\x1b\\") {
                break;
            }
        }
    }
    if !was_raw {
        let _ = crossterm::terminal::disable_raw_mode();
    }
    background_from_osc11_reply(&reply)
}

#[cfg(not(unix))]
fn query_terminal_background(_timeout: std::time::Duration) -> Option<TerminalBackground> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The colours a `terminal` theme may paint with: the default colours,
    /// the 16 ANSI colours, and the dim stand-in [`TERMINAL_DIM`] that
    /// [`Theme::finish_frame`] resolves.
    fn is_ansi_role(color: Color) -> bool {
        match color {
            Color::Rgb(..) => false,
            Color::Indexed(index) => index < 16 || color == TERMINAL_DIM,
            _ => true,
        }
    }

    /// Every bundled name resolves to a theme, `catppuccin-mocha` is the
    /// default, and an unknown bare name is refused naming the bundled ones.
    ///
    /// @spec specs/TUI-Color-Theme.md#tct-areq1-themes-are-chosen-by-name-or-by-file
    #[test]
    fn every_bundled_name_resolves() {
        for name in BUNDLED_THEMES {
            let theme = Theme::resolve(Some(name), false, BackgroundProbe::Environment)
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            assert_eq!(
                theme.terminal_palette,
                name.starts_with("terminal"),
                "{name}: only the terminal themes paint with the terminal's palette"
            );
        }
        let mocha = Theme::resolve(
            Some("catppuccin-mocha"),
            false,
            BackgroundProbe::Environment,
        )
        .expect("catppuccin-mocha");
        assert_eq!(mocha.bg, Theme::default().bg);
        assert_eq!(mocha.surface_selected, Color::Rgb(0x2B, 0x2C, 0x40));
        assert_eq!(mocha.surface_raised, Color::Rgb(0x31, 0x32, 0x44));
        assert_eq!(mocha.surface_attention, Color::Rgb(0x2E, 0x26, 0x30));
        let hc = Theme::resolve(Some("high-contrast"), false, BackgroundProbe::Environment)
            .expect("high-contrast");
        assert_eq!(hc.bg, Theme::high_contrast().bg);
        match Theme::resolve(Some("solarised"), false, BackgroundProbe::Environment) {
            Err(ThemeLoadError::UnknownTheme { name }) => assert_eq!(name, "solarised"),
            other => panic!("an unknown name must be refused, got {other:?}"),
        }
        assert!(
            ThemeLoadError::UnknownTheme { name: "x".into() }
                .to_string()
                .contains("solarized-dark"),
            "the refusal names the bundled themes"
        );
    }

    /// A TOML file still overrides the default theme's roles, the new ones
    /// included, and `high_contrast` is still its base.
    ///
    /// @spec specs/TUI-Color-Theme.md#tct-areq1-themes-are-chosen-by-name-or-by-file
    #[test]
    fn a_theme_file_overrides_the_default() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("mine.toml");
        std::fs::write(
            &path,
            "base = \"#010203\"\nsurface-selected = \"#040506\"\n",
        )
        .expect("write theme");
        let theme =
            Theme::resolve(path.to_str(), false, BackgroundProbe::Environment).expect("file theme");
        assert_eq!(theme.bg, Color::Rgb(1, 2, 3));
        assert_eq!(theme.surface_selected, Color::Rgb(4, 5, 6));
        assert_eq!(theme.text, Theme::default().text);
        let hc = Theme::resolve(path.to_str(), true, BackgroundProbe::Environment)
            .expect("file theme over high contrast");
        assert_eq!(hc.text, Theme::high_contrast().text);
        assert_eq!(hc.bg, Color::Rgb(1, 2, 3));
    }

    /// The `[data-theme='<id>']` block of app.css as `token -> value`.
    fn css_tokens(css: &str, id: &str) -> HashMap<String, String> {
        let opener = format!("[data-theme='{id}'] {{");
        let start = css.find(&opener).unwrap_or_else(|| panic!("app.css has no {opener}"));
        let body = &css[start + opener.len()..];
        let body = &body[..body.find('}').expect("the block ends")];
        body.lines()
            .filter_map(|line| {
                let (name, value) = line.trim().split_once(':')?;
                let value = value.trim().trim_end_matches(';').trim();
                name.starts_with("--").then(|| (name.to_string(), value.to_lowercase()))
            })
            .collect()
    }

    /// The Solarized themes are the WebUI's `solar-dark` and `solar-light`:
    /// every token they are made from has app.css's value, and every mapped
    /// role is its token's colour. Editing either side alone fails here.
    ///
    /// @spec specs/TUI-Color-Theme.md#tct-areq1-themes-are-chosen-by-name-or-by-file
    #[test]
    fn solarized_themes_match_the_webui_tokens() {
        let css_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../webui/app/src/app.css");
        let css = fs::read_to_string(&css_path)
            .unwrap_or_else(|error| panic!("read {}: {error}", css_path.display()));
        for (id, tokens, theme) in [
            ("solar-dark", SOLAR_DARK_TOKENS, Theme::solarized_dark()),
            ("solar-light", SOLAR_LIGHT_TOKENS, Theme::solarized_light()),
        ] {
            let webui = css_tokens(&css, id);
            for (token, value) in tokens {
                assert_eq!(
                    webui.get(*token).map(String::as_str),
                    Some(*value),
                    "{id} {token}: the TUI's value differs from app.css"
                );
            }
            for (role, token) in WEBUI_TOKEN_ROLES {
                let expected = parse_hex(&webui[*token], token).expect("a hex token");
                assert_eq!(
                    theme.get_color(role),
                    Some(expected),
                    "{id}: role {role} must be {token}"
                );
            }
        }
    }

    /// Under `terminal` every role is the default colour, an ANSI colour
    /// 0-15 or the dim stand-in, in both mappings, the spinners included.
    ///
    /// @spec specs/TUI-Color-Theme.md#tct-areq2-the-terminal-theme-paints-with-the-terminals-own-palette
    #[test]
    fn terminal_theme_roles_are_ansi() {
        for background in [TerminalBackground::Dark, TerminalBackground::Light] {
            let theme = Theme::terminal(background);
            let mut roles: Vec<(&str, Color)> = [
                "base",
                "surface",
                "surface_selected",
                "surface_raised",
                "surface_attention",
                "text",
                "muted",
                "primary",
                "accent",
                "success",
                "warning",
                "error",
                "border",
                "border_focused",
                "dim_text",
                "dim_border",
                "dim_error",
                "code_bg",
                "code_header_bg",
                "command_bg",
                "output_bg",
                "tooltip_bg",
                "tooltip_text",
                "gutter_stderr_bg",
                "gutter_stderr_fg",
                "shadow",
                "diff_add_bg",
                "diff_remove_bg",
                "diff_add_hl",
                "diff_remove_hl",
                "search_match_bg",
                "search_match_fg",
                "search_current_match_bg",
                "search_current_match_fg",
                "logo_text",
            ]
            .into_iter()
            .map(|role| (role, theme.get_color(role).expect(role)))
            .collect();
            roles.extend(theme.logo_gradient.iter().map(|color| ("logo-gradient", *color)));
            roles.extend(theme.spinners.values().map(|spinner| ("spinner", spinner.color)));
            for (role, color) in roles {
                assert!(is_ansi_role(color), "{background:?} {role} is {color:?}");
            }
            assert_eq!(theme.bg, Color::Reset);
            assert_eq!(theme.muted, TERMINAL_DIM, "muted is dim, not colour 8");
        }
        assert_eq!(
            Theme::terminal(TerminalBackground::Dark).surface,
            Color::Black
        );
        assert_eq!(
            Theme::terminal(TerminalBackground::Light).surface,
            Color::Gray
        );
    }

    /// `finish_frame` turns the dim stand-in into the default foreground with
    /// the dim attribute under `terminal`, and changes nothing otherwise.
    ///
    /// @spec specs/TUI-Color-Theme.md#tct-areq2-the-terminal-theme-paints-with-the-terminals-own-palette
    #[test]
    fn finish_frame_resolves_the_dim_role() {
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;
        let mut buffer = Buffer::empty(Rect::new(0, 0, 2, 1));
        buffer[(0, 0)].set_fg(TERMINAL_DIM).set_bg(TERMINAL_DIM);
        buffer[(1, 0)].set_fg(Color::Blue);
        let untouched = buffer.clone();
        Theme::default().finish_frame(&mut buffer);
        assert_eq!(buffer, untouched, "an RGB theme's frame is left alone");
        Theme::terminal(TerminalBackground::Dark).finish_frame(&mut buffer);
        assert_eq!(buffer[(0, 0)].fg, Color::Reset);
        assert_eq!(buffer[(0, 0)].bg, Color::Reset);
        assert!(buffer[(0, 0)].modifier.contains(Modifier::DIM));
        assert_eq!(buffer[(1, 0)].fg, Color::Blue);
        assert!(!buffer[(1, 0)].modifier.contains(Modifier::DIM));
    }

    /// Plain `terminal` reads the background from an OSC 11 reply (BEL or ST
    /// ended, 1-4 hex digits a channel), else `COLORFGBG`.
    ///
    /// @spec specs/TUI-Color-Theme.md#tct-areq2-the-terminal-theme-paints-with-the-terminals-own-palette
    #[test]
    fn background_detection_parses_osc11_and_colorfgbg() {
        assert_eq!(
            background_from_osc11_reply(b"\x1b]11;rgb:0000/2b2b/3636\x07"),
            Some(TerminalBackground::Dark)
        );
        assert_eq!(
            background_from_osc11_reply(b"\x1b]11;rgb:fdfd/f6f6/e3e3\x1b\\"),
            Some(TerminalBackground::Light)
        );
        assert_eq!(
            background_from_osc11_reply(b"\x1b]11;rgb:ff/ff/ff\x07"),
            Some(TerminalBackground::Light)
        );
        assert_eq!(background_from_osc11_reply(b""), None);
        assert_eq!(background_from_osc11_reply(b"garbage"), None);
        assert_eq!(
            background_from_colorfgbg("15;0"),
            Some(TerminalBackground::Dark)
        );
        assert_eq!(
            background_from_colorfgbg("0;15"),
            Some(TerminalBackground::Light)
        );
        assert_eq!(
            background_from_colorfgbg("0;default;7"),
            Some(TerminalBackground::Light)
        );
        assert_eq!(
            background_from_colorfgbg("12;8"),
            Some(TerminalBackground::Dark)
        );
        assert_eq!(background_from_colorfgbg("default"), None);
    }
}
