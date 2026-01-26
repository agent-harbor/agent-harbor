/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Retry Logic Infrastructure for Browser Automation
 *
 * Provides retry mechanisms with exponential backoff for handling transient
 * failures in cloud service automation (network errors, rate limits, timeouts).
 *
 * Design rationale:
 * - Cloud services can have transient failures (network issues, rate limiting)
 * - Immediate retry can trigger rate limits or waste resources
 * - Exponential backoff reduces load on services during issues
 * - Jitter prevents thundering herd when multiple sessions retry
 * - Different error types require different retry strategies
 *
 * References:
 * - AWS Exponential Backoff: https://aws.amazon.com/blogs/architecture/exponential-backoff-and-jitter/
 * - Google Cloud Retry Strategy: https://cloud.google.com/storage/docs/retry-strategy
 */

/**
 * Error classification for retry logic
 */
export enum RetryableErrorType {
  /** Network connectivity issues (ECONNREFUSED, ETIMEDOUT, etc.) */
  NETWORK = 'network',

  /** HTTP 429 Rate Limit */
  RATE_LIMIT = 'rate_limit',

  /** HTTP 503 Service Unavailable */
  SERVICE_UNAVAILABLE = 'service_unavailable',

  /** Operation timeout */
  TIMEOUT = 'timeout',

  /** Authentication session expired (may be recoverable) */
  AUTH_EXPIRED = 'auth_expired',

  /** Selector not found (may appear during page load) */
  SELECTOR_NOT_FOUND = 'selector_not_found',

  /** Element not ready (disabled, not visible) */
  ELEMENT_NOT_READY = 'element_not_ready',

  /** Cloudflare CAPTCHA challenge (may require manual intervention) */
  CAPTCHA_CHALLENGE = 'captcha_challenge',

  /** Unknown error that might be transient */
  UNKNOWN = 'unknown',
}

/**
 * Retry strategy configuration
 */
export interface RetryConfig {
  /** Maximum number of retry attempts (default: 3) */
  maxAttempts?: number;

  /** Initial delay in milliseconds (default: 1000ms) */
  initialDelayMs?: number;

  /** Maximum delay in milliseconds (default: 30000ms / 30 seconds) */
  maxDelayMs?: number;

  /** Backoff multiplier (default: 2 for exponential) */
  backoffMultiplier?: number;

  /** Add random jitter to prevent thundering herd (default: true) */
  useJitter?: boolean;

  /** Jitter factor (0-1, default: 0.1 = 10% jitter) */
  jitterFactor?: number;

  /** Which error types should trigger retry (default: all except auth_expired and captcha) */
  retryableErrors?: RetryableErrorType[];

  /** Callback invoked before each retry */
  onRetry?: (attempt: number, error: Error, delayMs: number) => void | Promise<void>;
}

/**
 * Default retry configuration
 */
export const DEFAULT_RETRY_CONFIG: Required<RetryConfig> = {
  maxAttempts: 3,
  initialDelayMs: 1000,
  maxDelayMs: 30000,
  backoffMultiplier: 2,
  useJitter: true,
  jitterFactor: 0.1,
  retryableErrors: [
    RetryableErrorType.NETWORK,
    RetryableErrorType.RATE_LIMIT,
    RetryableErrorType.SERVICE_UNAVAILABLE,
    RetryableErrorType.TIMEOUT,
    RetryableErrorType.SELECTOR_NOT_FOUND,
    RetryableErrorType.ELEMENT_NOT_READY,
    RetryableErrorType.UNKNOWN,
  ],
  onRetry: () => {},
};

/**
 * Result of error classification
 */
export interface ErrorClassification {
  /** Error type classification */
  type: RetryableErrorType;

  /** Whether this error type should be retried */
  shouldRetry: boolean;

  /** Human-readable reason */
  reason: string;
}

/**
 * Classify an error to determine if it's retryable
 *
 * @param error - Error to classify
 * @param config - Retry configuration
 * @returns Error classification
 */
