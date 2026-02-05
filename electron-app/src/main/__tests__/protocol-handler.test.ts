/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for the protocol-handler module.
 *
 * These tests verify:
 * - URL parsing for valid task URLs
 * - URL parsing rejects invalid URLs
 * - Task ID validation
 * - WebUI route generation
 *
 * The tests cover the specification from Handling-AH-URL-Scheme.md, including:
 * - Task ID format: ^[A-Za-z0-9_-]{6,128}$
 * - URL forms: agent-harbor://task/<id> and agent-harbor://task/<id>?tui=1
 */

import { test, expect } from '@playwright/test';
import {
  parseAgentHarborUrl,
  getWebuiRoute,
  getRouteFromUrl,
  isValidTaskId,
  PROTOCOL_SCHEME,
  TASK_ID_PATTERN,
  type ParsedUrl,
  type TaskUrlAction,
} from '../protocol-handler';

// ============================================================================
// Task ID Validation Tests
// ============================================================================

test.describe('isValidTaskId', () => {
  test.describe('valid task IDs', () => {
    test('should accept minimum length task ID (6 chars)', () => {
      expect(isValidTaskId('abc123')).toBe(true);
      expect(isValidTaskId('ABCDEF')).toBe(true);
      expect(isValidTaskId('123456')).toBe(true);
    });

    test('should accept maximum length task ID (128 chars)', () => {
      const maxId = 'a'.repeat(128);
      expect(isValidTaskId(maxId)).toBe(true);
    });

    test('should accept ULID-style IDs', () => {
      // ULIDs are 26 characters, alphanumeric
      expect(isValidTaskId('01J9V5ABCD1234567890ABCDEF')).toBe(true);
      expect(isValidTaskId('01ARYZ6S41TSV4RRFFQ69G5FAV')).toBe(true);
    });

    test('should accept UUID-style IDs (without hyphens)', () => {
      // UUIDs without hyphens are 32 characters
      expect(isValidTaskId('550e8400e29b41d4a716446655440000')).toBe(true);
    });

    test('should accept slug-style IDs with underscores', () => {
      expect(isValidTaskId('my_task_001')).toBe(true);
      expect(isValidTaskId('task_with_underscores')).toBe(true);
    });

    test('should accept slug-style IDs with hyphens', () => {
      expect(isValidTaskId('my-task-001')).toBe(true);
      expect(isValidTaskId('task-with-hyphens')).toBe(true);
    });

    test('should accept mixed alphanumeric with underscores and hyphens', () => {
      expect(isValidTaskId('Task-123_ABC')).toBe(true);
      expect(isValidTaskId('abc-DEF_123')).toBe(true);
    });
  });

  test.describe('invalid task IDs', () => {
    test('should reject task IDs shorter than 6 characters', () => {
      expect(isValidTaskId('')).toBe(false);
      expect(isValidTaskId('a')).toBe(false);
      expect(isValidTaskId('ab')).toBe(false);
      expect(isValidTaskId('abc')).toBe(false);
      expect(isValidTaskId('abcd')).toBe(false);
      expect(isValidTaskId('abcde')).toBe(false); // 5 chars
    });

    test('should reject task IDs longer than 128 characters', () => {
      const tooLongId = 'a'.repeat(129);
      expect(isValidTaskId(tooLongId)).toBe(false);

      const wayTooLongId = 'a'.repeat(256);
      expect(isValidTaskId(wayTooLongId)).toBe(false);
    });

    test('should reject task IDs with special characters', () => {
      expect(isValidTaskId('abc!23')).toBe(false);
      expect(isValidTaskId('abc@123')).toBe(false);
      expect(isValidTaskId('abc#123')).toBe(false);
      expect(isValidTaskId('abc$123')).toBe(false);
      expect(isValidTaskId('abc%123')).toBe(false);
      expect(isValidTaskId('abc&123')).toBe(false);
      expect(isValidTaskId('abc*123')).toBe(false);
      expect(isValidTaskId('abc(123')).toBe(false);
      expect(isValidTaskId('abc)123')).toBe(false);
      expect(isValidTaskId('abc+123')).toBe(false);
      expect(isValidTaskId('abc=123')).toBe(false);
    });

    test('should reject task IDs with spaces', () => {
      expect(isValidTaskId('abc 123')).toBe(false);
      expect(isValidTaskId(' abc123')).toBe(false);
      expect(isValidTaskId('abc123 ')).toBe(false);
    });

    test('should reject task IDs with slashes', () => {
      expect(isValidTaskId('abc/123')).toBe(false);
      expect(isValidTaskId('abc\\123')).toBe(false);
    });

    test('should reject task IDs with dots', () => {
      expect(isValidTaskId('abc.123')).toBe(false);
      expect(isValidTaskId('task.name')).toBe(false);
    });

    test('should reject task IDs with unicode characters', () => {
      expect(isValidTaskId('abc123\u00e9')).toBe(false); // accent
      expect(isValidTaskId('\u4e2d\u6587\u4efb\u52a1')).toBe(false); // Chinese
    });
  });
});

