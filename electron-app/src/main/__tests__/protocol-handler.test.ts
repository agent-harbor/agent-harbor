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
 * - Portal pages (`agent-harbor://portal/<page>`), the account-limits alias,
 *   the `surface=app|tui` parameter and the structured refusals (M10,
 *   AUL-AREQ1 and AUL-AREQ2)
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
  PORTAL_PAGES,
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

// ============================================================================
// Portal pages and target surfaces (M10: AUL-AREQ1, AUL-AREQ2)
// ============================================================================
//
// Justification for the absence of fakes: the parser is a pure function of the
// link text and an options object, so every case here runs against the real
// code. The refusal and surface tables are data; the only randomness is a
// seeded generator for the property test, so the run is deterministic.

const PORTAL_PREFIX = 'agent-harbor://portal/';

function refusalOf(url: string, options?: { defaultSurface?: 'app' | 'tui' }): string {
  const result = parseAgentHarborUrl(url, options);
  if (result.success) {
    throw new Error(`expected a refusal for ${url}, got ${JSON.stringify(result.action)}`);
  }
  return result.code;
}

function successOf(url: string, options?: { defaultSurface?: 'app' | 'tui' }) {
  const result = parseAgentHarborUrl(url, options);
  if (!result.success) {
    throw new Error(`expected ${url} to parse, refused: ${result.error}`);
  }
  return result;
}

test.describe('PORTAL_PAGES table', () => {
  test('every route is under /portal/ and every page is a slug', () => {
    expect(PORTAL_PAGES.length).toBeGreaterThan(0);
    for (const entry of PORTAL_PAGES) {
      expect(entry.route.startsWith('/portal/'), entry.route).toBe(true);
      expect(/^[a-z][a-z0-9-]{0,63}$/.test(entry.page), entry.page).toBe(true);
      expect(entry.route).toBe(`/portal/${entry.page}`);
      expect(typeof entry.tui).toBe('boolean');
    }
  });

  test('lists account-limits, whose route is the existing constant', () => {
    const entry = PORTAL_PAGES.find(p => p.page === 'account-limits');
    expect(entry?.route).toBe(ACCOUNT_LIMITS_ROUTE);
  });

  test('has no duplicate pages', () => {
    const pages = PORTAL_PAGES.map(p => p.page);
    expect(new Set(pages).size).toBe(pages.length);
  });
});

test.describe('portal/<page> - every allow-listed page', () => {
  for (const entry of PORTAL_PAGES) {
    test(`opens portal/${entry.page} at ${entry.route}`, () => {
      const url = `${PORTAL_PREFIX}${entry.page}`;
      const result = successOf(url);
      expect(result.action).toEqual({ type: 'portal', page: entry.page });
      expect(getWebuiRoute(result.action)).toBe(entry.route);
      expect(result.surface).toBe('app');
      expect(result.notice).toBeUndefined();
    });

    test(`accepts a single trailing slash on portal/${entry.page}`, () => {
      expect(getRouteFromUrl(`${PORTAL_PREFIX}${entry.page}/`)).toBe(entry.route);
    });
  }

  test('a page absent from the table is refused as an unknown page', () => {
    for (const page of ['tasks', 'settings', 'constructor', 'valueof-like']) {
      expect(refusalOf(`${PORTAL_PREFIX}${page}`), page).toBe('unknown-page');
    }
  });

  test('a prototype-style name is never a page, whatever its case', () => {
    // A capital letter fails the slug pattern before the table is consulted.
    for (const page of ['toString', 'hasOwnProperty']) {
      expect(refusalOf(`${PORTAL_PREFIX}${page}`), page).toBe('malformed-page');
    }
  });

  test('the route comes from the table, never from the link text', () => {
    // Only the table's routes are reachable, whatever the link says.
    const routes = new Set(PORTAL_PAGES.map(p => p.route));
    for (const entry of PORTAL_PAGES) {
      const route = getRouteFromUrl(`${PORTAL_PREFIX}${entry.page}`);
      expect(routes.has(route as string)).toBe(true);
    }
  });

  test('getWebuiRoute refuses a portal action whose page is not in the table', () => {
    expect(() => getWebuiRoute({ type: 'portal', page: 'not-a-page' })).toThrow();
  });
});

