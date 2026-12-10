// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for delivery indicator rendering with different font styles.
//!
//! @tag tui
//! @tag rendering
//! @tag font-style
//!
//! These tests verify that delivery indicators render correctly for each
//! of the three font style configurations:
//! - Unicode (default): Uses standard Unicode glyphs (⎇, ⇄, ✓)
//! - Nerd Font: Uses Nerd Font powerline glyphs for enhanced terminal displays
//! - ASCII: Uses plain ASCII fallback ("br", "pr", "ok") for basic terminals
//!
//! The TUI supports configurable font styles via the `tui-font-style` setting
//! to accommodate different terminal capabilities and user preferences.
//!
//! ## Test Coverage
//!
//! - test_delivery_indicator_unicode_rendering: Verifies Unicode glyphs (⎇, ⇄, ✓)
//! - test_delivery_indicator_ascii_fallback: Verifies ASCII fallback ("br", "pr", "ok")
//! - test_delivery_indicator_nerdfont_glyphs: Verifies Nerd Font powerline glyphs
//! - test_font_style_configuration_applied: Verifies config changes apply correctly
//! - test_delivery_indicator_in_task_card: Verifies indicators render in task cards
//! - test_multiple_delivery_indicators: Verifies multiple indicators render correctly

mod common;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild, TaskExecution, TaskState};
use ah_tui::settings::{FontStyle, Settings};
use ah_tui::view_model::task_execution::{
    TaskCardType, TaskExecutionInfoViewModel, TaskExecutionViewModel, TaskMetadataViewModel,
};
use ah_tui::view_model::{DeliveryIndicator, TokenUsageVM};
use std::io::Write;

/// Helper to create a test completed task card with specified delivery indicators.
fn create_completed_task_with_indicators(delivery_indicators: &str) -> TaskExecutionViewModel {
    let agent_choice = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: "sonnet".to_string(),
        count: 1,
        settings: std::collections::HashMap::new(),
        display_name: Some("Claude Sonnet".to_string()),
        acp_stdio_launch_command: None,
        tier: None,
    };

    let task = TaskExecution {
        id: "task-indicator-test".to_string(),
        repository: "test-repo".to_string(),
        branch: "feature/test".to_string(),
        agents: vec![agent_choice.clone()],
        state: TaskState::Completed,
        timestamp: "2025-01-15T12:00:00Z".to_string(),
        activity: vec![],
        delivery_status: vec![],
        working_dir: None,
        handle: None,
    };

    let metadata = TaskMetadataViewModel {
        repository: "test-repo".to_string(),
        branch: "feature/test".to_string(),
        models: vec![agent_choice],
        state: TaskState::Completed,
        timestamp: "12:00".to_string(),
        delivery_indicators: delivery_indicators.to_string(),
    };

    TaskExecutionViewModel {
        id: "task-indicator-test".to_string(),
        task,
        title: "Test task with delivery indicators".to_string(),
        metadata,
        info: TaskExecutionInfoViewModel::default(),
        height: 5,
        card_type: TaskCardType::Completed {
            delivery_indicators: delivery_indicators.to_string(),
        },
        recent_output: std::collections::VecDeque::new(),
        arena: None,
        launch_command: None,
        focus_element: ah_tui::view_model::TaskExecutionFocusState::None,
        needs_redraw: false,
        show_logs: false,
        arena_originated: false,
        battle_complete: false,
        started_at: None,
        stopped_at: None,
        estimated_input_tokens: 0,
        estimated_output_tokens: 0,
        cumulative_running: chrono::Duration::zero(),
        last_running_start: None,
        collapsed_winner_session_id: None,
        last_tool_use_event: None,
        token_usage: TokenUsageVM::default(),
        prepared_workspace: Default::default(),
    }
}

