// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M1 Card Rendering Infrastructure Verification Tests
//!
//! These tests verify the core card rendering infrastructure for the M1 milestone:
//! - CardHeader renders a 3-line floating title box per mockup specification
//! - ControlBox renders copy/expand/timestamp segments correctly
//! - Theme includes dim_border, dim_text, dim_error for forking display
//!
//! See `specs/Public/UI-Enhancements.status.org` for milestone details.

use ah_tui::theme::Theme;
use ah_tui::view::agent_session_view::{
    Card, ContentArea, ContentLine, ControlBox, ControlSegment,
};
use ah_tui::view::title_box::{TitleBox, render_title_box_three_lines, title_box_width};
use ratatui::style::{Color, Style};
use ratatui::{Terminal, backend::TestBackend, buffer::Buffer};
use std::borrow::Cow;

// ============================================================================
// Test Support Utilities
// ============================================================================

/// Extract text content from a row in the buffer.
fn get_row_text(buffer: &Buffer, y: u16) -> String {
    let mut line = String::with_capacity(buffer.area().width as usize);
    for x in 0..buffer.area().width {
        let symbol = buffer.cell((x, y)).unwrap().symbol();
        line.push(symbol.chars().next().unwrap_or(' '));
    }
    line
}

// ============================================================================
// Test 1: test_card_header_renders_floating_box
// Verifies CardHeader renders 3-line floating title per mockup lines 255-310
// ============================================================================

/// M1 Verification: CardHeader renders a 3-line floating title box.
///
/// The card header consists of three rows as per the mockup specification:
/// - Top row:    ╭─────╮ (top cap of the floating box)
/// - Middle row: ┤ LABEL ├─ (label straddling the card border)
/// - Bottom row: ╰─────╯ (bottom cap closing the floating box)
///
/// This test verifies:
/// 1. The TitleBox component renders across exactly 3 lines
/// 2. The correct box-drawing characters are used for the rounded corners
/// 3. The label is correctly positioned in the middle row
/// 4. The connecting horizontal lines (─) span the appropriate width
#[test]
fn test_card_header_renders_floating_box() {
    // Create a test terminal buffer
    let mut terminal = Terminal::new(TestBackend::new(40, 5)).unwrap();

    terminal
        .draw(|frame| {
            let theme = Theme::default();

            // Render the title box using the render_title_box_three_lines function
            // This is the same function used by Card::render internally
            let x = 2;
            let top_y = 0;
            let label = "THOUGHT";

            let width =
                render_title_box_three_lines(frame, x, top_y, label, theme.border, theme.text);

            // Verify the width calculation is correct
            let expected_width = title_box_width(label) as u16;
            assert_eq!(
                width, expected_width,
                "render_title_box_three_lines should return the correct width"
            );
        })
        .unwrap();

    let buffer = terminal.backend().buffer().clone();

    // Extract the three rows where the title box was rendered
    let row0 = get_row_text(&buffer, 0);
    let row1 = get_row_text(&buffer, 1);
    let row2 = get_row_text(&buffer, 2);

    // Verify top row contains the top cap: ╭─────╮
    assert!(
        row0.contains("╭"),
        "Top row should contain '╭' (top-left corner). Got: {}",
        row0
    );
    assert!(
        row0.contains("╮"),
        "Top row should contain '╮' (top-right corner). Got: {}",
        row0
    );
    assert!(
        row0.contains("─"),
        "Top row should contain '─' (horizontal line). Got: {}",
        row0
    );

    // Verify middle row contains: ┤ THOUGHT ├─
    assert!(
        row1.contains("┤"),
        "Middle row should contain '┤' (left connector). Got: {}",
        row1
    );
    assert!(
        row1.contains("THOUGHT"),
        "Middle row should contain the label 'THOUGHT'. Got: {}",
        row1
    );
    assert!(
        row1.contains("├"),
        "Middle row should contain '├' (right connector). Got: {}",
        row1
    );

    // Verify bottom row contains: ╰─────╯
    assert!(
        row2.contains("╰"),
        "Bottom row should contain '╰' (bottom-left corner). Got: {}",
        row2
    );
    assert!(
        row2.contains("╯"),
        "Bottom row should contain '╯' (bottom-right corner). Got: {}",
        row2
    );
    assert!(
        row2.contains("─"),
        "Bottom row should contain '─' (horizontal line). Got: {}",
        row2
    );
}

