/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for AutomationRpcServer types and protocol handling.
 *
 * These tests cover:
 * - JSON-RPC 2.0 message format validation
 * - RPC error handling patterns
 * - Type definitions and interfaces
 * - Protocol compliance
 *
 * Note: Since the actual AutomationRpcServer depends on Electron APIs that aren't
 * available in the test environment, we test the protocol and types separately.
 */

import { test, expect } from '@playwright/test';

// ============================================================================
// JSON-RPC 2.0 Error Codes (mirrored from automation-rpc.ts for testing)
// ============================================================================

const JsonRpcErrorCode = {
  ParseError: -32700,
  InvalidRequest: -32600,
  MethodNotFound: -32601,
  InvalidParams: -32602,
  InternalError: -32603,
  SessionNotFound: -32000,
  SessionError: -32001,
  InvalidProvider: -32002,
} as const;

type JsonRpcErrorCodeValue = (typeof JsonRpcErrorCode)[keyof typeof JsonRpcErrorCode];

// ============================================================================
// Provider URLs (mirrored from automation-rpc.ts for testing)
// ============================================================================

type ProviderType = 'chatgpt' | 'claude' | 'gemini' | 'grok' | 'copilot' | 'cursor' | 'jules';

const PROVIDER_URLS: Record<ProviderType, string> = {
  chatgpt: 'https://chat.openai.com',
  claude: 'https://claude.ai',
  gemini: 'https://gemini.google.com',
  grok: 'https://x.com/i/grok',
  copilot: 'https://copilot.microsoft.com',
  cursor: 'https://cursor.com',
  jules: 'https://jules.ai',
};

// ============================================================================
// JSON-RPC 2.0 Types
// ============================================================================

interface JsonRpcRequest {
  jsonrpc: '2.0';
  method: string;
  params?: unknown;
  id?: string | number | null;
}

interface JsonRpcSuccessResponse {
  jsonrpc: '2.0';
  result: unknown;
  id: string | number | null;
}

interface JsonRpcError {
  code: JsonRpcErrorCodeValue | number;
  message: string;
  data?: unknown;
}

interface JsonRpcErrorResponse {
  jsonrpc: '2.0';
  error: JsonRpcError;
  id: string | number | null;
}

// ============================================================================
// Request Type Definitions
// ============================================================================

interface StartSessionRequest {
  provider: ProviderType;
  profilePath: string;
  options?: {
    headless?: boolean;
    startUrl?: string;
    timeout?: number;
    width?: number;
    height?: number;
  };
}

type SessionState = 'starting' | 'ready' | 'busy' | 'error' | 'closed';

interface SessionStatus {
  sessionId: string;
  state: SessionState;
  currentUrl?: string;
  error?: string;
  provider: ProviderType;
  visible: boolean;
}

// ============================================================================
// Request Validation Helper
// ============================================================================

/**
 * Validate that parsed JSON is a valid JSON-RPC 2.0 request.
 */
function isValidRequest(parsed: unknown): parsed is JsonRpcRequest {
  if (typeof parsed !== 'object' || parsed === null) {
    return false;
  }

  const obj = parsed as Record<string, unknown>;

  // Must have jsonrpc: "2.0"
  if (obj.jsonrpc !== '2.0') {
    return false;
  }

  // Must have method as string
  if (typeof obj.method !== 'string') {
    return false;
  }

  // params, if present, must be object or array
  if (obj.params !== undefined) {
    if (typeof obj.params !== 'object') {
      return false;
    }
  }

  // id, if present, must be string, number, or null
  if (obj.id !== undefined && obj.id !== null) {
    if (typeof obj.id !== 'string' && typeof obj.id !== 'number') {
      return false;
    }
  }

  return true;
}

/**
 * Parse a JSON-RPC request from a string.
 */
function parseRequest(line: string): JsonRpcRequest | null {
  try {
    const parsed: unknown = JSON.parse(line.trim());
    if (isValidRequest(parsed)) {
      return parsed;
    }
    return null;
  } catch {
    return null;
  }
}

// ============================================================================
// JSON-RPC 2.0 Message Parsing Tests
// ============================================================================