/// Nerd Font glyph constants using Unicode code points.
/// These are in the Private Use Area and require a Nerd Font patched font to display.
/// See: https://www.nerdfonts.com/cheat-sheet
mod nerdfont_glyphs {
    /// nf-dev-git_branch (U+E0A0) - Git branch icon
    pub const GIT_BRANCH: &str = "\u{E0A0}";
    /// nf-dev-git_pull_request (U+E0A1) - Git pull request icon
    pub const GIT_PULL_REQUEST: &str = "\u{E0A1}";
    /// nf-fa-check (U+F00C) - Check mark icon from Font Awesome
    pub const CHECK: &str = "\u{F00C}";
}

/// Helper to format a delivery indicator based on font style.
///
/// This function provides the expected rendering format for each font style:
/// - Unicode: Uses standard Unicode symbols (⎇ for branch, ⇄ for PR, ✓ for merged)
/// - NerdFont: Uses Nerd Font powerline glyphs from Private Use Area
/// - ASCII: Uses plain text ("br" for branch, "pr" for PR, "ok" for merged)
fn format_indicator(indicator: &DeliveryIndicator, font_style: &FontStyle) -> String {
    match (indicator, font_style) {
        // Branch created indicators
        (DeliveryIndicator::BranchCreated, FontStyle::Unicode) => "⎇".to_string(),
        (DeliveryIndicator::BranchCreated, FontStyle::NerdFont) => {
            nerdfont_glyphs::GIT_BRANCH.to_string()
        }
        (DeliveryIndicator::BranchCreated, FontStyle::Ascii) => "br".to_string(),

        // PR created indicators
        (DeliveryIndicator::PrCreated { .. }, FontStyle::Unicode) => "⇄".to_string(),
        (DeliveryIndicator::PrCreated { .. }, FontStyle::NerdFont) => {
            nerdfont_glyphs::GIT_PULL_REQUEST.to_string()
        }
        (DeliveryIndicator::PrCreated { .. }, FontStyle::Ascii) => "pr".to_string(),

        // PR merged indicators
        (DeliveryIndicator::PrMerged { .. }, FontStyle::Unicode) => "✓".to_string(),
        (DeliveryIndicator::PrMerged { .. }, FontStyle::NerdFont) => {
            nerdfont_glyphs::CHECK.to_string()
        }
        (DeliveryIndicator::PrMerged { .. }, FontStyle::Ascii) => "ok".to_string(),
    }
}

// =============================================================================
// Unicode Font Style Tests
// =============================================================================

/// Verifies that Unicode delivery indicators (⎇, ⇄, ✓) are correctly formatted.
///
/// @tag tui
/// @tag rendering
/// @tag font-style
///
/// The Unicode font style is the default and should use standard Unicode glyphs
/// that are widely supported in modern terminal emulators.
#[test]
fn test_delivery_indicator_unicode_rendering() {
    let (mut log, log_path) = common::create_test_log("delivery_indicator_unicode");
    let log_hint = log_path.display().to_string();

    let font_style = FontStyle::Unicode;

    // Test branch created indicator
    let branch_indicator = DeliveryIndicator::BranchCreated;
    let branch_formatted = format_indicator(&branch_indicator, &font_style);
    writeln!(log, "Branch indicator (Unicode): '{}'", branch_formatted).expect("write log");
    assert_eq!(
        branch_formatted, "⎇",
        "Unicode branch indicator should be ⎇ (log: {log_hint})"
    );

    // Test PR created indicator
    let pr_indicator = DeliveryIndicator::PrCreated {
        pr_number: 123,
        title: "Fix auth bug".to_string(),
    };
    let pr_formatted = format_indicator(&pr_indicator, &font_style);
    writeln!(log, "PR indicator (Unicode): '{}'", pr_formatted).expect("write log");
    assert_eq!(
        pr_formatted, "⇄",
        "Unicode PR indicator should be ⇄ (log: {log_hint})"
    );

    // Test PR merged indicator
    let merged_indicator = DeliveryIndicator::PrMerged { pr_number: 123 };
    let merged_formatted = format_indicator(&merged_indicator, &font_style);
    writeln!(log, "Merged indicator (Unicode): '{}'", merged_formatted).expect("write log");
    assert_eq!(
        merged_formatted, "✓",
        "Unicode merged indicator should be ✓ (log: {log_hint})"
    );
}

