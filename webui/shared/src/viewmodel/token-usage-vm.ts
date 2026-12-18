/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M5: Token Usage ViewModel
 *
 * Pure presentation ViewModel that accumulates token usage from TurnComplete
 * events and calculates context window percentage with semantic usage levels.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no async operations
 * or framework dependencies. All calculations are synchronous and derive state
 * from accumulated token counts. Can be tested entirely without browser or
 * TestClock.
 *
 * **Design Principle**: ViewModels expose semantic state as enums (usageLevel),
 * not visual presentation values (colors, CSS classes). The View layer maps
 * these to visual properties.
 *
 * **Spec Reference**: specs/UI-Enhancements.status.org — M5 section
 *
 * **Usage**:
 * ```typescript
 * const vm = new TokenUsageVM({ maxTokens: 200000 });
 *
 * // Accumulate from TurnComplete events
 * vm.handleTurnComplete({ input_tokens: 5000, output_tokens: 1000 });
 * vm.handleTurnComplete({ input_tokens: 3000, output_tokens: 800 });
 *
 * vm.percentage;   // 4 (8800 / 200000 * 100)
 * vm.usageLevel;   // 'low'
 * vm.totalInputTokens;  // 8000
 * vm.totalOutputTokens; // 1800
 * ```
 */

import { format, t } from '../l10n';

// =============================================================================
// Types and Interfaces
// =============================================================================

/**
 * Configuration for the token usage ViewModel.
 */
export interface TokenUsageConfig {
  /**
   * Maximum context window size in tokens.
   *
   * Varies by model — e.g. 200,000 for Claude Opus/Sonnet.
   * Used as the denominator for percentage calculation.
   */
  maxTokens: number;
}

/**
 * Minimal interface for TurnComplete event data consumed by this ViewModel.
 *
 * Mirrors the relevant fields from SessionTurnCompleteEvent (defined in
 * js-libs/rest-client/src/types.ts) without importing the full event type,
 * keeping this ViewModel free of external dependencies.
 */
export interface TurnCompleteTokenData {
  /** Input tokens consumed for this turn */
  input_tokens: number;
  /** Output tokens generated for this turn */
  output_tokens: number;
}

/**
 * Semantic usage level for context window consumption.
 *
 * The ViewModel exposes semantic state, not colors. The View layer maps
 * these to visual properties (colors, icons).
 *
 * Thresholds from the M5 specification:
 * - low:    0-79%  (safe usage)
 * - medium: 80-94% (approaching limit — spec says >80% shows warning color)
 * - high:   95-100% (near or at limit — spec says >95% shows error color)
 */
export type TokenUsageLevel = 'low' | 'medium' | 'high';

/**
 * Detailed token breakdown for tooltip display.
 */
export interface TokenUsageBreakdown {
  /** Accumulated input tokens across all turns */
  inputTokens: number;
  /** Accumulated output tokens across all turns */
  outputTokens: number;
  /** Total tokens used (input + output) */
  totalTokens: number;
  /** Remaining tokens available in the context window */
  remainingTokens: number;
  /** Percentage of context window used (0-100) */
  percentage: number;
  /** Number of turns accumulated */
  turnCount: number;
}

// =============================================================================
// Default Configuration
// =============================================================================

/**
 * Default context window size in tokens.
 *
 * Uses 200,000 as the default, matching Claude Opus/Sonnet context windows.
 * Can be overridden via TokenUsageConfig.maxTokens.
 */
export const DEFAULT_MAX_TOKENS = 200_000;

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for Token Usage accumulation and context window percentage.
 *
 * Manages state for displaying token usage in the footer:
 * - Accumulates input_tokens and output_tokens from TurnComplete events
 * - Calculates percentage of context window used
 * - Determines semantic usage level for color coding
 * - Provides detailed breakdown for tooltip display
 *
 * This is a pure ViewModel — no framework dependencies, no async operations.
 */
export class TokenUsageVM {
  private _maxTokens: number;
  private _totalInputTokens: number = 0;
  private _totalOutputTokens: number = 0;
  private _turnCount: number = 0;

  /**
   * Creates a new TokenUsageVM instance.
   *
   * @param config - Configuration with context window size
   */
  constructor(config: TokenUsageConfig = { maxTokens: DEFAULT_MAX_TOKENS }) {
    this._maxTokens = config.maxTokens;
  }

  // ---------------------------------------------------------------------------
  // Event Handling
  // ---------------------------------------------------------------------------

  /**
   * Handles a TurnComplete event by accumulating its token counts.
   *
   * Called by the SSE adapter hook each time a turn_complete event arrives.
   *
   * @param data - Token data from the TurnComplete event
   */
  handleTurnComplete(data: TurnCompleteTokenData): void {
    this._totalInputTokens += data.input_tokens;
    this._totalOutputTokens += data.output_tokens;
    this._turnCount += 1;
  }

  // ---------------------------------------------------------------------------
  // Computed Properties
  // ---------------------------------------------------------------------------

