/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session-Viewer-UI-Extensions M8 — WebUI live terminal (xterm.js) E2E.
 *
 * Proves the real chain end-to-end against the real `ah-rest-server` mock:
 *  1. The Task Details center panel switches to the Terminal view.
 *  2. The xterm.js panel opens the bidirectional
 *     `GET /api/v1/sessions/{id}/terminal` WebSocket, which is relayed verbatim
 *     to the REAL mock-server terminal WS (see `bridgeTerminalWsToMock` — the
 *     E2E dev proxy does not reliably upgrade arbitrary WebSockets, so only the
 *     dev proxy is bypassed), replays the backlog PTY output pushed via
 *     `/__mock__/push-pty`, and renders it into the terminal buffer.
 *  3. Keystrokes typed into the terminal are forwarded over the WS and reach the
 *     agent (the mock `TaskController`'s InjectInput sink), verified via
 *     `/__mock__/terminal-input`.
 */

import { expect, test, type Page } from '@playwright/test';
import { WebSocket } from 'ws';
import { MockServerClient, TestContext, getMockApiBaseUrl } from '../test-helpers/mock-server';

/**
 * Bridge the browser's same-origin terminal WebSocket directly to the REAL mock
 * `ah-rest-server` WS, verbatim in both directions.
 *
 * The WebUI opens a *same-origin* `ws://<ssr>/api/v1/sessions/{id}/terminal`
 * (correct for production, where the API is same-origin). Under the E2E dev
 * stack the SSR sidecar's HTTP proxy does not reliably upgrade arbitrary
 * WebSockets, so we intercept the browser socket and relay every frame to/from
 * the real mock server's real terminal WS. This bypasses only the dev proxy —
 * the server relay (real `TaskSocketHub` fan-out + real `InjectInput` sink) is
 * fully exercised, so "output renders" and "input reaches the agent" remain
 * genuine end-to-end assertions.
 */
async function bridgeTerminalWsToMock(page: Page): Promise<void> {
  const mockWsBase = getMockApiBaseUrl().replace(/^http/i, 'ws');
  await page.routeWebSocket(/\/api\/v1\/sessions\/.*\/terminal/, route => {
    const url = new URL(route.url());
    const upstream = new WebSocket(`${mockWsBase}${url.pathname}${url.search}`);
    const pending: string[] = [];
    let open = false;
    upstream.on('open', () => {
      open = true;
      for (const msg of pending.splice(0)) upstream.send(msg);
    });
    upstream.on('message', (data: Buffer) => route.send(data.toString()));
    upstream.on('close', () => route.close());
    route.onMessage(message => {
      const text = typeof message === 'string' ? message : message.toString();
      if (open) upstream.send(text);
      else pending.push(text);
    });
    route.onClose(() => {
      try {
        upstream.close();
      } catch {
        /* ignore */
      }
    });
  });
}

async function setupRunningSession(
  page: Page,
  context: TestContext,
  opts: { taskId: string; sessionId: string },
): Promise<void> {
  const { taskId, sessionId } = opts;

  await context.setSessionsState([{ id: sessionId, status: 'running', prompt: 'M8 terminal' }]);

  await page.route('**/api/v1/platform/capabilities**', route =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        mode: 'local',
        auth: false,
        billing: false,
        teams: false,
        managedExecutors: false,
        pdfExport: false,
      }),
    }),
  );
  await page.route(`**/api/v1/tasks/${taskId}/sessions`, route =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        task_id: taskId,
        total: 1,
        sessions: [
          {
            id: sessionId,
            role: 'implementation',
            status: 'running',
            started_at: '2026-07-14T10:00:00Z',
          },
        ],
      }),
    }),
  );
  await page.route(`**/api/v1/sessions/${sessionId}`, route =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        id: sessionId,
        status: 'running',
        createdAt: '2026-07-14T10:00:00Z',
        prompt: 'M8 terminal',
        vcs: {},
        runtime: { type: 'local' },
        agent: { type: 'claude-code', version: 'latest' },
        workspace: { snapshotProvider: 'in_place', mountPath: '/work/project' },
        links: {
          self: `/api/v1/sessions/${sessionId}`,
          events: `/api/v1/sessions/${sessionId}/events`,
          logs: `/api/v1/sessions/${sessionId}/logs`,
        },
      }),
    }),
  );
  await page.route('**/api/v1/sessions/*/diff**', route =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ diff: '' }),
    }),
  );
  await page.route(`**/api/v1/tasks/${taskId}/feedback?**`, route =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ task_id: taskId, total: 0, items: [] }),
    }),
  );
  await page.route(`**/api/v1/tasks/${taskId}/milestones`, route =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ taskId, milestones: [], files: [] }),
    }),
  );
  await page.route('**/api/v1/semantic-search/status?**', route =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ exists: false }),
    }),
  );
}

test.describe('M8 WebUI live terminal (xterm.js)', () => {
  let client: MockServerClient;
  let context: TestContext;

  test.beforeAll(() => {
    client = new MockServerClient();
  });

  test.beforeEach(() => {
    context = client.createTestContext('m8-terminal');
  });

  test.afterEach(async () => {
    await context.cleanup();
  });

  test('e2e_webui_terminal_attaches_and_interacts_with_session', async ({ page }) => {
    const taskId = 'task-m8-terminal';
    const sessionId = `sess-m8-${Date.now()}`;
    const marker = `AGENT-OUTPUT-${Date.now()}`;

    await setupRunningSession(page, context, { taskId, sessionId });
    await bridgeTerminalWsToMock(page);

    // Seed the session's terminal backlog with a resize + a distinctive output
    // line so the attached xterm buffer replays it.
    await context.pushPty({ sessionId, kind: 'resize', cols: 80, rows: 24 });
    await context.pushPty({
      sessionId,
      data: Buffer.from(`${marker}\r\n`, 'utf-8').toString('base64'),
    });

    await context.gotoWithMockData(page, `/tasks/${taskId}`, '[data-testid="task-details"]');

    // Switch the center panel to the Terminal view.
    await page.getByTestId('center-view-tab-terminal').click();
    const panel = page.getByTestId('terminal-panel');
    await expect(panel).toBeVisible({ timeout: 15000 });

    // The xterm buffer renders the server-pushed backlog output.
    await expect(panel).toContainText(marker, { timeout: 15000 });

    // Type into the terminal; xterm forwards each keystroke over the WS.
    await panel.click();
    await page.keyboard.type('ls\r');

    // The typed input reached the agent (the mock TaskController's inject sink).
    await expect
      .poll(
        async () => {
          const frames = await context.getTerminalInput(sessionId);
          return frames
            .filter(f => f.kind === 'bytes' && typeof f.data === 'string')
            .map(f => Buffer.from(f.data as string, 'base64').toString('utf-8'))
            .join('');
        },
        { timeout: 15000, message: 'typed input should reach the agent over the terminal WS' },
      )
      .toContain('ls');
  });
});
