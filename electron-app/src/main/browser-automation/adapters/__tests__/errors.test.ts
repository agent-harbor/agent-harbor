/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for ChatError class and factory methods.
 */

import { test, expect } from '@playwright/test';
import { ChatError, type ChatErrorCode } from '../errors.js';
import { ChatFeature } from '../types.js';
import { type AutomationBrowserRuntime } from '../runtime.js';

test.describe('ChatError class', () => {
  test('should create error with code and message', () => {
    const error = new ChatError('Timeout', 'Operation timed out');

    expect(error).toBeInstanceOf(Error);
    expect(error).toBeInstanceOf(ChatError);
    expect(error.name).toBe('ChatError');
    expect(error.code).toBe('Timeout');
    expect(error.message).toBe('Operation timed out');
    expect(error.details).toBeUndefined();
  });

  test('should create error with details', () => {
    const error = new ChatError('Timeout', 'Operation timed out', {
      timeoutMs: 5000,
      operation: 'submitPrompt',
    });

    expect(error.code).toBe('Timeout');
    expect(error.details).toBeDefined();
    expect(error.details?.timeoutMs).toBe(5000);
    expect(error.details?.operation).toBe('submitPrompt');
  });

  test('should have proper prototype chain for instanceof', () => {
    const error = new ChatError('ElementNotFound', 'Element not found');

    // Should work with both Error and ChatError
    expect(error instanceof Error).toBe(true);
    expect(error instanceof ChatError).toBe(true);

    // Try/catch should work
    try {
      throw error;
    } catch (e) {
      expect(e instanceof ChatError).toBe(true);
      expect(ChatError.isChatError(e)).toBe(true);
    }
  });

  test('should have stack trace', () => {
    const error = new ChatError('ServiceError', 'Service unavailable');
    expect(error.stack).toBeDefined();
    expect(typeof error.stack).toBe('string');
  });
});