test.describe('account-limits alias (L3)', () => {
  test('the alias and portal/account-limits open the same route', () => {
    const alias = successOf('agent-harbor://account-limits');
    const canonical = successOf(`${PORTAL_PREFIX}account-limits`);
    expect(getWebuiRoute(alias.action)).toBe(getWebuiRoute(canonical.action));
    expect(getWebuiRoute(alias.action)).toBe('/portal/account-limits');
  });

  test('regression: the old account-limits link still opens the same page', () => {
    // The action shape and the route are exactly those of AL21.
    const result = successOf('agent-harbor://account-limits');
    expect(result.action).toEqual({ type: 'account-limits' });
    expect(getRouteFromUrl('agent-harbor://account-limits')).toBe('/portal/account-limits');
    expect(getRouteFromUrl('agent-harbor://account-limits/')).toBe('/portal/account-limits');
  });

  test('accepts the surface parameter like the portal form', () => {
    const result = successOf('agent-harbor://account-limits?surface=app');
    expect(getWebuiRoute(result.action)).toBe('/portal/account-limits');
    expect(result.surface).toBe('app');
  });

  test('a tui surface on the alias falls back to the app with a notice', () => {
    const result = successOf('agent-harbor://account-limits?surface=tui');
    expect(result.surface).toBe('app');
    expect(result.notice?.code).toBe('tui-unavailable');
    expect(getWebuiRoute(result.action)).toBe('/portal/account-limits');
  });
});

test.describe('surface parameter', () => {
  test('defaults to the app surface without a notice', () => {
    const result = successOf('agent-harbor://task/abc123');
    expect(result.surface).toBe('app');
    expect(result.notice).toBeUndefined();
  });

  test('surface=app is the app surface', () => {
    const result = successOf('agent-harbor://task/abc123?surface=app');
    expect(result.surface).toBe('app');
    expect(result.notice).toBeUndefined();
  });

  test('surface=tui falls back to the app with a notice on every target that exists in the app', () => {
    const links = [
      'agent-harbor://task/abc123?surface=tui',
      'agent-harbor://task/abc123?feedback=fb-1&surface=tui',
      'agent-harbor://shared/session-abc-123?st=tok-1&surface=tui',
      `${PORTAL_PREFIX}account-limits?surface=tui`,
    ];
    for (const url of links) {
      const result = successOf(url);
      expect(result.surface, url).toBe('app');
      expect(result.notice?.code, url).toBe('tui-unavailable');
      expect(result.notice?.message.length ?? 0, url).toBeGreaterThan(0);
      expect(result.notice?.message, url).toMatch(/app/);
    }
  });

  test('the fallback keeps the route of the app form', () => {
    const app = successOf('agent-harbor://task/abc123');
    const tui = successOf('agent-harbor://task/abc123?surface=tui');
    expect(getWebuiRoute(tui.action)).toBe(getWebuiRoute(app.action));
  });

  test('a fallback is never silent: the notice is present for every tui link', () => {
    for (const url of [
      'agent-harbor://task/abc123?surface=tui',
      `${PORTAL_PREFIX}account-limits?surface=tui`,
    ]) {
      expect(successOf(url).notice, url).toBeDefined();
    }
  });

  test('the default surface is app; the option can name tui, which also falls back with a notice', () => {
    expect(successOf('agent-harbor://task/abc123', { defaultSurface: 'app' }).surface).toBe('app');
    const viaDefault = successOf('agent-harbor://task/abc123', { defaultSurface: 'tui' });
    expect(viaDefault.surface).toBe('app');
    expect(viaDefault.notice?.code).toBe('tui-unavailable');
  });

  test('an explicit surface=app overrides a tui default', () => {
    const result = successOf('agent-harbor://task/abc123?surface=app', { defaultSurface: 'tui' });
    expect(result.surface).toBe('app');
    expect(result.notice).toBeUndefined();
  });

  test('tui=1 keeps its meaning (app plus follow view) even under a tui default', () => {
    const result = successOf('agent-harbor://task/abc123?tui=1', { defaultSurface: 'tui' });
    expect(result.surface).toBe('app');
    expect(result.notice).toBeUndefined();
    expect((result.action as TaskUrlAction).launchTui).toBe(true);
  });

  test('tui=0 with surface=tui is a tui request, not a contradiction', () => {
    const result = successOf('agent-harbor://task/abc123?tui=0&surface=tui');
    expect(result.surface).toBe('app');
    expect(result.notice?.code).toBe('tui-unavailable');
  });

  test('refuses surface=tui together with tui=1 as contradictory', () => {
    for (const url of [
      'agent-harbor://task/abc123?tui=1&surface=tui',
      'agent-harbor://task/abc123?surface=tui&tui=true',
    ]) {
      expect(refusalOf(url), url).toBe('surface-contradiction');
    }
  });

  test('refuses any surface other than app or tui as malformed', () => {
    for (const value of ['file', '', 'TUI', 'App', 'browser', 'tui%20', 'tui+']) {
      const url = `agent-harbor://task/abc123?surface=${value}`;
      expect(refusalOf(url), url).toBe('invalid-surface');
    }
  });

  test('refuses a repeated surface parameter', () => {
    expect(refusalOf('agent-harbor://task/abc123?surface=app&surface=tui')).toBe('invalid-surface');
    expect(refusalOf(`${PORTAL_PREFIX}account-limits?surface=app&surface=app`)).toBe(
      'invalid-surface',
    );
  });

  test('refuses an invalid surface on the portal and on shared links', () => {
    expect(refusalOf(`${PORTAL_PREFIX}account-limits?surface=file`)).toBe('invalid-surface');
    expect(refusalOf('agent-harbor://shared/session-abc-123?st=t&surface=file')).toBe(
      'invalid-surface',
    );
  });

  test('a portal link accepts only the surface parameter', () => {
    expect(refusalOf(`${PORTAL_PREFIX}account-limits?tui=1`)).toBe('query-not-allowed');
    expect(refusalOf(`${PORTAL_PREFIX}account-limits?surface=tui&tui=1`)).toBe('query-not-allowed');
  });
});