// ============================================================================
// URL Parsing Tests - Valid URLs
// ============================================================================

test.describe('parseAgentHarborUrl - valid URLs', () => {
  test.describe('basic task URLs', () => {
    test('should parse simple task URL', () => {
      const result = parseAgentHarborUrl('agent-harbor://task/abc123');
      expect(result.success).toBe(true);
      if (result.success) {
        expect(result.action.type).toBe('task');
        expect((result.action as TaskUrlAction).taskId).toBe('abc123');
        expect((result.action as TaskUrlAction).launchTui).toBe(false);
      }
    });

    test('should parse task URL with ULID', () => {
      const ulid = '01J9V5ABCD1234567890ABCDEF';
      const result = parseAgentHarborUrl(`agent-harbor://task/${ulid}`);
      expect(result.success).toBe(true);
      if (result.success) {
        expect((result.action as TaskUrlAction).taskId).toBe(ulid);
      }
    });

    test('should parse task URL with slug containing underscores', () => {
      const result = parseAgentHarborUrl('agent-harbor://task/my_task_001');
      expect(result.success).toBe(true);
      if (result.success) {
        expect((result.action as TaskUrlAction).taskId).toBe('my_task_001');
      }
    });

    test('should parse task URL with slug containing hyphens', () => {
      const result = parseAgentHarborUrl('agent-harbor://task/my-task-001');
      expect(result.success).toBe(true);
      if (result.success) {
        expect((result.action as TaskUrlAction).taskId).toBe('my-task-001');
      }
    });

    test('should parse task URL with mixed case', () => {
      const result = parseAgentHarborUrl('agent-harbor://task/MyTask123ABC');
      expect(result.success).toBe(true);
      if (result.success) {
        expect((result.action as TaskUrlAction).taskId).toBe('MyTask123ABC');
      }
    });
  });

  test.describe('task URLs with TUI parameter', () => {
    test('should parse task URL with tui=1', () => {
      const result = parseAgentHarborUrl('agent-harbor://task/abc123?tui=1');
      expect(result.success).toBe(true);
      if (result.success) {
        expect(result.action.type).toBe('task');
        expect((result.action as TaskUrlAction).taskId).toBe('abc123');
        expect((result.action as TaskUrlAction).launchTui).toBe(true);
      }
    });

    test('should parse task URL with tui=true', () => {
      const result = parseAgentHarborUrl('agent-harbor://task/abc123?tui=true');
      expect(result.success).toBe(true);
      if (result.success) {
        expect((result.action as TaskUrlAction).launchTui).toBe(true);
      }
    });

    test('should parse task URL with tui=0 as false', () => {
      const result = parseAgentHarborUrl('agent-harbor://task/abc123?tui=0');
      expect(result.success).toBe(true);
      if (result.success) {
        expect((result.action as TaskUrlAction).launchTui).toBe(false);
      }
    });

    test('should parse task URL with tui=false as false', () => {
      const result = parseAgentHarborUrl('agent-harbor://task/abc123?tui=false');
      expect(result.success).toBe(true);
      if (result.success) {
        expect((result.action as TaskUrlAction).launchTui).toBe(false);
      }
    });

    test('should parse task URL with other query params (ignore them)', () => {
      const result = parseAgentHarborUrl('agent-harbor://task/abc123?tui=1&other=value');
      expect(result.success).toBe(true);
      if (result.success) {
        expect((result.action as TaskUrlAction).taskId).toBe('abc123');
        expect((result.action as TaskUrlAction).launchTui).toBe(true);
      }
    });
  });

  test.describe('URL whitespace handling', () => {
    test('should trim leading whitespace', () => {
      const result = parseAgentHarborUrl('  agent-harbor://task/abc123');
      expect(result.success).toBe(true);
      if (result.success) {
        expect((result.action as TaskUrlAction).taskId).toBe('abc123');
      }
    });

    test('should trim trailing whitespace', () => {
      const result = parseAgentHarborUrl('agent-harbor://task/abc123  ');
      expect(result.success).toBe(true);
      if (result.success) {
        expect((result.action as TaskUrlAction).taskId).toBe('abc123');
      }
    });

    test('should handle trailing slash in task URL', () => {
      const result = parseAgentHarborUrl('agent-harbor://task/abc123/');
      expect(result.success).toBe(true);
      if (result.success) {
        expect((result.action as TaskUrlAction).taskId).toBe('abc123');
      }
    });
  });
});

