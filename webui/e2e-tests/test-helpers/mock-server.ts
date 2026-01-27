/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Mock Server Test Helper
 *
 * Provides a programmatic API for E2E tests to configure mock responses,
 * initialize state, and verify requests. Each test gets an isolated context
 * using unique tenant/project IDs for parallel execution.
 *
 * @example
 * ```typescript
 * const mockServer = new MockServerClient();
 * const context = mockServer.createTestContext('my-test');
 *
 * await context.setSessionsState([
 *   {
 *     id: 'session-1',
 *     status: 'running',
 *     prompt: 'Test task',
 *   },
 * ]);
 *
 * await page.goto(`/?tenant_id=${context.tenantId}`);
 * // ... assertions ...
 * await context.cleanup();
 * ```
 */

import type { Session, DraftTask } from '../../app/src/lib/api';

export interface RequestExpectation {
  method?: 'GET' | 'POST' | 'PUT' | 'DELETE' | 'PATCH';
  urlPattern: string | { type: 'regex' | 'prefix' | 'exact'; value: string };
  headers?: Record<string, string>;
  response: {
    status: number;
    body: any;
    headers?: Record<string, string>;
    delay?: number;
  };
  lifecycle?: 'ephemeral' | 'persistent' | 'limited';
  times?: number;
}

export interface CapturedRequest {
  method: string;
  url: string;
  headers: Record<string, string>;
  body?: string;
  timestamp: string;
}

export interface RequestMatcher {
  method?: string;
  urlPattern?: string;
}

/**
 * Mock Server Client
 *
 * Main entry point for test setup. Create test contexts with isolated state.
 */
export class MockServerClient {
  private baseUrl: string;

  constructor(baseUrl: string = 'http://localhost:3001') {
    this.baseUrl = baseUrl;
  }

  /**
   * Create an isolated test context with unique tenant/project IDs
   *
   * @param testName - Descriptive name for the test (used to generate IDs)
   * @returns TestContext for this specific test
   */
  createTestContext(testName: string): TestContext {
    const timestamp = Date.now();
    const tenantId = `test-${testName}-${timestamp}`;
    const projectId = `proj-${testName}-${timestamp}`;

    return new TestContext(this.baseUrl, tenantId, projectId);
  }

  /**
   * Reset all mocks and state for a test context
   *
   * @param context - The test context to reset
   */
  async reset(context: TestContext): Promise<void> {
    await context.cleanup();
  }
}

/**
 * Test Context
 *
 * Isolated test environment with unique tenant/project IDs. All state and
 * expectations are scoped to this context for parallel test execution.
 */
export class TestContext {
  public readonly tenantId: string;
  public readonly projectId: string;
  private baseUrl: string;

  constructor(baseUrl: string, tenantId: string, projectId: string) {
    this.baseUrl = baseUrl;
    this.tenantId = tenantId;
    this.projectId = projectId;
  }