test.describe('ChatError factory methods', () => {
  test('featureNotSupported should create correct error', () => {
    const error = ChatError.featureNotSupported(ChatFeature.ExtendedThinking);

    expect(error.code).toBe('FeatureNotSupported');
    expect(error.message).toBe('Feature not supported: extended_thinking');
    expect(error.details?.feature).toBe(ChatFeature.ExtendedThinking);
  });

  test('notImplemented should create correct error', () => {
    const error = ChatError.notImplemented('selectModel');

    expect(error.code).toBe('NotImplemented');
    expect(error.message).toBe('Method not implemented: selectModel');
    expect(error.details?.methodName).toBe('selectModel');
  });

  test('notAuthenticated should create correct error', () => {
    // Without service ID
    const error1 = ChatError.notAuthenticated();
    expect(error1.code).toBe('NotAuthenticated');
    expect(error1.message).toBe('Not authenticated');
    expect(error1.details).toBeUndefined();

    // With service ID
    const error2 = ChatError.notAuthenticated('chatgpt');
    expect(error2.code).toBe('NotAuthenticated');
    expect(error2.message).toBe('Not authenticated with chatgpt');
    expect(error2.details?.serviceId).toBe('chatgpt');
  });

  test('sessionExpired should create correct error', () => {
    // Without service ID
    const error1 = ChatError.sessionExpired();
    expect(error1.code).toBe('SessionExpired');
    expect(error1.message).toBe('Session expired');
    expect(error1.details).toBeUndefined();

    // With service ID
    const error2 = ChatError.sessionExpired('claude');
    expect(error2.code).toBe('SessionExpired');
    expect(error2.message).toBe('Session expired for claude');
    expect(error2.details?.serviceId).toBe('claude');
  });

  test('rateLimited should create correct error', () => {
    // Without retry time
    const error1 = ChatError.rateLimited();
    expect(error1.code).toBe('RateLimited');
    expect(error1.message).toBe('Rate limited');
    expect(error1.details).toBeUndefined();

    // With retry time
    const error2 = ChatError.rateLimited(30000);
    expect(error2.code).toBe('RateLimited');
    expect(error2.message).toBe('Rate limited, retry after 30 seconds');
    expect(error2.details?.retryAfterMs).toBe(30000);
  });

  test('timeout should create correct error', () => {
    // Without timeout value
    const error1 = ChatError.timeout('streaming completion');
    expect(error1.code).toBe('Timeout');
    expect(error1.message).toBe('Timeout waiting for streaming completion');
    expect(error1.details?.operation).toBe('streaming completion');
    expect(error1.details?.timeoutMs).toBeUndefined();

    // With timeout value
    const error2 = ChatError.timeout('element', 10000);
    expect(error2.code).toBe('Timeout');
    expect(error2.message).toBe('Timeout waiting for element');
    expect(error2.details?.operation).toBe('element');
    expect(error2.details?.timeoutMs).toBe(10000);
  });

  test('elementNotFound should create correct error', () => {
    // Without description
    const error1 = ChatError.elementNotFound('[data-testid="submit"]');
    expect(error1.code).toBe('ElementNotFound');
    expect(error1.message).toBe('Element not found: [data-testid="submit"]');
    expect(error1.details?.selector).toBe('[data-testid="submit"]');
    expect(error1.details?.description).toBeUndefined();

    // With description
    const error2 = ChatError.elementNotFound('[data-testid="submit"]', 'Submit button');
    expect(error2.code).toBe('ElementNotFound');
    expect(error2.message).toBe('Element not found: Submit button ([data-testid="submit"])');
    expect(error2.details?.selector).toBe('[data-testid="submit"]');
    expect(error2.details?.description).toBe('Submit button');
  });

  test('unsupportedBrowserVersion should create correct error', () => {
    const runtime: AutomationBrowserRuntime = {
      browserFamily: 'chromium',
      chromium: { raw: '129.0.6668.58', major: 129, minor: 0, patch: 6668, build: 58 },
      electron: { raw: '32.2.1', major: 32, minor: 2, patch: 1 },
    };

    const error = ChatError.unsupportedBrowserVersion(runtime, { min: 130, max: 146 });

    expect(error.code).toBe('UnsupportedBrowserVersion');
    expect(error.message).toContain('Chromium 129.0.6668.58');
    expect(error.message).toContain('Electron 32.2.1');
    expect(error.message).toContain('130-146');
    expect(error.details?.chromiumMajor).toBe(129);
    expect(error.details?.supportedChromiumMajorRange).toBe('130-146');
  });

  test('navigationFailed should create correct error', () => {
    // Without reason
    const error1 = ChatError.navigationFailed('https://chat.openai.com');
    expect(error1.code).toBe('NavigationFailed');
    expect(error1.message).toBe('Navigation to https://chat.openai.com failed');
    expect(error1.details?.url).toBe('https://chat.openai.com');
    expect(error1.details?.reason).toBeUndefined();

    // With reason
    const error2 = ChatError.navigationFailed('https://chat.openai.com', 'Connection refused');
    expect(error2.code).toBe('NavigationFailed');
    expect(error2.message).toBe('Navigation to https://chat.openai.com failed: Connection refused');
    expect(error2.details?.url).toBe('https://chat.openai.com');
    expect(error2.details?.reason).toBe('Connection refused');
  });

  test('streamingError should create correct error', () => {
    // Default (not recoverable)
    const error1 = ChatError.streamingError('Connection lost');
    expect(error1.code).toBe('StreamingError');
    expect(error1.message).toBe('Connection lost');
    expect(error1.details?.recoverable).toBe(false);

    // Recoverable
    const error2 = ChatError.streamingError('Temporary network issue', true);
    expect(error2.code).toBe('StreamingError');
    expect(error2.details?.recoverable).toBe(true);
  });

  test('pageError should create correct error', () => {
    // From string
    const error1 = ChatError.pageError('Uncaught TypeError');
    expect(error1.code).toBe('PageError');
    expect(error1.message).toBe('Page error: Uncaught TypeError');
    expect(error1.details?.originalError).toBe('Uncaught TypeError');

    // From Error object
    const jsError = new Error('Cannot read property x of undefined');
    jsError.stack = 'Error: Cannot read property x...\n    at foo.js:10';
    const error2 = ChatError.pageError(jsError);
    expect(error2.code).toBe('PageError');
    expect(error2.message).toBe('Page error: Cannot read property x of undefined');
    expect(error2.details?.originalError).toBe('Cannot read property x of undefined');
    expect(error2.details?.stack).toContain('foo.js');
  });

  test('serviceError should create correct error', () => {
    // Without status code
    const error1 = ChatError.serviceError('Internal server error');
    expect(error1.code).toBe('ServiceError');
    expect(error1.message).toBe('Internal server error');
    expect(error1.details).toBeUndefined();

    // With status code
    const error2 = ChatError.serviceError('Service unavailable', 503);
    expect(error2.code).toBe('ServiceError');
    expect(error2.message).toBe('Service unavailable');
    expect(error2.details?.statusCode).toBe(503);
  });
});

