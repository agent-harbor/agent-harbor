// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression tests for function key (F1..F24) parsing in keybinding configuration.
//!
//! These tests verify that function keys like "F1" are correctly parsed into
//! `KeyCode::F(n)` matchers so that keybindings using function keys (such as
//! the F1 Dashboard shortcut) work and display in the footer.
//!
//! Bug: `parse_key_token()` lacked a branch for "f1".."f24", causing them to
//! fall through to the single-character handler which rejected multi-char tokens.

use ah_tui::settings::{KeyBinding, KeymapConfig, KeyboardOperation};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// Regression test: "F1" must parse to KeyCode::F(1) and produce a valid matcher.
/// Previously, "F1" was rejected because parse_key_token only handled single-char
/// tokens in its fallback arm.
#[test]
fn test_f1_key_binding_parses_and_matches() {
    let binding = KeyBinding::from_string("F1").expect("F1 should parse as a KeyBinding");
    let matcher = binding
        .to_matcher()
        .expect("F1 binding should produce a valid KeyMatcher");

    // Verify the matcher matches an F1 key event
    let f1_event = KeyEvent::new(KeyCode::F(1), KeyModifiers::empty());
    assert!(
        matcher.matches(&f1_event),
        "F1 matcher should match an F1 key event"
    );

    // Verify it doesn't match other keys
    let f2_event = KeyEvent::new(KeyCode::F(2), KeyModifiers::empty());
    assert!(
        !matcher.matches(&f2_event),
        "F1 matcher should NOT match an F2 key event"
    );

    let enter_event = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    assert!(
        !matcher.matches(&enter_event),
        "F1 matcher should NOT match an Enter key event"
    );
}

/// Test that all function keys F1 through F12 parse correctly.
#[test]
fn test_function_keys_f1_through_f12_parse() {
    for n in 1..=12u8 {
        let key_str = format!("F{}", n);
        let binding = KeyBinding::from_string(&key_str)
            .unwrap_or_else(|e| panic!("{} should parse as a KeyBinding: {:?}", key_str, e));
        let matcher = binding.to_matcher().unwrap_or_else(|e| {
            panic!(
                "{} binding should produce a valid KeyMatcher: {:?}",
                key_str, e
            )
        });

        let event = KeyEvent::new(KeyCode::F(n), KeyModifiers::empty());
        assert!(
            matcher.matches(&event),
            "{} matcher should match KeyCode::F({})",
            key_str,
            n
        );
    }
}

/// Test function keys with modifier combinations (e.g. Ctrl+F1, Alt+F5).
#[test]
fn test_function_keys_with_modifiers() {
    // Ctrl+F5
    let binding = KeyBinding::from_string("Ctrl+F5").expect("Ctrl+F5 should parse");
    let matcher = binding.to_matcher().expect("Ctrl+F5 should produce a matcher");

    let event = KeyEvent::new(KeyCode::F(5), KeyModifiers::CONTROL);
    assert!(matcher.matches(&event), "Ctrl+F5 should match");

    let plain_f5 = KeyEvent::new(KeyCode::F(5), KeyModifiers::empty());
    assert!(
        !matcher.matches(&plain_f5),
        "Ctrl+F5 should NOT match plain F5"
    );

    // Alt+F1
    let binding = KeyBinding::from_string("Alt+F1").expect("Alt+F1 should parse");
    let matcher = binding.to_matcher().expect("Alt+F1 should produce a matcher");

    let event = KeyEvent::new(KeyCode::F(1), KeyModifiers::ALT);
    assert!(matcher.matches(&event), "Alt+F1 should match");
}

/// Test that function key display formatting is correct (e.g. "F1", "Ctrl+F5").
#[test]
fn test_function_key_display_format() {
    let binding = KeyBinding::from_string("F1").unwrap();
    let matcher = binding.to_matcher().unwrap();
    assert_eq!(
        matcher.to_string(),
        "F1",
        "F1 matcher display should be 'F1'"
    );

    let binding = KeyBinding::from_string("Ctrl+F5").unwrap();
    let matcher = binding.to_matcher().unwrap();
    assert_eq!(
        matcher.to_string(),
        "Ctrl+F5",
        "Ctrl+F5 matcher display should be 'Ctrl+F5'"
    );
}

/// Regression test: the default keymap must include a FocusDashboard binding
/// so that the F1 hint appears in the dashboard footer.
#[test]
fn test_default_keymap_has_focus_dashboard_binding() {
    let keymap = KeymapConfig::default();
    let matchers = keymap.get_matchers(KeyboardOperation::FocusDashboard);

    assert!(
        !matchers.is_empty(),
        "Default keymap should have at least one binding for FocusDashboard (F1)"
    );

    // The binding should match an F1 key event
    let f1_event = KeyEvent::new(KeyCode::F(1), KeyModifiers::empty());
    let matches = matchers.iter().any(|m| m.matches(&f1_event));
    assert!(
        matches,
        "FocusDashboard binding should match the F1 key event"
    );

    // The binding should have a sensible display string
    let display = matchers.first().unwrap().to_string();
    assert_eq!(
        display, "F1",
        "FocusDashboard binding display should be 'F1'"
    );
}

/// Test that out-of-range function keys are rejected (F0, F25).
#[test]
fn test_out_of_range_function_keys_rejected() {
    // F0 is not a valid function key
    let binding = KeyBinding::from_string("F0");
    assert!(
        binding.is_ok(),
        "F0 parses as a KeyBinding (key is 'F0')"
    );
    let result = binding.unwrap().to_matcher();
    assert!(
        result.is_err(),
        "F0 should fail to produce a matcher (out of 1..=24 range)"
    );

    // F25 is out of range
    let binding = KeyBinding::from_string("F25");
    assert!(binding.is_ok());
    let result = binding.unwrap().to_matcher();
    assert!(
        result.is_err(),
        "F25 should fail to produce a matcher (out of 1..=24 range)"
    );
}

/// Test lowercase "f1" also works (case insensitivity).
#[test]
fn test_function_key_case_insensitive() {
    let binding = KeyBinding::from_string("f1").expect("f1 (lowercase) should parse");
    let matcher = binding
        .to_matcher()
        .expect("f1 binding should produce a matcher");

    let event = KeyEvent::new(KeyCode::F(1), KeyModifiers::empty());
    assert!(matcher.matches(&event), "f1 should match F1 key event");
}
