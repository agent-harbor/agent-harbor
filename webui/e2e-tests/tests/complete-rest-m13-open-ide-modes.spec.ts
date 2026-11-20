/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { expect, test, type Page } from '@playwright/test';
import { mkdir, mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import nodePath from 'node:path';
import { getMockApiBaseUrl } from '../test-helpers/mock-server';

const MOCK_API_BASE_URL = getMockApiBaseUrl();

type PlatformMode = 'local' | 'self_hosted' | 'hosted';
type IdePreference = 'vscode' | 'cursor' | 'windsurf';

type RouteState = {
  mode: PlatformMode;
  preference: IdePreference;
  preferenceUpdates: Array<Record<string, unknown>>;
  taskId: string;
  sessionId: string;
  workspacePath: string;
};

const snapshot = { kind: 'snapshot', id: 'snap-rest-m13', contentId: 'content-rest-m13' };

type CreateTaskResponse = {
  id?: string;
  task_id?: string;
  taskId?: string;
  session_ids?: string[];
  sessionIds?: string[];
};

async function postApi<T>(path: string, body: unknown): Promise<T> {
  const response = await fetch(`${MOCK_API_BASE_URL}/api/v1${path}`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
  });

  if (!response.ok) {
    throw new Error(`POST ${path} failed: ${response.status} ${await response.text()}`);
  }

  return response.json() as Promise<T>;
}

function sessionBody(state: RouteState) {
  return {
    id: state.sessionId,
    status: 'completed',
    createdAt: '2026-05-14T09:00:00Z',
    startedAt: '2026-05-14T09:00:00Z',
    endedAt: '2026-05-14T09:05:00Z',
    prompt: 'Complete REST M13 browser open IDE modes',
    workspace: {
      snapshotProvider: 'agentharborfs',
      mountPath: state.workspacePath,
      ...(state.mode === 'hosted'
        ? {
            host: 'builder-01.example.com',
            devcontainerDetails: { name: 'agent-devcontainer' },
          }
        : {}),
    },
    vcs: { repo_url: 'https://github.com/acme/project', branch: 'rest-m13' },
    runtime: { type: state.mode === 'hosted' ? 'devcontainer' : 'local' },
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

async function installTaskDetailsRoutes(page: Page, state: RouteState) {
  await page.route('**/api/v1/platform/capabilities**', async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        mode: state.mode,
        auth: false,
        billing: false,
        teams: false,
        managedExecutors: state.mode !== 'local',
        pdfExport: false,
      }),
    });
  });

  await page.route('**/api/v1/user/preferences', async route => {
    if (route.request().method() === 'PUT') {
      const body = JSON.parse(route.request().postData() ?? '{}') as Record<string, unknown>;
      state.preferenceUpdates.push(body);
      if (body.open_ide_preference === 'vscode') state.preference = 'vscode';
      if (body.open_ide_preference === 'cursor') state.preference = 'cursor';
      if (body.open_ide_preference === 'windsurf') state.preference = 'windsurf';
    }

    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ open_ide_preference: state.preference }),
    });
  });

  await page.route(`**/api/v1/tasks/${state.taskId}/sessions`, async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        task_id: state.taskId,
        total: 1,
        sessions: [
          {
            id: state.sessionId,
            role: 'implementation',
            status: 'completed',
            started_at: '2026-05-14T09:00:00Z',
            ended_at: '2026-05-14T09:05:00Z',
          },
        ],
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
      body: JSON.stringify({
        items: [],
        total: 0,
        page: 1,
        perPage: 100,
        baseSnapshot: snapshot,
        snapshot,
      }),
    });
  });

  await page.route(`**/api/v1/tasks/${state.taskId}/feedback?**`, async route => {
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ task_id: state.taskId, total: 0, items: [] }),
    });
  });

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

function hasForbiddenOpenIdeEndpoint(url: string): boolean {
  const pathname = new URL(url).pathname.toLowerCase();
  return (
    pathname.includes('/open/ide') ||
    pathname.includes('/open-ide') ||
    pathname.endsWith('/ide') ||
    pathname.includes('/ide/')
  );
}