  /**
   * Total input tokens accumulated across all turns.
   */
  get totalInputTokens(): number {
    return this._totalInputTokens;
  }

  /**
   * Total output tokens accumulated across all turns.
   */
  get totalOutputTokens(): number {
    return this._totalOutputTokens;
  }

  /**
   * Total tokens consumed (input + output).
   */
  get totalTokens(): number {
    return this._totalInputTokens + this._totalOutputTokens;
  }

  /**
   * Maximum context window size in tokens.
   */
  get maxTokens(): number {
    return this._maxTokens;
  }

  /**
   * Number of TurnComplete events accumulated.
   */
  get turnCount(): number {
    return this._turnCount;
  }

  /**
   * Whether any tokens have been accumulated.
   *
   * Returns false until the first TurnComplete event is processed.
   * Used by the View layer to decide whether to render the token display.
   */
  get hasData(): boolean {
    return this._turnCount > 0;
  }

  /**
   * Calculates percentage of context window used.
   *
   * Formula: (total_input_tokens + total_output_tokens) / max_tokens * 100
   * Per M5 spec: "percentage = accumulated / model_limit * 100"
   *
   * @returns Percentage as integer (0-100), capped at 100
   */
  get percentage(): number {
    if (this._maxTokens === 0) return 0;
    const total = this._totalInputTokens + this._totalOutputTokens;
    return Math.min(100, Math.floor((total / this._maxTokens) * 100));
  }

  /**
   * Determines semantic usage level based on percentage thresholds.
   *
   * The ViewModel exposes semantic state, not colors. The View layer maps
   * usageLevel to CSS classes (e.g., 'low' -> text-status-success, etc.).
   *
   * Thresholds (from M5 spec):
   * - low:    0-79%  (safe, green in View)
   * - medium: 80-94% (warning, yellow in View)
   * - high:   95-100% (error, red in View)
   */
  get usageLevel(): TokenUsageLevel {
    const pct = this.percentage;
    if (pct >= 95) return 'high';
    if (pct >= 80) return 'medium';
    return 'low';
  }

  /**
   * Generates display text for the footer.
   *
   * @returns Formatted percentage string (e.g., "Context: 45%")
   */
  get displayText(): string {
    const percentage = this.percentage;
    return format(
      t({
        comment: 'Footer token meter; percentage: share of the context window used (0-100)',
      })`Context: ${percentage}%`,
    );
  }

  /**
   * Generates detailed breakdown for tooltip display.
   *
   * Provides input/output token split, remaining capacity, and turn count
   * for the hover tooltip in the footer.
   */
  get breakdown(): TokenUsageBreakdown {
    const totalTokens = this._totalInputTokens + this._totalOutputTokens;
    const remainingTokens = Math.max(0, this._maxTokens - totalTokens);

    return {
      inputTokens: this._totalInputTokens,
      outputTokens: this._totalOutputTokens,
      totalTokens,
      remainingTokens,
      percentage: this.percentage,
      turnCount: this._turnCount,
    };
  }

  /**
   * Generates tooltip content string for expanded state.
   *
   * Multi-line text suitable for a title attribute or tooltip component.
   *
   * @returns Formatted tooltip text with token breakdown
   */
  get tooltipContent(): string {
    const b = this.breakdown;
    // Token counts are pre-formatted with toLocaleString(), as before, so the
    // messages receive strings and the digits keep their grouping.
    const total = b.totalTokens.toLocaleString();
    const max = this._maxTokens.toLocaleString();
    const percentage = b.percentage;
    const input = b.inputTokens.toLocaleString();
    const output = b.outputTokens.toLocaleString();
    const remaining = b.remainingTokens.toLocaleString();
    const turns = String(b.turnCount);
    return [
      format(
        t({
          comment:
            'Token tooltip line; total: tokens used, max: context window size, percentage: share used (0-100)',
        })`Token Usage: ${total} / ${max} (${percentage}%)`,
      ),
      format(
        t({ comment: 'Token tooltip line; input: input token count' })`Input: ${input} tokens`,
      ),
      format(
        t({ comment: 'Token tooltip line; output: output token count' })`Output: ${output} tokens`,
      ),
      format(
        t({
          comment: 'Token tooltip line; remaining: tokens left in the context window',
        })`Remaining: ${remaining} tokens`,
      ),
      format(t({ comment: 'Token tooltip line; turns: number of agent turns' })`Turns: ${turns}`),
    ].join('\n');
  }

  // ---------------------------------------------------------------------------
  // Configuration Updates
  // ---------------------------------------------------------------------------

  /**
   * Updates the maximum context window size.
   *
   * Called when the model changes and has a different context window.
   *
   * @param maxTokens - New maximum token count
   */
  updateMaxTokens(maxTokens: number): void {
    this._maxTokens = maxTokens;
  }

  /**
   * Resets all accumulated token data to zero.
   *
   * Called when switching to a different session or starting fresh.
   */
  reset(): void {
    this._totalInputTokens = 0;
    this._totalOutputTokens = 0;
    this._turnCount = 0;
  }
}