/// Verify that the TitleBox struct correctly calculates its width.
#[test]
fn test_title_box_width_calculation() {
    // Test various label lengths
    let test_cases = vec![
        ("RAN", 8),      // "RAN" (3) + 5 for border chars
        ("THOUGHT", 12), // "THOUGHT" (7) + 5
        ("EDITED", 11),  // "EDITED" (6) + 5
        ("READ", 9),     // "READ" (4) + 5
        ("DELETED", 12), // "DELETED" (7) + 5
        ("PLAN", 9),     // "PLAN" (4) + 5
        ("A", 6),        // Single char (1) + 5
    ];

    for (label, expected_width) in test_cases {
        let width = title_box_width(label);
        assert_eq!(
            width, expected_width,
            "TitleBox for '{}' should have width {}, got {}",
            label, expected_width, width
        );
    }
}

/// Verify that TitleBox renders correctly with various labels.
#[test]
fn test_title_box_renders_various_labels() {
    let labels = vec!["RAN", "THOUGHT", "EDITED", "READ", "DELETED", "PLAN"];

    for label in labels {
        let mut terminal = Terminal::new(TestBackend::new(30, 4)).unwrap();

        terminal
            .draw(|frame| {
                let theme = Theme::default();
                render_title_box_three_lines(frame, 1, 0, label, theme.border, theme.text);
            })
            .unwrap();

        let buffer = terminal.backend().buffer().clone();
        let row1 = get_row_text(&buffer, 1);

        assert!(
            row1.contains(label),
            "Title box should contain label '{}'. Got: {}",
            label,
            row1
        );
    }
}

// ============================================================================
// Test 2: test_card_control_box_segments
// Verifies control box renders copy/expand/timestamp segments
// ============================================================================

/// M1 Verification: ControlBox renders copy/expand/timestamp segments.
///
/// The control box appears on the right side of the card header and contains
/// interactive segments separated by vertical bars:
/// - Copy button (❐): For copying card content to clipboard
/// - Expand/Collapse button (▼/▲): For toggling card expansion
/// - Timestamp: Shows when the action occurred or elapsed time
///
/// Running commands additionally have a Stop button (■) as the first segment.
///
/// This test verifies:
/// 1. Standard segments are created correctly (copy, expand, timestamp)
/// 2. The segment structure matches the expected format
/// 3. Each segment has proper width calculations
/// 4. Running command segments include the stop button
#[test]
fn test_card_control_box_segments() {
    let theme = Theme::default();

    // Test standard control segments (non-running card)
    let copy_segment = ControlSegment::new("❐", Style::default().fg(theme.muted));
    let expand_segment = ControlSegment::new("▼", Style::default().fg(theme.muted));
    let timestamp_segment = ControlSegment::new("14:22", Style::default().fg(theme.muted));

    // Verify copy button segment
    assert_eq!(
        copy_segment.content, "❐",
        "Copy button should have '❐' content"
    );
    assert!(
        copy_segment.width >= 3,
        "Copy button width should be at least MIN_SEGMENT_WIDTH (3)"
    );
    assert_eq!(
        copy_segment.style.fg,
        Some(theme.muted),
        "Copy button should use muted color"
    );

    // Verify expand button segment
    assert_eq!(
        expand_segment.content, "▼",
        "Expand button should have '▼' content"
    );
    assert!(
        expand_segment.width >= 3,
        "Expand button width should be at least MIN_SEGMENT_WIDTH (3)"
    );

    // Verify timestamp segment
    assert_eq!(
        timestamp_segment.content, "14:22",
        "Timestamp should preserve the time text"
    );
    assert_eq!(
        timestamp_segment.width, 5,
        "Timestamp '14:22' should have width 5"
    );
}

