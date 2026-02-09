// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Activity card trait for abstracting over different card types in the TUI.
//!
//! This module provides the `ActivityCard` trait which defines a common interface
//! for rendering different types of activity cards (RAN, THOUGHT, EDITED, READ,
//! DELETED, PLAN, USER) in the Agent Activity timeline.
//!
//! ## Design Rationale
//!
//! The trait abstracts over the visual and behavioral differences between card types:
//! - **RAN cards**: Show command execution with accent (success) or error (failure) title colors
//! - **THOUGHT cards**: Agent reasoning with primary color titles
//! - **EDITED cards**: File modifications with warning color titles
//! - **READ cards**: File reads with muted color titles
//! - **DELETED cards**: File deletions with error color titles
//! - **PLAN cards**: Task planning with primary color titles
//! - **USER cards**: User input with accent color titles
//!
//! ## Control Segments
//!
//! All cards share common control segments in their title bar:
//! - **Copy button** (❐): Copies card content to clipboard
//! - **Expand/Collapse button** (▼/▲): Toggles card expansion state
//! - **Timestamp**: Shows when the action occurred or elapsed time
//!
//! Some card types have additional controls:
//! - **RAN cards (running)**: Stop button (■) to interrupt execution

use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Style},
};

use super::Theme;

// ============================================================================
// CARD TYPE CONSTANTS
// ============================================================================

/// Card type identifier for command execution cards.
pub const CARD_TYPE_RAN: &str = "RAN";

/// Card type identifier for running command cards.
pub const CARD_TYPE_RUNNING: &str = "RUNNING";

/// Card type identifier for agent thought/reasoning cards.
pub const CARD_TYPE_THOUGHT: &str = "THOUGHT";

/// Card type identifier for file edit cards.
pub const CARD_TYPE_EDITED: &str = "EDITED";

/// Card type identifier for file read cards.
pub const CARD_TYPE_READ: &str = "READ";

/// Card type identifier for file deletion cards.
pub const CARD_TYPE_DELETED: &str = "DELETED";

/// Card type identifier for plan cards.
pub const CARD_TYPE_PLAN: &str = "PLAN";

/// Card type identifier for plan update cards.
pub const CARD_TYPE_PLAN_UPDATE: &str = "PLAN UPDATE";

/// Card type identifier for user input cards.
/// Note: The actual title varies (e.g., "YOU WROTE", "JOHN SAID").
pub const CARD_TYPE_USER: &str = "USER";

// ============================================================================
// CONTROL SEGMENT
// ============================================================================

/// A segment in the card's control box (e.g., Copy button, Expand button, Timestamp).
///
/// Control segments are rendered in a horizontal row at the top-right of the card,
/// integrated into the card's border. Each segment has content text, a style for
/// coloring, and a calculated width for layout purposes.
///
/// # Example
///
/// ```ignore
/// let copy_button = ControlSegment::new("❐", Style::default().fg(theme.muted));
/// let expand_button = ControlSegment::new("▼", Style::default().fg(theme.muted));
/// let timestamp = ControlSegment::new("14:22", Style::default().fg(theme.muted));
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct ControlSegment {
    /// The text content displayed in the segment (e.g., "❐", "▼", "14:22").
    pub content: String,

    /// The style applied to the segment content (foreground color, modifiers).
    pub style: Style,

    /// The calculated width of the segment in terminal columns.
    /// This accounts for unicode width of the content.
    pub width: usize,
}

/// Minimum width for a control segment to ensure proper visual appearance.
const MIN_SEGMENT_WIDTH: usize = 3;

impl ControlSegment {
    /// Creates a new control segment with the given content and style.
    ///
    /// The width is automatically calculated based on the unicode width of the content,
    /// with a minimum width of `MIN_SEGMENT_WIDTH` to ensure proper visual appearance.
    ///
    /// # Arguments
    ///
    /// * `content` - The text to display in the segment
    /// * `style` - The ratatui style to apply to the content
    ///
    /// # Example
    ///
    /// ```ignore
    /// let segment = ControlSegment::new("❐", Style::default().fg(theme.muted));
    /// ```
    pub fn new(content: impl Into<String>, style: Style) -> Self {
        let content = content.into();
        let width = unicode_width::UnicodeWidthStr::width(content.as_str()).max(MIN_SEGMENT_WIDTH);
        Self {
            content,
            width,
            style,
        }
    }

