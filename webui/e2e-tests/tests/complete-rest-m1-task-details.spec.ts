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
});