/// Verify ControlBox with stop button for running commands.
#[test]
fn test_control_box_with_stop_button() {
    let theme = Theme::default();

    // Create segments for a running command
    let stop_segment = ControlSegment::new("■", Style::default().fg(theme.dim_error));
    let copy_segment = ControlSegment::new("❐", Style::default().fg(theme.muted));
    let expand_segment = ControlSegment::new("▼", Style::default().fg(theme.muted));
    let timestamp_segment = ControlSegment::new("0:05", Style::default().fg(theme.muted));

    // Verify stop button segment
    assert_eq!(
        stop_segment.content, "■",
        "Stop button should have '■' content"
    );
    assert_eq!(
        stop_segment.style.fg,
        Some(theme.dim_error),
        "Stop button should use dim_error color"
    );

    // Create the ControlBox
    let control_box = ControlBox {
        segments: vec![
            stop_segment,
            copy_segment,
            expand_segment,
            timestamp_segment,
        ],
        focused_segment: None,
    };

    // Verify segment count for running commands
    assert_eq!(
        control_box.segments.len(),
        4,
        "Running command control box should have 4 segments"
    );

    // Verify first segment is the stop button
    assert_eq!(
        control_box.segments[0].content, "■",
        "First segment should be stop button"
    );
}

/// Verify ControlBox measure returns correct dimensions.
#[test]
fn test_control_box_measure() {
    use ah_tui::view::agent_session_view::Measureable;

    let theme = Theme::default();

    // Create a standard control box with 3 segments
    let control_box = ControlBox {
        segments: vec![
            ControlSegment::new("❐", Style::default().fg(theme.muted)),
            ControlSegment::new("▼", Style::default().fg(theme.muted)),
            ControlSegment::new("14:22", Style::default().fg(theme.muted)),
        ],
        focused_segment: None,
    };

    let size = control_box.measure(100);

    // Width calculation:
    // Leading ┤ (1) + segment1 (3+2) + separator (1) + segment2 (3+2) + separator (1) + segment3 (5+2) + trailing ├ (1)
    // = 1 + 5 + 1 + 5 + 1 + 7 + 1 = 21
    assert!(
        size.width >= 20,
        "ControlBox width should be at least 20. Got: {}",
        size.width
    );

    // Height should always be 1 (single row)
    assert_eq!(size.height, 1, "ControlBox height should be 1");
}

/// Verify collapse button has the correct content.
#[test]
fn test_collapse_button_segment() {
    let theme = Theme::default();

    // Create collapse button (for expanded cards)
    let collapse_segment = ControlSegment::new("▲", Style::default().fg(theme.muted));

    assert_eq!(
        collapse_segment.content, "▲",
        "Collapse button should have '▲' content"
    );
}

// ============================================================================
// Test 3: test_theme_dim_colors
// Verifies Theme includes dim_border, dim_text for forking display
// ============================================================================

/// M1 Verification: Theme includes dim_border, dim_text, dim_error for forking display.
///
/// When events are below the fork point or the user has scrolled up (auto_follow=false),
/// cards are rendered with dimmed styling to indicate their inactive/historical state:
/// - dim_border: Dimmer border color for inactive cards
/// - dim_text: Dimmer text color for inactive cards
/// - dim_error: Dimmer error color for stop buttons on inactive running commands
///
/// This test verifies:
/// 1. Theme::default() includes dim_border, dim_text, dim_error fields
/// 2. These colors are distinct from their normal counterparts
/// 3. These colors have lower brightness (are visually dimmer)
/// 4. Both default and high_contrast themes define these colors
#[test]
fn test_theme_dim_colors() {
    let theme = Theme::default();

    // Verify dim_text exists and has expected PRD value
    // PRD specifies dim_text as Color::Rgb(90, 95, 110) for Catppuccin Mocha
    let expected_dim_text = Color::Rgb(90, 95, 110);
    assert_eq!(
        theme.dim_text, expected_dim_text,
        "Theme::default() dim_text should be RGB(90, 95, 110) per PRD specification"
    );

    // Verify dim_border exists and has expected PRD value
    // PRD specifies dim_border as Color::Rgb(45, 47, 60) for Catppuccin Mocha
    let expected_dim_border = Color::Rgb(45, 47, 60);
    assert_eq!(
        theme.dim_border, expected_dim_border,
        "Theme::default() dim_border should be RGB(45, 47, 60) per PRD specification"
    );

    // Verify dim_error exists and has expected PRD value
    // PRD specifies dim_error as Color::Rgb(110, 60, 75) for Catppuccin Mocha
    let expected_dim_error = Color::Rgb(110, 60, 75);
    assert_eq!(
        theme.dim_error, expected_dim_error,
        "Theme::default() dim_error should be RGB(110, 60, 75) per PRD specification"
    );
}