    /// Creates a control segment with default (unstyled) appearance.
    ///
    /// This is useful for creating segments that will have their style
    /// determined later based on focus state or other context.
    pub fn plain(content: impl Into<String>) -> Self {
        let content = content.into();
        let width = unicode_width::UnicodeWidthStr::width(content.as_str()).max(MIN_SEGMENT_WIDTH);
        Self {
            content,
            width,
            style: Style::default(),
        }
    }

    /// Creates a copy button segment with the standard icon.
    pub fn copy_button(theme: &Theme) -> Self {
        Self::new("❐", Style::default().fg(theme.muted))
    }

    /// Creates an expand button segment (for collapsed cards).
    pub fn expand_button(theme: &Theme) -> Self {
        Self::new("▼", Style::default().fg(theme.muted))
    }

    /// Creates a collapse button segment (for expanded cards).
    pub fn collapse_button(theme: &Theme) -> Self {
        Self::new("▲", Style::default().fg(theme.muted))
    }

    /// Creates a stop button segment for running commands.
    ///
    /// Uses dim error color by default; should be brightened to error
    /// color when focused.
    pub fn stop_button(theme: &Theme) -> Self {
        Self::new("■", Style::default().fg(theme.dim_error))
    }

    /// Creates a timestamp segment.
    pub fn timestamp(time_str: impl Into<String>, theme: &Theme) -> Self {
        Self::new(time_str, Style::default().fg(theme.muted))
    }
}

impl From<&str> for ControlSegment {
    fn from(s: &str) -> Self {
        ControlSegment::plain(s)
    }
}

impl From<String> for ControlSegment {
    fn from(s: String) -> Self {
        ControlSegment::plain(s)
    }
}

// ============================================================================
// ACTIVITY CARD TRAIT
// ============================================================================

/// Trait for activity cards in the Agent Activity timeline.
///
/// This trait provides a common interface for different types of activity cards,
/// allowing the timeline renderer to work with any card type uniformly while
/// preserving type-specific styling and behavior.
///
/// ## Implementors
///
/// Card types that implement this trait:
/// - **RanCard**: Command execution results
/// - **ThoughtCard**: Agent reasoning and thought processes
/// - **EditedCard**: File modification summaries with diffs
/// - **ReadCard**: File read operations
/// - **DeletedCard**: File deletion records
/// - **PlanCard**: Task planning entries
/// - **UserCard**: User input messages
///
/// ## Rendering Pipeline
///
/// The trait methods are called in this order during rendering:
/// 1. `card_type()` - Determines the title label
/// 2. `title_color()` - Determines the title text color
/// 3. `control_segments()` - Provides the control box buttons
/// 4. `render_body()` - Renders the card content
///
/// ## Example Implementation
///
/// ```ignore
/// struct ThoughtCard {
///     content: String,
///     timestamp: String,
/// }
///
/// impl ActivityCard for ThoughtCard {
///     fn card_type(&self) -> &str {
///         CARD_TYPE_THOUGHT
///     }
///
///     fn title_color(&self, theme: &Theme) -> Color {
///         theme.primary
///     }
///
///     fn render_body(&self, frame: &mut Frame, area: Rect, theme: &Theme) {
///         // Render thought content with markdown formatting
///     }
///
///     fn control_segments(&self, theme: &Theme) -> Vec<ControlSegment> {
///         vec![
///             ControlSegment::copy_button(theme),
///             ControlSegment::expand_button(theme),
///             ControlSegment::timestamp(&self.timestamp, theme),
///         ]
///     }
/// }
/// ```
pub trait ActivityCard {
    /// Returns the card type identifier (e.g., "RAN", "THOUGHT", "EDITED").
    ///
    /// This value is typically displayed in the card's title box and is used
    /// to differentiate between card types in the UI.
    ///
    /// Note: Some card types have dynamic titles (e.g., "RAN grep" or "YOU WROTE").
    /// In these cases, this method should return just the base type ("RAN" or "USER")
    /// and the full title should be constructed by the renderer using additional context.
    fn card_type(&self) -> &str;

    /// Returns the color to use for the card's title text.
    ///
    /// Different card types use different colors to provide visual distinction:
    /// - **RAN**: `theme.accent` for success, `theme.error` for failure
    /// - **THOUGHT**: `theme.primary`
    /// - **EDITED**: `theme.warning`
    /// - **READ**: `theme.muted`
    /// - **DELETED**: `theme.error`
    /// - **PLAN**: `theme.primary`
    /// - **USER**: `theme.accent`
    ///
    /// # Arguments
    ///
    /// * `theme` - The current theme for color resolution
    fn title_color(&self, theme: &Theme) -> Color;