export function classifyError(
  error: Error | unknown,
  config: RetryConfig = {},
): ErrorClassification {
  const mergedConfig = { ...DEFAULT_RETRY_CONFIG, ...config };

  if (!(error instanceof Error)) {
    return {
      type: RetryableErrorType.UNKNOWN,
      shouldRetry: mergedConfig.retryableErrors.includes(RetryableErrorType.UNKNOWN),
      reason: 'Unknown error type',
    };
  }

  const message = error.message.toLowerCase();
  const errorName = error.name.toLowerCase();

  // Network errors
  if (
    message.includes('econnrefused') ||
    message.includes('etimedout') ||
    message.includes('enotfound') ||
    message.includes('network') ||
    errorName.includes('networkerror')
  ) {
    return {
      type: RetryableErrorType.NETWORK,
      shouldRetry: mergedConfig.retryableErrors.includes(RetryableErrorType.NETWORK),
      reason: 'Network connectivity issue',
    };
  }

  // Rate limiting
  if (message.includes('429') || message.includes('rate limit') || message.includes('too many')) {
    return {
      type: RetryableErrorType.RATE_LIMIT,
      shouldRetry: mergedConfig.retryableErrors.includes(RetryableErrorType.RATE_LIMIT),
      reason: 'Rate limit exceeded',
    };
  }

  // Service unavailable
  if (message.includes('503') || message.includes('service unavailable')) {
    return {
      type: RetryableErrorType.SERVICE_UNAVAILABLE,
      shouldRetry: mergedConfig.retryableErrors.includes(RetryableErrorType.SERVICE_UNAVAILABLE),
      reason: 'Service temporarily unavailable',
    };
  }

  // Timeouts
  if (
    message.includes('timeout') ||
    message.includes('timed out') ||
    errorName.includes('timeouterror')
  ) {
    return {
      type: RetryableErrorType.TIMEOUT,
      shouldRetry: mergedConfig.retryableErrors.includes(RetryableErrorType.TIMEOUT),
      reason: 'Operation timed out',
    };
  }

  // Authentication expired
  if (
    message.includes('not authenticated') ||
    message.includes('session expired') ||
    message.includes('auth')
  ) {
    return {
      type: RetryableErrorType.AUTH_EXPIRED,
      shouldRetry: mergedConfig.retryableErrors.includes(RetryableErrorType.AUTH_EXPIRED),
      reason: 'Authentication session expired',
    };
  }

  // Selector not found
  if (
    message.includes('selector') ||
    message.includes('not found') ||
    message.includes('no element')
  ) {
    return {
      type: RetryableErrorType.SELECTOR_NOT_FOUND,
      shouldRetry: mergedConfig.retryableErrors.includes(RetryableErrorType.SELECTOR_NOT_FOUND),
      reason: 'Element selector not found (may be loading)',
    };
  }

  // Element not ready
  if (
    message.includes('disabled') ||
    message.includes('not visible') ||
    message.includes('not ready')
  ) {
    return {
      type: RetryableErrorType.ELEMENT_NOT_READY,
      shouldRetry: mergedConfig.retryableErrors.includes(RetryableErrorType.ELEMENT_NOT_READY),
      reason: 'Element not ready for interaction',
    };
  }

  // Cloudflare CAPTCHA
  if (
    message.includes('cloudflare') ||
    message.includes('captcha') ||
    message.includes('challenge')
  ) {
    return {
      type: RetryableErrorType.CAPTCHA_CHALLENGE,
      shouldRetry: mergedConfig.retryableErrors.includes(RetryableErrorType.CAPTCHA_CHALLENGE),
      reason: 'CAPTCHA challenge detected (may require manual intervention)',
    };
  }

  // Unknown error - be conservative and allow retry
  return {
    type: RetryableErrorType.UNKNOWN,
    shouldRetry: mergedConfig.retryableErrors.includes(RetryableErrorType.UNKNOWN),
    reason: 'Unknown error (potentially transient)',
  };
}