/// Verify dim colors are distinct from their normal counterparts.
#[test]
fn test_dim_colors_distinct_from_normal() {
    let theme = Theme::default();

    // dim_text should be different from text
    assert_ne!(
        theme.dim_text, theme.text,
        "dim_text should be different from text for visual distinction"
    );

    // dim_border should be different from border
    assert_ne!(
        theme.dim_border, theme.border,
        "dim_border should be different from border for visual distinction"
    );

    // dim_error should be different from error
    assert_ne!(
        theme.dim_error, theme.error,
        "dim_error should be different from error for visual distinction"
    );
}

/// Verify dim colors have lower brightness than their normal counterparts.
#[test]
fn test_dim_colors_have_lower_brightness() {
    let theme = Theme::default();

    // Helper to calculate approximate brightness (simple RGB sum)
    fn brightness(color: Color) -> u32 {
        match color {
            Color::Rgb(r, g, b) => (r as u32) + (g as u32) + (b as u32),
            _ => 0,
        }
    }

    // dim_text should be dimmer (lower brightness) than text
    let text_brightness = brightness(theme.text);
    let dim_text_brightness = brightness(theme.dim_text);
    assert!(
        dim_text_brightness < text_brightness,
        "dim_text (brightness={}) should be dimmer than text (brightness={})",
        dim_text_brightness,
        text_brightness
    );

    // dim_border should be dimmer than border
    let border_brightness = brightness(theme.border);
    let dim_border_brightness = brightness(theme.dim_border);
    assert!(
        dim_border_brightness < border_brightness,
        "dim_border (brightness={}) should be dimmer than border (brightness={})",
        dim_border_brightness,
        border_brightness
    );

    // dim_error should be dimmer than error
    let error_brightness = brightness(theme.error);
    let dim_error_brightness = brightness(theme.dim_error);
    assert!(
        dim_error_brightness < error_brightness,
        "dim_error (brightness={}) should be dimmer than error (brightness={})",
        dim_error_brightness,
        error_brightness
    );
}

/// Verify high_contrast theme also includes dim colors.
#[test]
fn test_high_contrast_theme_dim_colors() {
    let theme = Theme::high_contrast();

    // PRD specifies high contrast dim_text as Color::Rgb(100, 116, 139) (slate-500)
    let expected_dim_text = Color::Rgb(100, 116, 139);
    assert_eq!(
        theme.dim_text, expected_dim_text,
        "High contrast dim_text should be RGB(100, 116, 139) (slate-500) per PRD specification"
    );

    // PRD specifies high contrast dim_border as Color::Rgb(51, 65, 85) (slate-700)
    let expected_dim_border = Color::Rgb(51, 65, 85);
    assert_eq!(
        theme.dim_border, expected_dim_border,
        "High contrast dim_border should be RGB(51, 65, 85) (slate-700) per PRD specification"
    );

    // PRD specifies high contrast dim_error as Color::Rgb(127, 29, 29) (red-800)
    let expected_dim_error = Color::Rgb(127, 29, 29);
    assert_eq!(
        theme.dim_error, expected_dim_error,
        "High contrast dim_error should be RGB(127, 29, 29) (red-800) per PRD specification"
    );
}

