// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Theme color verification tests.
//!
//! This module verifies that `Theme::default()` RGB values match the authoritative
//! color definitions in `scripts/tui_mockup.py`. The Python mockup serves as the
//! single source of truth for the TUI color palette.

use ah_process_output::ReliableOutput;
use ah_tui::theme::Theme;
use ratatui::style::Color;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;

/// RGB color values as returned by the Python mockup's `--dump-colors` flag.
#[derive(Debug, Deserialize)]
struct RgbColor {
    r: u8,
    g: u8,
    b: u8,
}

impl RgbColor {
    /// Convert to Ratatui Color for comparison.
    fn to_ratatui_color(&self) -> Color {
        Color::Rgb(self.r, self.g, self.b)
    }
}

/// Returns the path to the tui_mockup.py script relative to the workspace root.
fn get_mockup_script_path() -> PathBuf {
    // CARGO_MANIFEST_DIR points to crates/ah-tui
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    // Navigate up to workspace root (tui/) and then to scripts/
    manifest_dir
        .parent() // crates/
        .and_then(|p| p.parent()) // tui/
        .expect("Could not find workspace root")
        .join("scripts")
        .join("tui_mockup.py")
}

/// Returns the platform-appropriate Python command name, or `None` if Python is
/// not available on this system.
fn find_python_command() -> Option<&'static str> {
    // Try `python3` first (Unix convention), then `python` (Windows / py-launcher).
    // Check both that the command can be executed AND that it exits successfully,
    // since on Windows the Store stub for `python3` executes but returns a non-zero
    // exit code.
    ["python3", "python"]
        .iter()
        .find(|candidate| {
            Command::new(candidate)
                .arg("--version")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .ok()
                .is_some_and(|s| s.success())
        })
        .copied()
}

/// Execute the Python mockup with `--dump-colors` and parse the JSON output.
///
/// Returns `None` when Python is not available on this system (the caller
/// should skip the test gracefully).
fn get_mockup_colors() -> Option<HashMap<String, RgbColor>> {
    let python = find_python_command()?;
    let script_path = get_mockup_script_path();

    // Execute the Python script with --dump-colors flag
    let output = Command::new(python)
        .arg(&script_path)
        .arg("--dump-colors")
        .reliable_output()
        .expect("Failed to execute tui_mockup.py");

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        panic!(
            "tui_mockup.py --dump-colors failed with status {:?}: {}",
            output.status, stderr
        );
    }

    let stdout = String::from_utf8(output.stdout).expect("Invalid UTF-8 in mockup output");

    Some(serde_json::from_str(&stdout).expect("Failed to parse mockup colors JSON"))
}

/// Mapping between Python COLORS dict keys and Rust Theme field names.
///
/// Some colors in the Python mockup map directly to Theme fields, while others
/// may not have a direct equivalent (e.g., `success` is derived from `accent` in Rust).
/// This mapping documents the expected relationships.
struct ColorMapping {
    /// Key in the Python COLORS dict
    python_key: &'static str,
    /// Closure to extract the corresponding color from Theme
    get_rust_color: fn(&Theme) -> Color,
    /// Human-readable field name for error messages
    rust_field: &'static str,
}

