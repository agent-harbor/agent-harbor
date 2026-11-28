/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { randomUUID } from 'node:crypto';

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
 * await page.goto(`/dashboard?org_id=${context.tenantId}`);
 * // ... assertions ...
 * await context.cleanup();
 * ```
 */

/**
 * Input type for test session setup.
 *
 * This is intentionally separate from the canonical Session type because
 * test authors provide a simplified form that setSessionsState() transforms
 * into the Rust backend wire format. Fields like `task`, `workspace`,
 * `startedAt`, `endedAt` exist in the wire format but not in the
 * TypeScript Session type.
 */
export interface MockSessionInput {
  id?: string;
  status?: string;
  /** Shorthand for task.prompt — moved to root for convenience */
  prompt?: string;
  vcs?: {
    repo_url?: string;
    branch?: string;
    commit?: string;
  };
  runtime?: { type: string };
  agent?: {
    type?: string;
    version?: string;
    count?: number;
    /** New format: nested agent descriptor */
    agent?: { software: string; version: string };
    model?: string;
    settings?: Record<string, unknown>;
  };
  labels?: Record<string, string>;
  links?: { self: string; events: string; logs: string };
  recent_events?: unknown[];
  /** The session's priority (`urgent`, `high`, `normal`, `low`; the server defaults to `normal`). */
  priority?: string;
  /** Wire format fields (not in canonical Session type) */
  task?: { prompt: string; attachments?: Record<string, unknown>; labels?: Record<string, string> };
  workspace?: { snapshotProvider?: string; mountPath?: string };
  startedAt?: string | null;
  endedAt?: string | null;
  createdAt?: string;
  updatedAt?: string;
  parentSessionIds?: string[];
  continuesFrom?: string;
  agentharborfsBranchId?: string;
  baseSnapshot?: { kind: string; id: string; contentId?: string };
  startingPointSelection?: {
    kind?: string;
    startingPointId?: string;
    selectedArtifactIdentity?: string;
    fallbackReason?: string;
  };
  startingPointFallbackReason?: string;
  headSnapshot?: { kind: string; id: string; contentId?: string };
}

/**
 * Input type for test draft setup.
 *
 * Simplified form that setDraftsState() transforms into the wire format.
 * Uses camelCase to match the canonical DraftTask type where possible.
 */
export interface MockDraftInput {
  id?: string;
  prompt?: string;
  agents?: string[] | Array<{ type: string; version: string; instances: number }>;
  createdAt?: string;
  updatedAt?: string;
}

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
 * Base URL of the mock REST API server.
 *
 * The e2e harness (start-servers.sh) launches the mock on a dynamically
 * allocated ephemeral port and exports the resolved URL as MOCK_API_BASE_URL.
 * This avoids colliding with a real `ah server` that another worktree may be
 * running on the legacy 3001. The 3001 fallback is only for non-e2e/manual use
 * where the harness did not set the env var.
 */
export function getMockApiBaseUrl(): string {
  return process.env.MOCK_API_BASE_URL ?? 'http://localhost:3001';
}

/**
 * Recorded events pass through JavaScript numbers on their way to the mock
 * server, and a number above 2^53 loses precision. The only such value a
 * session event carries is `UNKNOWN_ANCHOR_BYTE` (`u64::MAX`, the `anchor_byte`
 * of a terminal mark on a line the recorder did not see start after a
 * newline), which JavaScript prints as 18446744073709552000, a number the
 * server's `u64` field refuses. Print it back as the value it stands for.
 */
export function restoreUnknownAnchorByte(json: string): string {
  return json.replace(/\b18446744073709552000\b/g, '18446744073709551615');
}

/**
 * Mock Server Client
 *
 * Main entry point for test setup. Create test contexts with isolated state.
 */
export class MockServerClient {
  private baseUrl: string;

  constructor(baseUrl: string = getMockApiBaseUrl()) {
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
  public readonly projectId: string | undefined;
  /**
   * Opaque id identifying THIS context to the mock control plane.
   *
   * Sent with every `/__mock__/expect` and `/__mock__/state` write and with
   * `/__mock__/reset`, so teardown removes only the fixtures this context
   * registered.
   *
   * Several specs must seed the shared, well-known `default` tenant — the WebUI
   * `/tasks/:id` route carries no `?org_id=`, so its API calls fall back to it —
   * and with `workers: 2` two of them overlap locally. Before per-owner
   * teardown, the first spec to finish reset the WHOLE tenant and silently wiped
   * the other's fixtures mid-run: that is what made the M66 Task Details
   * ah-browser spec time out waiting for `[data-testid="task-details"]`, because
   * its starting-points expectation had been dropped and the route rendered
   * not-found. See `specs/Mock-Server-Design.md` principle 5
   * ("Parallel Safety").
   */
  public readonly ownerId: string;
  private baseUrl: string;

  constructor(baseUrl: string, tenantId: string, projectId?: string) {
    this.baseUrl = baseUrl;
    this.tenantId = tenantId;
    this.projectId = projectId;
    this.ownerId = randomUUID();
  }

  /**
   * Retry a fetch call with exponential backoff on 429 Too Many Requests.
   *
   * The Rust mock server has rate limiting that can trigger when multiple
   * tests rapidly set up state in parallel. This helper retries with backoff.
   */
  private async fetchWithRetry(
    url: string,
    options: RequestInit,
    maxRetries: number = 3,
  ): Promise<Response> {
    let lastResponse: Response | undefined;
    for (let attempt = 0; attempt <= maxRetries; attempt++) {
      const response = await fetch(url, options);
      if (response.status !== 429) {
        return response;
      }
      lastResponse = response;
      // Exponential backoff: 200ms, 400ms, 800ms
      const delay = 200 * Math.pow(2, attempt);
      await new Promise(resolve => setTimeout(resolve, delay));
    }
    return lastResponse!;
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
    const response = await this.fetchWithRetry(`${this.baseUrl}/__mock__/expect`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
      },
      body: JSON.stringify({
        org_id: this.tenantId,
        project_id: this.projectId,
        owner: this.ownerId,
        method: config.method,
        url_pattern:
          typeof config.urlPattern === 'string' ? config.urlPattern : config.urlPattern.value,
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
  async setSessionsState(sessions: MockSessionInput[]): Promise<void> {
    // Fill in required fields with defaults if not provided
    // Transform from TypeScript Session format (prompt at root) to Rust format (prompt in task)
    const fullSessions = sessions.map(session => {
      const sessionId = session.id || `session-${Date.now()}`;

      // Map test-friendly agent types to valid Rust AgentSoftware enum values.
      // The Rust enum expects: Codex, Claude, Copilot, Gemini, Opencode, Qwen, CursorCli, Goose, Acp, etc.
      const agentSoftwareMap: Record<string, string> = {
        'opencode-local': 'Opencode',
        opencode: 'Opencode',
        'claude-code': 'Claude',
        claude: 'Claude',
        copilot: 'Copilot',
        gemini: 'Gemini',
        codex: 'Codex',
        qwen: 'Qwen',
        cursor: 'CursorCli',
        goose: 'Goose',
        acp: 'Acp',
      };

      // Transform agent format if needed
      // Old format: { type: 'opencode-local', version: 'latest', count: 1 }
      // New format: { agent: { software: 'Opencode', version: 'latest' }, model: 'sonnet', count: 1, settings: {} }
      let agent;
      if (session.agent) {
        const agentAny = session.agent as any;
        if (agentAny.agent && agentAny.model) {
          // Already in new format - validate software is a valid enum value
          const software = agentAny.agent.software;
          agent = {
            ...session.agent,
            agent: {
              ...agentAny.agent,
              software: agentSoftwareMap[software.toLowerCase()] || software,
            },
          };
        } else if (agentAny.type) {
          // Old format - transform it to new format with valid enum value
          const software = agentSoftwareMap[agentAny.type.toLowerCase()] || 'Opencode';
          agent = {
            agent: {
              software,
              version: agentAny.version || 'latest',
            },
            model: 'sonnet', // Default model
            count: agentAny.count || 1,
            settings: {},
          };
        } else {
          // Unknown format - use default
          agent = {
            agent: {
              software: 'Opencode',
              version: 'latest',
            },
            model: 'sonnet',
            count: 1,
            settings: {},
          };
        }
      } else {
        // No agent provided - use default
        agent = {
          agent: {
            software: 'Opencode',
            version: 'latest',
          },
          model: 'sonnet',
          count: 1,
          settings: {},
        };
      }

      // `createdAt`/`updatedAt` are required by the REST contract's Session
      // schema, so the mock must always emit them.
      const createdAt = session.createdAt || session.startedAt || new Date().toISOString();

      return {
        id: sessionId,
        org_id: this.tenantId,
        project_id: this.projectId,
        task: session.task || {
          prompt: (session as any).prompt || 'Test task',
          attachments: {},
          labels: session.labels || {},
        },
        agent,
        runtime: session.runtime || {
          type: 'local',
        },
        workspace: session.workspace || {
          snapshotProvider: 'git',
          mountPath: '/tmp/workspace',
        },
        vcs: session.vcs || {},
        status: session.status || 'queued',
        createdAt,
        updatedAt: session.updatedAt || createdAt,
        started_at: session.startedAt || null,
        ended_at: session.endedAt || null,
        parentSessionIds: session.parentSessionIds || [],
        ...(session.continuesFrom ? { continuesFrom: session.continuesFrom } : {}),
        ...(session.agentharborfsBranchId
          ? { agentharborfsBranchId: session.agentharborfsBranchId }
          : {}),
        ...(session.baseSnapshot ? { baseSnapshot: session.baseSnapshot } : {}),
        ...(session.startingPointSelection
          ? { startingPointSelection: session.startingPointSelection }
          : {}),
        ...(session.startingPointFallbackReason
          ? { startingPointFallbackReason: session.startingPointFallbackReason }
          : {}),
        ...(session.headSnapshot ? { headSnapshot: session.headSnapshot } : {}),
        links: session.links || {
          self: `/api/v1/sessions/${sessionId}`,
          events: `/api/v1/sessions/${sessionId}/events`,
          logs: `/api/v1/sessions/${sessionId}/logs`,
        },
        // Pass through recent_events for activity row pre-population
        ...(session.recent_events ? { recent_events: session.recent_events } : {}),
        ...(session.priority ? { priority: session.priority } : {}),
      };
    });

    const response = await this.fetchWithRetry(`${this.baseUrl}/__mock__/state`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
      },
      body: JSON.stringify({
        org_id: this.tenantId,
        project_id: this.projectId,
        owner: this.ownerId,
        sessions: fullSessions,
        drafts: [],
      }),
    });

    if (!response.ok) {
      const errorText = await response.text();
      throw new Error(
        `Failed to set sessions state: ${response.status} ${response.statusText}\n${errorText}`,
      );
    }
  }

  /**
   * Append timeline events to a seeded session, in order, as its recorder
   * would report them (Inbox Prioritization M5). The server's own inbox fold
   * and warmth estimate read them like any session's history, so a test drives
   * the inbox order through the real code. Events use the session-event wire
   * shape (`{ type: 'session_awaiting_input', request, timestamp }`, ...).
   */
  async pushEvents(sessionId: string, events: unknown[]): Promise<void> {
    const response = await this.fetchWithRetry(`${this.baseUrl}/__mock__/push-events`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: restoreUnknownAnchorByte(
        JSON.stringify({
          org_id: this.tenantId,
          project_id: this.projectId,
          session_id: sessionId,
          events,
        }),
      ),
    });
    if (!response.ok) {
      const errorText = await response.text();
      throw new Error(
        `Failed to push events: ${response.status} ${response.statusText}\n${errorText}`,
      );
    }
  }

  /**
   * Emit a real, stage-produced click-to-open source map for a session
   * (Session-Viewer-UI-Extensions M6). The Rust mock runs the same annotation
   * stage the production recorder installs over `text` against the workspace
   * at `workspaceDir`, then pushes the resulting `SessionEvent::LinkSpans` onto
   * the session's `/events` stream. The WebUI then linkifies a server-produced
   * source map — no hand-authored spans.
   *
   * @returns the number of spans emitted and the resolved target paths.
   */
  async emitLinkSpans(input: {
    sessionId: string;
    workspaceDir: string;
    text: string;
    modifiedPaths?: string[];
  }): Promise<{ spans_emitted: number; targets: string[]; spans: unknown }> {
    const response = await this.fetchWithRetry(`${this.baseUrl}/__mock__/emit-link-spans`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        org_id: this.tenantId,
        project_id: this.projectId,
        session_id: input.sessionId,
        workspace_dir: input.workspaceDir,
        text: input.text,
        modified_paths: input.modifiedPaths ?? [],
      }),
    });

    if (!response.ok) {
      const errorText = await response.text();
      throw new Error(
        `Failed to emit link spans: ${response.status} ${response.statusText}\n${errorText}`,
      );
    }
    return response.json();
  }

  /**
   * Push a PTY frame into a session's live-terminal stream (M8).
   *
   * Feeds the shared terminal bridge the real `ah-rest-server` mock uses, so the
   * frame is delivered to attached `/sessions/{id}/terminal` (WS) and
   * `/sessions/{id}/pty` (SSE) viewers — the same fan-out production uses.
   */
  async pushPty(input: {
    sessionId: string;
    data?: string;
    kind?: 'data' | 'resize';
    cols?: number;
    rows?: number;
  }): Promise<void> {
    const response = await this.fetchWithRetry(`${this.baseUrl}/__mock__/push-pty`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        session_id: input.sessionId,
        kind: input.kind ?? 'data',
        ...(input.data !== undefined ? { data: input.data } : {}),
        ...(input.cols !== undefined ? { cols: input.cols } : {}),
        ...(input.rows !== undefined ? { rows: input.rows } : {}),
      }),
    });
    if (!response.ok) {
      throw new Error(`Failed to push pty frame: ${response.status} ${response.statusText}`);
    }
  }

  /**
   * Read the input frames the mock `TaskController` received over the terminal
   * WS for a session — proof that browser keystrokes reached the agent (M8).
   */
  async getTerminalInput(
    sessionId: string,
  ): Promise<Array<{ kind: string; data?: string; cols?: number; rows?: number }>> {
    const params = new URLSearchParams({ session_id: sessionId });
    const response = await this.fetchWithRetry(
      `${this.baseUrl}/__mock__/terminal-input?${params}`,
      {},
    );
    if (!response.ok) {
      throw new Error(`Failed to read terminal input: ${response.status} ${response.statusText}`);
    }
    const body = (await response.json()) as {
      frames: Array<{ kind: string; data?: string; cols?: number; rows?: number }>;
    };
    return body.frames;
  }

  /**
   * Initialize drafts for this test
   *
   * Sets up mock draft data that will be returned by GET /api/v1/drafts.
   *
   * @param drafts - Array of draft task objects
   */
  async setDraftsState(drafts: MockDraftInput[]): Promise<void> {
    // Map test-friendly agent types to valid Rust AgentSoftware enum values.
    const agentSoftwareMap: Record<string, string> = {
      'opencode-local': 'Opencode',
      opencode: 'Opencode',
      'claude-code': 'Claude',
      claude: 'Claude',
      copilot: 'Copilot',
      gemini: 'Gemini',
      codex: 'Codex',
      qwen: 'Qwen',
      cursor: 'CursorCli',
      goose: 'Goose',
      acp: 'Acp',
    };

    // Transform drafts to match Rust DraftTask struct:
    // { id, description, repository, branch, selected_agents: Vec<AgentChoice>, created_at }
    const fullDrafts = drafts.map(draft => {
      // Transform agents to AgentChoice format
      const selectedAgents: Array<{
        agent: { software: string; version: string };
        model: string;
        count: number;
        settings: Record<string, unknown>;
      }> = [];

      if (draft.agents) {
        for (const agent of draft.agents) {
          if (typeof agent === 'string') {
            // Simple string format: 'opencode-local'
            const software = agentSoftwareMap[agent.toLowerCase()] || 'Opencode';
            selectedAgents.push({
              agent: { software, version: 'latest' },
              model: 'sonnet',
              count: 1,
              settings: {},
            });
          } else {
            // Object format: { type, version, instances }
            const software = agentSoftwareMap[agent.type.toLowerCase()] || 'Opencode';
            selectedAgents.push({
              agent: { software, version: agent.version || 'latest' },
              model: 'sonnet',
              count: agent.instances || 1,
              settings: {},
            });
          }
        }
      } else {
        // Default agent
        selectedAgents.push({
          agent: { software: 'Opencode', version: 'latest' },
          model: 'sonnet',
          count: 1,
          settings: {},
        });
      }

      return {
        id: draft.id || `draft-${Date.now()}`,
        description: draft.prompt || 'Test draft', // Rust uses 'description', not 'prompt'
        repository: 'https://github.com/test/repo', // Required field
        branch: 'main', // Required field
        selected_agents: selectedAgents, // Rust uses 'selected_agents', not 'agents'
        created_at: draft.createdAt || new Date().toISOString(),
      };
    });

    const response = await this.fetchWithRetry(`${this.baseUrl}/__mock__/state`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
      },
      body: JSON.stringify({
        org_id: this.tenantId,
        project_id: this.projectId,
        owner: this.ownerId,
        sessions: [],
        drafts: fullDrafts,
      }),
    });

    if (!response.ok) {
      const errorText = await response.text();
      throw new Error(
        `Failed to set drafts state: ${response.status} ${response.statusText}\n${errorText}`,
      );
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
      org_id: this.tenantId,
    });
    if (this.projectId !== undefined) {
      params.append('project_id', this.projectId);
    }

    if (matcher.method) {
      params.append('method', matcher.method);
    }
    if (matcher.urlPattern) {
      params.append('url_pattern', matcher.urlPattern);
    }

    const response = await this.fetchWithRetry(`${this.baseUrl}/__mock__/requests?${params}`, {});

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
      org_id: this.tenantId,
      // Owner-scoped teardown: drop only what THIS context registered. A shared
      // tenant (notably `default`) survives this reset while a peer still holds
      // fixtures in it; the server removes the tenant once its last owner leaves.
      owner: this.ownerId,
    });
    if (this.projectId !== undefined) {
      params.append('project_id', this.projectId);
    }

    const response = await this.fetchWithRetry(`${this.baseUrl}/__mock__/reset?${params}`, {
      method: 'DELETE',
    });

    if (!response.ok) {
      console.warn(`Failed to cleanup test context: ${response.statusText}`);
    }
  }

  /**
   * Get query parameters to append to page URLs
   *
   * Returns an object with org_id and project_id that can be used
   * with URLSearchParams or appended to URLs manually.
   *
   * @returns Query parameters object
   *
   * @example
   * ```typescript
   * const params = context.getQueryParams();
   * await page.goto(`/dashboard?${new URLSearchParams(params)}`);
   * // or
   * await page.goto(`/dashboard?org_id=${params.org_id}&project_id=${params.project_id}`);
   * ```
   */
  getQueryParams(): Record<string, string> {
    const params: Record<string, string> = {
      org_id: this.tenantId,
    };
    if (this.projectId !== undefined) {
      params.project_id = this.projectId;
    }
    return params;
  }

  /**
   * Navigate to a page with mock data, retrying on rate-limit failures.
   *
   * The mock server has rate limiting (60 req/min default). When many tests
   * run in parallel, the SSR server's proxy request to the mock server may
   * get rate-limited (429), causing the page to render without session data.
   * This helper navigates and checks for an expected element, reloading
   * if the mock data didn't load.
   *
   * @param page - Playwright Page object
   * @param url - URL to navigate to (defaults to main page with tenant params)
   * @param expectedSelector - CSS selector that should be visible when data loads
   * @param maxRetries - Maximum number of reload attempts
   *
   * @example
   * ```typescript
   * await context.gotoWithMockData(page, '/', '[data-testid="task-card"]');
   * ```
   */
  async gotoWithMockData(
    page: import('@playwright/test').Page,
    url?: string,
    expectedSelector: string = '[data-testid="task-card"]',
    maxRetries: number = 5,
  ): Promise<void> {
    // Always append tenant/project query params for mock data isolation.
    // Without these, the SSR server fetches from the mock server's default
    // tenant, which may contain data from other parallel tests.
    const params = new URLSearchParams(this.getQueryParams());
    const base = url || '/';
    const separator = base.includes('?') ? '&' : '?';
    const targetUrl = base + separator + params.toString();

    for (let attempt = 0; attempt <= maxRetries; attempt++) {
      // "load" can hang with dev SSR servers on Windows while background
      // connections stay open; DOMContentLoaded is sufficient for our selectors.
      await page.goto(targetUrl, { waitUntil: 'domcontentloaded' });
      try {
        await page.locator(expectedSelector).first().waitFor({
          state: 'visible',
          timeout: 8000,
        });
        // Wait for Solid client hydration BEFORE returning. The SSR-emitted
        // HTML satisfies the visibility selector immediately on
        // domcontentloaded, but interactive elements (buttons, TomSelect
        // widgets) have no click handlers attached until Solid hydrates.
        // app.tsx flips `document.body.dataset.hydrated` to "true" inside
        // its onMount, so we use that as the readiness gate. Without this
        // wait, tests that click immediately after navigation get silent
        // click misses (the :active visual state fires but the handler
        // never runs).
        await page.waitForFunction(() => document.body.dataset['hydrated'] === 'true', {
          timeout: 8000,
        });
        return; // Data loaded successfully
      } catch {
        if (attempt === maxRetries) {
          // Final attempt failed — throw so test reports the real error
          throw new Error(
            `Mock data not visible after ${maxRetries + 1} attempts. ` +
              `Expected selector: ${expectedSelector}. ` +
              `Check that mock data was set up correctly and SSR server is responding.`,
          );
        }
        // Wait before retry (exponential backoff: 500ms, 1000ms, 2000ms, 4000ms, 8000ms)
        await page.waitForTimeout(500 * Math.pow(2, attempt));
      }
    }
  }
}
