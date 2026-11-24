/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M5: Token Usage ViewModel Tests
 *
 * Comprehensive test suite for token usage accumulation and context window
 * percentage calculation. Covers all M5 verification requirements:
 * - test_token_accumulator_from_turn_complete: TurnComplete accumulation
 * - test_footer_percentage_calculation: percentage = accumulated / model_limit * 100
 * - test_footer_warning_color_threshold: >80% warning, >95% error
 *
 * Pure unit tests - no browser or TestClock needed.
 */

import { describe, it, expect } from 'vitest';
import {
  TokenUsageVM,
  DEFAULT_MAX_TOKENS,
  type TurnCompleteTokenData,
} from '@agent-harbor/webui-shared/viewmodel/token-usage-vm';

// =============================================================================
// Test Helpers
// =============================================================================

/**
 * Helper to create a TurnComplete token data fixture.
 */
function createTurnData(overrides?: Partial<TurnCompleteTokenData>): TurnCompleteTokenData {
  return {
    input_tokens: 5000,
    output_tokens: 1000,
    ...overrides,
  };
}

// =============================================================================
// Tests
// =============================================================================

describe('M5: Token Usage ViewModel Tests', () => {
  // ---------------------------------------------------------------------------
  // M5 Verification: test_token_accumulator_from_turn_complete
  // ---------------------------------------------------------------------------
  describe('Token Accumulation from TurnComplete Events', () => {
    it('test_token_accumulator_from_turn_complete: verifies TurnComplete input_tokens + output_tokens accumulate', () => {
      // Arrange: Create VM with default max tokens
      const vm = new TokenUsageVM();

      // Act: Process two TurnComplete events
      vm.handleTurnComplete({ input_tokens: 5000, output_tokens: 1000 });
      vm.handleTurnComplete({ input_tokens: 3000, output_tokens: 800 });

      // Assert: Tokens are accumulated
      expect(vm.totalInputTokens).toBe(8000);
      expect(vm.totalOutputTokens).toBe(1800);
      expect(vm.totalTokens).toBe(9800);
      expect(vm.turnCount).toBe(2);
    });

    it('starts with zero tokens and no data', () => {
      const vm = new TokenUsageVM();

      expect(vm.totalInputTokens).toBe(0);
      expect(vm.totalOutputTokens).toBe(0);
      expect(vm.totalTokens).toBe(0);
      expect(vm.turnCount).toBe(0);
      expect(vm.hasData).toBe(false);
    });

    it('sets hasData to true after first TurnComplete event', () => {
      const vm = new TokenUsageVM();

      vm.handleTurnComplete(createTurnData());

      expect(vm.hasData).toBe(true);
    });

    it('accumulates tokens across many turns', () => {
      const vm = new TokenUsageVM();

      // Simulate 10 turns
      for (let i = 0; i < 10; i++) {
        vm.handleTurnComplete({ input_tokens: 1000, output_tokens: 200 });
      }

      expect(vm.totalInputTokens).toBe(10000);
      expect(vm.totalOutputTokens).toBe(2000);
      expect(vm.totalTokens).toBe(12000);
      expect(vm.turnCount).toBe(10);
    });

    it('handles zero-token TurnComplete events gracefully', () => {
      const vm = new TokenUsageVM();

      vm.handleTurnComplete({ input_tokens: 0, output_tokens: 0 });

      expect(vm.totalTokens).toBe(0);
      expect(vm.turnCount).toBe(1);
      expect(vm.hasData).toBe(true);
    });
  });

  // ---------------------------------------------------------------------------
  // M5 Verification: test_footer_percentage_calculation
  // ---------------------------------------------------------------------------
  describe('Percentage Calculation', () => {
    it('test_footer_percentage_calculation: verifies percentage = accumulated / model_limit * 100', () => {
      // Arrange: Create VM with 200K limit
      const vm = new TokenUsageVM({ maxTokens: 200000 });

      // Act: Add tokens totalling 90,000
      vm.handleTurnComplete({ input_tokens: 50000, output_tokens: 10000 });
      vm.handleTurnComplete({ input_tokens: 20000, output_tokens: 10000 });

      // Assert: 90000 / 200000 * 100 = 45%
      expect(vm.percentage).toBe(45);
    });

    it('calculates 0% when no tokens are used', () => {
      const vm = new TokenUsageVM({ maxTokens: 200000 });

      expect(vm.percentage).toBe(0);
    });

    it('caps percentage at 100% when tokens exceed max', () => {
      const vm = new TokenUsageVM({ maxTokens: 100000 });

      vm.handleTurnComplete({ input_tokens: 80000, output_tokens: 30000 });

      // 110000 / 100000 = 110%, should be capped at 100
      expect(vm.percentage).toBe(100);
    });

    it('floors the percentage (no rounding up)', () => {
      const vm = new TokenUsageVM({ maxTokens: 200000 });

      // 1 / 200000 * 100 = 0.0005%, floor = 0
      vm.handleTurnComplete({ input_tokens: 1, output_tokens: 0 });
      expect(vm.percentage).toBe(0);

      // 999 / 200000 * 100 = 0.4995%, floor = 0
      vm.reset();
      vm.handleTurnComplete({ input_tokens: 500, output_tokens: 499 });
      expect(vm.percentage).toBe(0);
    });

    it('handles edge case of maxTokens = 0 without division by zero', () => {
      const vm = new TokenUsageVM({ maxTokens: 0 });

      vm.handleTurnComplete({ input_tokens: 1000, output_tokens: 500 });

      expect(vm.percentage).toBe(0);
    });

    it('uses default max tokens (200K) when no config is provided', () => {
      const vm = new TokenUsageVM();

      expect(vm.maxTokens).toBe(DEFAULT_MAX_TOKENS);
      expect(vm.maxTokens).toBe(200000);
    });
  });

  // ---------------------------------------------------------------------------
  // M5 Verification: test_footer_warning_color_threshold
  // ---------------------------------------------------------------------------
  describe('Warning Color Thresholds', () => {
    it('test_footer_warning_color_threshold: verifies >80% shows warning, >95% shows error', () => {
      // Test 1: Below 80% -> 'low' (green in View)
      const vmLow = new TokenUsageVM({ maxTokens: 200000 });
      vmLow.handleTurnComplete({ input_tokens: 100000, output_tokens: 50000 });
      // 150000 / 200000 = 75%
      expect(vmLow.usageLevel).toBe('low');

      // Test 2: Between 80% and 95% -> 'medium' (yellow in View)
      const vmMedium = new TokenUsageVM({ maxTokens: 200000 });
      vmMedium.handleTurnComplete({ input_tokens: 140000, output_tokens: 30000 });
      // 170000 / 200000 = 85%
      expect(vmMedium.usageLevel).toBe('medium');

      // Test 3: Above 95% -> 'high' (red in View)
      const vmHigh = new TokenUsageVM({ maxTokens: 200000 });
      vmHigh.handleTurnComplete({ input_tokens: 170000, output_tokens: 25000 });
      // 195000 / 200000 = 97%
      expect(vmHigh.usageLevel).toBe('high');
    });

    it('returns low usage level at 0%', () => {
      const vm = new TokenUsageVM({ maxTokens: 200000 });
      expect(vm.usageLevel).toBe('low');
    });

    it('returns low usage level at exactly 79%', () => {
      const vm = new TokenUsageVM({ maxTokens: 100000 });
      vm.handleTurnComplete({ input_tokens: 79000, output_tokens: 0 });
      // 79000 / 100000 = 79%
      expect(vm.percentage).toBe(79);
      expect(vm.usageLevel).toBe('low');
    });

    it('returns medium usage level at exactly 80%', () => {
      const vm = new TokenUsageVM({ maxTokens: 100000 });
      vm.handleTurnComplete({ input_tokens: 80000, output_tokens: 0 });
      // 80000 / 100000 = 80%
      expect(vm.percentage).toBe(80);
      expect(vm.usageLevel).toBe('medium');
    });

    it('returns medium usage level at exactly 94%', () => {
      const vm = new TokenUsageVM({ maxTokens: 100000 });
      vm.handleTurnComplete({ input_tokens: 94000, output_tokens: 0 });
      // 94000 / 100000 = 94%
      expect(vm.percentage).toBe(94);
      expect(vm.usageLevel).toBe('medium');
    });

    it('returns high usage level at exactly 95%', () => {
      const vm = new TokenUsageVM({ maxTokens: 100000 });
      vm.handleTurnComplete({ input_tokens: 95000, output_tokens: 0 });
      // 95000 / 100000 = 95%
      expect(vm.percentage).toBe(95);
      expect(vm.usageLevel).toBe('high');
    });

    it('returns high usage level at 100%', () => {
      const vm = new TokenUsageVM({ maxTokens: 100000 });
      vm.handleTurnComplete({ input_tokens: 100000, output_tokens: 0 });
      expect(vm.percentage).toBe(100);
      expect(vm.usageLevel).toBe('high');
    });
  });

  // ---------------------------------------------------------------------------
  // Display Text
  // ---------------------------------------------------------------------------
  describe('Display Text', () => {
    it('formats display text as "Context: X%"', () => {
      const vm = new TokenUsageVM({ maxTokens: 200000 });
      vm.handleTurnComplete({ input_tokens: 90000, output_tokens: 10000 });
      // 100000 / 200000 = 50%
      expect(vm.displayText).toBe('Context: 50%');
    });

    it('shows "Context: 0%" when no tokens used', () => {
      const vm = new TokenUsageVM();
      expect(vm.displayText).toBe('Context: 0%');
    });
  });

  // ---------------------------------------------------------------------------
  // Tooltip / Breakdown
  // ---------------------------------------------------------------------------
  describe('Breakdown and Tooltip', () => {
    it('provides complete token breakdown', () => {
      const vm = new TokenUsageVM({ maxTokens: 200000 });
      vm.handleTurnComplete({ input_tokens: 50000, output_tokens: 10000 });
      vm.handleTurnComplete({ input_tokens: 20000, output_tokens: 5000 });

      const breakdown = vm.breakdown;

      expect(breakdown.inputTokens).toBe(70000);
      expect(breakdown.outputTokens).toBe(15000);
      expect(breakdown.totalTokens).toBe(85000);
      expect(breakdown.remainingTokens).toBe(115000);
      expect(breakdown.percentage).toBe(42);
      expect(breakdown.turnCount).toBe(2);
    });

    it('clamps remaining tokens to zero when exceeded', () => {
      const vm = new TokenUsageVM({ maxTokens: 100000 });
      vm.handleTurnComplete({ input_tokens: 80000, output_tokens: 30000 });

      expect(vm.breakdown.remainingTokens).toBe(0);
    });

    it('generates multi-line tooltip content', () => {
      const vm = new TokenUsageVM({ maxTokens: 200000 });
      vm.handleTurnComplete({ input_tokens: 50000, output_tokens: 10000 });

      const tooltip = vm.tooltipContent;

      expect(tooltip).toContain('Token Usage:');
      expect(tooltip).toContain('Input:');
      expect(tooltip).toContain('Output:');
      expect(tooltip).toContain('Remaining:');
      expect(tooltip).toContain('Turns:');
    });
  });

  // ---------------------------------------------------------------------------
  // Configuration Updates
  // ---------------------------------------------------------------------------
  describe('Configuration Updates', () => {
    it('updates max tokens and recalculates percentage', () => {
      const vm = new TokenUsageVM({ maxTokens: 200000 });
      vm.handleTurnComplete({ input_tokens: 100000, output_tokens: 0 });
      expect(vm.percentage).toBe(50); // 100000 / 200000

      // Reduce the window size
      vm.updateMaxTokens(125000);
      expect(vm.maxTokens).toBe(125000);
      expect(vm.percentage).toBe(80); // 100000 / 125000 = 80%
    });

    it('resets all accumulated data', () => {
      const vm = new TokenUsageVM({ maxTokens: 200000 });
      vm.handleTurnComplete({ input_tokens: 50000, output_tokens: 10000 });

      expect(vm.hasData).toBe(true);
      expect(vm.totalTokens).toBe(60000);

      vm.reset();

      expect(vm.totalInputTokens).toBe(0);
      expect(vm.totalOutputTokens).toBe(0);
      expect(vm.totalTokens).toBe(0);
      expect(vm.turnCount).toBe(0);
      expect(vm.hasData).toBe(false);
      expect(vm.percentage).toBe(0);
      // maxTokens should be preserved after reset
      expect(vm.maxTokens).toBe(200000);
    });
  });
});