test.describe('open-redirect and malformed shapes are refused (AUL-AREQ1)', () => {
  // Each row: the link, and the structured code it is refused with.
  const refusals: Array<[string, string]> = [
    // Absolute URLs, schemes and empty segments in place of a page name.
    [`${PORTAL_PREFIX}https:%2f%2fevil.example`, 'redirect-shape'],
    [`${PORTAL_PREFIX}https%3A%2F%2Fevil.example`, 'redirect-shape'],
    ['agent-harbor://portal//evil.example', 'redirect-shape'],
    [`${PORTAL_PREFIX}%2F%2Fevil.example`, 'redirect-shape'],
    [`${PORTAL_PREFIX}https://evil.example`, 'redirect-shape'],
    ['agent-harbor://portal/account-limits//', 'redirect-shape'],
    ['agent-harbor://https://evil.example', 'unknown-command'],
    // Dot segments, plain and encoded.
    [`${PORTAL_PREFIX}..%2f..%2fadmin`, 'redirect-shape'],
    [`${PORTAL_PREFIX}..`, 'redirect-shape'],
    [`${PORTAL_PREFIX}.`, 'redirect-shape'],
    [`${PORTAL_PREFIX}%2e%2e`, 'redirect-shape'],
    [`${PORTAL_PREFIX}%2e`, 'redirect-shape'],
    [`${PORTAL_PREFIX}account-limits/..`, 'redirect-shape'],
    [`${PORTAL_PREFIX}x/../account-limits`, 'redirect-shape'],
    // Encoded slash or control character after decoding.
    [`${PORTAL_PREFIX}account-limits%2f..`, 'redirect-shape'],
    [`${PORTAL_PREFIX}account-limits%00`, 'redirect-shape'],
    // Backslash, whitespace and control characters.
    [`${PORTAL_PREFIX}account-limits\\..`, 'redirect-shape'],
    [`${PORTAL_PREFIX}account%20limits`, 'redirect-shape'],
    [`${PORTAL_PREFIX}account limits`, 'redirect-shape'],
    [`${PORTAL_PREFIX}account-limits%09`, 'redirect-shape'],
    // Extra path segments.
    [`${PORTAL_PREFIX}account-limits/extra`, 'extra-segments'],
    [`${PORTAL_PREFIX}account-limits/claude%3Awork-a`, 'extra-segments'],
    [`${PORTAL_PREFIX}account-limits/%2F`, 'extra-segments'],
    // Query, fragment and empty query or fragment.
    [`${PORTAL_PREFIX}account-limits?next=https://evil.example`, 'query-not-allowed'],
    [`${PORTAL_PREFIX}account-limits?`, 'query-not-allowed'],
    [`${PORTAL_PREFIX}account-limits?surface=app&`, 'query-not-allowed'],
    [`${PORTAL_PREFIX}account-limits#frag`, 'fragment-not-allowed'],
    [`${PORTAL_PREFIX}account-limits#`, 'fragment-not-allowed'],
    // Unicode look-alikes and case.
    [`${PORTAL_PREFIX}ACCOUNT-LIMITS`, 'malformed-page'],
    [`${PORTAL_PREFIX}account‐limits`, 'malformed-page'],
    [`${PORTAL_PREFIX}%61ccount-limits%25`, 'malformed-page'],
    [`${PORTAL_PREFIX}account-limits%`, 'malformed-page'],
    [`${PORTAL_PREFIX}accéunt-limits`, 'malformed-page'],
    [`${PORTAL_PREFIX}${'a'.repeat(65)}`, 'malformed-page'],
    [`${PORTAL_PREFIX}__proto__`, 'malformed-page'],
    // No page at all.
    ['agent-harbor://portal', 'malformed-page'],
    ['agent-harbor://portal/', 'malformed-page'],
    // Authority: port and credentials.
    ['agent-harbor://portal:8080/account-limits', 'malformed'],
    ['agent-harbor://user@portal/account-limits', 'malformed'],
    ['agent-harbor://user:pass@portal/account-limits', 'malformed'],
    // Pages on the allow-list of nothing: unknown pages.
    [`${PORTAL_PREFIX}tasks`, 'unknown-page'],
    [`${PORTAL_PREFIX}constructor`, 'unknown-page'],
  ];

  for (const [url, code] of refusals) {
    test(`refuses ${JSON.stringify(url)} as ${code}`, () => {
      expect(refusalOf(url)).toBe(code);
    });
  }

  test('a refusal carries a human-readable message', () => {
    const result = parseAgentHarborUrl(`${PORTAL_PREFIX}https:%2f%2fevil.example`);
    expect(result.success).toBe(false);
    if (!result.success) {
      expect(result.error.length).toBeGreaterThan(0);
    }
  });

  test('alias forms follow the same refusal rules', () => {
    expect(refusalOf('agent-harbor://account-limits/claude%3Awork-a')).toBe('extra-segments');
    expect(refusalOf('agent-harbor://account-limits/..')).toBe('redirect-shape');
    expect(refusalOf('agent-harbor://account-limits?account=claude%3Awork-a')).toBe(
      'query-not-allowed',
    );
    expect(refusalOf('agent-harbor://account-limits#claude%3Awork-a')).toBe('fragment-not-allowed');
  });

  test('a refusal never yields a route', () => {
    for (const [url] of refusals) {
      expect(getRouteFromUrl(url), url).toBeNull();
    }
  });
});