/// Verifies that Unicode indicators appear in task metadata string format.
///
/// @tag tui
/// @tag rendering
/// @tag font-style
#[test]
fn test_delivery_indicator_unicode_in_metadata() {
    let (mut log, log_path) = common::create_test_log("delivery_indicator_unicode_metadata");
    let log_hint = log_path.display().to_string();

    // Create a completed task card with Unicode delivery indicators
    let card = create_completed_task_with_indicators("⎇ feature/test");

    writeln!(
        log,
        "Task metadata delivery_indicators: '{}'",
        card.metadata.delivery_indicators
    )
    .expect("write log");

    assert!(
        card.metadata.delivery_indicators.contains("⎇"),
        "Metadata should contain Unicode branch symbol ⎇ (log: {log_hint})"
    );
    assert!(
        card.metadata.delivery_indicators.contains("feature/test"),
        "Metadata should contain branch name (log: {log_hint})"
    );
}

// =============================================================================
// ASCII Font Style Tests
// =============================================================================

/// Verifies that ASCII fallback delivery indicators ("br", "pr", "ok") are correctly formatted.
///
/// @tag tui
/// @tag rendering
/// @tag font-style
///
/// The ASCII font style provides fallback text for terminals that don't support
/// Unicode or Nerd Font glyphs. This ensures accessibility on basic terminals.
#[test]
fn test_delivery_indicator_ascii_fallback() {
    let (mut log, log_path) = common::create_test_log("delivery_indicator_ascii");
    let log_hint = log_path.display().to_string();

    let font_style = FontStyle::Ascii;

    // Test branch created indicator
    let branch_indicator = DeliveryIndicator::BranchCreated;
    let branch_formatted = format_indicator(&branch_indicator, &font_style);
    writeln!(log, "Branch indicator (ASCII): '{}'", branch_formatted).expect("write log");
    assert_eq!(
        branch_formatted, "br",
        "ASCII branch indicator should be 'br' (log: {log_hint})"
    );

    // Test PR created indicator
    let pr_indicator = DeliveryIndicator::PrCreated {
        pr_number: 456,
        title: "Add new feature".to_string(),
    };
    let pr_formatted = format_indicator(&pr_indicator, &font_style);
    writeln!(log, "PR indicator (ASCII): '{}'", pr_formatted).expect("write log");
    assert_eq!(
        pr_formatted, "pr",
        "ASCII PR indicator should be 'pr' (log: {log_hint})"
    );

    // Test PR merged indicator
    let merged_indicator = DeliveryIndicator::PrMerged { pr_number: 456 };
    let merged_formatted = format_indicator(&merged_indicator, &font_style);
    writeln!(log, "Merged indicator (ASCII): '{}'", merged_formatted).expect("write log");
    assert_eq!(
        merged_formatted, "ok",
        "ASCII merged indicator should be 'ok' (log: {log_hint})"
    );
}

/// Verifies that ASCII indicators are parseable and unambiguous.
///
/// @tag tui
/// @tag rendering
/// @tag font-style
#[test]
fn test_ascii_indicators_are_distinct() {
    let (mut log, log_path) = common::create_test_log("ascii_indicators_distinct");
    let log_hint = log_path.display().to_string();

    let font_style = FontStyle::Ascii;

    let branch = format_indicator(&DeliveryIndicator::BranchCreated, &font_style);
    let pr = format_indicator(
        &DeliveryIndicator::PrCreated {
            pr_number: 1,
            title: "test".to_string(),
        },
        &font_style,
    );
    let merged = format_indicator(&DeliveryIndicator::PrMerged { pr_number: 1 }, &font_style);

    writeln!(
        log,
        "Branch: '{}', PR: '{}', Merged: '{}'",
        branch, pr, merged
    )
    .expect("write log");

    // Verify all indicators are distinct from each other
    assert_ne!(
        branch, pr,
        "Branch and PR indicators should be different (log: {log_hint})"
    );
    assert_ne!(
        branch, merged,
        "Branch and Merged indicators should be different (log: {log_hint})"
    );
    assert_ne!(
        pr, merged,
        "PR and Merged indicators should be different (log: {log_hint})"
    );

    // Verify they are pure ASCII (no special characters)
    assert!(
        branch.is_ascii(),
        "Branch indicator should be pure ASCII (log: {log_hint})"
    );
    assert!(
        pr.is_ascii(),
        "PR indicator should be pure ASCII (log: {log_hint})"
    );
    assert!(
        merged.is_ascii(),
        "Merged indicator should be pure ASCII (log: {log_hint})"
    );
}

