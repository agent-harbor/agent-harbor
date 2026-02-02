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
 * Budget warning semantic states.
 *
 * The ViewModel exposes semantic state, not visual presentation.
 * The View layer maps these to colors, icons, or text.
 *
 * - none: Budget is well within limits (< 80%)
 * - approaching: Budget is nearing the limit (>= 80% and < 100%)
 * - exceeded: Budget has been exceeded (>= 100%)
 */
export type BudgetWarning = 'none' | 'approaching' | 'exceeded';

/**
 * Metrics tracked for a single model for comparison purposes.
 *
 * Used for side-by-side model performance comparison.
 */
export interface ModelMetrics {
  /** Model identifier */
  modelId: string;
  /** Average response time in milliseconds */
  responseTimeMs: number;
  /** Running average tokens per second */
  tokensPerSecond: number;
  /** Success rate as percentage (0-100) */
  successRate: number;
  /** Total cost accumulated in USD */
  costAccumulated: number;
  /** Total number of requests */
  requestCount: number;
  /** Number of failed requests */
  failedRequestCount: number;
}

/**
 * Data for a single request to track metrics.
 */
export interface RequestMetrics {
  /** Response time in milliseconds */
  responseTimeMs: number;
  /** Number of tokens generated in this response */
  tokensGenerated: number;
  /** Whether the request succeeded */
  success: boolean;
  /** Cost of this request in USD */
  costUsd: number;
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
 * - Real-time performance metrics (response time, TPS, success rate)
 * - Budget management with warning thresholds
 * - Multi-model comparison data
 */
export class ContextWindowIndicatorVM {
  private config: ContextWindowConfig;
  private _isExpanded: boolean = false;

  // Real-time metrics tracking
  private _totalResponseTimeMs: number = 0;
  private _totalTokensGenerated: number = 0;
  private _totalRequestDurationMs: number = 0;
  private _requestCount: number = 0;
  private _failedRequestCount: number = 0;
  private _costAccumulated: number = 0;
  private _budgetLimit: number | null = null;

  // Model comparison tracking
  private _modelMetrics: Map<string, ModelMetrics> = new Map();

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

  // =========================================================================
  // Real-time Performance Metrics (PRD Lines 174-180)
  // =========================================================================

  /**
   * Average response time in milliseconds across all tracked requests.
   *
   * Returns 0 if no requests have been recorded.
   */
  get responseTime(): number {
    if (this._requestCount === 0) return 0;
    return this._totalResponseTimeMs / this._requestCount;
  }

  /**
   * Running average tokens per second across all tracked requests.
   *
   * Calculated as total tokens generated divided by total request duration.
   * Returns 0 if no requests have been recorded or total duration is 0.
   */
  get tokensPerSecond(): number {
    if (this._totalRequestDurationMs === 0) return 0;
    // Convert ms to seconds for the calculation
    return (this._totalTokensGenerated / this._totalRequestDurationMs) * 1000;
  }

  /**
   * Success rate as a percentage (0-100).
   *
   * Calculated as (successful requests / total requests) * 100.
   * Returns 100 if no requests have been recorded (optimistic default).
   */
  get successRate(): number {
    if (this._requestCount === 0) return 100;
    const successfulRequests = this._requestCount - this._failedRequestCount;
    return (successfulRequests / this._requestCount) * 100;
  }

  /**
   * Total number of requests tracked.
   */
  get requestCount(): number {
    return this._requestCount;
  }

  /**
   * Number of failed requests tracked.
   */
  get failedRequestCount(): number {
    return this._failedRequestCount;
  }

  /**
   * Total cost accumulated across all tracked requests in USD.
   */
  get costAccumulated(): number {
    return this._costAccumulated;
  }

  /**
   * Current budget limit in USD, or null if no limit is set.
   */
  get budgetLimit(): number | null {
    return this._budgetLimit;
  }

  /**
   * Budget warning semantic state.
   *
   * Thresholds:
   * - none: < 80% of budget used
   * - approaching: >= 80% and < 100% of budget used
   * - exceeded: >= 100% of budget used
   *
   * Returns 'none' if no budget limit is set.
   */
  get budgetWarning(): BudgetWarning {
    if (this._budgetLimit === null || this._budgetLimit <= 0) return 'none';

    const percentUsed = (this._costAccumulated / this._budgetLimit) * 100;

    if (percentUsed >= 100) return 'exceeded';
    if (percentUsed >= 80) return 'approaching';
    return 'none';
  }

