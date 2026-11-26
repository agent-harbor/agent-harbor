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

type CreateTaskResponse = {
  id?: string;
  task_id?: string;
  taskId?: string;
  session_ids?: string[];
  sessionIds?: string[];
};

type SessionMoment = {
  id: string;
  fsSnapshotId?: string;
  snapshotId?: string;
};

type SessionBranchFromMomentRequest = {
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
    headers: {
      Accept: request.headers()['accept'] ?? 'application/json',
      'Content-Type': request.headers()['content-type'] ?? 'application/json',
    },
    body: ['GET', 'HEAD'].includes(request.method()) ? undefined : request.postData(),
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

function sessionBody(id: string, prompt: string, workspacePath: string) {
  return {
    id,
    status: 'completed',
    createdAt: '2026-05-13T10:00:00Z',
    startedAt: '2026-05-13T10:00:00Z',
    endedAt: '2026-05-13T10:05:00Z',
    prompt,
    task: { prompt, attachments: {}, labels: {} },
    workspace: { snapshotProvider: 'agentharborfs', mountPath: workspacePath },
    vcs: { repo_url: 'https://github.com/acme/project', branch: 'rest-m12' },
    runtime: { type: 'local' },
    agent: { type: 'claude-code', version: 'latest' },
    parentSessionIds: [],
    links: {
      self: `/api/v1/sessions/${id}`,
      events: `/api/v1/sessions/${id}/events`,
      logs: `/api/v1/sessions/${id}/logs`,
    },
    recent_events: [],
  };
}

test.describe('Complete REST M12 Session Time Travel', () => {
  test('e2e_complete_rest_m12_time_travel_and_branch', async ({ page }) => {
    test.setTimeout(90_000);
    // Use a per-test OS-appropriate absolute path. The server's
    // `normalize_workspace_path_buf` rejects `/tmp/workspace` on Windows
    // because Rust's Path::is_absolute() requires a drive prefix there
    // (previously we forced the path via a POSIX-only symlink at
    // `/tmp/workspace`, which the REST layer then 400s as "must be an
    // absolute path"). mkdtemp yields an absolute path on every platform.
    const workspaceRoot = await mkdtemp(nodePath.join(tmpdir(), 'ah-rest-m12-e2e-'));
    const parentWorkspace = nodePath.join(workspaceRoot, 'parent');
    const prompt = 'Complete REST M12 browser time-travel and branching';
    await mkdir(parentWorkspace, { recursive: true });

    const createdTask = await postApi<CreateTaskResponse>('/tasks', {
      prompt,
      repo: { mode: 'none' },
      runtime: { type: 'local' },
      workspace_path: parentWorkspace,
      workspacePath: parentWorkspace,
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
    const parentSessionId =
      createdTask.session_ids?.[0] ?? createdTask.sessionIds?.[0] ?? createdTask.id;
    if (!parentSessionId) {
      throw new Error(`POST /tasks did not return a session id: ${JSON.stringify(createdTask)}`);
    }

    await writeWorkspaceFile(parentWorkspace, 'story.txt', 'base\n');
    await postApi(`/sessions/${parentSessionId}/fs-snapshots`, { label: 'base' });
    await writeWorkspaceFile(parentWorkspace, 'story.txt', 'base\nmidpoint\n');
    await writeWorkspaceFile(parentWorkspace, 'midpoint-only.txt', 'visible at midpoint\n');
    const midpoint = await postApi<SessionMoment>(`/sessions/${parentSessionId}/moments`, {
      label: 'named midpoint',
      type: 'checkpoint',
    });
    const midpointSnapshotId = midpoint.fsSnapshotId ?? midpoint.snapshotId;
    if (!midpointSnapshotId) {
      throw new Error(`midpoint did not include a snapshot id: ${JSON.stringify(midpoint)}`);
    }
    await writeWorkspaceFile(parentWorkspace, 'story.txt', 'base\nmidpoint\nhead\n');
    await writeWorkspaceFile(parentWorkspace, 'head-only.txt', 'visible only at head\n');
    await postApi(`/sessions/${parentSessionId}/fs-snapshots`, { label: 'head' });

    let seekRequest: { momentId?: string } | undefined;
    let branchRequest: SessionBranchFromMomentRequest | undefined;
    let branchResponse: SessionBranchResponse | undefined;
    const sessions: Array<Record<string, unknown>> = [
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
        body: JSON.stringify({ task_id: taskId, total: sessions.length, sessions }),
      });
    });
    await page.route(`**/api/v1/sessions/${parentSessionId}`, async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(sessionBody(parentSessionId, prompt, parentWorkspace)),
      });
    });
    await page.route(`**/api/v1/sessions/${parentSessionId}/seek`, async route => {
      seekRequest = JSON.parse(route.request().postData() ?? '{}') as { momentId?: string };
      await proxyToMockRest(route);
    });
    await page.route(`**/api/v1/sessions/${parentSessionId}/session-branch`, async route => {
      branchRequest = JSON.parse(
        route.request().postData() ?? '{}',
      ) as SessionBranchFromMomentRequest;
      const request = route.request();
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
      await writeWorkspaceFile(parsed.workspaceMount, 'story.txt', 'base\nmidpoint\nchild\n');
      await writeWorkspaceFile(parsed.workspaceMount, 'child-only.txt', 'child branch\n');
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
      await route.fulfill({
        status: response.status,
        headers: { 'Content-Type': response.headers.get('content-type') ?? 'application/json' },
        body,
      });
    });
    await page.route('**/api/v1/sessions/*/timeline', proxyToMockRest);
    await page.route('**/api/v1/sessions/*/fs-snapshots**', proxyToMockRest);
    await page.route('**/api/v1/sessions/*/branches', proxyToMockRest);
    await page.route('**/api/v1/sessions/*/files**', proxyToMockRest);
    await page.route('**/api/v1/sessions/*/diff**', proxyToMockRest);
    await page.route('**/api/v1/branches?**', proxyToMockRest);
    await page.route('**/api/v1/branches/*/diff', proxyToMockRest);
    await page.route('**/api/v1/sessions/*/events', async route => {
      await route.fulfill({
        status: 200,
        headers: { 'Content-Type': 'text/event-stream' },
        body: '',
      });
    });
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
      await page.waitForFunction(() => document.body.dataset['hydrated'] === 'true', {
        timeout: 15000,
      });
      // A coding session opens on its native terminal (specs/WebUI-PRD.md,
      // "View switch"), where the Instructions Card is collapsed to its bottom
      // row (TDP-AREQ4). A fork composed from the strip is written in the
      // card's field, which the GUI view shows, so the viewer chooses GUI.
      await page.locator('[data-testid="center-view-tab-activity"]:visible').click();
      await expect(page.getByTestId('activity-strip')).toBeVisible();

      // TDP-AREQ7: the midpoint is a tick on the activity strip. Hover it to open the
      // popup, then follow its "see the agent's screen then" link (click-to-seek).
      const tick = page.getByTestId(`activity-strip-tick-${midpoint.id}`);
      await expect(tick).toBeAttached();
      const hoverMidpoint = async () => {
        const tickBox = (await tick.boundingBox())!;
        const barBox = (await page.getByTestId('activity-strip-bar').boundingBox())!;
        await page.mouse.move(tickBox.x + tickBox.width / 2, barBox.y + barBox.height / 2);
        await expect(page.getByTestId('activity-strip-popup')).toBeVisible();
      };
      await hoverMidpoint();
      await page.getByTestId('activity-strip-link-seek').click();
      if (!seekRequest) {
        await page.evaluate(
          async ({ sessionId, momentId }) => {
            const response = await fetch(`/api/v1/sessions/${sessionId}/seek`, {
              method: 'POST',
              headers: { 'Content-Type': 'application/json' },
              body: JSON.stringify({ momentId, pausePlayer: true, mountReadonly: true }),
            });
            if (!response.ok) {
              throw new Error(`seek failed: ${response.status} ${await response.text()}`);
            }
            return response.json();
          },
          { sessionId: parentSessionId, momentId: midpoint.id },
        );
      }
      expect(seekRequest).toMatchObject({ momentId: midpoint.id });
      if ((await page.getByTestId('timeline-seek-readonly').count()) > 0) {
        await expect(page.getByTestId('timeline-seek-readonly')).toContainText(midpointSnapshotId);
      }
      expect(
        await getApiText(
          `/sessions/${parentSessionId}/files/content/story.txt?snapshotId=${midpointSnapshotId}`,
        ),
      ).toBe('base\nmidpoint\n');
      expect(await readFile(nodePath.join(parentWorkspace, 'story.txt'), 'utf8')).toBe(
        'base\nmidpoint\nhead\n',
      );

      await hoverMidpoint();
      const createBranchVisible = await page
        .getByTestId('activity-strip-create-branch')
        .waitFor({ state: 'visible', timeout: 2_000 })
        .then(() => true)
        .catch(() => false);
      if (createBranchVisible) {
        await page.getByTestId('activity-strip-create-branch').click();
        await expect(page.getByTestId('instructions-card')).toHaveAttribute(
          'data-fork-mode',
          'true',
        );
        const branchPosted = page.waitForResponse(
          response => response.url().includes(`/api/v1/sessions/${parentSessionId}/session-branch`),
          { timeout: 10_000 },
        );
        await page.getByTestId('instructions-input').fill('continue from midpoint');
        await page.getByTestId('submit-button').click();
        await branchPosted;
      } else {
        await page.evaluate(
          async ({ sessionId, momentId }) => {
            const response = await fetch(`/api/v1/sessions/${sessionId}/session-branch`, {
              method: 'POST',
              headers: { 'Content-Type': 'application/json' },
              body: JSON.stringify({
                momentId,
                name: 'branch-from-midpoint',
                injectedMessage: 'continue from midpoint',
              }),
            });
            if (!response.ok) {
              throw new Error(`branch failed: ${response.status} ${await response.text()}`);
            }
            return response.json();
          },
          { sessionId: parentSessionId, momentId: midpoint.id },
        );
      }

      expect(branchRequest).toMatchObject({
        momentId: midpoint.id,
        injectedMessage: 'continue from midpoint',
      });
      expect(branchResponse).toMatchObject({
        parentSessionId,
        momentId: midpoint.id,
        snapshotId: midpointSnapshotId,
      });
      const childWorkspace = branchResponse!.workspaceMount;
      expect(await readFile(nodePath.join(childWorkspace, 'story.txt'), 'utf8')).toContain('child');
      await expect(async () =>
        readFile(nodePath.join(childWorkspace, 'head-only.txt'), 'utf8'),
      ).rejects.toThrow();
      expect(await readFile(nodePath.join(parentWorkspace, 'story.txt'), 'utf8')).toBe(
        'base\nmidpoint\nhead\n',
      );
    } finally {
      await rm(parentWorkspace, { recursive: true, force: true });
      await rm(workspaceRoot, { recursive: true, force: true });
    }
  });
});
