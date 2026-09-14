/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { expect, test, type Page, type Route } from '@playwright/test';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import nodePath from 'node:path';
import { getMockApiBaseUrl } from '../test-helpers/mock-server';

const MOCK_API_BASE_URL = getMockApiBaseUrl();

type FeedbackState = {
  taskId: string;
  sessionId: string;
  feedbackId: string;
  workspacePath: string;
};

type CreateTaskResponse = {
  id?: string;
  task_id?: string;
  taskId?: string;
  session_ids?: string[];
  sessionIds?: string[];
};

type CreateFeedbackResponse = {
  id: string;
  taskId: string;
  status: string;
  links: { self: string; respond: string; content?: string };
};

type FeedbackResponseItem = {
  id: string;
  taskId: string;
  sessionId?: string;
  type: string;
  question: string;
  attachments?: Array<{ type: string; src: string; width?: number; height?: number }>;
  context?: unknown;
  contentDir?: string;
  status: string;
  response?: unknown;
  links: { self: string; respond: string; content?: string };
};

async function requestApi<T>(
  method: string,
  path: string,
  body?: BodyInit | unknown,
  headers: Record<string, string> = {},
): Promise<T> {
  const isRawBody =
    body instanceof ArrayBuffer ||
    ArrayBuffer.isView(body) ||
    body instanceof Blob ||
    body instanceof FormData ||
    typeof body === 'string';
  const response = await fetch(`${MOCK_API_BASE_URL}/api/v1${path}`, {
    method,
    headers: {
      ...(isRawBody ? {} : { 'Content-Type': 'application/json' }),
      ...headers,
    },
    body: body == null ? undefined : isRawBody ? (body as BodyInit) : JSON.stringify(body),
  });

  if (!response.ok) {
    throw new Error(`${method} ${path} failed: ${response.status} ${await response.text()}`);
  }

  return response.json() as Promise<T>;
}

async function postApi<T>(path: string, body: unknown): Promise<T> {
  return requestApi<T>('POST', path, body);
}

function copyBufferToArrayBuffer(buffer: Buffer): ArrayBuffer {
  const copy = new Uint8Array(buffer.byteLength);
  copy.set(buffer);
  return copy.buffer;
}

function sessionBody(state: FeedbackState) {
  return {
    id: state.sessionId,
    status: 'running',
    createdAt: '2026-05-14T12:00:00Z',
    startedAt: '2026-05-14T12:00:00Z',
    prompt: 'Complete REST M17 custom form feedback',
    workspace: { snapshotProvider: 'agentharborfs', mountPath: state.workspacePath },
    vcs: { repo_url: 'https://github.com/acme/project', branch: 'rest-m17' },
    runtime: { type: 'local' },
    agent: { type: 'claude-code', version: 'latest' },
    parentSessionIds: [],
    links: {
      self: `/api/v1/sessions/${state.sessionId}`,
      events: `/api/v1/sessions/${state.sessionId}/events`,
      logs: `/api/v1/sessions/${state.sessionId}/logs`,
    },
    recent_events: [],
  };
}

async function proxyToRest(route: Route) {
  const request = route.request();
  const url = new URL(request.url());
  const requestBody = request.postDataBuffer();
  const response = await fetch(`${MOCK_API_BASE_URL}${url.pathname}${url.search}`, {
    method: request.method(),
    headers: {
      Accept: request.headers()['accept'] ?? '*/*',
      ...(request.headers()['content-type']
        ? { 'Content-Type': request.headers()['content-type'] }
        : {}),
    },
    body:
      ['GET', 'HEAD'].includes(request.method()) || requestBody == null
        ? undefined
        : copyBufferToArrayBuffer(requestBody),
  });
  const body = await response.arrayBuffer();
  await route.fulfill({
    status: response.status,
    headers: Object.fromEntries(response.headers.entries()),
    body: Buffer.from(body),
  });
}