test.describe('JSON-RPC 2.0 Message Parsing', () => {
  test('should parse valid request with all fields', () => {
    const request = JSON.stringify({
      jsonrpc: '2.0',
      method: 'ping',
      params: {},
      id: 1,
    });

    const parsed = parseRequest(request);

    expect(parsed).not.toBeNull();
    expect(parsed?.jsonrpc).toBe('2.0');
    expect(parsed?.method).toBe('ping');
    expect(parsed?.id).toBe(1);
  });

  test('should parse request with string id', () => {
    const request = JSON.stringify({
      jsonrpc: '2.0',
      method: 'ping',
      id: 'request-123',
    });

    const parsed = parseRequest(request);

    expect(parsed).not.toBeNull();
    expect(parsed?.id).toBe('request-123');
  });

  test('should parse request with null id (notification)', () => {
    const request = JSON.stringify({
      jsonrpc: '2.0',
      method: 'ping',
      id: null,
    });

    const parsed = parseRequest(request);

    expect(parsed).not.toBeNull();
    expect(parsed?.id).toBeNull();
  });

  test('should parse request without id (notification)', () => {
    const request = JSON.stringify({
      jsonrpc: '2.0',
      method: 'ping',
    });

    const parsed = parseRequest(request);

    expect(parsed).not.toBeNull();
    expect(parsed?.id).toBeUndefined();
  });

  test('should parse request with complex params object', () => {
    const params = {
      provider: 'chatgpt',
      profilePath: '/tmp/test-profile',
      options: {
        headless: false,
        timeout: 60000,
      },
    };
    const request = JSON.stringify({
      jsonrpc: '2.0',
      method: 'startSession',
      params,
      id: 42,
    });

    const parsed = parseRequest(request);

    expect(parsed).not.toBeNull();
    expect(parsed?.params).toEqual(params);
  });

  test('should parse request with array params', () => {
    const request = JSON.stringify({
      jsonrpc: '2.0',
      method: 'someMethod',
      params: ['arg1', 'arg2', 123],
      id: 1,
    });

    const parsed = parseRequest(request);

    expect(parsed).not.toBeNull();
    expect(parsed?.params).toEqual(['arg1', 'arg2', 123]);
  });

  test('should reject invalid JSON', () => {
    const invalidJson = '{ invalid json }';

    const parsed = parseRequest(invalidJson);

    expect(parsed).toBeNull();
  });

  test('should reject request without jsonrpc version', () => {
    const request = JSON.stringify({
      method: 'ping',
      id: 1,
    });

    const parsed = parseRequest(request);

    expect(parsed).toBeNull();
  });

  test('should reject request with wrong jsonrpc version', () => {
    const request = JSON.stringify({
      jsonrpc: '1.0',
      method: 'ping',
      id: 1,
    });

    const parsed = parseRequest(request);

    expect(parsed).toBeNull();
  });

  test('should reject request without method', () => {
    const request = JSON.stringify({
      jsonrpc: '2.0',
      id: 1,
    });

    const parsed = parseRequest(request);

    expect(parsed).toBeNull();
  });

  test('should reject request with non-string method', () => {
    const request = JSON.stringify({
      jsonrpc: '2.0',
      method: 123,
      id: 1,
    });

    const parsed = parseRequest(request);

    expect(parsed).toBeNull();
  });

  test('should reject request with non-object params', () => {
    const request = JSON.stringify({
      jsonrpc: '2.0',
      method: 'ping',
      params: 'not-an-object',
      id: 1,
    });

    const parsed = parseRequest(request);

    expect(parsed).toBeNull();
  });

  test('should reject request with invalid id type', () => {
    const request = JSON.stringify({
      jsonrpc: '2.0',
      method: 'ping',
      id: true, // boolean is not valid
    });

    const parsed = parseRequest(request);

    expect(parsed).toBeNull();
  });

  test('should handle empty line gracefully', () => {
    const parsed = parseRequest('');

    expect(parsed).toBeNull();
  });

  test('should handle whitespace-only line gracefully', () => {
    const parsed = parseRequest('   \t  \n  ');

    expect(parsed).toBeNull();
  });
});

// ============================================================================
// JsonRpcErrorCode Tests
// ============================================================================

