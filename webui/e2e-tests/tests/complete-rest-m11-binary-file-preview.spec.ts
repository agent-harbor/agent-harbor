/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { expect, test, type Route } from '@playwright/test';
import { Buffer } from 'node:buffer';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import nodePath from 'node:path';
import { MockServerClient, TestContext, getMockApiBaseUrl } from '../test-helpers/mock-server';

const MOCK_API_BASE_URL = getMockApiBaseUrl();
const taskId = 'task-rest-m11-session-files';
const sessionId = 'rest-m11-session-files';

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
  const headers: Record<string, string> = {};
  const accept = request.headers()['accept'];
  const range = request.headers()['range'];
  if (accept) headers.Accept = accept;
  if (range) headers.Range = range;

  const response = await fetch(upstream, {
    method: request.method(),
    headers,
  });
  await route.fulfill({
    status: response.status,
    headers: Object.fromEntries(response.headers.entries()),
    body: Buffer.from(await response.arrayBuffer()),
  });
}

async function proxySessionDiffWithoutUsefulAggregate(route: Route) {
  const request = route.request();
  const url = new URL(request.url());
  if (url.pathname.includes('/diff/')) {
    await proxyToMockRest(route);
    return;
  }

  const upstream = `${MOCK_API_BASE_URL}${url.pathname}${url.search}`;
  const response = await fetch(upstream, {
    method: request.method(),
    headers: { Accept: request.headers()['accept'] ?? 'application/json' },
  });
  const text = await response.text();
  if (!response.ok) {
    await route.fulfill({
      status: response.status,
      headers: Object.fromEntries(response.headers.entries()),
      body: text,
    });
    return;
  }

  const body = JSON.parse(text) as Record<string, unknown>;
  body.diff =
    'diff --git a/full-blob-only.txt b/full-blob-only.txt\n' +
    '@@ -0,0 +1 @@\n' +
    '+SHOULD_NOT_RENDER_FROM_FULL_DIFF\n';
  await route.fulfill({
    status: 200,
    contentType: 'application/json',
    body: JSON.stringify(body),
  });
}

async function writeWorkspaceFile(
  workspace: string,
  relativePath: string,
  content: string | Uint8Array,
) {
  const filePath = nodePath.join(workspace, relativePath);
  await mkdir(nodePath.dirname(filePath), { recursive: true });
  await writeFile(filePath, content);
}

async function createSessionSnapshotState(root: string) {
  const workspace = nodePath.join(root, sessionId);
  await mkdir(workspace, { recursive: true });
  await writeWorkspaceFile(workspace, 'docs/readme.txt', 'base\n');

  const base = await postApi<SnapshotResponse>('/snapshots', {
    workspacePath: workspace,
    sessionId,
    name: 'm11-browser-base',
  });
  const branch = await postApi<BranchResponse>('/branches', {
    fromSnapshot: base.id,
    sessionId,
    name: 'm11-browser-head',
  });

  await writeWorkspaceFile(
    workspace,
    'docs/readme.txt',
    'base\nvisible-through-per-file-diff\npreview text from selected snapshot\n',
  );
  await writeWorkspaceFile(
    workspace,
    'assets/blob.bin',
    new Uint8Array([0, 159, 146, 150, 255, 10]),
  );
  const head = await postApi<SnapshotResponse>('/snapshots', {
    workspacePath: workspace,
    sessionId,
    branchId: branch.id,
    name: 'm11-browser-head-snapshot',
  });

  await writeWorkspaceFile(workspace, 'docs/readme.txt', 'LIVE WORKSPACE MUST NOT LEAK\n');
  return { workspace, base, branch, head };
}

function sessionBody(
  prompt: string,
  workspacePath: string,
  base: SnapshotResponse,
  head: SnapshotResponse,
) {
  return {
    id: sessionId,
    status: 'completed',
    createdAt: '2026-05-13T10:00:00Z',
    startedAt: '2026-05-13T10:00:00Z',
    endedAt: '2026-05-13T10:05:00Z',
    prompt,
    task: { prompt, attachments: {}, labels: {} },
    workspace: { snapshotProvider: 'agentharborfs', mountPath: workspacePath },
    vcs: { repo_url: 'https://github.com/acme/project', branch: 'rest-m11' },
    runtime: { type: 'local' },
    agent: { type: 'claude-code', version: 'latest' },
    baseSnapshot: { kind: 'snapshot', id: base.id, contentId: base.contentId },
    headSnapshot: { kind: 'snapshot', id: head.id, contentId: head.contentId },
    links: {
      self: `/api/v1/sessions/${sessionId}`,
      events: `/api/v1/sessions/${sessionId}/events`,
      logs: `/api/v1/sessions/${sessionId}/logs`,
    },
    recent_events: [],
  };
}