  /**
   * Records metrics from a completed request.
   *
   * Updates running averages for response time, tokens per second,
   * success rate, and cost accumulation.
   *
   * @param metrics - Metrics from the completed request
   */
  recordRequest(metrics: RequestMetrics): void {
    this._requestCount++;
    this._totalResponseTimeMs += metrics.responseTimeMs;
    this._totalTokensGenerated += metrics.tokensGenerated;
    this._totalRequestDurationMs += metrics.responseTimeMs;
    this._costAccumulated += metrics.costUsd;

    if (!metrics.success) {
      this._failedRequestCount++;
    }
  }

  /**
   * Sets the budget limit for cost tracking.
   *
   * @param limit - Budget limit in USD, or null to remove the limit
   */
  setBudgetLimit(limit: number | null): void {
    this._budgetLimit = limit;
  }

  /**
   * Resets all performance metrics to their initial state.
   *
   * Clears response time averages, TPS calculations, success rate,
   * and cost accumulation. Does not reset token counts or budget limit.
   */
  resetMetrics(): void {
    this._totalResponseTimeMs = 0;
    this._totalTokensGenerated = 0;
    this._totalRequestDurationMs = 0;
    this._requestCount = 0;
    this._failedRequestCount = 0;
    this._costAccumulated = 0;
  }

  // =========================================================================
  // Model Comparison (PRD Lines 174-180)
  // =========================================================================

  /**
   * Adds or updates metrics for a specific model.
   *
   * Used for side-by-side model performance comparison.
   *
   * @param modelId - Unique identifier for the model
   * @param metrics - Request metrics to add to this model's tracking
   */
  addModelMetrics(modelId: string, metrics: RequestMetrics): void {
    const existing = this._modelMetrics.get(modelId);

    if (existing) {
      // Update existing model metrics
      const newRequestCount = existing.requestCount + 1;
      const newFailedCount = existing.failedRequestCount + (metrics.success ? 0 : 1);
      const totalResponseTime =
        existing.responseTimeMs * existing.requestCount + metrics.responseTimeMs;
      const totalTokens =
        existing.tokensPerSecond *
          (existing.responseTimeMs * existing.requestCount / 1000) +
        metrics.tokensGenerated;
      const totalDuration =
        existing.responseTimeMs * existing.requestCount + metrics.responseTimeMs;

      this._modelMetrics.set(modelId, {
        modelId,
        responseTimeMs: totalResponseTime / newRequestCount,
        tokensPerSecond: totalDuration > 0 ? (totalTokens / totalDuration) * 1000 : 0,
        successRate: ((newRequestCount - newFailedCount) / newRequestCount) * 100,
        costAccumulated: existing.costAccumulated + metrics.costUsd,
        requestCount: newRequestCount,
        failedRequestCount: newFailedCount,
      });
    } else {
      // Create new model metrics entry
      this._modelMetrics.set(modelId, {
        modelId,
        responseTimeMs: metrics.responseTimeMs,
        tokensPerSecond:
          metrics.responseTimeMs > 0
            ? (metrics.tokensGenerated / metrics.responseTimeMs) * 1000
            : 0,
        successRate: metrics.success ? 100 : 0,
        costAccumulated: metrics.costUsd,
        requestCount: 1,
        failedRequestCount: metrics.success ? 0 : 1,
      });
    }
  }

  /**
   * Gets comparison data for all tracked models.
   *
   * Returns an array of model metrics sorted by model ID for consistent ordering.
   *
   * @returns Array of ModelMetrics for side-by-side comparison
   */
  getModelComparison(): ModelMetrics[] {
    return Array.from(this._modelMetrics.values()).sort((a, b) =>
      a.modelId.localeCompare(b.modelId),
    );
  }

  /**
   * Clears all model comparison data.
   */
  clearModelComparison(): void {
    this._modelMetrics.clear();
  }
}