async function installRoutes(page: Page, state: FeedbackState) {
  await page.route('**/api/v1/platform/capabilities**', async route => {
    await route.fulfill({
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
    });
  });

  await page.route('**/api/v1/user/preferences', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ open_ide_preference: 'cursor' }),
    });
  });

  await page.route(`**/api/v1/tasks/${state.taskId}/sessions**`, async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        taskId: state.taskId,
        total: 1,
        sessions: [
          {
            id: state.sessionId,
            role: 'implementation',
            status: 'running',
            startedAt: '2026-05-14T12:00:00Z',
          },
        ],
      }),
    });
  });

  await page.route(`**/api/v1/tasks/${state.taskId}`, async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        id: state.taskId,
        taskId: state.taskId,
        prompt: 'Complete REST M17 custom form feedback',
        status: 'running',
        createdAt: '2026-05-14T12:00:00Z',
        updatedAt: '2026-05-14T12:00:00Z',
        workspacePath: state.workspacePath,
      }),
    });
  });

  await page.route(`**/api/v1/sessions/${state.sessionId}`, async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(sessionBody(state)),
    });
  });

  await page.route(`**/api/v1/sessions/${state.taskId}`, async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(sessionBody(state)),
    });
  });

  await page.route('**/api/v1/sessions/*/events', async route => {
    await route.fulfill({
      status: 200,
      headers: { 'Content-Type': 'text/event-stream' },
      body: '',
    });
  });

  await page.route('**/api/v1/sessions/*/branches', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ sessionId: state.sessionId, branches: [] }),
    });
  });

  await page.route('**/api/v1/branches?**', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ branches: [] }),
    });
  });

  await page.route('**/api/v1/sessions/*/timeline', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        sessionId: state.sessionId,
        durationSec: 0,
        currentTime: 0,
        moments: [],
        fsSnapshots: [],
      }),
    });
  });

  await page.route('**/api/v1/sessions/*/diff', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ sessionId: state.sessionId, diff: '', stat: '', files: [] }),
    });
  });

  await page.route('**/api/v1/sessions/*/files**', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ items: [], total: 0, page: 1, perPage: 100 }),
    });
  });

  await page.route(`**/api/v1/tasks/${state.taskId}/feedback**`, proxyToRest);
  await page.route('**/api/v1/feedback-client.js', proxyToRest);

  await page.route(`**/api/v1/tasks/${state.taskId}/milestones`, async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ taskId: state.taskId, milestones: [], files: [] }),
    });
  });

  await page.route('**/api/v1/semantic-search/status?**', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ exists: false }),
    });
  });
}