// ============================================================================
// URL Parsing Tests - Invalid URLs
// ============================================================================

test.describe('parseAgentHarborUrl - invalid URLs', () => {
  test.describe('malformed input', () => {
    test('should reject empty string', () => {
      const result = parseAgentHarborUrl('');
      expect(result.success).toBe(false);
      if (!result.success) {
        expect(result.error).toContain('required');
      }
    });

    test('should reject whitespace-only string', () => {
      const result = parseAgentHarborUrl('   ');
      expect(result.success).toBe(false);
      if (!result.success) {
        expect(result.error).toContain('empty');
      }
    });

    test('should reject null-like values', () => {
      const result = parseAgentHarborUrl(null as unknown as string);
      expect(result.success).toBe(false);
    });

    test('should reject undefined', () => {
      const result = parseAgentHarborUrl(undefined as unknown as string);
      expect(result.success).toBe(false);
    });

    test('should reject non-string values', () => {
      const result = parseAgentHarborUrl(123 as unknown as string);
      expect(result.success).toBe(false);
    });

    test('should reject invalid URL format', () => {
      const result = parseAgentHarborUrl('not a url');
      expect(result.success).toBe(false);
      if (!result.success) {
        expect(result.error).toContain('Invalid URL format');
      }
    });
  });

  test.describe('wrong scheme', () => {
    test('should reject http:// scheme', () => {
      const result = parseAgentHarborUrl('http://task/abc123');
      expect(result.success).toBe(false);
      if (!result.success) {
        expect(result.error).toContain('Invalid URL scheme');
        expect(result.error).toContain('http');
      }
    });

    test('should reject https:// scheme', () => {
      const result = parseAgentHarborUrl('https://task/abc123');
      expect(result.success).toBe(false);
      if (!result.success) {
        expect(result.error).toContain('Invalid URL scheme');
      }
    });

    test('should reject file:// scheme', () => {
      const result = parseAgentHarborUrl('file:///task/abc123');
      expect(result.success).toBe(false);
    });

    test('should reject custom but wrong scheme', () => {
      const result = parseAgentHarborUrl('myapp://task/abc123');
      expect(result.success).toBe(false);
      if (!result.success) {
        expect(result.error).toContain('Invalid URL scheme');
        expect(result.error).toContain('myapp');
      }
    });
  });

  test.describe('unknown commands', () => {
    test('should reject unknown command type', () => {
      const result = parseAgentHarborUrl('agent-harbor://unknown/abc123');
      expect(result.success).toBe(false);
      if (!result.success) {
        expect(result.error).toContain('Unknown URL command');
        expect(result.error).toContain('unknown');
      }
    });

    test('should reject "tasks" (plural) command', () => {
      const result = parseAgentHarborUrl('agent-harbor://tasks/abc123');
      expect(result.success).toBe(false);
      if (!result.success) {
        expect(result.error).toContain('Unknown URL command');
      }
    });

    test('should reject empty command', () => {
      // This would be agent-harbor:///abc123 which has empty hostname
      const result = parseAgentHarborUrl('agent-harbor:///abc123');
      expect(result.success).toBe(false);
    });

    test('should indicate "create" is not yet supported', () => {
      const result = parseAgentHarborUrl('agent-harbor://create?spec=test');
      expect(result.success).toBe(false);
      if (!result.success) {
        expect(result.error).toContain('create');
        expect(result.error).toContain('not yet supported');
      }
    });
  });

  test.describe('invalid task IDs in URL', () => {
    test('should reject missing task ID', () => {
      const result = parseAgentHarborUrl('agent-harbor://task/');
      expect(result.success).toBe(false);
      if (!result.success) {
        expect(result.error).toContain('must include a task ID');
      }
    });

    test('should reject task URL with no path', () => {
      const result = parseAgentHarborUrl('agent-harbor://task');
      expect(result.success).toBe(false);
      if (!result.success) {
        expect(result.error).toContain('must include a task ID');
      }
    });

    test('should reject task ID that is too short', () => {
      const result = parseAgentHarborUrl('agent-harbor://task/abc');
      expect(result.success).toBe(false);
      if (!result.success) {
        expect(result.error).toContain('Invalid task ID');
        expect(result.error).toContain('6-128');
      }
    });

    test('should reject task ID that is too long', () => {
      const longId = 'a'.repeat(129);
      const result = parseAgentHarborUrl(`agent-harbor://task/${longId}`);
      expect(result.success).toBe(false);
      if (!result.success) {
        expect(result.error).toContain('Invalid task ID');
      }
    });

    test('should reject task ID with special characters', () => {
      const result = parseAgentHarborUrl('agent-harbor://task/abc!@#123');
      expect(result.success).toBe(false);
      if (!result.success) {
        expect(result.error).toContain('Invalid task ID');
      }
    });

    test('should reject extra path segments after task ID', () => {
      const result = parseAgentHarborUrl('agent-harbor://task/abc123/extra/path');
      expect(result.success).toBe(false);
      if (!result.success) {
        expect(result.error).toContain('extra path segments');
      }
    });
  });

  test.describe('security-related rejections', () => {
    test('should reject URL with port', () => {
      const result = parseAgentHarborUrl('agent-harbor://task:8080/abc123');
      expect(result.success).toBe(false);
      if (!result.success) {
        expect(result.error).toContain('port');
      }
    });

    test('should reject URL with username', () => {
      const result = parseAgentHarborUrl('agent-harbor://user@task/abc123');
      expect(result.success).toBe(false);
      if (!result.success) {
        expect(result.error).toContain('authentication');
      }
    });

    test('should reject URL with username and password', () => {
      const result = parseAgentHarborUrl('agent-harbor://user:pass@task/abc123');
      expect(result.success).toBe(false);
      if (!result.success) {
        expect(result.error).toContain('authentication');
      }
    });
  });
});

