/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Performance Monitoring for Browser Automation
 *
 * Provides metrics collection and performance tracking for cloud coding
 * agent automation to identify bottlenecks and optimize operations.
 *
 * Design rationale:
 * - Browser automation can be slow and resource-intensive
 * - Performance metrics help identify optimization opportunities
 * - Session tracking enables resource usage analysis
 * - Operation timing helps detect degraded performance
 *
 * Metrics tracked:
 * - Operation durations (navigation, login, task submission, etc.)
 * - Session counts and durations
 * - Memory usage trends
 * - Error rates by operation type
 */

/**
 * Performance metric types
 */
export enum MetricType {
  /** Browser navigation timing */
  NAVIGATION = 'navigation',

  /** Authentication check timing */
  AUTH_CHECK = 'auth_check',

  /** Task submission timing */
  TASK_SUBMIT = 'task_submit',

  /** Status query timing */
  STATUS_QUERY = 'status_query',

  /** Task list fetch timing */
  TASK_LIST = 'task_list',

  /** Results pull timing */
  RESULTS_PULL = 'results_pull',

  /** Selector resolution timing */
  SELECTOR_RESOLUTION = 'selector_resolution',

  /** Wait operation timing */
  WAIT_OPERATION = 'wait_operation',

  /** Session duration */
  SESSION_DURATION = 'session_duration',

  /** Memory usage sample */
  MEMORY_USAGE = 'memory_usage',

  /** Custom metric */
  CUSTOM = 'custom',
}

/**
 * Performance metric entry
 */
export interface PerformanceMetric {
  /** Type of metric */
  type: MetricType;

  /** Metric name (for custom metrics or sub-categories) */
  name: string;

  /** Duration in milliseconds (for timing metrics) */
  durationMs?: number;

  /** Value (for counter/gauge metrics) */
  value?: number;

  /** Timestamp when metric was recorded */
  timestamp: Date;

  /** Service/adapter name */
  service?: string;

  /** Session ID if applicable */
  sessionId?: string;

  /** Whether the operation succeeded */
  success?: boolean;

  /** Error message if failed */
  error?: string;

  /** Additional metadata */
  metadata?: Record<string, unknown>;
}

/**
 * Performance statistics aggregation
 */
export interface PerformanceStats {
  /** Total number of operations */
  count: number;

  /** Success count */
  successes: number;

  /** Failure count */
  failures: number;

  /** Success rate (0-1) */
  successRate: number;

  /** Average duration in milliseconds */
  avgDurationMs: number;

  /** Minimum duration in milliseconds */
  minDurationMs: number;

  /** Maximum duration in milliseconds */
  maxDurationMs: number;

  /** 50th percentile (median) */
  p50Ms: number;

  /** 95th percentile */
  p95Ms: number;

  /** 99th percentile */
  p99Ms: number;
}

/**
 * Performance monitor for tracking automation metrics
 */
export class PerformanceMonitor {
  private metrics: PerformanceMetric[] = [];
  private enabled: boolean = true;
  private maxMetrics: number = 10000;

  /**
   * Enable or disable metrics collection
   *
   * @param enabled - Whether to collect metrics
   */
  setEnabled(enabled: boolean): void {
    this.enabled = enabled;
  }

  /**
   * Set maximum number of metrics to retain
   *
   * Older metrics are discarded when limit is reached.
   *
   * @param max - Maximum metrics to retain
   */
  setMaxMetrics(max: number): void {
    this.maxMetrics = max;
  }

  /**
   * Record a performance metric
   *
   * @param metric - Metric to record
   */
  record(metric: Omit<PerformanceMetric, 'timestamp'>): void {
    if (!this.enabled) return;

    const fullMetric: PerformanceMetric = {
      ...metric,
      timestamp: new Date(),
    };

    this.metrics.push(fullMetric);

    // Prune old metrics if we exceed the limit
    if (this.metrics.length > this.maxMetrics) {
      this.metrics = this.metrics.slice(-this.maxMetrics);
    }
  }

  /**
   * Start timing an operation
   *
   * Returns a function to call when the operation completes.
   *
   * Usage:
   * ```typescript
   * const end = monitor.startTiming(MetricType.NAVIGATION, 'ChatGPT navigation');
   * await page.goto('https://chatgpt.com');
   * end({ success: true });
   * ```
   *
   * @param type - Type of metric
   * @param name - Operation name
   * @param options - Additional metric options
   * @returns Function to call when operation completes
   */
  startTiming(
    type: MetricType,
    name: string,
    options: {
      service?: string;
      sessionId?: string;
      metadata?: Record<string, unknown>;
    } = {},
  ): (result: { success: boolean; error?: string }) => void {
    const startTime = Date.now();

    return (result: { success: boolean; error?: string }) => {
      const durationMs = Date.now() - startTime;

      this.record({
        type,
        name,
        durationMs,
        success: result.success,
        error: result.error,
        ...options,
      });
    };
  }

  /**
   * Record a value metric (counter or gauge)
   *
   * @param type - Type of metric
   * @param name - Metric name
   * @param value - Metric value
   * @param options - Additional metric options
   */
  recordValue(
    type: MetricType,
    name: string,
    value: number,
    options: {
      service?: string;
      sessionId?: string;
      metadata?: Record<string, unknown>;
    } = {},
  ): void {
    this.record({
      type,
      name,
      value,
      ...options,
    });
  }