/// Get all color mappings between Python COLORS dict and Rust Theme fields.
///
/// This is the authoritative mapping that defines which Python colors should
/// match which Rust Theme fields. Colors present in Python but not in this
/// list are intentionally not compared (e.g., semantic aliases).
fn get_color_mappings() -> Vec<ColorMapping> {
    vec![
        ColorMapping {
            python_key: "bg",
            get_rust_color: |t| t.bg,
            rust_field: "bg",
        },
        ColorMapping {
            python_key: "surface",
            get_rust_color: |t| t.surface,
            rust_field: "surface",
        },
        ColorMapping {
            python_key: "text",
            get_rust_color: |t| t.text,
            rust_field: "text",
        },
        ColorMapping {
            python_key: "muted",
            get_rust_color: |t| t.muted,
            rust_field: "muted",
        },
        ColorMapping {
            python_key: "dim_text",
            get_rust_color: |t| t.dim_text,
            rust_field: "dim_text",
        },
        ColorMapping {
            python_key: "primary",
            get_rust_color: |t| t.primary,
            rust_field: "primary",
        },
        ColorMapping {
            python_key: "accent",
            get_rust_color: |t| t.accent,
            rust_field: "accent",
        },
        ColorMapping {
            python_key: "warning",
            get_rust_color: |t| t.warning,
            rust_field: "warning",
        },
        ColorMapping {
            python_key: "error",
            get_rust_color: |t| t.error,
            rust_field: "error",
        },
        ColorMapping {
            python_key: "dim_error",
            get_rust_color: |t| t.dim_error,
            rust_field: "dim_error",
        },
        ColorMapping {
            python_key: "border",
            get_rust_color: |t| t.border,
            rust_field: "border",
        },
        ColorMapping {
            python_key: "dim_border",
            get_rust_color: |t| t.dim_border,
            rust_field: "dim_border",
        },
        ColorMapping {
            python_key: "command_bg",
            get_rust_color: |t| t.command_bg,
            rust_field: "command_bg",
        },
        ColorMapping {
            python_key: "output_bg",
            get_rust_color: |t| t.output_bg,
            rust_field: "output_bg",
        },
        ColorMapping {
            python_key: "code_bg",
            get_rust_color: |t| t.code_bg,
            rust_field: "code_bg",
        },
        ColorMapping {
            python_key: "code_header_bg",
            get_rust_color: |t| t.code_header_bg,
            rust_field: "code_header_bg",
        },
    ]
}

/// Helper to format a Color for error messages.
fn format_color(color: Color) -> String {
    match color {
        Color::Rgb(r, g, b) => format!("RGB({}, {}, {})", r, g, b),
        other => format!("{:?}", other),
    }
}

/// Verifies that `Theme::default()` RGB values match the COLORS dict in
/// `scripts/tui_mockup.py`.
///
/// This test ensures the Rust TUI implementation stays in sync with the
/// Python reference mockup. The Python COLORS dict is the single source
/// of truth for the color palette.
///
/// ## How it works
/// 1. Executes `tui_mockup.py --dump-colors` to get the authoritative colors as JSON
/// 2. Parses the JSON into a HashMap of color names to RGB values
/// 3. Compares each mapped color against the corresponding `Theme::default()` field
///
/// ## Maintenance
/// When adding new colors to the theme:
/// 1. Add the color to `COLORS` dict in `scripts/tui_mockup.py`
/// 2. Add the color field to `Theme` struct in `crates/ah-tui/src/theme.rs`
/// 3. Add a `ColorMapping` entry in `get_color_mappings()` above
#[test]
fn test_theme_colors_match_mockup_reference() {
    let Some(mockup_colors) = get_mockup_colors() else {
        // Python is not available on this system; skip test.
        return;
    };
    let theme = Theme::default();
    let mappings = get_color_mappings();

    let mut mismatches = Vec::new();

    for mapping in &mappings {
        let Some(python_color) = mockup_colors.get(mapping.python_key) else {
            mismatches.push(format!(
                "Color '{}' not found in Python COLORS dict (expected for Rust field '{}')",
                mapping.python_key, mapping.rust_field
            ));
            continue;
        };

        let expected = python_color.to_ratatui_color();
        let actual = (mapping.get_rust_color)(&theme);

        if expected != actual {
            mismatches.push(format!(
                "Color mismatch for '{}' (Rust: '{}'): Python has {}, Rust has {}",
                mapping.python_key,
                mapping.rust_field,
                format_color(expected),
                format_color(actual)
            ));
        }
    }

    if !mismatches.is_empty() {
        panic!(
            "Theme::default() does not match tui_mockup.py COLORS dict:\n  - {}",
            mismatches.join("\n  - ")
        );
    }
}