    /// Renders the card's body content within the specified area.
    ///
    /// The body area is the region inside the card's borders, below the title
    /// bar and above the bottom border. Implementations should handle content
    /// that may exceed the available area by truncating or scrolling as appropriate.
    ///
    /// # Arguments
    ///
    /// * `frame` - The ratatui frame to render into
    /// * `area` - The rectangular area available for the body content
    /// * `theme` - The current theme for styling
    fn render_body(&self, frame: &mut Frame, area: Rect, theme: &Theme);

    /// Returns the control segments for this card's control box.
    ///
    /// Standard segments include:
    /// - Copy button (❐)
    /// - Expand/Collapse button (▼/▲)
    /// - Timestamp
    ///
    /// Some card types may include additional segments:
    /// - Running commands include a Stop button (■) as the first segment
    ///
    /// # Arguments
    ///
    /// * `theme` - The current theme for styling segment colors
    fn control_segments(&self, theme: &Theme) -> Vec<ControlSegment>;

    /// Returns whether this card is currently in a "running" state.
    ///
    /// This is primarily used for command execution cards to distinguish
    /// between "RUNNING" and "RAN" states. Cards in running state may
    /// display a stop button and animated indicators.
    ///
    /// Default implementation returns `false`.
    fn is_running(&self) -> bool {
        false
    }

    /// Returns the full title to display in the card's title box.
    ///
    /// By default, this returns the result of `card_type()`. Override this
    /// method for cards that need dynamic titles (e.g., "RAN grep" or "YOU WROTE").
    ///
    /// # Arguments
    ///
    /// * `_theme` - The current theme (unused in default implementation)
    fn title(&self) -> String {
        self.card_type().to_string()
    }
}

// ============================================================================
// HELPER FUNCTIONS
// ============================================================================

/// Returns the standard title color for a given card type.
///
/// This function provides the default color mapping for card types.
/// Individual card implementations may override this by considering
/// additional context (e.g., exit code for RAN cards).
///
/// # Arguments
///
/// * `card_type` - The card type identifier
/// * `theme` - The current theme for color resolution
///
/// # Returns
///
/// The color to use for the card's title text.
pub fn default_title_color_for_type(card_type: &str, theme: &Theme) -> Color {
    match card_type {
        CARD_TYPE_RAN | CARD_TYPE_RUNNING => theme.accent,
        CARD_TYPE_THOUGHT => theme.primary,
        CARD_TYPE_EDITED => theme.warning,
        CARD_TYPE_READ => theme.muted,
        CARD_TYPE_DELETED => theme.error,
        CARD_TYPE_PLAN | CARD_TYPE_PLAN_UPDATE => theme.primary,
        CARD_TYPE_USER => theme.accent,
        _ => theme.text, // Fallback for unknown types
    }
}

/// Creates the standard control segments for a typical activity card.
///
/// This helper creates the common [Copy, Expand, Timestamp] segment pattern
/// used by most card types.
///
/// # Arguments
///
/// * `timestamp` - The timestamp string to display
/// * `theme` - The current theme for styling
/// * `expanded` - Whether the card is currently expanded
///
/// # Returns
///
/// A vector of control segments in the standard order.
pub fn standard_control_segments(
    timestamp: impl Into<String>,
    theme: &Theme,
    expanded: bool,
) -> Vec<ControlSegment> {
    vec![
        ControlSegment::copy_button(theme),
        if expanded {
            ControlSegment::collapse_button(theme)
        } else {
            ControlSegment::expand_button(theme)
        },
        ControlSegment::timestamp(timestamp, theme),
    ]
}

/// Creates control segments for a running command card.
///
/// This includes the stop button as the first segment, followed by
/// the standard Copy, Expand, and Timestamp segments.
///
/// # Arguments
///
/// * `timestamp` - The elapsed time string to display
/// * `theme` - The current theme for styling
/// * `expanded` - Whether the card is currently expanded
///
/// # Returns
///
/// A vector of control segments with stop button first.
pub fn running_command_control_segments(
    timestamp: impl Into<String>,
    theme: &Theme,
    expanded: bool,
) -> Vec<ControlSegment> {
    vec![
        ControlSegment::stop_button(theme),
        ControlSegment::copy_button(theme),
        if expanded {
            ControlSegment::collapse_button(theme)
        } else {
            ControlSegment::expand_button(theme)
        },
        ControlSegment::timestamp(timestamp, theme),
    ]
}

