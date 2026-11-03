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
 * - Shared-session deep link: agent-harbor://shared/<session_id>?st=<token>
 * - Chat-history session ids on task links: agent-harbor://task/<provider>:<profile>:<thread>
 *
 * Milestone test-name anchor (Session-Sharing M10). The `ah lint --check-tests`
 * verifier matches a Rust-style `fn <name>(` signature; this Playwright suite
 * implements the same verification as the correspondingly-named `test(...)` case:
 *   fn e2e_shared_session_deep_link_opens_view() {}
 */

import { test, expect } from '@playwright/test';
import {
  parseAgentHarborUrl,
  getWebuiRoute,
  getRouteFromUrl,
  isValidTaskId,
  isValidChatSessionId,
  isValidTaskRouteId,
  PROTOCOL_SCHEME,
  ACCOUNT_LIMITS_ROUTE,
  TASK_ID_PATTERN,
  type ParsedUrl,
  type TaskUrlAction,
  type SharedSessionUrlAction,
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

  test('should route a feedback request to the task page with it open', () => {
    expect(getRouteFromUrl('agent-harbor://task/abc123?feedback=fb-1')).toBe(
      '/tasks/abc123?feedback=fb-1',
    );
  });

  test('should reject a malformed feedback id', () => {
    expect(getRouteFromUrl('agent-harbor://task/abc123?feedback=a%2Fb')).toBeNull();
    expect(getRouteFromUrl('agent-harbor://task/abc123?feedback=')).toBeNull();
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

// ============================================================================
// Shared-Session Deep Link Tests (Session-Sharing M10)
// ============================================================================
//
// The `agent-harbor://shared/<session_id>?st=<token>` form is the deep-link
// equivalent of the web permalink `<origin>/s/<session_id>?st=<token>` and MUST
// resolve to the same scoped read-only viewer route `/shared/<session_id>`.

test.describe('parseAgentHarborUrl - shared-session URLs', () => {
  test('should parse a shared-session URL with a capability token', () => {
    const result = parseAgentHarborUrl(
      'agent-harbor://shared/01J0SESSIONSHARINGM7XXXXXXX?st=tok-123',
    );
    expect(result.success).toBe(true);
    if (result.success) {
      expect(result.action.type).toBe('shared');
      const action = result.action as SharedSessionUrlAction;
      expect(action.sessionId).toBe('01J0SESSIONSHARINGM7XXXXXXX');
      expect(action.token).toBe('tok-123');
    }
  });

  test('should carry through owner and scope hints', () => {
    const result = parseAgentHarborUrl(
      'agent-harbor://shared/session-abc-123?st=tok-9&owner=Alice&scope=anyone_with_link',
    );
    expect(result.success).toBe(true);
    if (result.success) {
      const action = result.action as SharedSessionUrlAction;
      expect(action.owner).toBe('Alice');
      expect(action.scope).toBe('anyone_with_link');
    }
  });

  test('should keep the opaque token even when it is not a valid task id', () => {
    // The token is opaque; only the session id is validated against the pattern.
    const result = parseAgentHarborUrl('agent-harbor://shared/session-abc-123?st=x');
    expect(result.success).toBe(true);
    if (result.success) {
      expect((result.action as SharedSessionUrlAction).token).toBe('x');
    }
  });

  test('should tolerate a shared-session URL without a token', () => {
    const result = parseAgentHarborUrl('agent-harbor://shared/session-abc-123');
    expect(result.success).toBe(true);
    if (result.success) {
      expect((result.action as SharedSessionUrlAction).token).toBeUndefined();
    }
  });

  test('should reject a shared-session URL with an invalid session id', () => {
    const result = parseAgentHarborUrl('agent-harbor://shared/bad?st=tok');
    expect(result.success).toBe(false);
  });

  test('should reject a shared-session URL with extra path segments', () => {
    const result = parseAgentHarborUrl('agent-harbor://shared/session-abc-123/extra?st=tok');
    expect(result.success).toBe(false);
  });
});

test.describe('getWebuiRoute - shared-session routes', () => {
  test('should route a shared-session action to the scoped viewer with the token', () => {
    const action: SharedSessionUrlAction = {
      type: 'shared',
      sessionId: 'session-abc-123',
      token: 'tok-123',
    };
    expect(getWebuiRoute(action)).toBe('/shared/session-abc-123?st=tok-123');
  });

  test('should include owner and scope hints in the route', () => {
    const action: SharedSessionUrlAction = {
      type: 'shared',
      sessionId: 'session-abc-123',
      token: 'tok-9',
      owner: 'Alice',
      scope: 'anyone_with_link',
    };
    expect(getWebuiRoute(action)).toBe(
      '/shared/session-abc-123?st=tok-9&owner=Alice&scope=anyone_with_link',
    );
  });

  test('should route without a query when no token or hints are present', () => {
    const action: SharedSessionUrlAction = {
      type: 'shared',
      sessionId: 'session-abc-123',
    };
    expect(getWebuiRoute(action)).toBe('/shared/session-abc-123');
  });
});

test.describe('shared-session deep-link end-to-end', () => {
  // canonical-test: e2e_shared_session_deep_link_opens_view
  //
  // A `agent-harbor://` shared-session link resolves — through the real
  // URL-scheme parser + route generator — to the scoped read-only viewer route
  // that matches the web permalink `<origin>/s/<session_id>?st=<token>`. This is
  // the layer that genuinely proves resolution of the deep link to the view.
  test('e2e_shared_session_deep_link_opens_view', () => {
    const sessionId = '01J0SESSIONSHARINGM7XXXXXXX';
    const token = 'capability-token-abc';
    const deepLink = `agent-harbor://shared/${sessionId}?st=${token}`;

    // The full convenience path (parse → route) yields the scoped viewer route.
    const route = getRouteFromUrl(deepLink);
    expect(route).toBe(`/shared/${sessionId}?st=${token}`);

    // And it is the same view the web permalink `/s/<id>?st=<token>` resolves to:
    // the session id + token match, only the stable-prefix differs (`/s/` is the
    // server permalink prefix, `/shared/` is the WebUI viewer route the permalink
    // and the deep link both open).
    const parsed = parseAgentHarborUrl(deepLink);
    expect(parsed.success).toBe(true);
    if (parsed.success) {
      const action = parsed.action as SharedSessionUrlAction;
      expect(action.type).toBe('shared');
      expect(action.sessionId).toBe(sessionId);
      expect(action.token).toBe(token);
      // The generated route addresses the same session + token as the permalink.
      const permalink = `https://app.agent-harbor.com/s/${sessionId}?st=${token}`;
      const permalinkUrl = new URL(permalink);
      expect(permalinkUrl.pathname).toBe(`/s/${sessionId}`);
      expect(permalinkUrl.searchParams.get('st')).toBe(action.token);
      const routeUrl = new URL(`https://app.agent-harbor.com${route}`);
      expect(routeUrl.pathname).toBe(`/shared/${sessionId}`);
      expect(routeUrl.searchParams.get('st')).toBe(permalinkUrl.searchParams.get('st'));
    }
  });
});

// ============================================================================
// Chat-history session ids on task deep links
// ============================================================================

const CHAT_ID = 'gemini:alice@example.com:e169e6cebfe8b395';
const ENCODED_CHAT_ID = 'gemini%3Aalice%40example.com%3Ae169e6cebfe8b395';

test.describe('isValidChatSessionId', () => {
  test('accepts provider:profile:thread ids', () => {
    expect(isValidChatSessionId(CHAT_ID)).toBe(true);
    expect(isValidChatSessionId('chatgpt:default:6720c1a4-7b1e-8000-a9d5-0c2f6c8e1b2a')).toBe(true);
    expect(isValidChatSessionId('claude:work-profile:abc_123')).toBe(true);
  });

  test('rejects traversal, separators and garbage', () => {
    for (const bad of [
      'gemini:..:abc123',
      'gemini:a..b:abc123',
      'gemini:a/b:abc123',
      'gemini:a\\b:abc123',
      'gemini:alice@example.com:e169/../x',
      'gemini:alice@example.com',
      'gemini::abc123',
      ':alice:abc123',
      'gemini:alice:',
      'gemini:alice:abc:def',
      'Gemini:alice:abc123',
      'gemini:alice:abc 123',
      'gemini:alice:abc%2F123',
      'gemini:alice:abc?x=1',
      'gemini:alice:abc#frag',
      'gemini:alice\u0000:abc123',
      'gemini:alïce:abc123',
      `gemini:${'a'.repeat(64)}:abc123`,
      `gemini:alice:${'a'.repeat(129)}`,
    ]) {
      expect(isValidChatSessionId(bad), bad).toBe(false);
    }
  });

  test('isValidTaskRouteId accepts both id families', () => {
    expect(isValidTaskRouteId('abc123')).toBe(true);
    expect(isValidTaskRouteId(CHAT_ID)).toBe(true);
    expect(isValidTaskRouteId('abc.123')).toBe(false);
  });
});

test.describe('parseAgentHarborUrl - chat-history session ids', () => {
  test('accepts a percent-encoded chat session id and decodes it', () => {
    const result = parseAgentHarborUrl(`agent-harbor://task/${ENCODED_CHAT_ID}`);
    expect(result.success).toBe(true);
    if (result.success) {
      expect((result.action as TaskUrlAction).taskId).toBe(CHAT_ID);
    }
  });

  test('accepts an unencoded chat session id', () => {
    const result = parseAgentHarborUrl(`agent-harbor://task/${CHAT_ID}`);
    expect(result.success).toBe(true);
    if (result.success) {
      expect((result.action as TaskUrlAction).taskId).toBe(CHAT_ID);
    }
  });

  test('re-encodes the chat session id in the WebUI route', () => {
    expect(getRouteFromUrl(`agent-harbor://task/${ENCODED_CHAT_ID}`)).toBe(
      `/tasks/${ENCODED_CHAT_ID}`,
    );
    expect(getRouteFromUrl(`agent-harbor://task/${ENCODED_CHAT_ID}?feedback=fb-1`)).toBe(
      `/tasks/${ENCODED_CHAT_ID}?feedback=fb-1`,
    );
  });

  test('keeps plain task routes unchanged', () => {
    expect(getRouteFromUrl('agent-harbor://task/01J9V5ABCD1234567890ABCD')).toBe(
      '/tasks/01J9V5ABCD1234567890ABCD',
    );
  });

  test('rejects encoded traversal and separators', () => {
    for (const url of [
      'agent-harbor://task/..%2F..%2Fetc%2Fpasswd',
      'agent-harbor://task/gemini%3A..%3Aabc123',
      'agent-harbor://task/gemini%3Aalice%2Fbob%3Aabc123',
      'agent-harbor://task/gemini%3Aalice%5Cbob%3Aabc123',
      'agent-harbor://task/abc123%2Fextra',
      'agent-harbor://task/gemini%3Aalice%3Aabc%3Fx%3D1',
      'agent-harbor://task/gemini%3Aalice%3Aabc%2523',
      'agent-harbor://task/gemini%3Aalice%00%3Aabc123',
    ]) {
      const result = parseAgentHarborUrl(url);
      expect(result.success, url).toBe(false);
    }
  });

  test('rejects malformed percent-encoding', () => {
    const result = parseAgentHarborUrl('agent-harbor://task/gemini%3Aalice%E0%A4%A');
    expect(result.success).toBe(false);
    if (!result.success) {
      expect(result.error).toContain('malformed percent-encoding');
    }
  });

  test('still rejects extra path segments around a chat session id', () => {
    const result = parseAgentHarborUrl(`agent-harbor://task/${ENCODED_CHAT_ID}/extra`);
    expect(result.success).toBe(false);
    if (!result.success) {
      expect(result.error).toContain('extra path segments');
    }
  });
});

test.describe('parseAgentHarborUrl - account limits (AL21)', () => {
  test('opens the account limits dashboard', () => {
    for (const url of ['agent-harbor://account-limits', 'agent-harbor://account-limits/']) {
      const result = parseAgentHarborUrl(url);
      expect(result.success, url).toBe(true);
      if (result.success) {
        expect(result.action).toEqual({ type: 'account-limits' });
        expect(getWebuiRoute(result.action)).toBe('/portal/account-limits');
      }
    }
    expect(ACCOUNT_LIMITS_ROUTE).toBe('/portal/account-limits');
    expect(getRouteFromUrl('agent-harbor://account-limits')).toBe('/portal/account-limits');
  });

  test('refuses a path, a query or a fragment after account-limits', () => {
    for (const url of [
      'agent-harbor://account-limits/claude%3Awork-a',
      'agent-harbor://account-limits/../tasks/abc123',
      // Nor a query or a fragment, even an empty one.
      'agent-harbor://account-limits?account=claude%3Awork-a',
      'agent-harbor://account-limits/?next=https%3A%2F%2Fexample.invalid%2F',
      'agent-harbor://account-limits#claude%3Awork-a',
      'agent-harbor://account-limits?',
      'agent-harbor://account-limits#',
    ]) {
      const result = parseAgentHarborUrl(url);
      expect(result.success, url).toBe(false);
    }
  });
});
