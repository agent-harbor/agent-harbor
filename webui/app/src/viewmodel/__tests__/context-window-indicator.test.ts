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
import {
  ContextWindowIndicatorVM,
  type ContextWindowConfig,
  type RequestMetrics,
} from '../context-window-indicator-vm';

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

  // =========================================================================
  // PRD Lines 174-180: Real-time Performance Metrics Tests
  // =========================================================================

  describe('Response Time Tracking', () => {
    it('test_response_time_initial_zero: verifies response time is 0 with no requests', () => {
      // Arrange: Create indicator with no requests
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Assert: Response time is 0
      expect(indicator.responseTime).toBe(0);
      expect(indicator.requestCount).toBe(0);
    });

    it('test_response_time_single_request: verifies response time equals single request duration', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());
      const metrics: RequestMetrics = {
        responseTimeMs: 500,
        tokensGenerated: 100,
        success: true,
        costUsd: 0.01,
      };

      // Act
      indicator.recordRequest(metrics);

      // Assert
      expect(indicator.responseTime).toBe(500);
      expect(indicator.requestCount).toBe(1);
    });

    it('test_response_time_averaging: verifies average response time across multiple requests', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Act: Record multiple requests with different response times
      indicator.recordRequest({
        responseTimeMs: 200,
        tokensGenerated: 50,
        success: true,
        costUsd: 0.005,
      });
      indicator.recordRequest({
        responseTimeMs: 400,
        tokensGenerated: 100,
        success: true,
        costUsd: 0.01,
      });
      indicator.recordRequest({
        responseTimeMs: 600,
        tokensGenerated: 150,
        success: true,
        costUsd: 0.015,
      });

      // Assert: Average is (200 + 400 + 600) / 3 = 400
      expect(indicator.responseTime).toBe(400);
      expect(indicator.requestCount).toBe(3);
    });

    it('test_response_time_includes_failed_requests: verifies failed requests are included in average', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Act: Record mix of successful and failed requests
      indicator.recordRequest({
        responseTimeMs: 300,
        tokensGenerated: 100,
        success: true,
        costUsd: 0.01,
      });
      indicator.recordRequest({
        responseTimeMs: 100,
        tokensGenerated: 0,
        success: false,
        costUsd: 0,
      });

      // Assert: Average includes failed request (300 + 100) / 2 = 200
      expect(indicator.responseTime).toBe(200);
      expect(indicator.requestCount).toBe(2);
    });
  });

  describe('Tokens Per Second Calculation', () => {
    it('test_tps_initial_zero: verifies TPS is 0 with no requests', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Assert
      expect(indicator.tokensPerSecond).toBe(0);
    });

    it('test_tps_single_request: verifies TPS calculation for single request', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Act: 100 tokens in 500ms = 200 tokens/second
      indicator.recordRequest({
        responseTimeMs: 500,
        tokensGenerated: 100,
        success: true,
        costUsd: 0.01,
      });

      // Assert: TPS = (100 / 500) * 1000 = 200
      expect(indicator.tokensPerSecond).toBe(200);
    });

    it('test_tps_multiple_requests: verifies running average TPS across requests', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Act: Multiple requests
      // Request 1: 100 tokens in 250ms
      indicator.recordRequest({
        responseTimeMs: 250,
        tokensGenerated: 100,
        success: true,
        costUsd: 0.01,
      });
      // Request 2: 200 tokens in 500ms
      indicator.recordRequest({
        responseTimeMs: 500,
        tokensGenerated: 200,
        success: true,
        costUsd: 0.02,
      });
      // Request 3: 150 tokens in 250ms
      indicator.recordRequest({
        responseTimeMs: 250,
        tokensGenerated: 150,
        success: true,
        costUsd: 0.015,
      });

      // Assert: Total 450 tokens in 1000ms = 450 TPS
      expect(indicator.tokensPerSecond).toBe(450);
    });

    it('test_tps_zero_duration: verifies TPS handles zero duration gracefully', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Act: Request with 0ms duration (edge case)
      indicator.recordRequest({
        responseTimeMs: 0,
        tokensGenerated: 100,
        success: true,
        costUsd: 0.01,
      });

      // Assert: TPS remains 0 to avoid division by zero
      expect(indicator.tokensPerSecond).toBe(0);
    });

    it('test_tps_failed_requests_included: verifies failed requests contribute to TPS calculation', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Act: Mix of successful and failed
      indicator.recordRequest({
        responseTimeMs: 500,
        tokensGenerated: 100,
        success: true,
        costUsd: 0.01,
      });
      indicator.recordRequest({
        responseTimeMs: 500,
        tokensGenerated: 0,
        success: false,
        costUsd: 0,
      });

      // Assert: 100 tokens in 1000ms = 100 TPS
      expect(indicator.tokensPerSecond).toBe(100);
    });
  });

  describe('Success Rate Computation', () => {
    it('test_success_rate_initial: verifies 100% success rate with no requests', () => {
      // Arrange: No requests - optimistic default
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Assert: Default to 100% (optimistic)
      expect(indicator.successRate).toBe(100);
    });

    it('test_success_rate_all_successful: verifies 100% with all successful requests', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Act
      for (let i = 0; i < 5; i++) {
        indicator.recordRequest({
          responseTimeMs: 100,
          tokensGenerated: 50,
          success: true,
          costUsd: 0.01,
        });
      }

      // Assert
      expect(indicator.successRate).toBe(100);
      expect(indicator.failedRequestCount).toBe(0);
    });

    it('test_success_rate_all_failed: verifies 0% with all failed requests', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Act
      for (let i = 0; i < 5; i++) {
        indicator.recordRequest({
          responseTimeMs: 100,
          tokensGenerated: 0,
          success: false,
          costUsd: 0,
        });
      }

      // Assert
      expect(indicator.successRate).toBe(0);
      expect(indicator.failedRequestCount).toBe(5);
    });

    it('test_success_rate_mixed: verifies correct percentage with mixed results', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Act: 7 successful, 3 failed = 70%
      for (let i = 0; i < 7; i++) {
        indicator.recordRequest({
          responseTimeMs: 100,
          tokensGenerated: 50,
          success: true,
          costUsd: 0.01,
        });
      }
      for (let i = 0; i < 3; i++) {
        indicator.recordRequest({
          responseTimeMs: 100,
          tokensGenerated: 0,
          success: false,
          costUsd: 0,
        });
      }

      // Assert
      expect(indicator.successRate).toBe(70);
      expect(indicator.requestCount).toBe(10);
      expect(indicator.failedRequestCount).toBe(3);
    });

    it('test_success_rate_single_failure: verifies rate with single failure', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Act: 1 failure only
      indicator.recordRequest({
        responseTimeMs: 100,
        tokensGenerated: 0,
        success: false,
        costUsd: 0,
      });

      // Assert
      expect(indicator.successRate).toBe(0);
      expect(indicator.failedRequestCount).toBe(1);
      expect(indicator.requestCount).toBe(1);
    });
  });

  describe('Cost Accumulation Over Multiple Requests', () => {
    it('test_accumulated_cost_initial_zero: verifies zero accumulated cost initially', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Assert
      expect(indicator.costAccumulated).toBe(0);
    });

    it('test_accumulated_cost_single_request: verifies cost from single request', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Act
      indicator.recordRequest({
        responseTimeMs: 100,
        tokensGenerated: 50,
        success: true,
        costUsd: 0.15,
      });

      // Assert
      expect(indicator.costAccumulated).toBe(0.15);
    });

    it('test_accumulated_cost_multiple_requests: verifies cost accumulation across requests', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Act
      indicator.recordRequest({
        responseTimeMs: 100,
        tokensGenerated: 50,
        success: true,
        costUsd: 0.10,
      });
      indicator.recordRequest({
        responseTimeMs: 200,
        tokensGenerated: 100,
        success: true,
        costUsd: 0.25,
      });
      indicator.recordRequest({
        responseTimeMs: 150,
        tokensGenerated: 75,
        success: true,
        costUsd: 0.15,
      });

      // Assert: Total = 0.10 + 0.25 + 0.15 = 0.50
      expect(indicator.costAccumulated).toBeCloseTo(0.50, 4);
    });

    it('test_accumulated_cost_failed_requests: verifies failed requests can have zero cost', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Act: Successful and failed requests
      indicator.recordRequest({
        responseTimeMs: 100,
        tokensGenerated: 50,
        success: true,
        costUsd: 0.10,
      });
      indicator.recordRequest({
        responseTimeMs: 50,
        tokensGenerated: 0,
        success: false,
        costUsd: 0, // Failed request, no cost
      });
      indicator.recordRequest({
        responseTimeMs: 100,
        tokensGenerated: 50,
        success: true,
        costUsd: 0.10,
      });

      // Assert: Only successful requests contributed cost
      expect(indicator.costAccumulated).toBeCloseTo(0.20, 4);
    });

    it('test_accumulated_cost_precision: verifies cost accumulation maintains precision', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Act: Many small costs that could cause floating point issues
      for (let i = 0; i < 100; i++) {
        indicator.recordRequest({
          responseTimeMs: 10,
          tokensGenerated: 5,
          success: true,
          costUsd: 0.001,
        });
      }

      // Assert: 100 * 0.001 = 0.1
      expect(indicator.costAccumulated).toBeCloseTo(0.1, 4);
    });
  });

  describe('Budget Warning Thresholds', () => {
    it('test_budget_warning_no_limit: verifies none when no budget limit set', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());
      indicator.recordRequest({
        responseTimeMs: 100,
        tokensGenerated: 50,
        success: true,
        costUsd: 100, // High cost but no limit
      });

      // Assert
      expect(indicator.budgetLimit).toBe(null);
      expect(indicator.budgetWarning).toBe('none');
    });

    it('test_budget_warning_none_under_80: verifies none when under 80% of budget', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());
      indicator.setBudgetLimit(10.0);
      indicator.recordRequest({
        responseTimeMs: 100,
        tokensGenerated: 50,
        success: true,
        costUsd: 5.0, // 50% of budget
      });

      // Assert
      expect(indicator.budgetWarning).toBe('none');
    });

    it('test_budget_warning_approaching_at_80: verifies approaching at exactly 80%', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());
      indicator.setBudgetLimit(10.0);
      indicator.recordRequest({
        responseTimeMs: 100,
        tokensGenerated: 50,
        success: true,
        costUsd: 8.0, // Exactly 80% of budget
      });

      // Assert
      expect(indicator.budgetWarning).toBe('approaching');
    });

    it('test_budget_warning_approaching_between_80_100: verifies approaching between 80-100%', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());
      indicator.setBudgetLimit(10.0);
      indicator.recordRequest({
        responseTimeMs: 100,
        tokensGenerated: 50,
        success: true,
        costUsd: 9.0, // 90% of budget
      });

      // Assert
      expect(indicator.budgetWarning).toBe('approaching');
    });

    it('test_budget_warning_exceeded_at_100: verifies exceeded at exactly 100%', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());
      indicator.setBudgetLimit(10.0);
      indicator.recordRequest({
        responseTimeMs: 100,
        tokensGenerated: 50,
        success: true,
        costUsd: 10.0, // Exactly 100% of budget
      });

      // Assert
      expect(indicator.budgetWarning).toBe('exceeded');
    });

    it('test_budget_warning_exceeded_over_100: verifies exceeded when over budget', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());
      indicator.setBudgetLimit(10.0);
      indicator.recordRequest({
        responseTimeMs: 100,
        tokensGenerated: 50,
        success: true,
        costUsd: 15.0, // 150% of budget
      });

      // Assert
      expect(indicator.budgetWarning).toBe('exceeded');
    });

    it('test_budget_warning_transitions: verifies warning transitions as cost accumulates', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());
      indicator.setBudgetLimit(10.0);

      // Act & Assert: Initially none
      expect(indicator.budgetWarning).toBe('none');

      // Add cost to 50%
      indicator.recordRequest({
        responseTimeMs: 100,
        tokensGenerated: 50,
        success: true,
        costUsd: 5.0,
      });
      expect(indicator.budgetWarning).toBe('none');

      // Add cost to 85%
      indicator.recordRequest({
        responseTimeMs: 100,
        tokensGenerated: 50,
        success: true,
        costUsd: 3.5,
      });
      expect(indicator.budgetWarning).toBe('approaching');

      // Add cost to exceed 100%
      indicator.recordRequest({
        responseTimeMs: 100,
        tokensGenerated: 50,
        success: true,
        costUsd: 2.0,
      });
      expect(indicator.budgetWarning).toBe('exceeded');
    });

    it('test_budget_limit_zero: verifies none when budget limit is zero', () => {
      // Arrange: Zero budget limit is treated as no limit
      const indicator = new ContextWindowIndicatorVM(createTestConfig());
      indicator.setBudgetLimit(0);
      indicator.recordRequest({
        responseTimeMs: 100,
        tokensGenerated: 50,
        success: true,
        costUsd: 100,
      });

      // Assert: Zero limit treated as no limit
      expect(indicator.budgetWarning).toBe('none');
    });

    it('test_set_budget_limit: verifies budget limit can be set and retrieved', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Assert: Initially null
      expect(indicator.budgetLimit).toBe(null);

      // Act: Set a limit
      indicator.setBudgetLimit(25.0);

      // Assert
      expect(indicator.budgetLimit).toBe(25.0);

      // Act: Remove limit
      indicator.setBudgetLimit(null);

      // Assert
      expect(indicator.budgetLimit).toBe(null);
    });
  });

  describe('Model Comparison Data', () => {
    it('test_model_comparison_empty: verifies empty comparison with no models', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Assert
      expect(indicator.getModelComparison()).toEqual([]);
    });

    it('test_model_comparison_single_model: verifies metrics for single model', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Act
      indicator.addModelMetrics('claude-opus-4', {
        responseTimeMs: 500,
        tokensGenerated: 100,
        success: true,
        costUsd: 0.05,
      });

      // Assert
      const comparison = indicator.getModelComparison();
      expect(comparison).toHaveLength(1);
      expect(comparison[0].modelId).toBe('claude-opus-4');
      expect(comparison[0].responseTimeMs).toBe(500);
      expect(comparison[0].tokensPerSecond).toBe(200); // 100 / 0.5s = 200 TPS
      expect(comparison[0].successRate).toBe(100);
      expect(comparison[0].costAccumulated).toBe(0.05);
      expect(comparison[0].requestCount).toBe(1);
      expect(comparison[0].failedRequestCount).toBe(0);
    });

    it('test_model_comparison_multiple_models: verifies metrics for multiple models', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Act
      indicator.addModelMetrics('claude-opus-4', {
        responseTimeMs: 500,
        tokensGenerated: 100,
        success: true,
        costUsd: 0.05,
      });
      indicator.addModelMetrics('claude-sonnet-4', {
        responseTimeMs: 200,
        tokensGenerated: 80,
        success: true,
        costUsd: 0.02,
      });

      // Assert: Sorted by model ID
      const comparison = indicator.getModelComparison();
      expect(comparison).toHaveLength(2);
      expect(comparison[0].modelId).toBe('claude-opus-4');
      expect(comparison[1].modelId).toBe('claude-sonnet-4');
    });

    it('test_model_comparison_accumulates: verifies metrics accumulate for same model', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Act: Add multiple requests for same model
      indicator.addModelMetrics('claude-opus-4', {
        responseTimeMs: 400,
        tokensGenerated: 80,
        success: true,
        costUsd: 0.04,
      });
      indicator.addModelMetrics('claude-opus-4', {
        responseTimeMs: 600,
        tokensGenerated: 120,
        success: true,
        costUsd: 0.06,
      });

      // Assert
      const comparison = indicator.getModelComparison();
      expect(comparison).toHaveLength(1);
      expect(comparison[0].modelId).toBe('claude-opus-4');
      expect(comparison[0].responseTimeMs).toBe(500); // Average: (400 + 600) / 2
      expect(comparison[0].costAccumulated).toBeCloseTo(0.10, 4); // Sum: 0.04 + 0.06
      expect(comparison[0].requestCount).toBe(2);
    });

    it('test_model_comparison_with_failures: verifies model metrics include failures', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Act: 2 successful, 1 failed
      indicator.addModelMetrics('claude-opus-4', {
        responseTimeMs: 300,
        tokensGenerated: 60,
        success: true,
        costUsd: 0.03,
      });
      indicator.addModelMetrics('claude-opus-4', {
        responseTimeMs: 100,
        tokensGenerated: 0,
        success: false,
        costUsd: 0,
      });
      indicator.addModelMetrics('claude-opus-4', {
        responseTimeMs: 400,
        tokensGenerated: 80,
        success: true,
        costUsd: 0.04,
      });

      // Assert
      const comparison = indicator.getModelComparison();
      expect(comparison[0].requestCount).toBe(3);
      expect(comparison[0].failedRequestCount).toBe(1);
      expect(comparison[0].successRate).toBeCloseTo(66.67, 1); // 2/3 = 66.67%
    });

    it('test_model_comparison_sorted_by_id: verifies models sorted alphabetically by ID', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Act: Add in random order
      indicator.addModelMetrics('gpt-4', {
        responseTimeMs: 300,
        tokensGenerated: 50,
        success: true,
        costUsd: 0.03,
      });
      indicator.addModelMetrics('claude-opus-4', {
        responseTimeMs: 400,
        tokensGenerated: 80,
        success: true,
        costUsd: 0.04,
      });
      indicator.addModelMetrics('claude-sonnet-4', {
        responseTimeMs: 200,
        tokensGenerated: 60,
        success: true,
        costUsd: 0.02,
      });

      // Assert: Sorted alphabetically
      const comparison = indicator.getModelComparison();
      expect(comparison.map((m) => m.modelId)).toEqual([
        'claude-opus-4',
        'claude-sonnet-4',
        'gpt-4',
      ]);
    });

    it('test_clear_model_comparison: verifies clearing model comparison data', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());
      indicator.addModelMetrics('claude-opus-4', {
        responseTimeMs: 500,
        tokensGenerated: 100,
        success: true,
        costUsd: 0.05,
      });
      expect(indicator.getModelComparison()).toHaveLength(1);

      // Act
      indicator.clearModelComparison();

      // Assert
      expect(indicator.getModelComparison()).toEqual([]);
    });
  });

  describe('Reset Metrics', () => {
    it('test_reset_metrics: verifies all metrics reset to initial state', () => {
      // Arrange: Create indicator with accumulated metrics
      const indicator = new ContextWindowIndicatorVM(createTestConfig());
      indicator.setBudgetLimit(10.0);
      for (let i = 0; i < 5; i++) {
        indicator.recordRequest({
          responseTimeMs: 200,
          tokensGenerated: 50,
          success: i < 4, // 4 successful, 1 failed
          costUsd: 0.5,
        });
      }

      // Verify metrics are accumulated
      expect(indicator.requestCount).toBe(5);
      expect(indicator.failedRequestCount).toBe(1);
      expect(indicator.costAccumulated).toBeCloseTo(2.5, 4);
      expect(indicator.responseTime).toBe(200);
      expect(indicator.tokensPerSecond).toBe(250);

      // Act: Reset metrics
      indicator.resetMetrics();

      // Assert: All metrics reset
      expect(indicator.requestCount).toBe(0);
      expect(indicator.failedRequestCount).toBe(0);
      expect(indicator.costAccumulated).toBe(0);
      expect(indicator.responseTime).toBe(0);
      expect(indicator.tokensPerSecond).toBe(0);
      expect(indicator.successRate).toBe(100); // Default optimistic

      // Budget limit should NOT be reset
      expect(indicator.budgetLimit).toBe(10.0);
    });

    it('test_reset_does_not_affect_token_counts: verifies token counts preserved on reset', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(
        createTestConfig({
          inputTokens: 50000,
          outputTokens: 10000,
        }),
      );
      indicator.recordRequest({
        responseTimeMs: 200,
        tokensGenerated: 50,
        success: true,
        costUsd: 0.5,
      });

      // Act
      indicator.resetMetrics();

      // Assert: Token counts preserved
      expect(indicator.breakdown.inputTokens).toBe(50000);
      expect(indicator.breakdown.outputTokens).toBe(10000);
      expect(indicator.percentage).toBe(30);
    });
  });

  describe('Edge Cases - Real-time Metrics', () => {
    it('test_edge_case_no_requests: verifies all metrics handle zero requests', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Assert: All metrics have sensible defaults
      expect(indicator.responseTime).toBe(0);
      expect(indicator.tokensPerSecond).toBe(0);
      expect(indicator.successRate).toBe(100);
      expect(indicator.requestCount).toBe(0);
      expect(indicator.failedRequestCount).toBe(0);
      expect(indicator.costAccumulated).toBe(0);
    });

    it('test_edge_case_zero_tokens_generated: verifies TPS with zero tokens', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Act: Request with zero tokens (e.g., failed early)
      indicator.recordRequest({
        responseTimeMs: 100,
        tokensGenerated: 0,
        success: false,
        costUsd: 0,
      });

      // Assert
      expect(indicator.tokensPerSecond).toBe(0);
    });

    it('test_edge_case_very_fast_response: verifies handling of very fast responses', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Act: Very fast response (1ms)
      indicator.recordRequest({
        responseTimeMs: 1,
        tokensGenerated: 10,
        success: true,
        costUsd: 0.001,
      });

      // Assert: TPS = (10 / 1) * 1000 = 10000
      expect(indicator.tokensPerSecond).toBe(10000);
    });

    it('test_edge_case_very_large_cost: verifies handling of large costs', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());
      indicator.setBudgetLimit(1000.0);

      // Act: Large cost
      indicator.recordRequest({
        responseTimeMs: 1000,
        tokensGenerated: 10000,
        success: true,
        costUsd: 500.0,
      });
      indicator.recordRequest({
        responseTimeMs: 1000,
        tokensGenerated: 10000,
        success: true,
        costUsd: 500.0,
      });

      // Assert
      expect(indicator.costAccumulated).toBe(1000.0);
      expect(indicator.budgetWarning).toBe('exceeded');
    });

    it('test_edge_case_model_zero_duration: verifies model metrics handle zero duration', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Act: Request with 0ms duration
      indicator.addModelMetrics('test-model', {
        responseTimeMs: 0,
        tokensGenerated: 100,
        success: true,
        costUsd: 0.01,
      });

      // Assert: TPS should be 0 to avoid infinity
      const comparison = indicator.getModelComparison();
      expect(comparison[0].tokensPerSecond).toBe(0);
    });

    it('test_edge_case_negative_budget: verifies negative budget treated as no limit', () => {
      // Arrange
      const indicator = new ContextWindowIndicatorVM(createTestConfig());

      // Act: Set negative budget limit
      indicator.setBudgetLimit(-10.0);
      indicator.recordRequest({
        responseTimeMs: 100,
        tokensGenerated: 50,
        success: true,
        costUsd: 100.0,
      });

      // Assert: Treated as no limit (negative values are invalid)
      expect(indicator.budgetWarning).toBe('none');
    });
  });
});