  /**
   * Get all metrics matching a filter
   *
   * @param filter - Filter function
   * @returns Matching metrics
   */
  getMetrics(filter?: (metric: PerformanceMetric) => boolean): PerformanceMetric[] {
    if (!filter) return [...this.metrics];
    return this.metrics.filter(filter);
  }

  /**
   * Get metrics for a specific service
   *
   * @param service - Service name
   * @returns Metrics for the service
   */
  getMetricsByService(service: string): PerformanceMetric[] {
    return this.metrics.filter(m => m.service === service);
  }

  /**
   * Get metrics for a specific type
   *
   * @param type - Metric type
   * @returns Metrics of the specified type
   */
  getMetricsByType(type: MetricType): PerformanceMetric[] {
    return this.metrics.filter(m => m.type === type);
  }

  /**
   * Calculate statistics for a set of metrics
   *
   * @param metrics - Metrics to analyze (defaults to all timing metrics)
   * @returns Performance statistics
   */
  getStats(metrics?: PerformanceMetric[]): PerformanceStats | null {
    const metricsToAnalyze = metrics ?? this.metrics.filter(m => m.durationMs !== undefined);

    if (metricsToAnalyze.length === 0) return null;

    const count = metricsToAnalyze.length;
    const successes = metricsToAnalyze.filter(m => m.success === true).length;
    const failures = count - successes;
    const successRate = count > 0 ? successes / count : 0;

    // Extract durations and sort
    const durations = metricsToAnalyze
      .map(m => m.durationMs)
      .filter((d): d is number => d !== undefined)
      .sort((a, b) => a - b);

    if (durations.length === 0) {
      return {
        count,
        successes,
        failures,
        successRate,
        avgDurationMs: 0,
        minDurationMs: 0,
        maxDurationMs: 0,
        p50Ms: 0,
        p95Ms: 0,
        p99Ms: 0,
      };
    }

    const sum = durations.reduce((acc, d) => acc + d, 0);
    const avgDurationMs = sum / durations.length;
    const minDurationMs = durations[0];
    const maxDurationMs = durations[durations.length - 1];

    // Calculate percentiles
    const p50Ms = durations[Math.floor(durations.length * 0.5)];
    const p95Ms = durations[Math.floor(durations.length * 0.95)];
    const p99Ms = durations[Math.floor(durations.length * 0.99)];

    return {
      count,
      successes,
      failures,
      successRate,
      avgDurationMs,
      minDurationMs,
      maxDurationMs,
      p50Ms,
      p95Ms,
      p99Ms,
    };
  }

  /**
   * Get statistics grouped by metric type
   *
   * @returns Map of metric type to statistics
   */
  getStatsByType(): Map<MetricType, PerformanceStats> {
    const statsByType = new Map<MetricType, PerformanceStats>();

    for (const type of Object.values(MetricType)) {
      const metrics = this.getMetricsByType(type as MetricType);
      const stats = this.getStats(metrics);
      if (stats) {
        statsByType.set(type as MetricType, stats);
      }
    }

    return statsByType;
  }

  /**
   * Clear all metrics
   */
  clear(): void {
    this.metrics = [];
  }

  /**
   * Export metrics to JSON
   *
   * @returns JSON representation of all metrics
   */
  exportToJson(): string {
    return JSON.stringify(
      {
        metrics: this.metrics,
        stats: Object.fromEntries(this.getStatsByType()),
        exportedAt: new Date().toISOString(),
      },
      null,
      2,
    );
  }

  /**
   * Print a summary report to console
   *
   * @param service - Optional service filter
   */
  printSummary(service?: string): void {
    const metrics = service ? this.getMetricsByService(service) : this.metrics;

    if (metrics.length === 0) {
      console.log('No metrics recorded');
      return;
    }

    console.log('\n=== Performance Summary ===\n');

    if (service) {
      console.log(`Service: ${service}`);
    }

    console.log(`Total metrics: ${metrics.length}\n`);

    // Stats by type
    const types = new Set(metrics.map(m => m.type));
    const typeArray = Array.from(types);
    for (const type of typeArray) {
      const typeMetrics = metrics.filter(m => m.type === type);
      const stats = this.getStats(typeMetrics);

      if (stats) {
        console.log(`${type}:`);
        console.log(`  Count: ${stats.count}`);
        console.log(`  Success rate: ${(stats.successRate * 100).toFixed(1)}%`);
        if (stats.avgDurationMs > 0) {
          console.log(`  Avg duration: ${stats.avgDurationMs.toFixed(0)}ms`);
          console.log(`  P50: ${stats.p50Ms.toFixed(0)}ms`);
          console.log(`  P95: ${stats.p95Ms.toFixed(0)}ms`);
          console.log(`  P99: ${stats.p99Ms.toFixed(0)}ms`);
        }
        console.log('');
      }
    }
  }
}

/**
 * Global performance monitor instance
 *
 * Use this singleton for collecting metrics across the application.
 */
export const globalPerformanceMonitor = new PerformanceMonitor();