  /**
   * Set up mock response for a request
   *
   * @param config - Request expectation configuration
   * @returns Expectation ID
   *
   * @example
   * ```typescript
   * await context.expectRequest({
   *   method: 'GET',
   *   urlPattern: '/api/v1/sessions',
   *   response: {
   *     status: 200,
   *     body: { items: [...] },
   *   },
   * });
   * ```
   */
  async expectRequest(config: RequestExpectation): Promise<string> {
    const response = await fetch(`${this.baseUrl}/__mock__/expect`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
      },
      body: JSON.stringify({
        tenant_id: this.tenantId,
        project_id: this.projectId,
        url_pattern:
          typeof config.urlPattern === 'string'
            ? config.urlPattern
            : config.urlPattern.value,
        response: {
          status: config.response.status,
          body: config.response.body,
          headers: config.response.headers || {},
        },
      }),
    });

    if (!response.ok) {
      throw new Error(`Failed to set expectation: ${response.statusText}`);
    }

    const data = await response.json();
    return data.expectation_id;
  }

  /**
   * Initialize sessions for this test
   *
   * Sets up mock session data that will be returned by GET /api/v1/sessions.
   * Sessions are tenant-isolated and won't affect other tests.
   *
   * @param sessions - Array of session objects (partial Session type accepted)
   *
   * @example
   * ```typescript
   * await context.setSessionsState([
   *   {
   *     id: 'session-1',
   *     status: 'running',
   *     prompt: 'Implement feature',
   *     vcs: {
   *       repo_url: 'https://github.com/test/repo',
   *       branch: 'main',
   *     },
   *     agent: {
   *       type: 'opencode-local',
   *       version: 'latest',
   *       count: 1,
   *     },
   *   },
   * ]);
   * ```
   */
  async setSessionsState(sessions: Partial<Session>[]): Promise<void> {
    // Fill in required fields with defaults if not provided
    const fullSessions = sessions.map(session => ({
      id: session.id || `session-${Date.now()}`,
      tenant_id: this.tenantId,
      project_id: this.projectId,
      task: session.task || {
        prompt: session.prompt || 'Test task',
        attachments: {},
        labels: [],
      },
      agent: session.agent || {
        type: 'opencode-local',
        version: 'latest',
        count: 1,
      },
      runtime: session.runtime || undefined,
      workspace: session.workspace || {
        snapshot_provider: 'git',
        mount_path: '/tmp/workspace',
      },
      vcs: session.vcs || {},
      status: session.status || 'queued',
      started_at: session.started_at || null,
      ended_at: session.ended_at || null,
      links: session.links || {
        self_link: `/api/v1/sessions/${session.id}`,
        events: `/api/v1/sessions/${session.id}/events`,
        logs: `/api/v1/sessions/${session.id}/logs`,
      },
    }));

    const response = await fetch(`${this.baseUrl}/__mock__/state`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
      },
      body: JSON.stringify({
        tenant_id: this.tenantId,
        project_id: this.projectId,
        sessions: fullSessions,
        drafts: [],
      }),
    });

    if (!response.ok) {
      throw new Error(`Failed to set sessions state: ${response.statusText}`);
    }
  }

  /**
   * Initialize drafts for this test
   *
   * Sets up mock draft data that will be returned by GET /api/v1/drafts.
   *
   * @param drafts - Array of draft task objects
   */
  async setDraftsState(drafts: Partial<DraftTask>[]): Promise<void> {
    const fullDrafts = drafts.map(draft => ({
      id: draft.id || `draft-${Date.now()}`,
      prompt: draft.prompt || 'Test draft',
      agents: draft.agents || ['opencode-local'],
      created_at: draft.created_at || new Date().toISOString(),
      updated_at: draft.updated_at || new Date().toISOString(),
    }));

    const response = await fetch(`${this.baseUrl}/__mock__/state`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
      },
      body: JSON.stringify({
        tenant_id: this.tenantId,
        project_id: this.projectId,
        sessions: [],
        drafts: fullDrafts,
      }),
    });

    if (!response.ok) {
      throw new Error(`Failed to set drafts state: ${response.statusText}`);
    }
  }

  /**
   * Verify that a request was made
   *
   * Retrieves captured requests matching the given criteria. Useful for
   * asserting that the UI made expected API calls.
   *
   * @param matcher - Request matching criteria
   * @returns Array of captured requests
   *
   * @example
   * ```typescript
   * const requests = await context.verifyRequest({
   *   method: 'POST',
   *   urlPattern: '/api/v1/sessions',
   * });
   * expect(requests.length).toBeGreaterThan(0);
   * ```
   */
  async verifyRequest(matcher: RequestMatcher): Promise<CapturedRequest[]> {
    const params = new URLSearchParams({
      tenant_id: this.tenantId,
      project_id: this.projectId,
    });

    if (matcher.method) {
      params.append('method', matcher.method);
    }
    if (matcher.urlPattern) {
      params.append('url_pattern', matcher.urlPattern);
    }

    const response = await fetch(`${this.baseUrl}/__mock__/requests?${params}`);

    if (!response.ok) {
      throw new Error(`Failed to retrieve requests: ${response.statusText}`);
    }

    const data = await response.json();
    return data.requests;
  }

  /**
   * Clean up after test
   *
   * Removes all mocks, state, and captured requests for this test context.
   * Should be called in test cleanup (e.g., afterEach or finally block).
   */
  async cleanup(): Promise<void> {
    const params = new URLSearchParams({
      tenant_id: this.tenantId,
      project_id: this.projectId,
    });

    const response = await fetch(`${this.baseUrl}/__mock__/reset?${params}`, {
      method: 'DELETE',
    });

    if (!response.ok) {
      console.warn(`Failed to cleanup test context: ${response.statusText}`);
    }
  }

  /**
   * Get query parameters to append to page URLs
   *
   * Returns an object with tenant_id and project_id that can be used
   * with URLSearchParams or appended to URLs manually.
   *
   * @returns Query parameters object
   *
   * @example
   * ```typescript
   * const params = context.getQueryParams();
   * await page.goto(`/?${new URLSearchParams(params)}`);
   * // or
   * await page.goto(`/?tenant_id=${params.tenant_id}&project_id=${params.project_id}`);
   * ```
   */
  getQueryParams(): Record<string, string> {
    return {
      tenant_id: this.tenantId,
      project_id: this.projectId,
    };
  }
}