test.describe('ChatError static helpers', () => {
  test('isChatError should identify ChatError instances', () => {
    const chatError = new ChatError('Timeout', 'Timed out');
    const regularError = new Error('Regular error');
    const randomObject = { code: 'Timeout', message: 'Timed out' };

    expect(ChatError.isChatError(chatError)).toBe(true);
    expect(ChatError.isChatError(regularError)).toBe(false);
    expect(ChatError.isChatError(randomObject)).toBe(false);
    expect(ChatError.isChatError(null)).toBe(false);
    expect(ChatError.isChatError(undefined)).toBe(false);
    expect(ChatError.isChatError('string')).toBe(false);
  });

  test('hasCode should check error code', () => {
    const timeoutError = new ChatError('Timeout', 'Timed out');
    const elementError = new ChatError('ElementNotFound', 'Not found');
    const regularError = new Error('Regular');

    expect(ChatError.hasCode(timeoutError, 'Timeout')).toBe(true);
    expect(ChatError.hasCode(timeoutError, 'ElementNotFound')).toBe(false);
    expect(ChatError.hasCode(elementError, 'ElementNotFound')).toBe(true);
    expect(ChatError.hasCode(regularError, 'Timeout')).toBe(false);
    expect(ChatError.hasCode(null, 'Timeout')).toBe(false);
  });
});

test.describe('ChatError JSON serialization', () => {
  test('toJSON should serialize error', () => {
    const error = new ChatError('Timeout', 'Operation timed out', {
      timeoutMs: 5000,
      operation: 'submitPrompt',
    });

    const json = error.toJSON();

    expect(json.name).toBe('ChatError');
    expect(json.code).toBe('Timeout');
    expect(json.message).toBe('Operation timed out');
    expect(json.details).toEqual({
      timeoutMs: 5000,
      operation: 'submitPrompt',
    });
    expect(typeof json.stack).toBe('string');

    // Should be JSON serializable
    const jsonString = JSON.stringify(json);
    expect(typeof jsonString).toBe('string');
    const parsed = JSON.parse(jsonString);
    expect(parsed.code).toBe('Timeout');
  });

  test('fromJSON should deserialize error', () => {
    const json = {
      name: 'ChatError',
      code: 'RateLimited' as ChatErrorCode,
      message: 'Too many requests',
      details: { retryAfterMs: 60000 },
      stack: 'Error stack...',
    };

    const error = ChatError.fromJSON(json);

    expect(error).toBeInstanceOf(ChatError);
    expect(error.code).toBe('RateLimited');
    expect(error.message).toBe('Too many requests');
    expect(error.details?.retryAfterMs).toBe(60000);
  });

  test('roundtrip serialization should preserve error', () => {
    const original = ChatError.featureNotSupported(ChatFeature.DeepResearch);

    const json = original.toJSON();
    const jsonString = JSON.stringify(json);
    const parsed = JSON.parse(jsonString);
    const restored = ChatError.fromJSON(parsed);

    expect(restored.code).toBe(original.code);
    expect(restored.message).toBe(original.message);
    expect(restored.details).toEqual(original.details);
  });
});

test.describe('ChatErrorCode type', () => {
  test('should cover all error codes', () => {
    // This test verifies that all error codes are usable
    const codes: ChatErrorCode[] = [
      'FeatureNotSupported',
      'NotImplemented',
      'NotAuthenticated',
      'SessionExpired',
      'RateLimited',
      'ElementNotFound',
      'Timeout',
      'NavigationFailed',
      'StreamingError',
      'PageError',
      'ServiceError',
    ];

    // Each code should be a valid ChatErrorCode
    for (const code of codes) {
      const error = new ChatError(code, `Test error for ${code}`);
      expect(error.code).toBe(code);
    }

    // Verify we have 11 error codes
    expect(codes.length).toBe(11);
  });
});