// ============================================================================
// Route Generation Tests
// ============================================================================

test.describe('getWebuiRoute', () => {
  test('should generate correct route for task action', () => {
    const action: ParsedUrl = {
      type: 'task',
      taskId: 'abc123',
      launchTui: false,
    };
    expect(getWebuiRoute(action)).toBe('/tasks/abc123');
  });

  test('should generate correct route for task with TUI flag', () => {
    // TUI flag doesn't affect the route, only the launchTui property
    const action: ParsedUrl = {
      type: 'task',
      taskId: 'my-task-001',
      launchTui: true,
    };
    expect(getWebuiRoute(action)).toBe('/tasks/my-task-001');
  });

  test('should handle ULID-style task IDs', () => {
    const action: ParsedUrl = {
      type: 'task',
      taskId: '01J9V5ABCD1234567890ABCDEF',
      launchTui: false,
    };
    expect(getWebuiRoute(action)).toBe('/tasks/01J9V5ABCD1234567890ABCDEF');
  });

  test('should handle task IDs with underscores and hyphens', () => {
    const action: ParsedUrl = {
      type: 'task',
      taskId: 'task_with-mixed_separators',
      launchTui: false,
    };
    expect(getWebuiRoute(action)).toBe('/tasks/task_with-mixed_separators');
  });
});

