/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M12: Context Window Indicator ViewModel
 *
 * Pure presentation ViewModel for displaying token usage in the chat interface.
 * Calculates percentage, applies color coding, manages hover state, and tracks costs.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no async operations.
 * All calculations are synchronous and derive state from message history.
 * Can be tested entirely without browser or TestClock.
 *
 * **Usage**:
 * ```typescript
 * const indicator = new ContextWindowIndicatorVM({
 *   maxTokens: 200000,
 *   inputTokens: 50000,
 *   outputTokens: 10000,
 *   inputCostPerToken: 0.000003,
 *   outputCostPerToken: 0.000015,
 * });
 *
 * indicator.percentage; // 30 (60000 / 200000 * 100)
 * indicator.usageLevel; // 'low' (View maps to green color)
 * indicator.toggleExpanded(); // Show detailed tooltip
 * ```
 */

/**
 * Configuration for the context window indicator.
 */
export interface ContextWindowConfig {
  /** Maximum context window size in tokens */
  maxTokens: number;
  /** Current input tokens used */
  inputTokens: number;
  /** Current output tokens used */
  outputTokens: number;
  /** Cost per input token in USD */
  inputCostPerToken: number;
  /** Cost per output token in USD */
  outputCostPerToken: number;
}

/**
 * Usage level for context window usage.
 *
 * The ViewModel exposes semantic state (low/medium/high), not colors.
 * The View layer maps these to visual properties (colors, icons).
 *
 * - low: 0-59% (safe usage)
 * - medium: 60-79% (approaching limit)
 * - high: 80-100% (near or at limit)
 */
export type ContextWindowUsageLevel = 'low' | 'medium' | 'high';

/**
 * Breakdown of token usage for detailed tooltip.
 */
export interface TokenBreakdown {
  /** Total tokens used (input + output) */
  totalTokens: number;
  /** Input tokens */
  inputTokens: number;
  /** Output tokens */
  outputTokens: number;
  /** Remaining tokens available */
  remainingTokens: number;
  /** Percentage used (0-100) */
  percentage: number;
  /** Total cost in USD */
  totalCostUsd: number;
  /** Input cost in USD */
  inputCostUsd: number;
  /** Output cost in USD */
  outputCostUsd: number;
}

/**
 * ViewModel for Context Window Indicator.
 *
 * Manages state for displaying token usage with visual feedback:
 * - Percentage calculation from token counts
 * - Color coding based on usage thresholds
 * - Hover state for expanded/collapsed display
 * - Cost tracking and accumulation
 */
export class ContextWindowIndicatorVM {
  private config: ContextWindowConfig;
  private _isExpanded: boolean = false;

  /**
   * Creates a new ContextWindowIndicatorVM instance.
   *
   * @param config - Initial configuration with token counts and pricing
   */
  constructor(config: ContextWindowConfig) {
    this.config = config;
  }

  /**
   * Updates token counts and recalculates all derived state.
   *
   * This method is called when SSE events provide token usage updates.
   *
   * @param updates - Partial token usage updates
   */
  updateTokens(updates: Partial<Omit<ContextWindowConfig, 'maxTokens'>>): void {
    this.config = {
      ...this.config,
      ...updates,
    };
  }

  /**
   * Updates maximum tokens (when model changes).
   *
   * @param maxTokens - New maximum token count
   */
  updateMaxTokens(maxTokens: number): void {
    this.config.maxTokens = maxTokens;
  }

  /**
   * Toggles expanded state for showing detailed tooltip.
   */
  toggleExpanded(): void {
    this._isExpanded = !this._isExpanded;
  }

  /**
   * Sets expanded state directly.
   *
   * @param expanded - Whether tooltip should be expanded
   */
  setExpanded(expanded: boolean): void {
    this._isExpanded = expanded;
  }

  /**
   * Gets current expanded state.
   */
  get isExpanded(): boolean {
    return this._isExpanded;
  }

  /**
   * Calculates percentage of context window used.
   *
   * @returns Percentage as integer (0-100)
   */
  get percentage(): number {
    const total = this.config.inputTokens + this.config.outputTokens;
    if (this.config.maxTokens === 0) return 0;
    return Math.min(100, Math.floor((total / this.config.maxTokens) * 100));
  }

  /**
   * Determines usage level based on percentage.
   *
   * The ViewModel exposes semantic state, not colors.
   * The View layer maps usageLevel to visual properties.
   *
   * Thresholds:
   * - low: 0-59% (inclusive)
   * - medium: 60-79% (inclusive)
   * - high: 80-100% (inclusive)
   */
  get usageLevel(): ContextWindowUsageLevel {
    const pct = this.percentage;
    if (pct >= 80) return 'high';
    if (pct >= 60) return 'medium';
    return 'low';
  }

  /**
   * Generates detailed breakdown for tooltip display.
   */
  get breakdown(): TokenBreakdown {
    const totalTokens = this.config.inputTokens + this.config.outputTokens;
    const remainingTokens = Math.max(0, this.config.maxTokens - totalTokens);
    const inputCostUsd = this.config.inputTokens * this.config.inputCostPerToken;
    const outputCostUsd = this.config.outputTokens * this.config.outputCostPerToken;
    const totalCostUsd = inputCostUsd + outputCostUsd;

    return {
      totalTokens,
      inputTokens: this.config.inputTokens,
      outputTokens: this.config.outputTokens,
      remainingTokens,
      percentage: this.percentage,
      totalCostUsd,
      inputCostUsd,
      outputCostUsd,
    };
  }

  /**
   * Generates display text for collapsed state.
   *
   * @returns Formatted percentage string (e.g., "30%")
   */
  get displayText(): string {
    return `${this.percentage}%`;
  }

  /**
   * Generates tooltip content for expanded state.
   *
   * @returns Multi-line tooltip text
   */
  get tooltipContent(): string {
    const b = this.breakdown;
    return [
      `Token Usage: ${b.totalTokens.toLocaleString()} / ${this.config.maxTokens.toLocaleString()} (${b.percentage}%)`,
      `Input: ${b.inputTokens.toLocaleString()} tokens ($${b.inputCostUsd.toFixed(4)})`,
      `Output: ${b.outputTokens.toLocaleString()} tokens ($${b.outputCostUsd.toFixed(4)})`,
      `Remaining: ${b.remainingTokens.toLocaleString()} tokens`,
      `Total Cost: $${b.totalCostUsd.toFixed(4)}`,
    ].join('\n');
  }
}
