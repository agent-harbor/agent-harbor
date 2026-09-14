/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { expect, test, type Locator, type Route } from '@playwright/test';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import nodePath from 'node:path';
import { MockServerClient, TestContext, getMockApiBaseUrl } from '../test-helpers/mock-server';

const MOCK_API_BASE_URL = getMockApiBaseUrl();
const taskId = 'task-rest-m9-snapshot-diff';
const sessionA = 'rest-m9-session-a';
const sessionB = 'rest-m9-session-b';

type SnapshotResponse = { id: string; contentId: string };
type BranchResponse = { id: string; name?: string };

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

async function selectAndNotify(locator: Locator, value: string) {
  await locator.selectOption(value);
  await locator.dispatchEvent('input');
  await locator.dispatchEvent('change');
}

async function createSnapshotBranch(
  root: string,
  sessionId: string,
  branchName: string,
  filePath: string,
  marker: string,
) {
  const workspace = nodePath.join(root, `${sessionId}-${branchName}`);
  await mkdir(workspace, { recursive: true });
  await writeWorkspaceFile(workspace, filePath, 'base\n');

  const base = await postApi<SnapshotResponse>('/snapshots', {
    workspacePath: workspace,
    sessionId,
    name: `${branchName}-base`,
  });
  const branch = await postApi<BranchResponse>('/branches', {
    fromSnapshot: base.id,
    sessionId,
    name: branchName,
  });

  await writeWorkspaceFile(workspace, filePath, `base\n${marker}\n`);
  const head = await postApi<SnapshotResponse>('/snapshots', {
    workspacePath: workspace,
    sessionId,
    branchId: branch.id,
    name: `${branchName}-head`,
  });

  await writeWorkspaceFile(workspace, filePath, 'base\nLIVE WORKSPACE MUST NOT LEAK\n');

  return { base, branch, head, workspace };
}

function sessionBody(id: string, prompt: string, branch: string, workspacePath: string) {
  return {
    id,
    status: 'completed',
    createdAt: '2026-05-13T10:00:00Z',
    startedAt: '2026-05-13T10:00:00Z',
    endedAt: '2026-05-13T10:05:00Z',
    prompt,
    task: { prompt, attachments: {}, labels: {} },
    workspace: { snapshotProvider: 'agentharborfs', mountPath: workspacePath },
    vcs: { repo_url: 'https://github.com/acme/project', branch },
    runtime: { type: 'local' },
    agent: { type: 'claude-code', version: 'latest' },
    links: {
      self: `/api/v1/sessions/${id}`,
      events: `/api/v1/sessions/${id}/events`,
      logs: `/api/v1/sessions/${id}/logs`,
    },
    recent_events: [],
  };
}

