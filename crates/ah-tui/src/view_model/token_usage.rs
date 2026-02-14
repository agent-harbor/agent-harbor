// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Token Usage ViewModel for tracking and displaying LLM token consumption.
//!
//! This module provides the `TokenUsageVM` struct which accumulates token usage
//! from `TurnComplete` events and computes percentage-based metrics for UI display.
//!
//! ## Usage Thresholds
//!
//! The context percentage indicator uses three color states based on PRD specification:
//! - **Normal** (<80%): Uses theme.text color
//! - **Warning** (80-94%): Uses theme.warning color
//! - **Critical/Error** (>=95%): Uses theme.error color
//!
//! ## Integration
//!
//! Wire `TurnComplete` events from the ACP session stream to the `handle_turn_complete`
//! method to accumulate token counts. The `usage_percentage` and `usage_color` methods
//! provide computed values for footer rendering.

use crate::theme::Theme;
use ratatui::style::Color;

/// Default model context limit for Claude models.
///
/// This is the default token limit used when no specific model limit is known.
/// Claude 3.5/4 models typically have a 200K token context window.
pub const DEFAULT_MODEL_CONTEXT_LIMIT: u64 = 200_000;

/// ViewModel for tracking token usage across a session.
///
/// Accumulates input and output tokens from `TurnComplete` events and provides
/// methods for computing usage percentage and color coding for the footer display.
#[derive(Debug, Clone, PartialEq)]
pub struct TokenUsageVM {
    /// Total input tokens consumed across all turns in the session.
    pub total_input_tokens: u64,
    /// Total output tokens generated across all turns in the session.
    pub total_output_tokens: u64,
    /// Maximum tokens allowed for the model's context window.
    ///
    /// This is used to compute the usage percentage. Different models have different
    /// context limits (e.g., Claude 3 Opus: 200K, GPT-4: 128K).
    pub model_context_limit: u64,
}

impl Default for TokenUsageVM {
    fn default() -> Self {
        Self {
            total_input_tokens: 0,
            total_output_tokens: 0,
            model_context_limit: DEFAULT_MODEL_CONTEXT_LIMIT,
        }
    }
}

impl TokenUsageVM {
    /// Create a new token usage tracker with a custom context limit.
    ///
    /// # Arguments
    ///
    /// * `model_context_limit` - The maximum token limit for the model's context window.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_tui::view_model::token_usage::TokenUsageVM;
    ///
    /// let tracker = TokenUsageVM::with_limit(128_000);  // GPT-4 limit
    /// assert_eq!(tracker.model_context_limit, 128_000);
    /// ```
    pub fn with_limit(model_context_limit: u64) -> Self {
        Self {
            total_input_tokens: 0,
            total_output_tokens: 0,
            model_context_limit,
        }
    }

    /// Handle a TurnComplete event by accumulating token counts.
    ///
    /// This should be called when a `SessionEvent::TurnComplete` is received.
    /// The input and output tokens from the turn are added to the running totals.
    ///
    /// # Arguments
    ///
    /// * `input_tokens` - Number of input tokens consumed in this turn.
    /// * `output_tokens` - Number of output tokens generated in this turn.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_tui::view_model::token_usage::TokenUsageVM;
    ///
    /// let mut tracker = TokenUsageVM::default();
    /// tracker.handle_turn_complete(1000, 500);
    /// tracker.handle_turn_complete(1500, 750);
    ///
    /// assert_eq!(tracker.total_input_tokens, 2500);
    /// assert_eq!(tracker.total_output_tokens, 1250);
    /// assert_eq!(tracker.total_tokens(), 3750);
    /// ```
    pub fn handle_turn_complete(&mut self, input_tokens: u64, output_tokens: u64) {
        self.total_input_tokens += input_tokens;
        self.total_output_tokens += output_tokens;
    }

    /// Get the total tokens consumed (input + output).
    pub fn total_tokens(&self) -> u64 {
        self.total_input_tokens + self.total_output_tokens
    }

    /// Calculate the usage percentage relative to the model context limit.
    ///
    /// Returns a value between 0.0 and 100.0 (or higher if the limit is exceeded).
    ///
    /// # Example
    ///
    /// ```
    /// use ah_tui::view_model::token_usage::TokenUsageVM;
    ///
    /// let mut tracker = TokenUsageVM::with_limit(100_000);
    /// tracker.handle_turn_complete(40_000, 5_000);  // 45% usage
    ///
    /// let pct = tracker.usage_percentage();
    /// assert!((pct - 45.0).abs() < 0.01);
    /// ```
    pub fn usage_percentage(&self) -> f32 {
        if self.model_context_limit == 0 {
            return 0.0;
        }
        let total = self.total_tokens();
        (total as f32 / self.model_context_limit as f32) * 100.0
    }