test.describe('Complete REST M11 Session File Browsing', () => {
  test('e2e_complete_rest_m11_binary_file_preview', async ({ page }) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('complete-rest-m11-binary-file-preview');
    const defaultContext = new TestContext(MOCK_API_BASE_URL, 'default');
    const seenRequests: string[] = [];
    const workspaceRoot = await mkdtemp(nodePath.join(tmpdir(), 'ah-rest-m11-e2e-'));
    const prompt = 'Complete REST M11 browser file preview';

    const snapshotState = await createSessionSnapshotState(workspaceRoot);
    const sessions = [
      {
        id: sessionId,
        role: 'implementation',
        status: 'completed',
        prompt,
        startedAt: '2026-05-13T10:00:00Z',
        endedAt: '2026-05-13T10:05:00Z',
        workspace: { snapshotProvider: 'agentharborfs', mountPath: snapshotState.workspace },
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
          total: 1,
          sessions,
        }),
      });
    });
    await page.route(`**/api/v1/sessions/${sessionId}`, async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(
          sessionBody(prompt, snapshotState.workspace, snapshotState.base, snapshotState.head),
        ),
      });
    });
    await page.route(`**/api/v1/sessions/${sessionId}/events`, async route => {
      await route.fulfill({
        status: 200,
        headers: { 'Content-Type': 'text/event-stream' },
        body: '',
      });
    });
    await page.route('**/api/v1/branches?**', proxyToMockRest);
    await page.route('**/api/v1/sessions/*/files**', proxyToMockRest);
    await page.route('**/api/v1/sessions/*/diff**', proxySessionDiffWithoutUsefulAggregate);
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
      await context.gotoWithMockData(page, `/tasks/${taskId}`, '[data-testid="task-details"]');

      await expect(page.getByText('docs/readme.txt').first()).toBeVisible();
      await expect(page.getByText('assets/blob.bin').first()).toBeVisible();
      await expect(page.getByText('visible-through-per-file-diff').first()).toBeVisible();
      await expect(page.getByText('SHOULD_NOT_RENDER_FROM_FULL_DIFF')).toHaveCount(0);
      await expect(page.getByText('LIVE WORKSPACE MUST NOT LEAK')).toHaveCount(0);

      await page.getByTestId('load-full-file-docs-readme-txt').click();
      const textPreview = page.getByTestId('file-preview-docs-readme-txt');
      await expect(textPreview.getByTestId('file-preview-content-type')).toContainText(
        'text/plain',
      );
      await expect(textPreview.getByTestId('file-preview-kind')).toHaveText('text');
      await expect(textPreview.getByTestId('file-preview-range')).toContainText('bytes 0-');
      await expect(textPreview.getByTestId('file-preview-text')).toContainText(
        'preview text from selected snapshot',
      );
      await expect(textPreview.getByText('LIVE WORKSPACE MUST NOT LEAK')).toHaveCount(0);

      await page.getByTestId('load-full-file-assets-blob-bin').click();
      const binaryPreview = page.getByTestId('file-preview-assets-blob-bin');
      await expect(binaryPreview.getByTestId('file-preview-content-type')).toHaveText(
        'application/octet-stream',
      );
      await expect(binaryPreview.getByTestId('file-preview-kind')).toHaveText('binary');
      await expect(binaryPreview.getByTestId('file-preview-binary')).toContainText(
        '6 bytes loaded from snapshot',
      );

      const safeErrors = await page.evaluate(async id => {
        const missing = await fetch(`/api/v1/sessions/${id}/files/content/missing.bin`);
        const traversal = await fetch(`/api/v1/sessions/${id}/files/content/%2e%2e%2Fsecret.txt`);
        return {
          missingStatus: missing.status,
          traversalStatus: traversal.status,
          missingText: await missing.text(),
          traversalText: await traversal.text(),
        };
      }, sessionId);
      expect(safeErrors.missingStatus).toBe(404);
      expect(safeErrors.traversalStatus).toBe(400);
      expect(safeErrors.missingText).not.toContain(workspaceRoot);
      expect(safeErrors.traversalText).not.toContain(workspaceRoot);

      expect(
        seenRequests.some(url =>
          url.includes(`/api/v1/sessions/${sessionId}/diff/docs/readme.txt`),
        ),
      ).toBe(true);
      expect(
        seenRequests.some(url =>
          url.includes(`/api/v1/sessions/${sessionId}/diff/assets/blob.bin`),
        ),
      ).toBe(true);
      expect(
        seenRequests.some(url =>
          url.includes(`/api/v1/sessions/${sessionId}/files/docs/readme.txt`),
        ),
      ).toBe(true);
      expect(
        seenRequests.some(url =>
          url.includes(`/api/v1/sessions/${sessionId}/files/content/docs/readme.txt`),
        ),
      ).toBe(true);
      expect(
        seenRequests.some(url =>
          url.includes(`/api/v1/sessions/${sessionId}/files/content/assets/blob.bin`),
        ),
      ).toBe(true);
      expect(seenRequests.some(url => url.includes(`/api/v1/tasks/${taskId}/diff`))).toBe(false);
    } finally {
      await context.cleanup();
      await defaultContext.cleanup();
      await rm(workspaceRoot, { recursive: true, force: true });
    }
  });
});
