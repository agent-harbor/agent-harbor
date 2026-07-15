/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { dirname } from 'node:path';

import { expect, test, type TestInfo } from '@playwright/test';
import { MockServerClient, TestContext, getMockApiBaseUrl } from '../test-helpers/mock-server';

function writeE2eLog(testInfo: TestInfo, name: string, lines: string[]): string {
  const logPath = testInfo.outputPath(`${name}.log`);
  mkdirSync(dirname(logPath), { recursive: true });
  writeFileSync(logPath, `${lines.join('\n')}\n`);
  return logPath;
}

test.describe('Complete REST M1 Task Details', () => {
  test('e2e_complete_rest_m1_task_details_direct_task_url_hydrates_client_resources', async ({
    page,
  }, testInfo) => {
    testInfo.setTimeout(90_000);
    const taskId = 'task-direct-hydration';
    const leafSessionId = 'task-direct-hydration-leaf';
    const prompt = 'Fix task details hydration';
    const observedRequests: string[] = [];
    let releaseSessionResponse: (() => void) | undefined;
    const sessionResponseReady = new Promise<void>(resolve => {
      releaseSessionResponse = resolve;
    });

    await page.route(`**/api/v1/tasks/${taskId}/sessions`, async route => {
      observedRequests.push(route.request().url());
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          task_id: taskId,
          total: 1,
          sessions: [
            {
              id: leafSessionId,
              agent: 'codex',
              role: 'implementation',
              status: 'running',
              started_at: '2026-07-03T13:00:00Z',
            },
          ],
        }),
      });
    });
    await page.route(`**/api/v1/sessions/${leafSessionId}`, async route => {
      observedRequests.push(route.request().url());
      await sessionResponseReady;
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          id: leafSessionId,
          status: 'running',
          prompt,
          createdAt: '2026-07-03T13:00:00Z',
          vcs: { repo_url: 'https://github.com/acme/project', branch: 'direct-hydration' },
          runtime: { type: 'local' },
          agent: { type: 'codex', version: 'latest' },
          links: {
            self: `/api/v1/sessions/${leafSessionId}`,
            events: `/api/v1/sessions/${leafSessionId}/events`,
            logs: `/api/v1/sessions/${leafSessionId}/logs`,
          },
          recent_events: [],
        }),
      });
    });
    await page.route(`**/api/v1/sessions/${leafSessionId}/events`, async route => {
      observedRequests.push(route.request().url());
      await route.fulfill({
        status: 200,
        headers: { 'Content-Type': 'text/event-stream' },
        body: '',
      });
    });
    await page.route(`**/api/v1/branches?sessionId=${leafSessionId}`, async route => {
      observedRequests.push(route.request().url());
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ branches: [] }),
      });
    });
    await page.route(`**/api/v1/sessions/${leafSessionId}/timeline`, async route => {
      observedRequests.push(route.request().url());
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          sessionId: leafSessionId,
          moments: [],
          durationSec: 0,
        }),
      });
    });
    await page.route(`**/api/v1/sessions/${leafSessionId}/fs-snapshots`, async route => {
      observedRequests.push(route.request().url());
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          sessionId: leafSessionId,
          snapshots: [],
          footprint: null,
        }),
      });
    });
    await page.route(`**/api/v1/sessions/${leafSessionId}/diff`, async route => {
      observedRequests.push(route.request().url());
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          diff: '',
          stat: '',
          files: [],
        }),
      });
    });
    await page.route(`**/api/v1/sessions/${leafSessionId}/files**`, async route => {
      observedRequests.push(route.request().url());
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          items: [],
          page: 1,
          perPage: 100,
          total: 0,
        }),
      });
    });
    await page.route(`**/api/v1/tasks/${taskId}/milestones`, async route => {
      observedRequests.push(route.request().url());
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ files: [] }),
      });
    });
    await page.route(`**/api/v1/tasks/${taskId}/feedback?status=pending`, async route => {
      observedRequests.push(route.request().url());
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ items: [], total: 0 }),
      });
    });
    await page.route(`**/api/v1/sessions/${leafSessionId}/sudo-approvals`, async route => {
      observedRequests.push(route.request().url());
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ items: [], total: 0 }),
      });
    });

    try {
      const taskSessionsRequest = page.waitForRequest(
        request => request.url().includes(`/api/v1/tasks/${taskId}/sessions`),
        { timeout: 45_000 },
      );
      const sessionDetailsRequest = page.waitForRequest(
        request => new URL(request.url()).pathname === `/api/v1/sessions/${leafSessionId}`,
        { timeout: 45_000 },
      );
      await page.goto(`/tasks/${taskId}`, { waitUntil: 'domcontentloaded' });
      await taskSessionsRequest;
      await sessionDetailsRequest;
      await page.waitForFunction(() => document.body.dataset['hydrated'] === 'true', {
        timeout: 45_000,
      });
      await expect(page.getByText('Task not found').first()).toBeHidden();

      releaseSessionResponse?.();
      releaseSessionResponse = undefined;

      await expect(page.getByTestId('task-details-loading')).toBeHidden({ timeout: 10_000 });
      await expect(page.getByTestId('task-details')).toBeVisible();
      await expect(page.getByTestId(`breadcrumb-dropdown-${leafSessionId}`)).toHaveText(prompt);
      await expect(page.getByTestId('task-details-agent-badge')).toContainText('Codex');
      await expect(page.getByTestId(`task-list-item-agent-${leafSessionId}`)).toHaveText('Codex');
    } finally {
      releaseSessionResponse?.();
      const logPath = writeE2eLog(testInfo, 'direct-task-url-hydrates-client-resources', [
        `taskId=${taskId}`,
        `leafSessionId=${leafSessionId}`,
        `hydrated=${await page.evaluate(() => document.body.dataset['hydrated'] ?? '')}`,
        `observedRequests=${JSON.stringify(observedRequests, null, 2)}`,
      ]);
      testInfo.annotations.push({ type: 'log', description: logPath });
    }
  });

  test('e2e_complete_rest_m1_task_details_renders_standalone_session_route', async ({ page }) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('complete-rest-m1-standalone-session');
    const defaultContext = new TestContext(getMockApiBaseUrl(), 'default');
    const sessionId = 'standalone-review-session';
    const prompt = 'ah review security-auth reviewer';

    const sessions = [
      {
        id: sessionId,
        status: 'running',
        prompt,
        startedAt: '2026-06-26T10:18:58Z',
        agent: { type: 'claude', version: 'latest' },
        runtime: { type: 'local' },
        workspace: {
          snapshotProvider: 'remote-vm',
          mountPath: '/workspaces/agent-harbor',
        },
      },
    ];
    await context.setSessionsState(sessions);
    await defaultContext.setSessionsState(sessions);

    await page.route(`**/api/v1/tasks/${sessionId}/sessions`, async route => {
      await route.fulfill({
        status: 404,
        contentType: 'application/json',
        body: JSON.stringify({ error: 'task not found' }),
      });
    });

    try {
      await context.gotoWithMockData(page, `/tasks/${sessionId}`, '[data-testid="task-details"]');

      await expect(page.getByTestId('task-details')).toBeVisible();
      await expect(page.getByText('Task not found')).toHaveCount(0);
      await expect(page.getByTestId(`breadcrumb-dropdown-${sessionId}`)).toHaveText(prompt);
      await expect(page.getByRole('button', { name: `Running ${prompt}` })).toBeVisible();
    } finally {
      await context.cleanup();
      await defaultContext.cleanup();
    }
  });

  test('e2e_complete_rest_m1_task_details_hides_not_found_while_standalone_session_fallback_pending', async ({
    page,
  }) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('complete-rest-m1-standalone-session-loading');
    const defaultContext = new TestContext(getMockApiBaseUrl(), 'default');
    const sessionId = 'standalone-review-session-loading';
    const prompt = 'ah review security-auth reviewer';
    let releaseSessionResponse: (() => void) | undefined;
    const sessionResponseReady = new Promise<void>(resolve => {
      releaseSessionResponse = resolve;
    });

    await context.setSessionsState([]);
    await defaultContext.setSessionsState([]);

    await page.route(`**/api/v1/tasks/${sessionId}/sessions`, async route => {
      await route.fulfill({
        status: 404,
        contentType: 'application/json',
        body: JSON.stringify({ error: 'task not found' }),
      });
    });
    await page.route(`**/api/v1/sessions/${sessionId}`, async route => {
      await sessionResponseReady;
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          id: sessionId,
          status: 'failed',
          task: { prompt },
          agent: {
            agent: { software: 'Claude', version: 'latest' },
            model: 'default',
            count: 1,
          },
          runtime: { type: 'local' },
          workspace: {
            snapshotProvider: 'remote-vm',
            mountPath: '/workspaces/agent-harbor',
          },
          vcs: {},
          started_at: '2026-06-26T10:18:58Z',
          ended_at: '2026-06-26T10:48:58Z',
        }),
      });
    });
    await page.route(`**/api/v1/sessions/${sessionId}/events`, async route => {
      await route.fulfill({
        status: 200,
        headers: { 'Content-Type': 'text/event-stream' },
        body: '',
      });
    });

    try {
      const params = new URLSearchParams(context.getQueryParams());
      await page.goto(`/tasks/${sessionId}?${params.toString()}`, {
        waitUntil: 'domcontentloaded',
      });

      await expect(page.getByTestId('task-details-loading')).toBeVisible({
        timeout: 10_000,
      });
      await expect(page.getByText('Task not found').first()).toBeHidden();

      releaseSessionResponse?.();
      await expect(page.getByTestId('task-details')).toBeVisible({ timeout: 10_000 });
      await expect(page.getByTestId(`breadcrumb-dropdown-${sessionId}`)).toHaveText(prompt);
      await expect(page.getByRole('button', { name: `Failed ${prompt}` })).toBeVisible();
    } finally {
      releaseSessionResponse?.();
      await context.cleanup();
      await defaultContext.cleanup();
    }
  });

  test('e2e_complete_rest_m1_task_details_prompt_and_stop', async ({ page }) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('complete-rest-m1-task-details');
    const defaultContext = new TestContext(getMockApiBaseUrl(), 'default');
    const taskId = 'task-rest-m1';
    const leafSessionId = 'implementation-leaf-session';
    const promptRequests: unknown[] = [];
    const stopRequests: string[] = [];
    const runningToolEvent = {
      type: 'tool_execution',
      sessionId: leafSessionId,
      ts: '2026-05-13T10:03:00Z',
      tool_name: 'bash',
      tool_args: {
        command: 'just test-rust-single checkout_regression',
      },
      tool_status: 'running',
    };

    const sessions = [
      {
        id: 'manager-root-session',
        status: 'completed',
        prompt: 'Manage REST M1',
        startedAt: '2026-05-13T10:00:00Z',
      },
      {
        id: leafSessionId,
        status: 'running',
        prompt: 'Implement REST M1 task details wiring',
        startedAt: '2026-05-13T10:01:00Z',
        parentSessionIds: ['manager-root-session'],
        recent_events: [runningToolEvent],
      },
      {
        id: 'completed-review-session',
        status: 'completed',
        prompt: 'Review REST M1',
        startedAt: '2026-05-13T10:02:00Z',
        parentSessionIds: ['manager-root-session'],
      },
    ];
    await context.setSessionsState(sessions);
    await defaultContext.setSessionsState(sessions);

    await page.route(`**/api/v1/tasks/${taskId}/sessions`, async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          task_id: taskId,
          total: 3,
          sessions: [
            {
              id: 'manager-root-session',
              role: 'manager',
              status: 'completed',
              started_at: '2026-05-13T10:00:00Z',
            },
            {
              id: leafSessionId,
              role: 'implementation',
              status: 'running',
              started_at: '2026-05-13T10:01:00Z',
              parentSessionIds: ['manager-root-session'],
            },
            {
              id: 'completed-review-session',
              role: 'reviewer',
              status: 'completed',
              started_at: '2026-05-13T10:02:00Z',
              parentSessionIds: ['manager-root-session'],
            },
          ],
        }),
      });
    });
    await page.route(`**/api/v1/sessions/${leafSessionId}`, async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          id: leafSessionId,
          status: 'running',
          createdAt: '2026-05-13T10:00:00Z',
          prompt: 'Implement REST M1 task details wiring',
          vcs: { repo_url: 'https://github.com/acme/project', branch: 'rest-m1' },
          runtime: { type: 'local' },
          agent: { type: 'claude-code', version: 'latest' },
          links: {
            self: `/api/v1/sessions/${leafSessionId}`,
            events: `/api/v1/sessions/${leafSessionId}/events`,
            logs: `/api/v1/sessions/${leafSessionId}/logs`,
          },
          recent_events: [runningToolEvent],
        }),
      });
    });

    await page.route(`**/api/v1/sessions/${leafSessionId}/events`, async route => {
      await route.fulfill({
        status: 200,
        headers: { 'Content-Type': 'text/event-stream' },
        body: 'event: session\n' + `data: ${JSON.stringify(runningToolEvent)}\n\n`,
      });
    });
    await page.route(`**/api/v1/sessions/${leafSessionId}/prompt`, async route => {
      promptRequests.push(route.request().postDataJSON());
      await route.fulfill({
        status: 202,
        contentType: 'application/json',
        body: JSON.stringify({ sessionId: leafSessionId, accepted: true }),
      });
    });
    await page.route(`**/api/v1/sessions/${leafSessionId}/stop`, async route => {
      stopRequests.push(route.request().url());
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: '{}',
      });
    });
    await page.route(`**/api/v1/sessions/${taskId}/**`, route => {
      throw new Error(`Task id was incorrectly used as a session id: ${route.request().url()}`);
    });

    try {
      const leafEventsRequest = page.waitForRequest(
        request => request.url().includes(`/api/v1/sessions/${leafSessionId}/events`),
        { timeout: 20_000 },
      );

      await context.gotoWithMockData(page, `/tasks/${taskId}`, '[data-testid="instructions-card"]');
      await leafEventsRequest;
      await expect(page.getByTestId('hero-stop-button')).toBeVisible({ timeout: 10_000 });

      const promptText = 'rerun the checkout regression and summarize failures';
      const instructionsInput = page.getByTestId('instructions-input');
      await instructionsInput.fill(promptText);
      await expect(instructionsInput).toHaveValue(promptText);
      await expect(page.getByTestId('submit-button')).toBeEnabled();
      await page.getByTestId('submit-button').click();

      await expect.poll(() => promptRequests.length).toBe(1);

      await page.getByTestId('hero-stop-button').click();

      await expect.poll(() => stopRequests.length).toBe(1);

      expect(promptRequests[0]).toEqual({ prompt: promptText });
      expect(stopRequests[0]).toContain(`/api/v1/sessions/${leafSessionId}/stop`);
      expect(stopRequests[0]).not.toContain(`/api/v1/sessions/${taskId}/stop`);
    } finally {
      await context.cleanup();
      await defaultContext.cleanup();
    }
  });

  test('e2e_complete_rest_m1_task_details_terminal_mobile_layout_stays_accessible', async ({
    page,
  }, testInfo) => {
    testInfo.setTimeout(90_000);
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('complete-rest-m1-terminal-mobile-layout');
    const defaultContext = new TestContext(getMockApiBaseUrl(), 'default');
    const taskId = 'task-terminal-mobile-layout';
    const sessionId = 'vm-session-with-a-long-starting-point-identity-for-mobile-layout';
    const eventRequests: string[] = [];
    const observedBounds: Record<string, { x: number; width: number }> = {};
    let mobileMetrics:
      | {
          documentScrollWidth: number;
          bodyScrollWidth: number;
          viewportWidth: number;
          logScrollWidth: number;
          logClientWidth: number;
          timelineOverflowY: string;
        }
      | undefined;
    const logMessage =
      '[SC8 in-VM recording] uploaded a long AHR sequence to the task session endpoint; ' +
      `target=${sessionId}; result=completed-without-opening-a-live-event-stream`;
    const sessions = [
      {
        id: sessionId,
        status: 'completed',
        prompt: 'Validate terminal Task Details on a narrow viewport',
        startedAt: '2026-07-13T03:00:00Z',
        endedAt: '2026-07-13T03:05:00Z',
        vcs: { repo_url: 'https://github.com/agent-harbor/agent-harbor', branch: 'dev' },
        runtime: { type: 'local' },
        workspace: {
          snapshotProvider: 'remote-vm',
          mountPath: '/workspaces/agent-harbor',
        },
        startingPointSelection: {
          kind: 'image-backed',
          startingPointId: 'ah-linux-nixos-24.11-agent-harbor-startingpoint',
          selectedArtifactIdentity: 'sha256:0123456789abcdef0123456789abcdef',
        },
        recent_events: [
          {
            type: 'orchestration',
            kind: 'session_log_info',
            targetSessionId: sessionId,
            description: logMessage,
            timestamp: Date.parse('2026-07-13T03:04:59Z'),
          },
        ],
      },
    ];
    await context.setSessionsState(sessions);
    await defaultContext.setSessionsState(sessions);

    await page.route(`**/api/v1/tasks/${taskId}/sessions`, async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          task_id: taskId,
          total: 1,
          sessions: [
            {
              id: sessionId,
              role: 'implementation',
              status: 'completed',
              prompt: 'Validate terminal Task Details on a narrow viewport',
              started_at: '2026-07-13T03:00:00Z',
            },
          ],
        }),
      });
    });
    await page.route(`**/api/v1/sessions/${sessionId}`, async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(sessions[0]),
      });
    });
    await page.route(`**/api/v1/sessions/${sessionId}/events`, async route => {
      eventRequests.push(route.request().url());
      await route.fulfill({
        status: 200,
        headers: { 'Content-Type': 'text/event-stream' },
        body: '',
      });
    });

    const horizontalBounds = async (
      testId: string,
      viewportWidth: number,
      phase: 'mobile' | 'desktop',
    ) => {
      const locator = page.getByTestId(testId).first();
      await expect(locator).toBeVisible();
      const box = await locator.boundingBox();
      expect(box, `${testId} must have a rendered bounding box`).not.toBeNull();
      expect(box!.x, `${testId} left edge`).toBeGreaterThanOrEqual(-0.5);
      expect(box!.x + box!.width, `${testId} right edge`).toBeLessThanOrEqual(viewportWidth + 0.5);
      observedBounds[`${phase}:${testId}`] = { x: box!.x, width: box!.width };
    };

    try {
      await page.setViewportSize({ width: 390, height: 844 });
      await context.gotoWithMockData(page, `/tasks/${taskId}`, '[data-testid="task-details"]');
      await expect(page.getByTestId('session-log-message')).toContainText(logMessage);
      await expect(page.getByTestId('task-details')).toHaveAttribute(
        'data-session-status',
        'completed',
      );
      await expect(page.getByTestId('hero-stop-button')).toHaveCount(0);
      // EventSource retries are delayed, so keep the terminal page open long
      // enough to catch both an initial connection and the first retry.
      await page.waitForTimeout(1_500);
      expect(eventRequests).toEqual([]);

      for (const testId of [
        'task-details',
        'task-details-header',
        'session-breadcrumbs',
        'task-details-header-controls',
        'task-details-starting-point-summary',
        'task-details-shell',
        'task-details-activity-panel',
        'activity-timeline',
        'orchestration-card',
        'session-log-message',
      ]) {
        await horizontalBounds(testId, 390, 'mobile');
      }

      mobileMetrics = await page.evaluate(() => {
        const log = document.querySelector<HTMLElement>('[data-testid="session-log-message"]')!;
        const timeline = document.querySelector<HTMLElement>(
          '[data-testid="activity-timeline-scroll-container"]',
        )!;
        return {
          documentScrollWidth: document.documentElement.scrollWidth,
          bodyScrollWidth: document.body.scrollWidth,
          viewportWidth: window.innerWidth,
          logScrollWidth: log.scrollWidth,
          logClientWidth: log.clientWidth,
          timelineOverflowY: getComputedStyle(timeline).overflowY,
        };
      });
      expect(mobileMetrics.documentScrollWidth).toBeLessThanOrEqual(mobileMetrics.viewportWidth);
      expect(mobileMetrics.bodyScrollWidth).toBeLessThanOrEqual(mobileMetrics.viewportWidth);
      expect(mobileMetrics.logScrollWidth).toBeLessThanOrEqual(mobileMetrics.logClientWidth + 1);
      expect(['auto', 'scroll']).toContain(mobileMetrics.timelineOverflowY);

      await page.setViewportSize({ width: 1440, height: 900 });
      await horizontalBounds('task-details-header', 1440, 'desktop');
      await horizontalBounds('task-details-shell', 1440, 'desktop');
      await horizontalBounds('activity-timeline', 1440, 'desktop');
      await expect(page.getByTestId('task-details-task-list-panel')).toBeVisible();
      await expect(page.getByTestId('task-details-files-panel')).toBeVisible();
    } finally {
      const metrics = await page
        .evaluate(() => ({
          url: location.href,
          viewport: { width: innerWidth, height: innerHeight },
          documentScrollWidth: document.documentElement.scrollWidth,
          bodyScrollWidth: document.body.scrollWidth,
        }))
        .catch(error => ({ error: String(error) }));
      const logPath = writeE2eLog(testInfo, 'terminal-mobile-layout', [
        `taskId=${taskId}`,
        `sessionId=${sessionId}`,
        `eventRequests=${JSON.stringify(eventRequests)}`,
        `observedBounds=${JSON.stringify(observedBounds, null, 2)}`,
        `mobileMetrics=${JSON.stringify(mobileMetrics, null, 2)}`,
        `finalMetrics=${JSON.stringify(metrics, null, 2)}`,
      ]);
      testInfo.annotations.push({ type: 'log', description: logPath });
      await context.cleanup();
      await defaultContext.cleanup();
    }
  });
});