    /// Calculate the usage percentage as a rounded integer (0-100).
    ///
    /// This is clamped to 100 for display purposes even if actual usage exceeds the limit.
    pub fn usage_percentage_u8(&self) -> u8 {
        let pct = self.usage_percentage();
        if pct > 100.0 {
            100
        } else if pct < 0.0 {
            0
        } else {
            pct.round() as u8
        }
    }

    /// Get the appropriate color for the usage percentage based on threshold levels.
    ///
    /// Color thresholds follow the PRD specification:
    /// - Normal (<80%): Uses theme.text color
    /// - Warning (80-94%): Uses theme.warning color
    /// - Critical/Error (>=95%): Uses theme.error color
    ///
    /// # Arguments
    ///
    /// * `theme` - The current theme to get colors from.
    ///
    /// # Example
    ///
    /// ```
    /// use ah_tui::view_model::token_usage::TokenUsageVM;
    /// use ah_tui::theme::Theme;
    ///
    /// let theme = Theme::default();
    /// let mut tracker = TokenUsageVM::with_limit(100_000);
    ///
    /// // Normal range
    /// tracker.handle_turn_complete(50_000, 0);  // 50%
    /// assert_eq!(tracker.usage_color(&theme), theme.text);
    ///
    /// // Reset and test warning range
    /// let mut tracker2 = TokenUsageVM::with_limit(100_000);
    /// tracker2.handle_turn_complete(85_000, 0);  // 85%
    /// assert_eq!(tracker2.usage_color(&theme), theme.warning);
    ///
    /// // Reset and test error range
    /// let mut tracker3 = TokenUsageVM::with_limit(100_000);
    /// tracker3.handle_turn_complete(96_000, 0);  // 96%
    /// assert_eq!(tracker3.usage_color(&theme), theme.error);
    /// ```
    pub fn usage_color(&self, theme: &Theme) -> Color {
        let pct = self.usage_percentage();
        if pct >= 95.0 {
            theme.error
        } else if pct >= 80.0 {
            theme.warning
        } else {
            theme.text
        }
    }

    /// Reset the token counts to zero.
    ///
    /// This is useful when starting a new session or clearing accumulated data.
    pub fn reset(&mut self) {
        self.total_input_tokens = 0;
        self.total_output_tokens = 0;
    }