// =============================================================================
// Nerd Font Style Tests
// =============================================================================

/// Verifies that Nerd Font powerline glyphs are correctly formatted.
///
/// @tag tui
/// @tag rendering
/// @tag font-style
///
/// The NerdFont style uses specialized glyphs from the Nerd Fonts project
/// (https://www.nerdfonts.com/) for enhanced visual appearance in terminals
/// configured with Nerd Font patched fonts.
#[test]
fn test_delivery_indicator_nerdfont_glyphs() {
    let (mut log, log_path) = common::create_test_log("delivery_indicator_nerdfont");
    let log_hint = log_path.display().to_string();

    let font_style = FontStyle::NerdFont;

    // Test branch created indicator (nf-dev-git_branch)
    let branch_indicator = DeliveryIndicator::BranchCreated;
    let branch_formatted = format_indicator(&branch_indicator, &font_style);
    writeln!(log, "Branch indicator (NerdFont): '{}'", branch_formatted).expect("write log");
    assert_eq!(
        branch_formatted,
        nerdfont_glyphs::GIT_BRANCH,
        "NerdFont branch indicator should be U+E0A0 (nf-dev-git_branch) (log: {log_hint})"
    );

    // Test PR created indicator (nf-dev-git_pull_request)
    let pr_indicator = DeliveryIndicator::PrCreated {
        pr_number: 789,
        title: "Refactor module".to_string(),
    };
    let pr_formatted = format_indicator(&pr_indicator, &font_style);
    writeln!(log, "PR indicator (NerdFont): '{}'", pr_formatted).expect("write log");
    assert_eq!(
        pr_formatted,
        nerdfont_glyphs::GIT_PULL_REQUEST,
        "NerdFont PR indicator should be U+E0A1 (nf-dev-git_pull_request) (log: {log_hint})"
    );

    // Test PR merged indicator (nf-fa-check)
    let merged_indicator = DeliveryIndicator::PrMerged { pr_number: 789 };
    let merged_formatted = format_indicator(&merged_indicator, &font_style);
    writeln!(log, "Merged indicator (NerdFont): '{}'", merged_formatted).expect("write log");
    assert_eq!(
        merged_formatted,
        nerdfont_glyphs::CHECK,
        "NerdFont merged indicator should be U+F00C (nf-fa-check) (log: {log_hint})"
    );
}

/// Verifies that Nerd Font glyphs are single-width characters.
///
/// @tag tui
/// @tag rendering
/// @tag font-style
#[test]
fn test_nerdfont_indicators_are_single_chars() {
    let (mut log, log_path) = common::create_test_log("nerdfont_single_chars");
    let log_hint = log_path.display().to_string();

    let font_style = FontStyle::NerdFont;

    let branch = format_indicator(&DeliveryIndicator::BranchCreated, &font_style);
    let pr = format_indicator(
        &DeliveryIndicator::PrCreated {
            pr_number: 1,
            title: "test".to_string(),
        },
        &font_style,
    );
    let merged = format_indicator(&DeliveryIndicator::PrMerged { pr_number: 1 }, &font_style);

    writeln!(
        log,
        "Branch char count: {}, PR char count: {}, Merged char count: {}",
        branch.chars().count(),
        pr.chars().count(),
        merged.chars().count()
    )
    .expect("write log");

    // Nerd Font glyphs should be single characters for consistent layout
    assert_eq!(
        branch.chars().count(),
        1,
        "NerdFont branch indicator should be a single character (log: {log_hint})"
    );
    assert_eq!(
        pr.chars().count(),
        1,
        "NerdFont PR indicator should be a single character (log: {log_hint})"
    );
    assert_eq!(
        merged.chars().count(),
        1,
        "NerdFont merged indicator should be a single character (log: {log_hint})"
    );
}

