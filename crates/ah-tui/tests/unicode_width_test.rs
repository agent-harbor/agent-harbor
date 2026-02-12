// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests for emoji and Unicode character display widths used in the TUI.
//!
//! The dashboard uses emoji in filter bar buttons (⚔ ARENA, 📁 repo, 🌿 branch,
//! 🤖 model, ⏎ GO, ≡ OPTIONS). These tests verify that `unicode-width` reports
//! the expected display widths so that filter bar layout calculations are correct.

/// Verify the display widths of specific emoji and symbols used in the TUI
/// filter bar. A width mismatch here indicates that the unicode-width crate
/// version may have changed its width table, which would break the filter bar
/// layout calculations.
#[test]
fn check_emoji_widths() {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

    // Individual character widths — these are the characters used in the TUI
    // filter bar buttons and headings.
    let chars: Vec<(char, &str, usize)> = vec![
        ('⚔', "CROSSED SWORDS", 1),        // U+2694: narrow symbol
        ('📁', "FILE FOLDER", 2),           // U+1F4C1: wide emoji
        ('🌿', "HERB", 2),                  // U+1F33F: wide emoji
        ('🤖', "ROBOT", 2),                 // U+1F916: wide emoji
        ('⏎', "RETURN SYMBOL", 1),          // U+23CE: narrow symbol
        ('≡', "IDENTICAL TO", 1),           // U+2261: narrow symbol
    ];

    for (c, name, expected_width) in &chars {
        let w = UnicodeWidthChar::width(*c).unwrap_or(0);
        assert_eq!(
            w, *expected_width,
            "{} {} (U+{:04X}): expected width={}, got width={}",
            c, name, *c as u32, expected_width, w
        );
    }

    // Compound string widths — these are the actual filter bar segment strings.
    // Display width = character widths + space padding. These match the strings
    // built in `crates/ah-tui/src/view/dashboard/filter_bar.rs`.
    let segments_with_expected: Vec<(&str, usize)> = vec![
        (" ⚔ ARENA ", 9),
        (" 📁 agent-harbor-2 ", 19),  // 📁 is width 2 + 17 ASCII chars
        (" 🌿 main ", 9),
        (" 🤖 Claude Opus 4.6 ", 20), // 🤖 is width 2 + 18 ASCII chars
        (" ⏎ GO ", 6),
        (" ≡ OPTIONS ", 11),
    ];

    for (s, expected) in &segments_with_expected {
        let w = UnicodeWidthStr::width(*s);
        assert_eq!(
            w, *expected,
            "Segment {:?}: expected width={}, got width={}",
            s, expected, w
        );
    }
}
