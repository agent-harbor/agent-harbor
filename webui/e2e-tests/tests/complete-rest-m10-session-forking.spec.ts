/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { expect, test, type Route } from '@playwright/test';
import { mkdir, mkdtemp, readFile, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import nodePath from 'node:path';
import { getMockApiBaseUrl } from '../test-helpers/mock-server';

const MOCK_API_BASE_URL = getMockApiBaseUrl();

type SnapshotResponse = { id: string; contentId: string };

type CreateTaskResponse = {
  id?: string;
  task_id?: string;
  taskId?: string;
  session_ids?: string[];
  sessionIds?: string[];
};

type SessionBranchRequest = {
  snapshotId?: string;
  momentId?: string;
  name?: string;
  injectedMessage?: string;
};

type SessionBranchResponse = {
  id: string;
  parentSessionId: string;
  parentSessionIds: string[];
  momentId?: string;
  snapshotId: string;
  branchId: string;
  workspaceMount: string;
  baseSnapshot: { kind: 'snapshot'; id: string; contentId: string };
  headSnapshot: { kind: 'snapshot'; id: string; contentId: string };
};

type TaskSessionListItem = {
  id: string;
  role: string;
  status: string;
  started_at: string;
  ended_at: string;
  parentSessionIds?: string[];
  forkedFrom?: {
    parentSessionId: string;
    momentId?: string;
    snapshot: SessionBranchResponse['baseSnapshot'];
    branchId: string;
  };
  agentharborfsBranchId?: string;
  baseSnapshot?: SessionBranchResponse['baseSnapshot'];
  headSnapshot?: SessionBranchResponse['headSnapshot'];
  workspace: { snapshotProvider: 'agentharborfs'; mountPath: string };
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

async function getApiText(path: string): Promise<string> {
  const response = await fetch(`${MOCK_API_BASE_URL}/api/v1${path}`);
  const body = await response.text();
  if (!response.ok) {
    throw new Error(`GET ${path} failed: ${response.status} ${body}`);
  }
  return body;
}

async function proxyToMockRest(route: Route) {
  const request = route.request();
  const url = new URL(request.url());
  const upstream = `${MOCK_API_BASE_URL}${url.pathname}${url.search}`;
  const response = await fetch(upstream, {
    method: request.method(),
    headers: { Accept: request.headers()['accept'] ?? 'application/json' },
  });
  const body = await response.text();
  await route.fulfill({
    status: response.status,
    headers: Object.fromEntries(response.headers.entries()),
    body,
  });
}

async function writeWorkspaceFile(workspace: string, relativePath: string, content: string) {
  const filePath = nodePath.join(workspace, relativePath);
  await mkdir(nodePath.dirname(filePath), { recursive: true });
  await writeFile(filePath, content);
}

function hashString(value: string): string {
  let hash = 2166136261;
  for (let i = 0; i < value.length; i += 1) {
    hash ^= value.charCodeAt(i);
    hash = Math.imul(hash, 16777619);
  }
  return (hash >>> 0).toString(36);
}

function cardMomentId(event: Record<string, unknown>): string {
  const ts = typeof event.ts === 'string' ? event.ts : new Date().toISOString();
  return `moment-${event.type}-${ts}-${hashString(JSON.stringify(event))}`;
}

function sessionBody(
  id: string,
  prompt: string,
  workspacePath: string,
  recentEvents: Array<Record<string, unknown>>,
  options: {
    parentSessionIds?: string[];
    forkedFrom?: SessionBranchResponse;
  } = {},
) {
  const forkedFrom = options.forkedFrom;
  return {
    id,
    status: 'completed',
    createdAt: '2026-05-13T10:00:00Z',
    startedAt: '2026-05-13T10:00:00Z',
    endedAt: '2026-05-13T10:05:00Z',
    prompt,
    task: { prompt, attachments: {}, labels: {} },
    workspace: { snapshotProvider: 'agentharborfs', mountPath: workspacePath },
    vcs: { repo_url: 'https://github.com/acme/project', branch: 'rest-m10' },
    runtime: { type: 'local' },
    agent: { type: 'claude-code', version: 'latest' },
    parentSessionIds: options.parentSessionIds ?? [],
    ...(forkedFrom
      ? {
          forkedFrom: {
            parentSessionId: forkedFrom.parentSessionId,
            momentId: forkedFrom.momentId,
            snapshot: forkedFrom.baseSnapshot,
            branchId: forkedFrom.branchId,
          },
          agentharborfsBranchId: forkedFrom.branchId,
          baseSnapshot: forkedFrom.baseSnapshot,
          headSnapshot: forkedFrom.headSnapshot,
        }
      : {}),
    links: {
      self: `/api/v1/sessions/${id}`,
      events: `/api/v1/sessions/${id}/events`,
      logs: `/api/v1/sessions/${id}/logs`,
    },
    recent_events: recentEvents,
  };
}

test.describe('Complete REST M10 Session Forking', () => {
  test('e2e_complete_rest_m10_session_forking', async ({ page }) => {
    const workspaceRoot = await mkdtemp(nodePath.join(tmpdir(), 'ah-rest-m10-e2e-'));
    const parentWorkspace = nodePath.join(workspaceRoot, 'parent');
    const prompt = 'Complete REST M10 browser session forking';
    await mkdir(parentWorkspace, { recursive: true });

    const createdTask = await postApi<CreateTaskResponse>('/tasks', {
      prompt,
      repo: { mode: 'none' },
      runtime: { type: 'local' },
      workspace_path: parentWorkspace,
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
    const parentSessionId =
      createdTask.session_ids?.[0] ?? createdTask.sessionIds?.[0] ?? createdTask.id;
    if (!parentSessionId) {
      throw new Error(`POST /tasks did not return a session id: ${JSON.stringify(createdTask)}`);
    }
    const taskId = createdTask.task_id ?? createdTask.taskId ?? parentSessionId;

    const iterationOneEvent = {
      type: 'file_edit',
      sessionId: parentSessionId,
      file_path: 'task.txt',
      lines_added: 1,
      lines_removed: 0,
      ts: '2026-05-13T10:00:01.000Z',
    };
    const iterationTwoEvent = {
      type: 'file_edit',
      sessionId: parentSessionId,
      file_path: 'task.txt',
      lines_added: 1,
      lines_removed: 0,
      ts: '2026-05-13T10:00:02.000Z',
    };
    const parentLateEvent = {
      type: 'file_edit',
      sessionId: parentSessionId,
      file_path: 'parent-only.txt',
      lines_added: 1,
      lines_removed: 0,
      ts: '2026-05-13T10:00:03.000Z',
    };
    const parentEvents = [iterationOneEvent, iterationTwoEvent, parentLateEvent];
    const iterationTwoMomentId = cardMomentId(iterationTwoEvent);

    await writeWorkspaceFile(parentWorkspace, 'task.txt', 'start\n');

    const parentSession = sessionBody(parentSessionId, prompt, parentWorkspace, parentEvents);

    await writeWorkspaceFile(parentWorkspace, 'task.txt', 'start\niteration-one\n');
    await postApi<SnapshotResponse>('/snapshots', {
      workspacePath: parentWorkspace,
      sessionId: parentSessionId,
      name: cardMomentId(iterationOneEvent),
    });

    await writeWorkspaceFile(parentWorkspace, 'task.txt', 'start\niteration-one\niteration-two\n');
    const forkSnapshot = await postApi<SnapshotResponse>('/snapshots', {
      workspacePath: parentWorkspace,
      sessionId: parentSessionId,
      name: iterationTwoMomentId,
    });

    await writeWorkspaceFile(
      parentWorkspace,
      'task.txt',
      'start\niteration-one\niteration-two\nparent-path\n',
    );
    await writeWorkspaceFile(parentWorkspace, 'parent-only.txt', 'parent diverged\n');
    await postApi<SnapshotResponse>('/snapshots', {
      workspacePath: parentWorkspace,
      sessionId: parentSessionId,
      name: cardMomentId(parentLateEvent),
    });

    let branchRequest: SessionBranchRequest | undefined;
    let branchResponse: SessionBranchResponse | undefined;
    const sessions: TaskSessionListItem[] = [
      {
        id: parentSessionId,
        role: 'implementation',
        status: 'completed',
        started_at: '2026-05-13T10:00:00Z',
        ended_at: '2026-05-13T10:05:00Z',
        workspace: { snapshotProvider: 'agentharborfs', mountPath: parentWorkspace },
      },
    ];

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

    await page.route(`**/api/v1/tasks/${taskId}/sessions`, async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          task_id: taskId,
          total: sessions.length,
          sessions,
        }),
      });
    });

    await page.route(`**/api/v1/sessions/${parentSessionId}`, async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(parentSession),
      });
    });

    await page.route(`**/api/v1/sessions/${parentSessionId}/session-branch`, async route => {
      const request = route.request();
      branchRequest = JSON.parse(request.postData() ?? '{}') as SessionBranchRequest;
      const url = new URL(request.url());
      const response = await fetch(`${MOCK_API_BASE_URL}${url.pathname}${url.search}`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: request.postData(),
      });
      const body = await response.text();
      if (!response.ok) {
        throw new Error(`POST ${url.pathname} failed: ${response.status} ${body}`);
      }
      const parsed = JSON.parse(body) as SessionBranchResponse;
      branchResponse = parsed;

      await writeWorkspaceFile(
        parsed.workspaceMount,
        'task.txt',
        'start\niteration-one\niteration-two\nchild-path\n',
      );
      await writeWorkspaceFile(parsed.workspaceMount, 'child-only.txt', 'child diverged\n');
      await postApi<SnapshotResponse>('/snapshots', {
        workspacePath: parsed.workspaceMount,
        sessionId: parsed.id,
        branchId: parsed.branchId,
        name: 'browser-child-after-branch',
      });

      sessions.push({
        id: parsed.id,
        role: 'branch',
        status: 'queued',
        started_at: '2026-05-13T10:06:00Z',
        ended_at: '2026-05-13T10:06:00Z',
        parentSessionIds: [parentSessionId],
        forkedFrom: {
          parentSessionId,
          momentId: parsed.momentId,
          snapshot: parsed.baseSnapshot,
          branchId: parsed.branchId,
        },
        agentharborfsBranchId: parsed.branchId,
        baseSnapshot: parsed.baseSnapshot,
        headSnapshot: parsed.headSnapshot,
        workspace: { snapshotProvider: 'agentharborfs', mountPath: parsed.workspaceMount },
      });

      const childSession = sessionBody(
        parsed.id,
        'try alternate ending',
        parsed.workspaceMount,
        [],
        {
          parentSessionIds: [parentSessionId],
          forkedFrom: parsed,
        },
      );
      await page.route(`**/api/v1/sessions/${parsed.id}`, async childRoute => {
        await childRoute.fulfill({
          status: 200,
          contentType: 'application/json',
          body: JSON.stringify(childSession),
        });
      });

      await route.fulfill({
        status: response.status,
        headers: { 'Content-Type': response.headers.get('content-type') ?? 'application/json' },
        body,
      });
    });

    await page.route('**/api/v1/sessions/*/events', async route => {
      const url = new URL(route.request().url());
      const body = url.pathname.endsWith(`/sessions/${parentSessionId}/events`)
        ? parentEvents.map(event => `event: session\ndata: ${JSON.stringify(event)}\n\n`).join('')
        : '';
      await route.fulfill({
        status: 200,
        headers: { 'Content-Type': 'text/event-stream' },
        body,
      });
    });
    await page.route('**/api/v1/branches?**', proxyToMockRest);
    await page.route('**/api/v1/sessions/*/diff', proxyToMockRest);
    await page.route('**/api/v1/branches/*/diff', proxyToMockRest);
    await page.route(`**/api/v1/tasks/${taskId}/feedback?**`, async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ task_id: taskId, total: 0, items: [] }),
      });
    });
    await page.route(`**/api/v1/tasks/${taskId}/milestones`, async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ taskId, milestones: [], files: [] }),
      });
    });
    await page.route('**/api/v1/semantic-search/status?**', async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ exists: false }),
      });
    });

    try {
      await page.goto(`/tasks/${taskId}`, { waitUntil: 'domcontentloaded' });
      await page.getByTestId('task-details').waitFor({ state: 'visible' });

      // Gate interaction on Solid client hydration. The activity feed (including
      // parent-only.txt and the branch-insertion-point) is emitted by SSR from
      // recent_events, before app.tsx's onMount attaches the click handlers
      // (the view switch's, BranchInsertionPoint's). Under full-suite load the
      // SSR dev server lags hydration; a click before the handler is wired is
      // a silent miss (the :active state fires but the handler never runs).
      // Waiting for the body[data-hydrated] gate app.tsx flips in onMount makes
      // the clicks land deterministically (mirrors gotoWithMockData in
      // test-helpers/mock-server).
      await page.waitForFunction(() => document.body.dataset['hydrated'] === 'true', {
        timeout: 15000,
      });

      // A coding session opens on its native terminal (specs/WebUI-PRD.md,
      // "View switch"); the fork points and the inline fork card are in the
      // GUI's activity feed, so the viewer chooses GUI.
      await page.locator('[data-testid="center-view-tab-activity"]:visible').click();
      await expect(page.getByTestId('activity-timeline')).toBeVisible();
      // The default GUI style, Compact, coalesces a run of tool work into one
      // row, and fork points are only between top-level rows
      // (WebUI-Task-Details-Page.md, "Where fork points are"). Detailed shows
      // each file edit on its own row, so the second iteration has a fork
      // point after it.
      await page.locator('[data-testid="activity-verbosity"]:visible').click();
      await page.locator('[data-gui-style-item="detailed"]').click();
      await expect(page.getByTestId('activity-timeline')).toHaveAttribute(
        'data-gui-style',
        'detailed',
      );
      await expect(page.getByText('parent-only.txt').first()).toBeVisible();

      const branchPoint = page.locator('[data-testid="branch-insertion-point"][data-position="2"]');
      await expect(branchPoint).toBeAttached();
      await branchPoint.dispatchEvent('mouseenter');
      const branchButton = branchPoint.getByTestId('branch-insertion-button');
      await expect(branchButton).toBeVisible();
      await branchButton.click({ force: true });

      // The Instructions Card moves to the fork point (TDP-AREQ7, FST-B-57).
      await expect(
        page.getByTestId('fork-composer-slot').getByTestId('instructions-card'),
      ).toBeVisible();
      await expect(page.getByTestId('instructions-card')).toHaveAttribute('data-fork-mode', 'true');

      const branchPosted = page.waitForResponse(response =>
        response.url().includes(`/api/v1/sessions/${parentSessionId}/session-branch`),
      );
      await page.getByTestId('instructions-input').fill('try alternate ending');
      await page.getByTestId('submit-button').click();
      await branchPosted;

      expect(branchRequest).toEqual({
        momentId: iterationTwoMomentId,
        name: 'branch-2',
        injectedMessage: 'try alternate ending',
      });
      expect(branchResponse).toMatchObject({
        parentSessionId,
        parentSessionIds: [parentSessionId],
        momentId: iterationTwoMomentId,
        snapshotId: forkSnapshot.id,
      });
      expect(branchResponse?.baseSnapshot.id).toBe(forkSnapshot.id);
      expect(branchResponse?.headSnapshot.id).toBe(forkSnapshot.id);

      const childSessionId = branchResponse!.id;
      const childWorkspace = branchResponse!.workspaceMount;
      await expect(page.getByTestId('task-details-session-selector')).toHaveAttribute(
        'title',
        childSessionId,
      );
      await expect(page.getByText('child-only.txt').first()).toBeVisible();
      await expect(page.getByText('child diverged').first()).toBeVisible();
      await expect(page.getByText('parent diverged')).toHaveCount(0);

      const childBranchTaskFile = await getApiText(
        `/branches/${branchResponse!.branchId}/files/task.txt`,
      );
      expect(childBranchTaskFile).toBe('start\niteration-one\niteration-two\nchild-path\n');
      expect(await readFile(nodePath.join(childWorkspace, 'task.txt'), 'utf8')).toContain(
        'child-path',
      );
      expect(await readFile(nodePath.join(parentWorkspace, 'task.txt'), 'utf8')).toContain(
        'parent-path',
      );
      await expect(async () =>
        readFile(nodePath.join(childWorkspace, 'parent-only.txt'), 'utf8'),
      ).rejects.toThrow();
      await expect(async () =>
        readFile(nodePath.join(parentWorkspace, 'child-only.txt'), 'utf8'),
      ).rejects.toThrow();

      const childSessionJson = await getApiText(`/sessions/${childSessionId}`);
      const childSession = JSON.parse(childSessionJson) as {
        parentSessionIds?: string[];
        forkedFrom?: { parentSessionId: string; momentId?: string; snapshot: { id: string } };
      };
      expect(childSession.parentSessionIds).toEqual([parentSessionId]);
      expect(childSession.forkedFrom).toMatchObject({
        parentSessionId,
        momentId: iterationTwoMomentId,
        snapshot: { id: forkSnapshot.id },
      });
    } finally {
      await rm(workspaceRoot, { recursive: true, force: true });
    }
  });
});