/// Verify dim colors are accessible via Theme::get_color method.
#[test]
fn test_dim_colors_accessible_via_get_color() {
    let theme = Theme::default();

    // Verify dim_text is accessible
    let dim_text = theme.get_color("dim_text");
    assert_eq!(
        dim_text,
        Some(theme.dim_text),
        "get_color('dim_text') should return the dim_text color"
    );

    // Also test kebab-case variant
    let dim_text_kebab = theme.get_color("dim-text");
    assert_eq!(
        dim_text_kebab,
        Some(theme.dim_text),
        "get_color('dim-text') should return the dim_text color"
    );

    // Verify dim_border is accessible
    let dim_border = theme.get_color("dim_border");
    assert_eq!(
        dim_border,
        Some(theme.dim_border),
        "get_color('dim_border') should return the dim_border color"
    );

    // Also test kebab-case variant
    let dim_border_kebab = theme.get_color("dim-border");
    assert_eq!(
        dim_border_kebab,
        Some(theme.dim_border),
        "get_color('dim-border') should return the dim_border color"
    );

    // Verify dim_error is accessible
    let dim_error = theme.get_color("dim_error");
    assert_eq!(
        dim_error,
        Some(theme.dim_error),
        "get_color('dim_error') should return the dim_error color"
    );

    // Also test kebab-case variant
    let dim_error_kebab = theme.get_color("dim-error");
    assert_eq!(
        dim_error_kebab,
        Some(theme.dim_error),
        "get_color('dim-error') should return the dim_error color"
    );
}

// ============================================================================
// Additional Card Rendering Infrastructure Tests
// ============================================================================

/// Verify Card component correctly integrates TitleBox and ControlBox.
#[test]
fn test_card_integrates_title_and_control_box() {
    let theme = Theme::default();

    // Create a complete Card with all components
    let title_box = TitleBox {
        label: Cow::Borrowed("THOUGHT"),
    };

    let control_box = ControlBox {
        segments: vec![
            ControlSegment::new("❐", Style::default().fg(theme.muted)),
            ControlSegment::new("▼", Style::default().fg(theme.muted)),
            ControlSegment::new("14:22", Style::default().fg(theme.muted)),
        ],
        focused_segment: None,
    };

    let content_area = ContentArea {
        lines: vec![ContentLine::plain("This is a thought card.")],
    };

    let card = Card {
        title_box: Some(title_box),
        control_box,
        content_area,
    };

    // Verify the card has the expected structure
    assert!(card.title_box.is_some(), "Card should have a title box");
    assert_eq!(
        card.title_box.as_ref().unwrap().label,
        "THOUGHT",
        "Title box should have label 'THOUGHT'"
    );
    assert_eq!(
        card.control_box.segments.len(),
        3,
        "Control box should have 3 segments"
    );
    assert_eq!(
        card.content_area.lines.len(),
        1,
        "Content area should have 1 line"
    );
}

/// Verify ControlSegment From implementations work correctly.
#[test]
fn test_control_segment_from_implementations() {
    // From &str
    let from_str: ControlSegment = "test".into();
    assert_eq!(from_str.content, "test");
    assert_eq!(from_str.style, Style::default());
    assert_eq!(from_str.width, 4);

    // From String
    let from_string: ControlSegment = String::from("test2").into();
    assert_eq!(from_string.content, "test2");
    assert_eq!(from_string.style, Style::default());
    assert_eq!(from_string.width, 5);
}

/// Verify ContentLine variants work correctly.
#[test]
fn test_content_line_variants() {
    let theme = Theme::default();

    // Plain content line
    let plain = ContentLine::plain("Hello, world!");
    assert_eq!(plain.text, "Hello, world!");
    assert!(plain.style.is_none());
    assert!(!plain.has_spans());
    assert!(!plain.is_stderr);

    // Styled content line
    let style = Style::default().fg(theme.primary);
    let styled = ContentLine::styled("Styled text", style);
    assert_eq!(styled.text, "Styled text");
    assert_eq!(styled.style, Some(style));
    assert!(!styled.has_spans());

    // Multi-span content line
    let spans = ContentLine::with_spans(vec![
        ("file.rs ".to_string(), None),
        ("+5".to_string(), Some(Style::default().fg(theme.accent))),
        (" ".to_string(), None),
        ("-3".to_string(), Some(Style::default().fg(theme.error))),
    ]);
    assert!(spans.has_spans());
    assert_eq!(spans.spans.len(), 4);

    // Stderr content line
    let stderr = ContentLine::stderr("Error message");
    assert_eq!(stderr.text, "Error message");
    assert!(stderr.is_stderr);

    // with_stderr builder
    let with_stderr = ContentLine::plain("Warning").with_stderr(true);
    assert!(with_stderr.is_stderr);
}