/**
 * Calculate delay for next retry using exponential backoff with jitter
 *
 * Formula: delay = min(maxDelay, initialDelay * (multiplier ^ attempt))
 * With jitter: delay = delay * (1 ± jitterFactor * random)
 *
 * @param attempt - Current attempt number (0-indexed)
 * @param config - Retry configuration
 * @returns Delay in milliseconds
 */
export function calculateRetryDelay(attempt: number, config: RetryConfig = {}): number {
  const mergedConfig = { ...DEFAULT_RETRY_CONFIG, ...config };

  // Exponential backoff
  let delay = mergedConfig.initialDelayMs * Math.pow(mergedConfig.backoffMultiplier, attempt);

  // Cap at maximum delay
  delay = Math.min(delay, mergedConfig.maxDelayMs);

  // Add jitter to prevent thundering herd
  if (mergedConfig.useJitter) {
    const jitter = delay * mergedConfig.jitterFactor * (Math.random() * 2 - 1);
    delay = Math.max(0, delay + jitter);
  }

  return Math.floor(delay);
}

/**
 * Execute an operation with automatic retry on failure
 *
 * Usage:
 * ```typescript
 * const result = await retryWithBackoff(
 *   async () => {
 *     await page.goto('https://example.com');
 *     return await page.title();
 *   },
 *   {
 *     maxAttempts: 3,
 *     onRetry: (attempt, error, delay) => {
 *       console.log(`Retry ${attempt} after ${delay}ms: ${error.message}`);
 *     },
 *   }
 * );
 * ```
 *
 * @param operation - Async operation to retry
 * @param config - Retry configuration
 * @returns Result of the operation
 * @throws Last error if all retries are exhausted
 */
export async function retryWithBackoff<T>(
  operation: () => Promise<T>,
  config: RetryConfig = {},
): Promise<T> {
  const mergedConfig = { ...DEFAULT_RETRY_CONFIG, ...config };
  let lastError: Error | unknown;

  for (let attempt = 0; attempt < mergedConfig.maxAttempts; attempt++) {
    try {
      // Attempt the operation
      return await operation();
    } catch (error) {
      lastError = error;

      // Classify the error
      const classification = classifyError(error, mergedConfig);

      // If this is the last attempt or error is not retryable, throw
      if (attempt === mergedConfig.maxAttempts - 1 || !classification.shouldRetry) {
        throw error;
      }

      // Calculate delay for next retry
      const delayMs = calculateRetryDelay(attempt, mergedConfig);

      // Invoke retry callback
      await mergedConfig.onRetry(
        attempt + 1,
        error instanceof Error ? error : new Error(String(error)),
        delayMs,
      );

      // Wait before retrying
      await new Promise(resolve => setTimeout(resolve, delayMs));
    }
  }

  // Should never reach here, but TypeScript needs this
  throw lastError;
}

/**
 * Retry configuration presets for common scenarios
 */
export const RETRY_PRESETS = {
  /** Fast retry for operations that should be quick (selector resolution) */
  FAST: {
    maxAttempts: 3,
    initialDelayMs: 500,
    maxDelayMs: 5000,
    backoffMultiplier: 2,
  } as RetryConfig,

  /** Standard retry for most operations */
  STANDARD: {
    maxAttempts: 3,
    initialDelayMs: 1000,
    maxDelayMs: 30000,
    backoffMultiplier: 2,
  } as RetryConfig,

  /** Aggressive retry for critical operations */
  AGGRESSIVE: {
    maxAttempts: 5,
    initialDelayMs: 2000,
    maxDelayMs: 60000,
    backoffMultiplier: 2,
  } as RetryConfig,

  /** Rate limit specific retry (longer delays) */
  RATE_LIMIT: {
    maxAttempts: 3,
    initialDelayMs: 10000,
    maxDelayMs: 120000,
    backoffMultiplier: 3,
    retryableErrors: [RetryableErrorType.RATE_LIMIT],
  } as RetryConfig,
};