// ============================================================================
// TESTS
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    /// Test that ControlSegment::new calculates width correctly.
    #[test]
    fn test_control_segment_width_calculation() {
        // ASCII content
        let segment = ControlSegment::plain("test");
        assert_eq!(segment.width, 4, "ASCII width should be character count");

        // Unicode content (copy symbol)
        let segment = ControlSegment::plain("❐");
        // The minimum width is 3, so even single-char unicode should be at least 3
        assert!(
            segment.width >= MIN_SEGMENT_WIDTH,
            "Width should be at least MIN_SEGMENT_WIDTH"
        );

        // Empty content should get minimum width
        let segment = ControlSegment::plain("");
        assert_eq!(
            segment.width, MIN_SEGMENT_WIDTH,
            "Empty content should have minimum width"
        );
    }

    /// Test that ControlSegment factory methods create correct segments.
    #[test]
    fn test_control_segment_factory_methods() {
        let theme = Theme::default();

        let copy = ControlSegment::copy_button(&theme);
        assert_eq!(copy.content, "❐", "Copy button should have ❐ content");
        assert_eq!(
            copy.style.fg,
            Some(theme.muted),
            "Copy button should use muted color"
        );

        let expand = ControlSegment::expand_button(&theme);
        assert_eq!(expand.content, "▼", "Expand button should have ▼ content");

        let collapse = ControlSegment::collapse_button(&theme);
        assert_eq!(
            collapse.content, "▲",
            "Collapse button should have ▲ content"
        );

        let stop = ControlSegment::stop_button(&theme);
        assert_eq!(stop.content, "■", "Stop button should have ■ content");
        assert_eq!(
            stop.style.fg,
            Some(theme.dim_error),
            "Stop button should use dim_error color"
        );

        let timestamp = ControlSegment::timestamp("14:22", &theme);
        assert_eq!(timestamp.content, "14:22", "Timestamp should preserve text");
        assert_eq!(
            timestamp.style.fg,
            Some(theme.muted),
            "Timestamp should use muted color"
        );
    }

    /// Test that From implementations work correctly.
    #[test]
    fn test_control_segment_from_implementations() {
        let from_str: ControlSegment = "test".into();
        assert_eq!(from_str.content, "test");
        assert_eq!(from_str.style, Style::default());

        let from_string: ControlSegment = String::from("test2").into();
        assert_eq!(from_string.content, "test2");
        assert_eq!(from_string.style, Style::default());
    }

    /// Test default_title_color_for_type returns correct colors.
    #[test]
    fn test_default_title_colors() {
        let theme = Theme::default();

        assert_eq!(
            default_title_color_for_type(CARD_TYPE_RAN, &theme),
            theme.accent,
            "RAN should use accent color"
        );

        assert_eq!(
            default_title_color_for_type(CARD_TYPE_RUNNING, &theme),
            theme.accent,
            "RUNNING should use accent color"
        );

        assert_eq!(
            default_title_color_for_type(CARD_TYPE_THOUGHT, &theme),
            theme.primary,
            "THOUGHT should use primary color"
        );

        assert_eq!(
            default_title_color_for_type(CARD_TYPE_EDITED, &theme),
            theme.warning,
            "EDITED should use warning color"
        );

        assert_eq!(
            default_title_color_for_type(CARD_TYPE_READ, &theme),
            theme.muted,
            "READ should use muted color"
        );

        assert_eq!(
            default_title_color_for_type(CARD_TYPE_DELETED, &theme),
            theme.error,
            "DELETED should use error color"
        );

        assert_eq!(
            default_title_color_for_type(CARD_TYPE_PLAN, &theme),
            theme.primary,
            "PLAN should use primary color"
        );

        assert_eq!(
            default_title_color_for_type(CARD_TYPE_USER, &theme),
            theme.accent,
            "USER should use accent color"
        );

        // Unknown type should fall back to text color
        assert_eq!(
            default_title_color_for_type("UNKNOWN", &theme),
            theme.text,
            "Unknown type should use text color"
        );
    }

    /// Test standard_control_segments creates correct segments.
    #[test]
    fn test_standard_control_segments() {
        let theme = Theme::default();

        // Collapsed state
        let segments = standard_control_segments("14:22", &theme, false);
        assert_eq!(segments.len(), 3, "Should have 3 segments");
        assert_eq!(segments[0].content, "❐", "First should be copy button");
        assert_eq!(
            segments[1].content, "▼",
            "Second should be expand button when collapsed"
        );
        assert_eq!(segments[2].content, "14:22", "Third should be timestamp");

        // Expanded state
        let segments = standard_control_segments("14:22", &theme, true);
        assert_eq!(
            segments[1].content, "▲",
            "Second should be collapse button when expanded"
        );
    }

    /// Test running_command_control_segments includes stop button.
    #[test]
    fn test_running_command_control_segments() {
        let theme = Theme::default();

        let segments = running_command_control_segments("0:05", &theme, false);
        assert_eq!(segments.len(), 4, "Should have 4 segments including stop");
        assert_eq!(segments[0].content, "■", "First should be stop button");
        assert_eq!(segments[1].content, "❐", "Second should be copy button");
        assert_eq!(
            segments[2].content, "▼",
            "Third should be expand button when collapsed"
        );
        assert_eq!(segments[3].content, "0:05", "Fourth should be timestamp");

        // Verify stop button uses dim_error color
        assert_eq!(
            segments[0].style.fg,
            Some(theme.dim_error),
            "Stop button should use dim_error color"
        );
    }

    /// Test card type constants are defined correctly.
    #[test]
    fn test_card_type_constants() {
        assert_eq!(CARD_TYPE_RAN, "RAN");
        assert_eq!(CARD_TYPE_RUNNING, "RUNNING");
        assert_eq!(CARD_TYPE_THOUGHT, "THOUGHT");
        assert_eq!(CARD_TYPE_EDITED, "EDITED");
        assert_eq!(CARD_TYPE_READ, "READ");
        assert_eq!(CARD_TYPE_DELETED, "DELETED");
        assert_eq!(CARD_TYPE_PLAN, "PLAN");
        assert_eq!(CARD_TYPE_PLAN_UPDATE, "PLAN UPDATE");
        assert_eq!(CARD_TYPE_USER, "USER");
    }

    /// Mock implementation of ActivityCard for testing the trait.
    struct MockCard {
        card_type: String,
        is_running: bool,
        title_override: Option<String>,
    }

    impl ActivityCard for MockCard {
        fn card_type(&self) -> &str {
            &self.card_type
        }

        fn title_color(&self, theme: &Theme) -> Color {
            default_title_color_for_type(&self.card_type, theme)
        }

        fn render_body(&self, _frame: &mut Frame, _area: Rect, _theme: &Theme) {
            // No-op for testing
        }

        fn control_segments(&self, theme: &Theme) -> Vec<ControlSegment> {
            if self.is_running {
                running_command_control_segments("0:00", theme, false)
            } else {
                standard_control_segments("14:22", theme, false)
            }
        }

        fn is_running(&self) -> bool {
            self.is_running
        }

        fn title(&self) -> String {
            self.title_override.clone().unwrap_or_else(|| self.card_type.clone())
        }
    }

    /// Test ActivityCard trait methods with mock implementation.
    #[test]
    fn test_activity_card_trait_methods() {
        let theme = Theme::default();

        // Test non-running card
        let card = MockCard {
            card_type: CARD_TYPE_THOUGHT.to_string(),
            is_running: false,
            title_override: None,
        };

        assert_eq!(card.card_type(), CARD_TYPE_THOUGHT);
        assert_eq!(card.title_color(&theme), theme.primary);
        assert!(!card.is_running());
        assert_eq!(card.title(), CARD_TYPE_THOUGHT);

        let segments = card.control_segments(&theme);
        assert_eq!(segments.len(), 3);
        assert_eq!(segments[0].content, "❐");

        // Test running card
        let running_card = MockCard {
            card_type: CARD_TYPE_RAN.to_string(),
            is_running: true,
            title_override: Some("RAN grep".to_string()),
        };

        assert!(running_card.is_running());
        assert_eq!(running_card.title(), "RAN grep");

        let segments = running_card.control_segments(&theme);
        assert_eq!(segments.len(), 4);
        assert_eq!(segments[0].content, "■");
    }

    /// Test that the trait default implementations work correctly.
    #[test]
    fn test_activity_card_default_implementations() {
        let card = MockCard {
            card_type: CARD_TYPE_EDITED.to_string(),
            is_running: false,
            title_override: None,
        };

        // Default is_running() returns false
        assert!(!card.is_running());

        // Default title() returns card_type()
        assert_eq!(card.title(), card.card_type());
    }
}