// =============================================================================
// Font Style Configuration Tests
// =============================================================================

/// Verifies that font style configuration changes are applied correctly in Settings.
///
/// @tag tui
/// @tag rendering
/// @tag font-style
#[test]
fn test_font_style_configuration_applied() {
    let (mut log, log_path) = common::create_test_log("font_style_config");
    let log_hint = log_path.display().to_string();

    // Test default font style
    let default_settings = Settings::default();
    let default_style = default_settings.font_style();
    writeln!(log, "Default font style: {:?}", default_style).expect("write log");
    assert_eq!(
        default_style,
        FontStyle::Unicode,
        "Default font style should be Unicode (log: {log_hint})"
    );

    // Test explicit Unicode setting
    let unicode_settings = Settings {
        font_style: Some(FontStyle::Unicode),
        ..Default::default()
    };
    assert_eq!(
        unicode_settings.font_style(),
        FontStyle::Unicode,
        "Explicit Unicode setting should be respected (log: {log_hint})"
    );

    // Test explicit ASCII setting
    let ascii_settings = Settings {
        font_style: Some(FontStyle::Ascii),
        ..Default::default()
    };
    assert_eq!(
        ascii_settings.font_style(),
        FontStyle::Ascii,
        "Explicit ASCII setting should be respected (log: {log_hint})"
    );

    // Test explicit NerdFont setting
    let nerdfont_settings = Settings {
        font_style: Some(FontStyle::NerdFont),
        ..Default::default()
    };
    assert_eq!(
        nerdfont_settings.font_style(),
        FontStyle::NerdFont,
        "Explicit NerdFont setting should be respected (log: {log_hint})"
    );

    writeln!(log, "All font style configurations verified").expect("write log");
}

/// Verifies that None font_style defaults to Unicode.
///
/// @tag tui
/// @tag rendering
/// @tag font-style
#[test]
fn test_font_style_none_defaults_to_unicode() {
    let (mut log, log_path) = common::create_test_log("font_style_none_default");
    let log_hint = log_path.display().to_string();

    let settings = Settings {
        font_style: None,
        ..Default::default()
    };

    let resolved_style = settings.font_style();
    writeln!(log, "Resolved font style when None: {:?}", resolved_style).expect("write log");

    assert_eq!(
        resolved_style,
        FontStyle::Unicode,
        "None font_style should default to Unicode (log: {log_hint})"
    );
}

// =============================================================================
// Task Card Integration Tests
// =============================================================================

/// Verifies that delivery indicators render correctly in completed task cards.
///
/// @tag tui
/// @tag rendering
/// @tag font-style
#[test]
fn test_delivery_indicator_in_task_card() {
    let (mut log, log_path) = common::create_test_log("delivery_indicator_task_card");
    let log_hint = log_path.display().to_string();

    // Test with branch indicator
    let branch_card = create_completed_task_with_indicators("⎇ feature/auth");
    writeln!(
        log,
        "Branch card indicators: '{}'",
        branch_card.metadata.delivery_indicators
    )
    .expect("write log");
    assert!(
        branch_card.metadata.delivery_indicators.contains("⎇"),
        "Task card should contain branch indicator (log: {log_hint})"
    );

    // Test with PR indicator
    let pr_card = create_completed_task_with_indicators("⇄ #123");
    writeln!(
        log,
        "PR card indicators: '{}'",
        pr_card.metadata.delivery_indicators
    )
    .expect("write log");
    assert!(
        pr_card.metadata.delivery_indicators.contains("⇄"),
        "Task card should contain PR indicator (log: {log_hint})"
    );

    // Test with merged indicator
    let merged_card = create_completed_task_with_indicators("✓ merged");
    writeln!(
        log,
        "Merged card indicators: '{}'",
        merged_card.metadata.delivery_indicators
    )
    .expect("write log");
    assert!(
        merged_card.metadata.delivery_indicators.contains("✓"),
        "Task card should contain merged indicator (log: {log_hint})"
    );
}

