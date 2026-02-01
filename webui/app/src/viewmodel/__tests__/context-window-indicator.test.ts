/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M12: Context Window Indicator ViewModel Tests
 *
 * Comprehensive test suite for context window indicator functionality covering:
 * - Percentage calculation from token counts
 * - Usage level thresholds (low/medium/high) - View maps to colors
 * - Hover state transitions (collapsed ↔ expanded)
 * - Real-time updates from SSE streaming
 * - Cost accumulation tracking
 *
 * **Architecture Note**: ViewModels expose state as ENUMS (usageLevel), not
 * colors. Display mapping (usageLevel → colors) is a View-layer responsibility.
 *
 * Pure unit tests - no browser or TestClock needed.
 */

import { describe, it, expect } from 'vitest';
import { ContextWindowIndicatorVM, type ContextWindowConfig } from '../context-window-indicator-vm';

/**
 * Helper to create a test configuration fixture
 */
function createTestConfig(overrides?: Partial<ContextWindowConfig>): ContextWindowConfig {
  return {
    maxTokens: 200000,
    inputTokens: 0,
    outputTokens: 0,
    inputCostPerToken: 0.000003, // $3 per million tokens
    outputCostPerToken: 0.000015, // $15 per million tokens
    ...overrides,
  };
}

describe('M12: Context Window Indicator ViewModel Tests', () => {
  describe('Percentage Calculation', () => {
    it('test_context_window_percentage_calculation: verifies token counts correctly calculate percentage', () => {
      // Arrange: Create indicator with known token usage
      const config = createTestConfig({
        maxTokens: 200000,
        inputTokens: 50000,
        outputTokens: 10000,
      });
      const indicator = new ContextWindowIndicatorVM(config);

      // Act & Assert: Verify percentage calculation
      expect(indicator.percentage).toBe(30); // (50000 + 10000) / 200000 * 100 = 30%
    });

    it('test_context_window_percentage_zero_tokens: verifies 0% when no tokens used', () => {
      // Arrange: Create indicator with zero token usage
      const config = createTestConfig({
        inputTokens: 0,
        outputTokens: 0,
      });
      const indicator = new ContextWindowIndicatorVM(config);

      // Act & Assert
      expect(indicator.percentage).toBe(0);
    });

    it('test_context_window_percentage_full_capacity: verifies 100% when at max tokens', () => {
      // Arrange: Create indicator at full capacity
      const config = createTestConfig({
        maxTokens: 200000,
        inputTokens: 150000,
        outputTokens: 50000,
      });
      const indicator = new ContextWindowIndicatorVM(config);

      // Act & Assert
      expect(indicator.percentage).toBe(100); // (150000 + 50000) / 200000 * 100 = 100%
    });

    it('test_context_window_percentage_over_capacity: verifies capped at 100% when exceeding max', () => {
      // Arrange: Create indicator exceeding capacity (should not happen in practice)
      const config = createTestConfig({
        maxTokens: 200000,
        inputTokens: 150000,
        outputTokens: 100000,
      });
      const indicator = new ContextWindowIndicatorVM(config);

      // Act & Assert
      expect(indicator.percentage).toBe(100); // Capped at 100% (250000 / 200000 = 125%)
    });

    it('test_context_window_percentage_rounding: verifies percentage rounds down', () => {
      // Arrange: Create indicator with percentage that should round down
      const config = createTestConfig({
        maxTokens: 200000,
        inputTokens: 119000,
        outputTokens: 1000,
      });
      const indicator = new ContextWindowIndicatorVM(config);

      // Act & Assert: 120000 / 200000 = 0.6 = 60% (exactly at threshold)
      expect(indicator.percentage).toBe(60);

      // Arrange: Slightly below threshold
      const config2 = createTestConfig({
        maxTokens: 200000,
        inputTokens: 118000,
        outputTokens: 1000,
      });
      const indicator2 = new ContextWindowIndicatorVM(config2);

      // Act & Assert: 119000 / 200000 = 0.595 = 59% (rounds down)
      expect(indicator2.percentage).toBe(59);
    });

    it('test_context_window_percentage_zero_max_tokens: verifies 0% when maxTokens is 0', () => {
      // Arrange: Edge case - zero max tokens (should not happen in practice)
      const config = createTestConfig({
        maxTokens: 0,
        inputTokens: 10000,
        outputTokens: 5000,
      });
      const indicator = new ContextWindowIndicatorVM(config);

      // Act & Assert: Avoid division by zero
      expect(indicator.percentage).toBe(0);
    });
  });

  describe('Usage Level Thresholds', () => {
    // NOTE: The ViewModel exposes usageLevel (low/medium/high) as semantic state.
    // The View layer maps these to colors (green/yellow/red).

    it('test_context_window_usage_level_transitions: verifies level changes at threshold boundaries', () => {
      // Test low zone (0-59%)
      const low = new ContextWindowIndicatorVM(
        createTestConfig({
          maxTokens: 200000,
          inputTokens: 100000,
          outputTokens: 18000, // 59% (118000 / 200000)
        }),
      );
      expect(low.percentage).toBe(59);
      expect(low.usageLevel).toBe('low');

      // Test medium zone boundary (60%)
      const mediumBoundary = new ContextWindowIndicatorVM(
        createTestConfig({
          maxTokens: 200000,
          inputTokens: 100000,
          outputTokens: 20000, // 60% (120000 / 200000)
        }),
      );
      expect(mediumBoundary.percentage).toBe(60);
      expect(mediumBoundary.usageLevel).toBe('medium');

      // Test medium zone (61-79%)
      const medium = new ContextWindowIndicatorVM(
        createTestConfig({
          maxTokens: 200000,
          inputTokens: 120000,
          outputTokens: 20000, // 70% (140000 / 200000)
        }),
      );
      expect(medium.percentage).toBe(70);
      expect(medium.usageLevel).toBe('medium');

      // Test high zone boundary (80%)
      const highBoundary = new ContextWindowIndicatorVM(
        createTestConfig({
          maxTokens: 200000,
          inputTokens: 130000,
          outputTokens: 30000, // 80% (160000 / 200000)
        }),
      );
      expect(highBoundary.percentage).toBe(80);
      expect(highBoundary.usageLevel).toBe('high');

      // Test high zone (81-100%)
      const high = new ContextWindowIndicatorVM(
        createTestConfig({
          maxTokens: 200000,
          inputTokens: 150000,
          outputTokens: 40000, // 95% (190000 / 200000)
        }),
      );
      expect(high.percentage).toBe(95);
      expect(high.usageLevel).toBe('high');
    });

    it('test_context_window_usage_level_low_zone: verifies low for 0-59%', () => {
      // Test at 0%
      const zero = new ContextWindowIndicatorVM(
        createTestConfig({ inputTokens: 0, outputTokens: 0 }),
      );
      expect(zero.percentage).toBe(0);
      expect(zero.usageLevel).toBe('low');

      // Test at 30%
      const mid = new ContextWindowIndicatorVM(
        createTestConfig({ inputTokens: 50000, outputTokens: 10000 }),
      );
      expect(mid.percentage).toBe(30);
      expect(mid.usageLevel).toBe('low');

      // Test at 59%
      const nearMedium = new ContextWindowIndicatorVM(
        createTestConfig({ inputTokens: 100000, outputTokens: 18000 }),
      );
      expect(nearMedium.percentage).toBe(59);
      expect(nearMedium.usageLevel).toBe('low');
    });

    it('test_context_window_usage_level_medium_zone: verifies medium for 60-79%', () => {
      // Test at 60%
      const atBoundary = new ContextWindowIndicatorVM(
        createTestConfig({ inputTokens: 100000, outputTokens: 20000 }),
      );
      expect(atBoundary.percentage).toBe(60);
      expect(atBoundary.usageLevel).toBe('medium');

      // Test at 70%
      const mid = new ContextWindowIndicatorVM(
        createTestConfig({ inputTokens: 120000, outputTokens: 20000 }),
      );
      expect(mid.percentage).toBe(70);
      expect(mid.usageLevel).toBe('medium');

      // Test at 79%
      const nearHigh = new ContextWindowIndicatorVM(
        createTestConfig({ inputTokens: 130000, outputTokens: 28000 }),
      );
      expect(nearHigh.percentage).toBe(79);
      expect(nearHigh.usageLevel).toBe('medium');
    });

    it('test_context_window_usage_level_high_zone: verifies high for 80-100%', () => {
      // Test at 80%
      const atBoundary = new ContextWindowIndicatorVM(
        createTestConfig({ inputTokens: 130000, outputTokens: 30000 }),
      );
      expect(atBoundary.percentage).toBe(80);
      expect(atBoundary.usageLevel).toBe('high');

      // Test at 90%
      const mid = new ContextWindowIndicatorVM(
        createTestConfig({ inputTokens: 150000, outputTokens: 30000 }),
      );
      expect(mid.percentage).toBe(90);
      expect(mid.usageLevel).toBe('high');

      // Test at 100%
      const full = new ContextWindowIndicatorVM(
        createTestConfig({ inputTokens: 150000, outputTokens: 50000 }),
      );
      expect(full.percentage).toBe(100);
      expect(full.usageLevel).toBe('high');
    });
  });

  describe('Hover State Transitions', () => {
    it('test_context_window_hover_tooltip: verifies expanded tooltip shows detailed breakdown', () => {
      // Arrange: Create indicator with sample token usage
      const indicator = new ContextWindowIndicatorVM(
        createTestConfig({
          maxTokens: 200000,
          inputTokens: 50000,
          outputTokens: 10000,
        }),
      );

      // Assert: Initially collapsed
      expect(indicator.isExpanded).toBe(false);

      // Act: Expand tooltip
      indicator.toggleExpanded();

      // Assert: Now expanded
      expect(indicator.isExpanded).toBe(true);

      // Assert: Tooltip content includes breakdown
      const tooltip = indicator.tooltipContent;
      expect(tooltip).toContain('Token Usage: 60,000 / 200,000 (30%)');
      expect(tooltip).toContain('Input: 50,000 tokens');
      expect(tooltip).toContain('Output: 10,000 tokens');
      expect(tooltip).toContain('Remaining: 140,000 tokens');
      expect(tooltip).toContain('Total Cost:');
    });

    it('test_context_window_hover_toggle: verifies toggle switches between collapsed and expanded', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Assert: Initially collapsed
      expect(indicator.isExpanded).toBe(false);

      // Act: Toggle to expanded
      indicator.toggleExpanded();
      expect(indicator.isExpanded).toBe(true);

      // Act: Toggle back to collapsed
      indicator.toggleExpanded();
      expect(indicator.isExpanded).toBe(false);

      // Act: Toggle again
      indicator.toggleExpanded();
      expect(indicator.isExpanded).toBe(true);
    });

    it('test_context_window_hover_set_expanded: verifies setExpanded directly sets state', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Act: Set expanded to true
      indicator.setExpanded(true);
      expect(indicator.isExpanded).toBe(true);

      // Act: Set expanded to false
      indicator.setExpanded(false);
      expect(indicator.isExpanded).toBe(false);

      // Act: Set expanded to true again
      indicator.setExpanded(true);
      expect(indicator.isExpanded).toBe(true);
    });

    it('test_context_window_display_text: verifies collapsed display text format', () => {
      // Arrange: Create indicator with 30% usage
      const indicator = new ContextWindowIndicatorVM(
        createTestConfig({
          inputTokens: 50000,
          outputTokens: 10000,
        }),
      );

      // Assert: Display text is percentage
      expect(indicator.displayText).toBe('30%');
    });

    it('test_context_window_breakdown_structure: verifies breakdown includes all fields', () => {
      // Arrange: Create indicator with known values
      const indicator = new ContextWindowIndicatorVM(
        createTestConfig({
          maxTokens: 200000,
          inputTokens: 50000,
          outputTokens: 10000,
          inputCostPerToken: 0.000003,
          outputCostPerToken: 0.000015,
        }),
      );

      // Act: Get breakdown
      const breakdown = indicator.breakdown;

      // Assert: All fields present and correct
      expect(breakdown.totalTokens).toBe(60000);
      expect(breakdown.inputTokens).toBe(50000);
      expect(breakdown.outputTokens).toBe(10000);
      expect(breakdown.remainingTokens).toBe(140000);
      expect(breakdown.percentage).toBe(30);
      expect(breakdown.inputCostUsd).toBeCloseTo(0.15, 4); // 50000 * 0.000003
      expect(breakdown.outputCostUsd).toBeCloseTo(0.15, 4); // 10000 * 0.000015
      expect(breakdown.totalCostUsd).toBeCloseTo(0.3, 4); // 0.15 + 0.15
    });
  });

  describe('Real-time Updates from SSE', () => {
    it('test_context_window_sse_updates: verifies real-time updates from streaming responses', () => {
      // Arrange: Create indicator with initial state
      const indicator = new ContextWindowIndicatorVM(
        createTestConfig({
          inputTokens: 10000,
          outputTokens: 2000,
        }),
      );

      // Assert: Initial state
      expect(indicator.percentage).toBe(6); // (10000 + 2000) / 200000 = 6%
      expect(indicator.usageLevel).toBe('low');

      // Act: Simulate SSE update (new message adds tokens)
      indicator.updateTokens({
        inputTokens: 30000,
        outputTokens: 5000,
      });

      // Assert: State updated
      expect(indicator.percentage).toBe(17); // (30000 + 5000) / 200000 = 17.5% → 17%
      expect(indicator.usageLevel).toBe('low');

      // Act: Simulate another SSE update (approaching medium zone)
      indicator.updateTokens({
        inputTokens: 100000,
        outputTokens: 20000,
      });

      // Assert: State updated to medium zone
      expect(indicator.percentage).toBe(60);
      expect(indicator.usageLevel).toBe('medium');

      // Act: Simulate another SSE update (reaching high zone)
      indicator.updateTokens({
        inputTokens: 140000,
        outputTokens: 30000,
      });

      // Assert: State updated to high zone
      expect(indicator.percentage).toBe(85);
      expect(indicator.usageLevel).toBe('high');
    });

    it('test_context_window_sse_partial_updates: verifies partial token updates work correctly', () => {
      // Arrange: Create indicator
      const indicator = new ContextWindowIndicatorVM(
        createTestConfig({
          inputTokens: 10000,
          outputTokens: 5000,
        }),
      );

      // Act: Update only input tokens
      indicator.updateTokens({ inputTokens: 20000 });

      // Assert: Input updated, output unchanged
      expect(indicator.breakdown.inputTokens).toBe(20000);
      expect(indicator.breakdown.outputTokens).toBe(5000);

      // Act: Update only output tokens
      indicator.updateTokens({ outputTokens: 10000 });

      // Assert: Output updated, input unchanged
      expect(indicator.breakdown.inputTokens).toBe(20000);
      expect(indicator.breakdown.outputTokens).toBe(10000);
    });

    it('test_context_window_model_change: verifies max tokens updates when model changes', () => {
      // Arrange: Create indicator with initial model (200k tokens)
      const indicator = new ContextWindowIndicatorVM(
        createTestConfig({
          maxTokens: 200000,
          inputTokens: 100000,
          outputTokens: 20000,
        }),
      );

      // Assert: Initial state (60%)
      expect(indicator.percentage).toBe(60);
      expect(indicator.usageLevel).toBe('medium');

      // Act: Switch to model with larger context window (e.g., Claude Opus with 400k)
      indicator.updateMaxTokens(400000);

      // Assert: Percentage recalculated with new max (30%)
      expect(indicator.percentage).toBe(30); // (100000 + 20000) / 400000 = 30%
      expect(indicator.usageLevel).toBe('low');

      // Act: Switch to model with smaller context window (e.g., 100k)
      indicator.updateMaxTokens(100000);

      // Assert: Percentage recalculated with new max (over capacity)
      expect(indicator.percentage).toBe(100); // (100000 + 20000) / 100000 = 120% → capped at 100%
      expect(indicator.usageLevel).toBe('high');
    });
  });

  describe('Cost Accumulation Tracking', () => {
    it('test_context_window_cost_tracking: verifies cost accumulation from token usage', () => {
      // Arrange: Create indicator with known pricing
      const indicator = new ContextWindowIndicatorVM(
        createTestConfig({
          inputTokens: 100000,
          outputTokens: 20000,
          inputCostPerToken: 0.000003, // $3 per million tokens
          outputCostPerToken: 0.000015, // $15 per million tokens
        }),
      );

      // Act: Get breakdown
      const breakdown = indicator.breakdown;

      // Assert: Costs calculated correctly
      expect(breakdown.inputCostUsd).toBeCloseTo(0.3, 4); // 100000 * 0.000003 = $0.30
      expect(breakdown.outputCostUsd).toBeCloseTo(0.3, 4); // 20000 * 0.000015 = $0.30
      expect(breakdown.totalCostUsd).toBeCloseTo(0.6, 4); // $0.30 + $0.30 = $0.60
    });

    it('test_context_window_cost_zero_tokens: verifies zero cost with zero tokens', () => {
      // Arrange: Create indicator with zero tokens
      const indicator = new ContextWindowIndicatorVM(
        createTestConfig({
          inputTokens: 0,
          outputTokens: 0,
        }),
      );

      // Act: Get breakdown
      const breakdown = indicator.breakdown;

      // Assert: All costs are zero
      expect(breakdown.inputCostUsd).toBe(0);
      expect(breakdown.outputCostUsd).toBe(0);
      expect(breakdown.totalCostUsd).toBe(0);
    });

    it('test_context_window_cost_accumulation: verifies cost increases with token updates', () => {
      // Arrange: Create indicator with initial tokens
      const indicator = new ContextWindowIndicatorVM(
        createTestConfig({
          inputTokens: 10000,
          outputTokens: 2000,
          inputCostPerToken: 0.000003,
          outputCostPerToken: 0.000015,
        }),
      );

      // Assert: Initial cost
      let breakdown = indicator.breakdown;
      expect(breakdown.totalCostUsd).toBeCloseTo(0.06, 4); // (10000 * 0.000003) + (2000 * 0.000015)

      // Act: Add more tokens
      indicator.updateTokens({
        inputTokens: 30000,
        outputTokens: 5000,
      });

      // Assert: Cost accumulated
      breakdown = indicator.breakdown;
      expect(breakdown.totalCostUsd).toBeCloseTo(0.165, 4); // (30000 * 0.000003) + (5000 * 0.000015)

      // Act: Add even more tokens
      indicator.updateTokens({
        inputTokens: 100000,
        outputTokens: 20000,
      });

      // Assert: Cost accumulated further
      breakdown = indicator.breakdown;
      expect(breakdown.totalCostUsd).toBeCloseTo(0.6, 4); // (100000 * 0.000003) + (20000 * 0.000015)
    });

    it('test_context_window_cost_pricing_update: verifies costs update when pricing changes', () => {
      // Arrange: Create indicator with initial pricing
      const indicator = new ContextWindowIndicatorVM(
        createTestConfig({
          inputTokens: 100000,
          outputTokens: 20000,
          inputCostPerToken: 0.000003,
          outputCostPerToken: 0.000015,
        }),
      );

      // Assert: Initial cost
      let breakdown = indicator.breakdown;
      expect(breakdown.totalCostUsd).toBeCloseTo(0.6, 4);

      // Act: Update pricing (e.g., price increase)
      indicator.updateTokens({
        inputCostPerToken: 0.000005,
        outputCostPerToken: 0.000025,
      });

      // Assert: Cost recalculated with new pricing
      breakdown = indicator.breakdown;
      expect(breakdown.totalCostUsd).toBeCloseTo(1.0, 4); // (100000 * 0.000005) + (20000 * 0.000025)
    });

    it('test_context_window_cost_tooltip_format: verifies cost display in tooltip', () => {
      // Arrange: Create indicator with known values
      const indicator = new ContextWindowIndicatorVM(
        createTestConfig({
          inputTokens: 50000,
          outputTokens: 10000,
          inputCostPerToken: 0.000003,
          outputCostPerToken: 0.000015,
        }),
      );

      // Act: Get tooltip content
      const tooltip = indicator.tooltipContent;

      // Assert: Tooltip includes formatted cost information
      expect(tooltip).toContain('Input: 50,000 tokens ($0.1500)');
      expect(tooltip).toContain('Output: 10,000 tokens ($0.1500)');
      expect(tooltip).toContain('Total Cost: $0.3000');
    });
  });

  describe('Edge Cases', () => {
    it('test_context_window_remaining_tokens_negative: verifies remaining tokens never goes negative', () => {
      // Arrange: Create indicator exceeding capacity
      const indicator = new ContextWindowIndicatorVM(
        createTestConfig({
          maxTokens: 100000,
          inputTokens: 80000,
          outputTokens: 50000, // Total: 130000 > 100000
        }),
      );

      // Act: Get breakdown
      const breakdown = indicator.breakdown;

      // Assert: Remaining tokens is 0, not negative
      expect(breakdown.remainingTokens).toBe(0);
      expect(breakdown.remainingTokens).toBeGreaterThanOrEqual(0);
    });

    it('test_context_window_large_numbers: verifies correct handling of large token counts', () => {
      // Arrange: Create indicator with very large numbers
      const indicator = new ContextWindowIndicatorVM(
        createTestConfig({
          maxTokens: 1000000,
          inputTokens: 500000,
          outputTokens: 200000,
        }),
      );

      // Assert: Calculations still correct
      expect(indicator.percentage).toBe(70); // (500000 + 200000) / 1000000 = 70%
      expect(indicator.usageLevel).toBe('medium');
      expect(indicator.breakdown.totalTokens).toBe(700000);
      expect(indicator.breakdown.remainingTokens).toBe(300000);
    });
  });
});