test.describe('Complete REST M13 Open IDE Modes', () => {
  test('e2e_complete_rest_m13_browser_open_ide_modes', async ({ page }) => {
    const workspaceRoot = await mkdtemp(nodePath.join(tmpdir(), 'ah-rest-m13-e2e-'));
    await mkdir(workspaceRoot, { recursive: true });
    const createdTask = await postApi<CreateTaskResponse>('/tasks', {
      prompt: 'Complete REST M13 browser open IDE modes',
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

    const state: RouteState = {
      mode: 'local',
      preference: 'cursor',
      preferenceUpdates: [],
      taskId,
      sessionId,
      workspacePath: workspaceRoot,
    };
    const apiRequests: string[] = [];

    await page.addInitScript(() => {
      const target = window as unknown as { __ahOpenIdeUrls: string[] };
      target.__ahOpenIdeUrls = [];
      window.open = ((url?: string | URL) => {
        target.__ahOpenIdeUrls.push(String(url));
        return null;
      }) as typeof window.open;
    });
    page.on('request', request => {
      if (request.url().includes('/api/v1/')) {
        apiRequests.push(request.url());
      }
    });
    try {
      await installTaskDetailsRoutes(page, state);

      await page.goto(`/tasks/${taskId}`, { waitUntil: 'domcontentloaded' });
      await expect(page.getByTestId('task-details')).toBeVisible();
      // The stored editor names the breadcrumb's IDE icon (the status bar has no editor select).
      await expect(page.getByTestId('open-ide-button')).toHaveAttribute(
        'aria-label',
        'Open in IDE (Cursor)',
      );
      await page.getByTestId('open-ide-button').click();

      const localUrls = await page.evaluate(
        () => (window as unknown as { __ahOpenIdeUrls: string[] }).__ahOpenIdeUrls,
      );
      expect(localUrls).toHaveLength(1);
      expect(localUrls[0]).toContain(`agent-harbor://task/${taskId}`);
      const localUrl = new URL(localUrls[0]!);
      expect(localUrl.searchParams.get('ide')).toBe('cursor');
      expect(localUrl.searchParams.get('session')).toBe(sessionId);
      const linkedWorkspace = localUrl.searchParams.get('workspace');
      expect(linkedWorkspace).toBeTruthy();
      expect(apiRequests.some(hasForbiddenOpenIdeEndpoint)).toBe(false);

      state.mode = 'hosted';
      state.preference = 'windsurf';
      state.preferenceUpdates = [];
      await page.evaluate(() => {
        (window as unknown as { __ahOpenIdeUrls: string[] }).__ahOpenIdeUrls = [];
      });

      await page.goto(`/tasks/${taskId}`, { waitUntil: 'domcontentloaded' });
      await expect(page.getByTestId('task-details')).toBeVisible();
      // The editor is chosen from the IDE icon's caret.
      await expect(page.getByTestId('open-ide-button')).toHaveAttribute(
        'aria-label',
        'Open in IDE (Windsurf)',
      );
      await page.getByTestId('open-ide-editor-toggle').click();
      await page.getByTestId('open-ide-editor-option-cursor').click();
      await expect
        .poll(() => state.preferenceUpdates.length, { timeout: 5_000 })
        .toBeGreaterThanOrEqual(1);
      expect(state.preferenceUpdates[0]).toEqual({ open_ide_preference: 'cursor' });

      await page.getByTestId('open-ide-button').click();

      await expect(page.getByTestId('open-ide-remote-instructions')).toBeVisible();
      await expect(page.getByTestId('open-ide-ssh-command')).toHaveText(
        /^ssh (builder-01\.example\.com|<executor-host>)$/,
      );
      await expect(page.getByTestId('open-ide-remote-command')).toContainText(
        'cursor --remote ssh-remote+',
      );
      await expect(page.getByTestId('open-ide-remote-command')).toContainText(linkedWorkspace!);
      const hostedUrls = await page.evaluate(
        () => (window as unknown as { __ahOpenIdeUrls: string[] }).__ahOpenIdeUrls,
      );
      expect(hostedUrls).toHaveLength(0);
      expect(apiRequests.some(hasForbiddenOpenIdeEndpoint)).toBe(false);
    } finally {
      await rm(workspaceRoot, { recursive: true, force: true });
    }
  });
});