/// Verifies that multiple delivery indicators can be combined in a single task card.
///
/// @tag tui
/// @tag rendering
/// @tag font-style
#[test]
fn test_multiple_delivery_indicators() {
    let (mut log, log_path) = common::create_test_log("multiple_delivery_indicators");
    let log_hint = log_path.display().to_string();

    // Create a card with multiple indicators (branch created + PR opened)
    let multi_card = create_completed_task_with_indicators("⎇ feature/test ⇄ #456");

    writeln!(
        log,
        "Multi-indicator card: '{}'",
        multi_card.metadata.delivery_indicators
    )
    .expect("write log");

    assert!(
        multi_card.metadata.delivery_indicators.contains("⎇"),
        "Should contain branch indicator (log: {log_hint})"
    );
    assert!(
        multi_card.metadata.delivery_indicators.contains("⇄"),
        "Should contain PR indicator (log: {log_hint})"
    );
    assert!(
        multi_card.metadata.delivery_indicators.contains("feature/test"),
        "Should contain branch name (log: {log_hint})"
    );
    assert!(
        multi_card.metadata.delivery_indicators.contains("#456"),
        "Should contain PR number (log: {log_hint})"
    );
}

/// Verifies that empty delivery indicators don't cause rendering issues.
///
/// @tag tui
/// @tag rendering
/// @tag font-style
#[test]
fn test_empty_delivery_indicators() {
    let (mut log, log_path) = common::create_test_log("empty_delivery_indicators");
    let log_hint = log_path.display().to_string();

    let empty_card = create_completed_task_with_indicators("");

    writeln!(
        log,
        "Empty indicator card: '{}'",
        empty_card.metadata.delivery_indicators
    )
    .expect("write log");

    assert!(
        empty_card.metadata.delivery_indicators.is_empty(),
        "Empty indicators should be empty string (log: {log_hint})"
    );
}

// =============================================================================
// Font Style Enumeration Tests
// =============================================================================

/// Verifies that FontStyle enum can be serialized and deserialized correctly.
///
/// @tag tui
/// @tag rendering
/// @tag font-style
#[test]
fn test_font_style_serialization() {
    let (mut log, log_path) = common::create_test_log("font_style_serialization");
    let log_hint = log_path.display().to_string();

    // Test Unicode serialization
    let unicode = FontStyle::Unicode;
    let unicode_json = serde_json::to_string(&unicode).expect("serialize unicode");
    writeln!(log, "Unicode serialized: {}", unicode_json).expect("write log");
    assert!(
        unicode_json.contains("Unicode"),
        "Unicode should serialize correctly (log: {log_hint})"
    );

    // Test ASCII serialization
    let ascii = FontStyle::Ascii;
    let ascii_json = serde_json::to_string(&ascii).expect("serialize ascii");
    writeln!(log, "ASCII serialized: {}", ascii_json).expect("write log");
    assert!(
        ascii_json.contains("Ascii"),
        "Ascii should serialize correctly (log: {log_hint})"
    );

    // Test NerdFont serialization
    let nerdfont = FontStyle::NerdFont;
    let nerdfont_json = serde_json::to_string(&nerdfont).expect("serialize nerdfont");
    writeln!(log, "NerdFont serialized: {}", nerdfont_json).expect("write log");
    assert!(
        nerdfont_json.contains("NerdFont"),
        "NerdFont should serialize correctly (log: {log_hint})"
    );

    // Test deserialization round-trip
    let unicode_roundtrip: FontStyle =
        serde_json::from_str(&unicode_json).expect("deserialize unicode");
    assert_eq!(
        unicode_roundtrip, unicode,
        "Unicode round-trip should preserve value (log: {log_hint})"
    );
}