test.describe('Complete REST M9 Task Details Snapshot Diff', () => {
  test('e2e_complete_rest_m9_task_details_snapshot_diff', async ({ page }) => {
    // This spec is often the first consumer of the task-details route in a full
    // run. Cold SSR compilation plus gotoWithMockData's recovery navigation can
    // exceed Playwright's 30s default before the functional assertions begin.
    test.setTimeout(90_000);

    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('complete-rest-m9-task-details-snapshot-diff');
    const defaultContext = new TestContext(MOCK_API_BASE_URL, 'default');
    const seenRequests: string[] = [];
    const workspaceRoot = await mkdtemp(nodePath.join(tmpdir(), 'ah-rest-m9-e2e-'));

    const branchAState = await createSnapshotBranch(
      workspaceRoot,
      sessionA,
      'branch-a',
      'branch-a.txt',
      'branch-a-snapshot',
    );
    const sessionAState = await createSnapshotBranch(
      workspaceRoot,
      sessionA,
      'session-a-head',
      'session-a.txt',
      'session-a-snapshot',
    );
    const branchBState = await createSnapshotBranch(
      workspaceRoot,
      sessionB,
      'branch-b',
      'branch-b.txt',
      'branch-b-snapshot',
    );
    const sessionBState = await createSnapshotBranch(
      workspaceRoot,
      sessionB,
      'session-b-head',
      'session-b.txt',
      'session-b-snapshot',
    );

    const sessions = [
      {
        id: 'rest-m9-manager',
        status: 'completed',
        prompt: 'Manage REST M9',
        startedAt: '2026-05-13T09:59:00Z',
        endedAt: '2026-05-13T10:00:00Z',
      },
      {
        id: sessionA,
        status: 'completed',
        prompt: 'Implement REST M9 path A',
        startedAt: '2026-05-13T10:01:00Z',
        endedAt: '2026-05-13T10:06:00Z',
        parentSessionIds: ['rest-m9-manager'],
        workspace: { snapshotProvider: 'agentharborfs', mountPath: sessionAState.workspace },
      },
      {
        id: sessionB,
        status: 'completed',
        prompt: 'Implement REST M9 path B',
        startedAt: '2026-05-13T10:02:00Z',
        endedAt: '2026-05-13T10:08:00Z',
        parentSessionIds: ['rest-m9-manager'],
        workspace: { snapshotProvider: 'agentharborfs', mountPath: sessionBState.workspace },
      },
    ];

    await context.setSessionsState(sessions);
    await defaultContext.setSessionsState(sessions);

    page.on('request', request => {
      const url = request.url();
      if (url.includes('/api/v1/')) {
        seenRequests.push(url);
      }
    });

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
          total: 3,
          sessions: [
            {
              id: 'rest-m9-manager',
              role: 'manager',
              status: 'completed',
              started_at: '2026-05-13T09:59:00Z',
              ended_at: '2026-05-13T10:00:00Z',
            },
            {
              id: sessionA,
              role: 'implementation',
              status: 'completed',
              started_at: '2026-05-13T10:01:00Z',
              ended_at: '2026-05-13T10:06:00Z',
              parentSessionIds: ['rest-m9-manager'],
            },
            {
              id: sessionB,
              role: 'reviewer',
              status: 'completed',
              started_at: '2026-05-13T10:02:00Z',
              ended_at: '2026-05-13T10:08:00Z',
              parentSessionIds: ['rest-m9-manager'],
            },
          ],
        }),
      });
    });

    await page.route(`**/api/v1/sessions/${sessionA}`, async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(
          sessionBody(sessionA, 'Implement REST M9 path A', 'rest-m9-a', sessionAState.workspace),
        ),
      });
    });
    await page.route(`**/api/v1/sessions/${sessionB}`, async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(
          sessionBody(sessionB, 'Implement REST M9 path B', 'rest-m9-b', sessionBState.workspace),
        ),
      });
    });
    for (const id of [sessionA, sessionB]) {
      await page.route(`**/api/v1/sessions/${id}/events`, async route => {
        await route.fulfill({
          status: 200,
          headers: { 'Content-Type': 'text/event-stream' },
          body: '',
        });
      });
    }
    await page.route('**/api/v1/branches?**', proxyToMockRest);
    await page.route('**/api/v1/sessions/*/diff', proxyToMockRest);
    await page.route('**/api/v1/branches/*/diff', proxyToMockRest);

    await page.route(`**/api/v1/tasks/${taskId}/diff**`, route => {
      throw new Error(`Task Details must not use legacy task diff: ${route.request().url()}`);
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
      const clientReady = page.waitForResponse(response =>
        response.url().includes('/api/v1/platform/capabilities'),
      );
      await context.gotoWithMockData(page, `/tasks/${taskId}`, '[data-testid="task-details"]');
      await clientReady;

      const sessionSelector = page.getByTestId('task-details-session-selector');
      await expect(sessionSelector).toBeVisible();
      if ((await sessionSelector.inputValue()) !== sessionB) {
        await selectAndNotify(sessionSelector, sessionB);
      }

      // The selector is populated by a separate branches request after route
      // hydration, which can trail the task shell under full-suite load.
      await expect(page.getByTestId('task-details-branch-selector')).toContainText('branch-b', {
        timeout: 15_000,
      });

      const branchBDiff = page.waitForResponse(response =>
        response.url().includes(`/api/v1/branches/${branchBState.branch.id}/diff`),
      );
      await selectAndNotify(
        page.getByTestId('task-details-branch-selector'),
        branchBState.branch.id,
      );
      await branchBDiff;
      await expect(page.getByText('branch-b.txt').first()).toBeVisible();
      await expect(page.getByText('branch-b-snapshot')).toBeVisible();
      await expect(page.getByText('session-b-snapshot')).toHaveCount(0);
      await expect(page.getByText('LIVE WORKSPACE MUST NOT LEAK')).toHaveCount(0);

      const sessionBDiff = page.waitForResponse(response =>
        response.url().includes(`/api/v1/sessions/${sessionB}/diff`),
      );
      await selectAndNotify(page.getByTestId('task-details-branch-selector'), '');
      await sessionBDiff;
      await expect(page.getByText('session-b.txt').first()).toBeVisible();
      await expect(page.getByText('session-b-snapshot')).toBeVisible();

      const sessionADiff = page.waitForResponse(response =>
        response.url().includes(`/api/v1/sessions/${sessionA}/diff`),
      );
      await selectAndNotify(page.getByTestId('task-details-session-selector'), sessionA);
      await sessionADiff;
      await expect(page.getByText('session-a.txt').first()).toBeVisible();
      await expect(page.getByText('session-a-snapshot')).toBeVisible();
      // Same trailing-branches-request race as the `branch-b` assertion above:
      // switching sessions repopulates the branch selector via a separate
      // request, so it needs the same explicit allowance under full-suite load.
      await expect(page.getByTestId('task-details-branch-selector')).toContainText('branch-a', {
        timeout: 15_000,
      });

      const branchADiff = page.waitForResponse(response =>
        response.url().includes(`/api/v1/branches/${branchAState.branch.id}/diff`),
      );
      await selectAndNotify(
        page.getByTestId('task-details-branch-selector'),
        branchAState.branch.id,
      );
      await branchADiff;
      await expect(page.getByText('branch-a.txt').first()).toBeVisible();
      await expect(page.getByText('branch-a-snapshot')).toBeVisible();

      const sessionADiffAgain = page.waitForResponse(response =>
        response.url().includes(`/api/v1/sessions/${sessionA}/diff`),
      );
      await selectAndNotify(page.getByTestId('task-details-branch-selector'), '');
      await sessionADiffAgain;
      await expect(page.getByText('session-a.txt').first()).toBeVisible();
      await expect(page.getByText('session-a-snapshot')).toBeVisible();
      await expect(page.getByText('LIVE WORKSPACE MUST NOT LEAK')).toHaveCount(0);

      expect(seenRequests.some(url => url.includes(`/api/v1/tasks/${taskId}/diff`))).toBe(false);
      expect(seenRequests.some(url => url.includes(`/api/v1/sessions/${sessionA}/diff`))).toBe(
        true,
      );
      expect(seenRequests.some(url => url.includes(`/api/v1/sessions/${sessionB}/diff`))).toBe(
        true,
      );
      expect(
        seenRequests.some(url => url.includes(`/api/v1/branches/${branchAState.branch.id}/diff`)),
      ).toBe(true);
      expect(
        seenRequests.some(url => url.includes(`/api/v1/branches/${branchBState.branch.id}/diff`)),
      ).toBe(true);
    } finally {
      await context.cleanup();
      await defaultContext.cleanup();
      await rm(workspaceRoot, { recursive: true, force: true });
    }
  });
});