// ============================================================================
// getRouteFromUrl Convenience Function Tests
// ============================================================================

test.describe('getRouteFromUrl', () => {
  test('should return route for valid task URL', () => {
    expect(getRouteFromUrl('agent-harbor://task/abc123')).toBe('/tasks/abc123');
  });

  test('should return route for task URL with TUI flag', () => {
    expect(getRouteFromUrl('agent-harbor://task/abc123?tui=1')).toBe('/tasks/abc123');
  });

  test('should return null for invalid URL', () => {
    expect(getRouteFromUrl('invalid://url')).toBeNull();
  });

  test('should return null for wrong scheme', () => {
    expect(getRouteFromUrl('https://example.com')).toBeNull();
  });

  test('should return null for empty string', () => {
    expect(getRouteFromUrl('')).toBeNull();
  });

  test('should return null for invalid task ID', () => {
    expect(getRouteFromUrl('agent-harbor://task/bad')).toBeNull();
  });
});

// ============================================================================
// Constants Tests
// ============================================================================

test.describe('module constants', () => {
  test('PROTOCOL_SCHEME should be "agent-harbor"', () => {
    expect(PROTOCOL_SCHEME).toBe('agent-harbor');
  });

  test('TASK_ID_PATTERN should match valid IDs', () => {
    expect(TASK_ID_PATTERN.test('abc123')).toBe(true);
    expect(TASK_ID_PATTERN.test('a'.repeat(128))).toBe(true);
    expect(TASK_ID_PATTERN.test('My_Task-001')).toBe(true);
  });

  test('TASK_ID_PATTERN should reject invalid IDs', () => {
    expect(TASK_ID_PATTERN.test('short')).toBe(false);
    expect(TASK_ID_PATTERN.test('a'.repeat(129))).toBe(false);
    expect(TASK_ID_PATTERN.test('bad!id')).toBe(false);
  });
});

// ============================================================================
// End-to-End Parsing and Routing Tests
// ============================================================================

test.describe('end-to-end URL handling', () => {
  test('should parse and route simple task URL', () => {
    const url = 'agent-harbor://task/my-test-task-123';
    const result = parseAgentHarborUrl(url);

    expect(result.success).toBe(true);
    if (result.success) {
      const route = getWebuiRoute(result.action);
      expect(route).toBe('/tasks/my-test-task-123');
    }
  });

  test('should parse and route task URL with TUI parameter', () => {
    const url = 'agent-harbor://task/task_with_tui?tui=1';
    const result = parseAgentHarborUrl(url);

    expect(result.success).toBe(true);
    if (result.success) {
      expect(result.action.type).toBe('task');
      expect((result.action as TaskUrlAction).launchTui).toBe(true);

      const route = getWebuiRoute(result.action);
      expect(route).toBe('/tasks/task_with_tui');
    }
  });

  test('should handle realistic ULID task URL', () => {
    // ULID format: 01ARZ3NDEKTSV4RRFFQ69G5FAV (26 chars)
    const url = 'agent-harbor://task/01ARZ3NDEKTSV4RRFFQ69';
    const result = parseAgentHarborUrl(url);

    expect(result.success).toBe(true);
    if (result.success) {
      const route = getWebuiRoute(result.action);
      expect(route).toBe('/tasks/01ARZ3NDEKTSV4RRFFQ69');
    }
  });

  test('should handle URL from browser address bar (with trailing slash)', () => {
    const url = 'agent-harbor://task/browser-task-id/';
    const result = parseAgentHarborUrl(url);

    expect(result.success).toBe(true);
    if (result.success) {
      expect((result.action as TaskUrlAction).taskId).toBe('browser-task-id');
    }
  });
});