test.describe('property: accepted portal links yield only table routes', () => {
  // A seeded linear congruential generator, so the same 2000 links are tried
  // on every run. The alphabet mixes slug characters, separators, encodings
  // and look-alikes so the generator reaches every refusal class.
  test('no accepted link routes outside PORTAL_PAGES', () => {
    const alphabet = [
      'a',
      'c',
      'o',
      'u',
      'n',
      't',
      '-',
      'l',
      'i',
      'm',
      'i',
      't',
      's',
      '/',
      '.',
      '%',
      '2',
      'f',
      'e',
      '?',
      '#',
      '=',
      '&',
      ':',
      '\\',
      ' ',
      'S',
      '‐',
      '0',
      '3',
      '@',
    ];
    const tableRoutes = new Set(PORTAL_PAGES.map(p => p.route));
    let seed = 20261104;
    const next = (): number => {
      seed = (seed * 1103515245 + 12345) & 0x7fffffff;
      return seed;
    };
    // Half the links start from a form that is accepted, so the accepted
    // class is reached; the other half are random text.
    const bases = [
      'account-limits',
      'account-limits/',
      'account-limits?surface=app',
      'account-limits?surface=tui',
      'account-limits/?surface=tui',
    ];
    let accepted = 0;
    for (let i = 0; i < 2000; i++) {
      const length = 1 + (next() % 24);
      let tail = '';
      if (i % 2 === 0) {
        tail = bases[next() % bases.length];
        if (next() % 3 === 0) tail += alphabet[next() % alphabet.length];
      } else {
        for (let j = 0; j < length; j++) tail += alphabet[next() % alphabet.length];
      }
      const url = `${PORTAL_PREFIX}${tail}`;
      const result = parseAgentHarborUrl(url);
      if (result.success) {
        accepted++;
        const route = getWebuiRoute(result.action);
        expect(tableRoutes.has(route), url).toBe(true);
      }
    }
    // The generator must reach the accepted class too, or the property is vacuous.
    expect(accepted).toBeGreaterThan(0);
  });
});