test.describe('Complete REST M17 custom form feedback', () => {
  test('e2e_complete_rest_m17_custom_form_feedback', async ({ page }) => {
    const workspaceRoot = await mkdtemp(nodePath.join(tmpdir(), 'ah-rest-m17-e2e-'));
    const createdTask = await postApi<CreateTaskResponse>('/tasks', {
      prompt: 'Complete REST M17 custom form feedback',
      repo: { mode: 'none' },
      runtime: { type: 'local' },
      workspace_path: workspaceRoot,
      workspacePath: workspaceRoot,
      working_copy_mode: 'in_place',
      agents: [
        {
          agent: { software: 'Claude', version: 'latest' },
          model: 'sonnet',
          count: 1,
          settings: {},
          displayName: 'Claude Sonnet',
        },
      ],
      output: { format: 'text', flavor: 'native', nonInteractive: false },
    });
    const taskId =
      createdTask.task_id ?? createdTask.taskId ?? createdTask.session_ids?.[0] ?? createdTask.id;
    if (!taskId) {
      throw new Error(`POST /tasks did not return a task id: ${JSON.stringify(createdTask)}`);
    }
    const sessionId = createdTask.session_ids?.[0] ?? createdTask.sessionIds?.[0] ?? createdTask.id;
    if (!sessionId) {
      throw new Error(`POST /tasks did not return a session id: ${JSON.stringify(createdTask)}`);
    }

    const feedback = await postApi<CreateFeedbackResponse>(`/tasks/${taskId}/feedback`, {
      type: 'custom_form',
      question: 'Provide deployment details',
      sessionId,
      attachments: [
        {
          type: 'image',
          src: 'assets/preview.png',
          width: 64,
          height: 64,
          caption: 'Deployment preview',
        },
      ],
      context: { release: 'm17', source: 'browser-e2e' },
      contentDir: 'custom-form',
      timeout: '30m',
      expiresAt: '2026-05-14T12:30:00Z',
    });
    const feedbackId = feedback.id;
    const contentBase = `/tasks/${taskId}/feedback/${feedbackId}/content`;
    const formHtml = `<!doctype html>
      <html>
        <body>
          <script src="/api/v1/feedback-client.js"></script>
          <p id="init">Waiting for init</p>
          <button id="submit">Submit deployment</button>
          <script>
            window.AhFeedback.onInit(function (init) {
              document.getElementById('init').textContent =
                init.feedbackId + ':' + init.context.release;
            });
            document.getElementById('submit').addEventListener('click', function () {
              window.AhFeedback.submit({
                environment: 'staging',
                release: 'm17',
                checks: ['database', 'cache']
              });
            });
            window.AhFeedback.resize({ height: 420 });
          </script>
        </body>
      </html>`;
    await requestApi('PUT', `${contentBase}/index.html`, formHtml, {
      'Content-Type': 'text/html',
    });
    await requestApi(
      'PUT',
      `${contentBase}/assets/preview.png`,
      Buffer.from(
        'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAFgwJ/lP0wYQAAAABJRU5ErkJggg==',
        'base64',
      ),
      { 'Content-Type': 'image/png' },
    );

    const state: FeedbackState = {
      taskId,
      sessionId,
      feedbackId,
      workspacePath: workspaceRoot,
    };

    try {
      await installRoutes(page, state);
      await page.goto(`/tasks/${state.taskId}`, { waitUntil: 'domcontentloaded' });
      await expect(page.getByTestId('task-details')).toBeVisible();
      await expect(page.getByRole('heading', { name: 'Pending Feedback' })).toBeVisible();

      const iframe = page.frameLocator(`iframe[title="Feedback form ${state.feedbackId}"]`);
      await expect(iframe.locator('#init')).toHaveText(`${state.feedbackId}:m17`, {
        timeout: 15_000,
      });
      await expect(iframe.getByRole('button', { name: 'Submit deployment' })).toBeVisible();
      await iframe.getByRole('button', { name: 'Submit deployment' }).click();

      await expect
        .poll(
          async () =>
            page.evaluate(async ({ taskId, feedbackId }) => {
              const response = await fetch(`/api/v1/tasks/${taskId}/feedback/${feedbackId}`);
              return response.json();
            }, state),
          // Submission crosses the iframe message bridge before the REST write.
          // Keep the same strict response assertion while allowing the loaded
          // full-suite workers the same readiness window as iframe startup.
          { timeout: 15_000 },
        )
        .toMatchObject({
          status: 'answered',
          response: {
            environment: 'staging',
            release: 'm17',
            checks: ['database', 'cache'],
          },
        });
      const storedFeedback = await page.evaluate(async ({ taskId, feedbackId }) => {
        const response = await fetch(`/api/v1/tasks/${taskId}/feedback/${feedbackId}`);
        return response.json();
      }, state);
      expect(storedFeedback).toMatchObject({
        id: state.feedbackId,
        taskId: state.taskId,
        sessionId: state.sessionId,
        type: 'custom_form',
        question: 'Provide deployment details',
        context: { release: 'm17', source: 'browser-e2e' },
        contentDir: 'custom-form',
        status: 'answered',
        links: {
          self: `/api/v1/tasks/${state.taskId}/feedback/${state.feedbackId}`,
          respond: `/api/v1/tasks/${state.taskId}/feedback/${state.feedbackId}/respond`,
          content: `/api/v1/tasks/${state.taskId}/feedback/${state.feedbackId}/content/`,
        },
      } satisfies Partial<FeedbackResponseItem>);
      expect(storedFeedback.attachments).toEqual([
        {
          type: 'image',
          src: 'assets/preview.png',
          width: 64,
          height: 64,
          caption: 'Deployment preview',
        },
      ]);
      expect(storedFeedback.response).toEqual({
        environment: 'staging',
        release: 'm17',
        checks: ['database', 'cache'],
      });

      const contentListing = await requestApi<{ total: number; items: Array<{ path: string }> }>(
        'GET',
        `${contentBase}`,
      );
      expect(contentListing.total).toBe(2);
      expect(contentListing.items.map(item => item.path)).toEqual([
        'assets/preview.png',
        'index.html',
      ]);
    } finally {
      await rm(workspaceRoot, { recursive: true, force: true });
    }
  });
});