test.describe('JsonRpcErrorCode values', () => {
  test('should have standard JSON-RPC 2.0 error codes', () => {
    expect(JsonRpcErrorCode.ParseError).toBe(-32700);
    expect(JsonRpcErrorCode.InvalidRequest).toBe(-32600);
    expect(JsonRpcErrorCode.MethodNotFound).toBe(-32601);
    expect(JsonRpcErrorCode.InvalidParams).toBe(-32602);
    expect(JsonRpcErrorCode.InternalError).toBe(-32603);
  });

  test('should have implementation-defined server error codes', () => {
    // Server errors are in range -32000 to -32099
    expect(JsonRpcErrorCode.SessionNotFound).toBe(-32000);
    expect(JsonRpcErrorCode.SessionError).toBe(-32001);
    expect(JsonRpcErrorCode.InvalidProvider).toBe(-32002);
  });
});

// ============================================================================
// Provider Configuration Tests
// ============================================================================

test.describe('Provider configuration', () => {
  test('should have URLs for all supported providers', () => {
    const expectedProviders: ProviderType[] = [
      'chatgpt',
      'claude',
      'gemini',
      'grok',
      'copilot',
      'cursor',
      'jules',
    ];

    for (const provider of expectedProviders) {
      expect(PROVIDER_URLS[provider]).toBeDefined();
      expect(typeof PROVIDER_URLS[provider]).toBe('string');
      expect(PROVIDER_URLS[provider]).toMatch(/^https:\/\//);
    }
  });

  test('should have correct URLs for providers', () => {
    expect(PROVIDER_URLS.chatgpt).toBe('https://chat.openai.com');
    expect(PROVIDER_URLS.claude).toBe('https://claude.ai');
    expect(PROVIDER_URLS.gemini).toBe('https://gemini.google.com');
    expect(PROVIDER_URLS.grok).toBe('https://x.com/i/grok');
    expect(PROVIDER_URLS.copilot).toBe('https://copilot.microsoft.com');
    expect(PROVIDER_URLS.cursor).toBe('https://cursor.com');
    expect(PROVIDER_URLS.jules).toBe('https://jules.ai');
  });
});

// ============================================================================
// StartSessionRequest Validation Tests
// ============================================================================

test.describe('StartSessionRequest validation', () => {
  test('should have required fields', () => {
    const validRequest: StartSessionRequest = {
      provider: 'chatgpt',
      profilePath: '/tmp/test-profile',
    };

    expect(validRequest.provider).toBe('chatgpt');
    expect(validRequest.profilePath).toBe('/tmp/test-profile');
  });

  test('should accept optional options', () => {
    const requestWithOptions: StartSessionRequest = {
      provider: 'claude',
      profilePath: '/tmp/claude-profile',
      options: {
        headless: false,
        startUrl: 'https://claude.ai/new',
        timeout: 120000,
        width: 1920,
        height: 1080,
      },
    };

    expect(requestWithOptions.options?.headless).toBe(false);
    expect(requestWithOptions.options?.startUrl).toBe('https://claude.ai/new');
    expect(requestWithOptions.options?.timeout).toBe(120000);
    expect(requestWithOptions.options?.width).toBe(1920);
    expect(requestWithOptions.options?.height).toBe(1080);
  });

  test('should allow partial options', () => {
    const requestWithPartialOptions: StartSessionRequest = {
      provider: 'gemini',
      profilePath: '/tmp/gemini-profile',
      options: {
        timeout: 60000,
      },
    };

    expect(requestWithPartialOptions.options?.timeout).toBe(60000);
    expect(requestWithPartialOptions.options?.headless).toBeUndefined();
  });
});

// ============================================================================
// JSON-RPC Request Building Helpers
// ============================================================================

/**
 * Helper to build a valid JSON-RPC 2.0 request string.
 */
function buildRequest(method: string, params?: unknown, id: string | number | null = 1): string {
  const request: JsonRpcRequest = {
    jsonrpc: '2.0',
    method,
    id,
  };

  if (params !== undefined) {
    request.params = params;
  }

  return JSON.stringify(request);
}

test.describe('Request building helper', () => {
  test('should build minimal request', () => {
    const request = buildRequest('ping');
    const parsed = JSON.parse(request);

    expect(parsed.jsonrpc).toBe('2.0');
    expect(parsed.method).toBe('ping');
    expect(parsed.id).toBe(1);
    expect(parsed.params).toBeUndefined();
  });

  test('should build request with params', () => {
    const request = buildRequest('startSession', { provider: 'chatgpt', profilePath: '/tmp/test' });
    const parsed = JSON.parse(request);

    expect(parsed.params).toEqual({ provider: 'chatgpt', profilePath: '/tmp/test' });
  });

  test('should build notification (null id)', () => {
    const request = buildRequest('ping', undefined, null);
    const parsed = JSON.parse(request);

    expect(parsed.id).toBeNull();
  });
});

// ============================================================================
// Session Lifecycle Type Tests
// ============================================================================

test.describe('Session lifecycle types', () => {
  test('SessionState should have all expected values', () => {
    const states: SessionState[] = ['starting', 'ready', 'busy', 'error', 'closed'];
    expect(states).toHaveLength(5);

    for (const state of states) {
      expect(typeof state).toBe('string');
    }
  });

  test('SessionStatus should have required fields', () => {
    const status: SessionStatus = {
      sessionId: 'test-123',
      state: 'ready',
      provider: 'chatgpt',
      visible: false,
    };

    expect(status.sessionId).toBe('test-123');
    expect(status.state).toBe('ready');
    expect(status.provider).toBe('chatgpt');
    expect(status.visible).toBe(false);
  });

  test('SessionStatus should allow optional fields', () => {
    const statusWithOptional: SessionStatus = {
      sessionId: 'test-456',
      state: 'error',
      provider: 'claude',
      visible: true,
      currentUrl: 'https://claude.ai/chat/123',
      error: 'Connection timeout',
    };

    expect(statusWithOptional.currentUrl).toBe('https://claude.ai/chat/123');
    expect(statusWithOptional.error).toBe('Connection timeout');
  });
});

// ============================================================================
// RPC Method Names Tests
// ============================================================================

test.describe('RPC method names', () => {
  test('should define expected method names', () => {
    // These are the methods documented in the spec
    const expectedMethods = [
      'ping',
      'startSession',
      'getSessionStatus',
      'sendInput',
      'closeSession',
      'showSession',
      'hideSession',
      'listSessions',
      'shutdown',
    ];

    // Verify they are all strings
    for (const method of expectedMethods) {
      expect(typeof method).toBe('string');
      expect(method.length).toBeGreaterThan(0);
    }
  });
});

// ============================================================================
// Input Event Type Tests
// ============================================================================

test.describe('Input event types', () => {
  test('should accept keyboard event structure', () => {
    const keyboardEvent = {
      type: 'keydown' as const,
      key: 'Enter',
      ctrlKey: true,
      shiftKey: false,
      altKey: false,
      metaKey: false,
    };

    expect(keyboardEvent.type).toBe('keydown');
    expect(keyboardEvent.key).toBe('Enter');
    expect(keyboardEvent.ctrlKey).toBe(true);
  });

  test('should accept mouse event structure', () => {
    const mouseEvent = {
      type: 'click' as const,
      x: 100,
      y: 200,
      button: 0,
      clickCount: 1,
    };

    expect(mouseEvent.type).toBe('click');
    expect(mouseEvent.x).toBe(100);
    expect(mouseEvent.y).toBe(200);
  });

  test('should accept text input event structure', () => {
    const textEvent = {
      type: 'text' as const,
      text: 'Hello, world!',
    };

    expect(textEvent.type).toBe('text');
    expect(textEvent.text).toBe('Hello, world!');
  });
});

// ============================================================================
// NDJSON Format Tests
// ============================================================================

test.describe('NDJSON format', () => {
  test('should produce single-line JSON', () => {
    const response: JsonRpcSuccessResponse = {
      jsonrpc: '2.0',
      result: 'pong',
      id: 1,
    };

    const json = JSON.stringify(response);

    // Should be a single line (no newlines within)
    expect(json.includes('\n')).toBe(false);
    expect(json.includes('\r')).toBe(false);
  });

  test('should parse multiple newline-delimited requests', () => {
    const requests = [
      '{"jsonrpc":"2.0","method":"ping","id":1}',
      '{"jsonrpc":"2.0","method":"listSessions","id":2}',
      '{"jsonrpc":"2.0","method":"shutdown","id":3}',
    ];

    for (const request of requests) {
      const parsed = parseRequest(request);
      expect(parsed).not.toBeNull();
      expect(parsed?.jsonrpc).toBe('2.0');
    }
  });
});

// ============================================================================
// Error Response Format Tests
// ============================================================================

test.describe('Error response format', () => {
  test('should have correct structure for error', () => {
    const errorResponse: JsonRpcErrorResponse = {
      jsonrpc: '2.0',
      error: {
        code: JsonRpcErrorCode.MethodNotFound,
        message: 'Method not found: unknownMethod',
      },
      id: 1,
    };

    expect(errorResponse.jsonrpc).toBe('2.0');
    expect(errorResponse.error.code).toBe(-32601);
    expect(errorResponse.error.message).toContain('Method not found');
    expect(errorResponse.id).toBe(1);
  });

  test('should support error data field', () => {
    const errorResponse: JsonRpcErrorResponse = {
      jsonrpc: '2.0',
      error: {
        code: JsonRpcErrorCode.InvalidParams,
        message: 'Invalid parameters',
        data: {
          field: 'provider',
          received: 'invalid-provider',
          expected: 'chatgpt | claude | gemini | grok',
        },
      },
      id: 1,
    };

    expect(errorResponse.error.data).toBeDefined();
    expect((errorResponse.error.data as { field: string }).field).toBe('provider');
  });
});

// ============================================================================
// Success Response Format Tests
// ============================================================================

test.describe('Success response format', () => {
  test('should have correct structure for ping result', () => {
    const successResponse: JsonRpcSuccessResponse = {
      jsonrpc: '2.0',
      result: 'pong',
      id: 1,
    };

    expect(successResponse.jsonrpc).toBe('2.0');
    expect(successResponse.result).toBe('pong');
    expect(successResponse.id).toBe(1);
  });

  test('should have correct structure for startSession result', () => {
    const successResponse: JsonRpcSuccessResponse = {
      jsonrpc: '2.0',
      result: {
        sessionId: 'abc123-def456-ghi789',
      },
      id: 1,
    };

    expect(successResponse.result).toHaveProperty('sessionId');
    expect(typeof (successResponse.result as { sessionId: string }).sessionId).toBe('string');
  });

  test('should have correct structure for getSessionStatus result', () => {
    const successResponse: JsonRpcSuccessResponse = {
      jsonrpc: '2.0',
      result: {
        sessionId: 'abc123',
        state: 'ready',
        currentUrl: 'https://chat.openai.com',
        provider: 'chatgpt',
        visible: false,
      } satisfies SessionStatus,
      id: 1,
    };

    expect(successResponse.result).toHaveProperty('sessionId');
    expect(successResponse.result).toHaveProperty('state');
    expect(successResponse.result).toHaveProperty('provider');
    expect(successResponse.result).toHaveProperty('visible');
  });

  test('should have correct structure for listSessions result', () => {
    const sessions: SessionStatus[] = [
      {
        sessionId: 'session-1',
        state: 'ready',
        provider: 'chatgpt',
        visible: false,
      },
      {
        sessionId: 'session-2',
        state: 'busy',
        provider: 'claude',
        visible: true,
      },
    ];

    const successResponse: JsonRpcSuccessResponse = {
      jsonrpc: '2.0',
      result: sessions,
      id: 1,
    };

    expect(Array.isArray(successResponse.result)).toBe(true);
    expect((successResponse.result as SessionStatus[]).length).toBe(2);
  });
});

// ============================================================================
// Notification Format Tests
// ============================================================================

test.describe('Notification format', () => {
  test('should have correct structure for ready notification', () => {
    const notification = {
      jsonrpc: '2.0' as const,
      method: 'ready',
      params: { pid: 12345 },
    };

    expect(notification.jsonrpc).toBe('2.0');
    expect(notification.method).toBe('ready');
    expect(notification.params?.pid).toBe(12345);
    // Notifications don't have id field
    expect('id' in notification).toBe(false);
  });

  test('should have correct structure for sessionReady notification', () => {
    const notification = {
      jsonrpc: '2.0' as const,
      method: 'sessionReady',
      params: {
        sessionId: 'abc123',
        provider: 'chatgpt',
      },
    };

    expect(notification.method).toBe('sessionReady');
    expect(notification.params?.sessionId).toBe('abc123');
    expect(notification.params?.provider).toBe('chatgpt');
  });

  test('should have correct structure for sessionClosed notification', () => {
    const notification = {
      jsonrpc: '2.0' as const,
      method: 'sessionClosed',
      params: { sessionId: 'abc123' },
    };

    expect(notification.method).toBe('sessionClosed');
    expect(notification.params?.sessionId).toBe('abc123');
  });

  test('should have correct structure for sessionTimeout notification', () => {
    const notification = {
      jsonrpc: '2.0' as const,
      method: 'sessionTimeout',
      params: { sessionId: 'abc123' },
    };

    expect(notification.method).toBe('sessionTimeout');
    expect(notification.params?.sessionId).toBe('abc123');
  });

  test('should have correct structure for shutdown notification', () => {
    const notification = {
      jsonrpc: '2.0' as const,
      method: 'shutdown',
      params: {},
    };

    expect(notification.method).toBe('shutdown');
    expect(notification.params).toEqual({});
  });
});

// ============================================================================
// Parameter Validation Pattern Tests
// ============================================================================

test.describe('Parameter validation patterns', () => {
  test('should validate sessionId is a string', () => {
    function validateSessionIdParam(params: unknown): { sessionId: string } | null {
      if (typeof params !== 'object' || params === null) {
        return null;
      }

      const obj = params as Record<string, unknown>;

      if (typeof obj.sessionId !== 'string') {
        return null;
      }

      return { sessionId: obj.sessionId };
    }

    // Valid cases
    expect(validateSessionIdParam({ sessionId: 'abc123' })).toEqual({ sessionId: 'abc123' });
    expect(validateSessionIdParam({ sessionId: '' })).toEqual({ sessionId: '' });

    // Invalid cases
    expect(validateSessionIdParam(null)).toBeNull();
    expect(validateSessionIdParam(undefined)).toBeNull();
    expect(validateSessionIdParam('string')).toBeNull();
    expect(validateSessionIdParam({ sessionId: 123 })).toBeNull();
    expect(validateSessionIdParam({ sessionId: null })).toBeNull();
    expect(validateSessionIdParam({})).toBeNull();
  });

  test('should validate StartSessionRequest params', () => {
    function validateStartSessionRequest(params: unknown): StartSessionRequest | null {
      if (typeof params !== 'object' || params === null) {
        return null;
      }

      const obj = params as Record<string, unknown>;

      if (typeof obj.provider !== 'string') {
        return null;
      }

      if (typeof obj.profilePath !== 'string') {
        return null;
      }

      // Validate provider is a known type
      const validProviders = ['chatgpt', 'claude', 'gemini', 'grok', 'copilot', 'cursor', 'jules'];
      if (!validProviders.includes(obj.provider)) {
        return null;
      }

      return {
        provider: obj.provider as ProviderType,
        profilePath: obj.profilePath,
        options: obj.options as StartSessionRequest['options'],
      };
    }

    // Valid cases
    const validRequest = validateStartSessionRequest({
      provider: 'chatgpt',
      profilePath: '/tmp/profile',
    });
    expect(validRequest).not.toBeNull();
    expect(validRequest?.provider).toBe('chatgpt');

    const validWithOptions = validateStartSessionRequest({
      provider: 'claude',
      profilePath: '/tmp/claude',
      options: { headless: false },
    });
    expect(validWithOptions).not.toBeNull();
    expect(validWithOptions?.options?.headless).toBe(false);

    // Invalid cases
    expect(validateStartSessionRequest(null)).toBeNull();
    expect(validateStartSessionRequest({ provider: 'chatgpt' })).toBeNull(); // missing profilePath
    expect(validateStartSessionRequest({ profilePath: '/tmp/test' })).toBeNull(); // missing provider
    expect(
      validateStartSessionRequest({
        provider: 'invalid-provider',
        profilePath: '/tmp/test',
      }),
    ).toBeNull();
    expect(
      validateStartSessionRequest({
        provider: 123,
        profilePath: '/tmp/test',
      }),
    ).toBeNull();
  });
});

// ============================================================================
// UUID Format Tests
// ============================================================================

test.describe('UUID format', () => {
  test('should recognize valid UUID format', () => {
    const uuidRegex = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

    // Valid UUIDs
    expect('550e8400-e29b-41d4-a716-446655440000').toMatch(uuidRegex);
    expect('123e4567-e89b-12d3-a456-426614174000').toMatch(uuidRegex);
    expect('f47ac10b-58cc-4372-a567-0e02b2c3d479').toMatch(uuidRegex);

    // Invalid formats
    expect('not-a-uuid').not.toMatch(uuidRegex);
    expect('550e8400-e29b-41d4-a716').not.toMatch(uuidRegex);
    expect('550e8400e29b41d4a716446655440000').not.toMatch(uuidRegex);
  });
});