    /// Set the model context limit.
    ///
    /// This updates the limit used for percentage calculations.
    pub fn set_model_context_limit(&mut self, limit: u64) {
        self.model_context_limit = limit;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test: TurnComplete events accumulate input and output tokens correctly.
    ///
    /// Verifies that multiple TurnComplete events result in correct accumulation
    /// of both input and output tokens.
    #[test]
    fn test_token_accumulator_from_turn_complete() {
        let mut tracker = TokenUsageVM::default();

        // First turn
        tracker.handle_turn_complete(1000, 500);
        assert_eq!(tracker.total_input_tokens, 1000);
        assert_eq!(tracker.total_output_tokens, 500);
        assert_eq!(tracker.total_tokens(), 1500);

        // Second turn
        tracker.handle_turn_complete(2000, 1000);
        assert_eq!(tracker.total_input_tokens, 3000);
        assert_eq!(tracker.total_output_tokens, 1500);
        assert_eq!(tracker.total_tokens(), 4500);

        // Third turn with smaller counts
        tracker.handle_turn_complete(500, 250);
        assert_eq!(tracker.total_input_tokens, 3500);
        assert_eq!(tracker.total_output_tokens, 1750);
        assert_eq!(tracker.total_tokens(), 5250);
    }

    /// Test: Percentage calculation uses accumulated tokens and model limit.
    ///
    /// Verifies that percentage = accumulated / model_limit * 100
    #[test]
    fn test_footer_percentage_calculation() {
        // Use a simple limit for easy percentage calculation
        let mut tracker = TokenUsageVM::with_limit(100_000);

        // 45% usage
        tracker.handle_turn_complete(40_000, 5_000);
        let pct = tracker.usage_percentage();
        assert!((pct - 45.0).abs() < 0.01, "Expected 45%, got {}", pct);

        // Accumulate more to reach 82%
        tracker.handle_turn_complete(30_000, 7_000); // +37K = 82K total
        let pct = tracker.usage_percentage();
        assert!((pct - 82.0).abs() < 0.01, "Expected 82%, got {}", pct);

        // Accumulate more to reach 96%
        tracker.handle_turn_complete(10_000, 4_000); // +14K = 96K total
        let pct = tracker.usage_percentage();
        assert!((pct - 96.0).abs() < 0.01, "Expected 96%, got {}", pct);
    }

    /// Test: Warning color threshold at 80% and error color threshold at 95%.
    ///
    /// Verifies that:
    /// - <80% shows theme.text (normal) color
    /// - >=80% and <95% shows theme.warning color
    /// - >=95% shows theme.error color
    #[test]
    fn test_footer_warning_color_threshold() {
        let theme = Theme::default();

        // Test normal range (0-79%)
        for pct in [0, 45, 79] {
            let mut tracker = TokenUsageVM::with_limit(100);
            tracker.handle_turn_complete(pct, 0);
            assert_eq!(
                tracker.usage_color(&theme),
                theme.text,
                "{}% should use theme.text",
                pct
            );
        }

        // Test warning range (80-94%)
        for pct in [80, 85, 94] {
            let mut tracker = TokenUsageVM::with_limit(100);
            tracker.handle_turn_complete(pct, 0);
            assert_eq!(
                tracker.usage_color(&theme),
                theme.warning,
                "{}% should use theme.warning",
                pct
            );
        }

        // Test error range (95-100%)
        for pct in [95, 96, 100] {
            let mut tracker = TokenUsageVM::with_limit(100);
            tracker.handle_turn_complete(pct, 0);
            assert_eq!(
                tracker.usage_color(&theme),
                theme.error,
                "{}% should use theme.error",
                pct
            );
        }
    }

    /// Test: Boundary values for color thresholds.
    #[test]
    fn test_color_threshold_boundaries() {
        let theme = Theme::default();

        // Exactly at 79% should be normal
        let mut tracker = TokenUsageVM::with_limit(100_000);
        tracker.handle_turn_complete(79_000, 0);
        assert_eq!(
            tracker.usage_color(&theme),
            theme.text,
            "79% should be normal"
        );

        // Exactly at 80% should be warning
        let mut tracker = TokenUsageVM::with_limit(100_000);
        tracker.handle_turn_complete(80_000, 0);
        assert_eq!(
            tracker.usage_color(&theme),
            theme.warning,
            "80% should be warning"
        );

        // Exactly at 94% should be warning
        let mut tracker = TokenUsageVM::with_limit(100_000);
        tracker.handle_turn_complete(94_000, 0);
        assert_eq!(
            tracker.usage_color(&theme),
            theme.warning,
            "94% should be warning"
        );

        // Exactly at 95% should be error
        let mut tracker = TokenUsageVM::with_limit(100_000);
        tracker.handle_turn_complete(95_000, 0);
        assert_eq!(
            tracker.usage_color(&theme),
            theme.error,
            "95% should be error"
        );
    }

    /// Test: Default constructor uses default context limit.
    #[test]
    fn test_default_context_limit() {
        let tracker = TokenUsageVM::default();
        assert_eq!(tracker.model_context_limit, DEFAULT_MODEL_CONTEXT_LIMIT);
        assert_eq!(tracker.total_input_tokens, 0);
        assert_eq!(tracker.total_output_tokens, 0);
    }

    /// Test: Reset clears accumulated tokens but preserves limit.
    #[test]
    fn test_reset() {
        let mut tracker = TokenUsageVM::with_limit(150_000);
        tracker.handle_turn_complete(50_000, 25_000);

        assert_eq!(tracker.total_tokens(), 75_000);

        tracker.reset();

        assert_eq!(tracker.total_input_tokens, 0);
        assert_eq!(tracker.total_output_tokens, 0);
        assert_eq!(tracker.total_tokens(), 0);
        assert_eq!(tracker.model_context_limit, 150_000); // Limit preserved
    }

    /// Test: usage_percentage_u8 returns clamped u8 values.
    #[test]
    fn test_usage_percentage_u8() {
        let mut tracker = TokenUsageVM::with_limit(100);

        // 45% rounds to 45
        tracker.handle_turn_complete(45, 0);
        assert_eq!(tracker.usage_percentage_u8(), 45);

        // Reset and test over 100%
        tracker.reset();
        tracker.handle_turn_complete(150, 0);
        assert_eq!(tracker.usage_percentage_u8(), 100); // Clamped to 100
    }

    /// Test: Zero limit edge case.
    #[test]
    fn test_zero_limit_edge_case() {
        let mut tracker = TokenUsageVM::with_limit(0);
        tracker.handle_turn_complete(1000, 500);

        // Should return 0% when limit is zero to avoid division by zero
        assert_eq!(tracker.usage_percentage(), 0.0);
    }
}