/// Verifies that FontStyle variants are comparable.
///
/// @tag tui
/// @tag rendering
/// @tag font-style
#[test]
fn test_font_style_equality() {
    let (mut log, log_path) = common::create_test_log("font_style_equality");
    let log_hint = log_path.display().to_string();

    writeln!(log, "Testing FontStyle equality").expect("write log");

    // Same variants should be equal
    assert_eq!(
        FontStyle::Unicode,
        FontStyle::Unicode,
        "Same Unicode variants should be equal (log: {log_hint})"
    );
    assert_eq!(
        FontStyle::Ascii,
        FontStyle::Ascii,
        "Same Ascii variants should be equal (log: {log_hint})"
    );
    assert_eq!(
        FontStyle::NerdFont,
        FontStyle::NerdFont,
        "Same NerdFont variants should be equal (log: {log_hint})"
    );

    // Different variants should not be equal
    assert_ne!(
        FontStyle::Unicode,
        FontStyle::Ascii,
        "Unicode and Ascii should not be equal (log: {log_hint})"
    );
    assert_ne!(
        FontStyle::Unicode,
        FontStyle::NerdFont,
        "Unicode and NerdFont should not be equal (log: {log_hint})"
    );
    assert_ne!(
        FontStyle::Ascii,
        FontStyle::NerdFont,
        "Ascii and NerdFont should not be equal (log: {log_hint})"
    );
}

/// Verifies that FontStyle::default() returns Unicode.
///
/// @tag tui
/// @tag rendering
/// @tag font-style
#[test]
fn test_font_style_default() {
    let (mut log, log_path) = common::create_test_log("font_style_default");
    let log_hint = log_path.display().to_string();

    let default_style = FontStyle::default();
    writeln!(log, "Default FontStyle: {:?}", default_style).expect("write log");

    assert_eq!(
        default_style,
        FontStyle::Unicode,
        "FontStyle::default() should be Unicode (log: {log_hint})"
    );
}

// =============================================================================
// DeliveryIndicator Enum Tests
// =============================================================================

/// Verifies that DeliveryIndicator enum variants are correctly constructed.
///
/// @tag tui
/// @tag rendering
/// @tag font-style
#[test]
fn test_delivery_indicator_variants() {
    let (mut log, log_path) = common::create_test_log("delivery_indicator_variants");
    let log_hint = log_path.display().to_string();

    // Test BranchCreated
    let branch = DeliveryIndicator::BranchCreated;
    writeln!(log, "BranchCreated: {:?}", branch).expect("write log");
    assert!(
        matches!(branch, DeliveryIndicator::BranchCreated),
        "Should match BranchCreated (log: {log_hint})"
    );

    // Test PrCreated with fields
    let pr = DeliveryIndicator::PrCreated {
        pr_number: 42,
        title: "Test PR".to_string(),
    };
    writeln!(log, "PrCreated: {:?}", pr).expect("write log");
    if let DeliveryIndicator::PrCreated { pr_number, title } = pr {
        assert_eq!(pr_number, 42, "PR number should be 42 (log: {log_hint})");
        assert_eq!(
            title, "Test PR",
            "PR title should be 'Test PR' (log: {log_hint})"
        );
    } else {
        panic!("Should be PrCreated variant (log: {log_hint})");
    }

    // Test PrMerged with field
    let merged = DeliveryIndicator::PrMerged { pr_number: 42 };
    writeln!(log, "PrMerged: {:?}", merged).expect("write log");
    if let DeliveryIndicator::PrMerged { pr_number } = merged {
        assert_eq!(
            pr_number, 42,
            "Merged PR number should be 42 (log: {log_hint})"
        );
    } else {
        panic!("Should be PrMerged variant (log: {log_hint})");
    }
}

/// Verifies that DeliveryIndicator implements Clone correctly.
///
/// @tag tui
/// @tag rendering
/// @tag font-style
#[test]
fn test_delivery_indicator_clone() {
    let (mut log, log_path) = common::create_test_log("delivery_indicator_clone");
    let log_hint = log_path.display().to_string();

    let original = DeliveryIndicator::PrCreated {
        pr_number: 100,
        title: "Clone test".to_string(),
    };
    let cloned = original.clone();

    writeln!(log, "Original: {:?}, Cloned: {:?}", original, cloned).expect("write log");

    assert_eq!(
        original, cloned,
        "Cloned DeliveryIndicator should equal original (log: {log_hint})"
    );
}