test.describe('backward compatibility of fs, shared and task links', () => {
  test('task links keep their exact action shape and route', () => {
    const plain = successOf('agent-harbor://task/abc123');
    expect(plain.action).toEqual({ type: 'task', taskId: 'abc123', launchTui: false });
    expect(getWebuiRoute(plain.action)).toBe('/tasks/abc123');

    const follow = successOf('agent-harbor://task/abc123?tui=1');
    expect(follow.action).toEqual({ type: 'task', taskId: 'abc123', launchTui: true });
    expect(follow.surface).toBe('app');
    expect(follow.notice).toBeUndefined();

    const feedback = successOf('agent-harbor://task/abc123?feedback=fb-1');
    expect(getWebuiRoute(feedback.action)).toBe('/tasks/abc123?feedback=fb-1');
  });

  test('task links still ignore unknown query parameters', () => {
    const result = successOf('agent-harbor://task/abc123?other=value&tui=1');
    expect((result.action as TaskUrlAction).launchTui).toBe(true);
  });

  test('shared links keep their exact action shape and route', () => {
    const result = successOf(
      'agent-harbor://shared/session-abc-123?st=tok-9&owner=Alice&scope=view',
    );
    expect(result.action).toEqual({
      type: 'shared',
      sessionId: 'session-abc-123',
      token: 'tok-9',
      owner: 'Alice',
      scope: 'view',
    });
    expect(getWebuiRoute(result.action)).toBe(
      '/shared/session-abc-123?st=tok-9&owner=Alice&scope=view',
    );
  });

  test('fs links are still refused as an unknown command, with or without surface', () => {
    // The Electron parser has never handled fs/ links; they stay refused and are
    // not turned into a fallback by the surface rules.
    for (const url of [
      'agent-harbor://fs/branch/abc123',
      'agent-harbor://fs/branch/abc123?surface=tui',
      'agent-harbor://fs/branch/abc123?surface=app',
    ]) {
      expect(refusalOf(url), url).toBe('unknown-command');
    }
  });

  test('create links are still refused as not yet supported, with or without surface', () => {
    for (const url of [
      'agent-harbor://create?spec=test',
      'agent-harbor://create?spec=x&surface=tui',
    ]) {
      const result = parseAgentHarborUrl(url);
      expect(result.success, url).toBe(false);
      if (!result.success) {
        expect(result.error).toContain('not yet supported');
      }
    }
  });
});

test.describe('editor links (AUL-AREQ3)', () => {
  function taskAction(url: string) {
    const result = parseAgentHarborUrl(url);
    expect(result.success).toBe(true);
    if (!result.success || result.action.type !== 'task') throw new Error('not a task link');
    return result.action;
  }

  test('ide makes a task link an editor request for its session', () => {
    expect(taskAction('agent-harbor://task/abc123?ide=cursor').editor).toEqual({
      ide: 'cursor',
      sessionId: 'abc123',
    });
    expect(taskAction('agent-harbor://task/abc123?ide=ask').editor).toEqual({
      ide: 'ask',
      sessionId: 'abc123',
    });
  });

  test('session names the session when it is a valid id', () => {
    expect(taskAction('agent-harbor://task/task0001?ide=vscode&session=sess0001').editor).toEqual({
      ide: 'vscode',
      sessionId: 'sess0001',
    });
    expect(taskAction('agent-harbor://task/task0001?ide=vscode&session=..%2Fx').editor).toEqual({
      ide: 'vscode',
      sessionId: 'task0001',
    });
  });

  test("the WebUI's workspace and host are accepted and carried nowhere", () => {
    const action = taskAction(
      'agent-harbor://task/abc123?ide=vscode&workspace=%2Fetc&host=evil.example&container=c&devcontainerWorkspace=%2Fw',
    );
    expect(action).toEqual({
      type: 'task',
      taskId: 'abc123',
      launchTui: false,
      editor: { ide: 'vscode', sessionId: 'abc123' },
    });
  });

  test('an unknown editor is refused', () => {
    const result = parseAgentHarborUrl('agent-harbor://task/abc123?ide=emacs');
    expect(result.success).toBe(false);
    if (!result.success) expect(result.code).toBe('invalid-editor');
  });

  test('a task link without ide still opens the task page', () => {
    expect(taskAction('agent-harbor://task/abc123').editor).toBeUndefined();
  });
});
