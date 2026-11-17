/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session-Viewer-UI-Extensions M6 — click-to-open-file in the WebUI diff
 * sidebar (Playwright E2E).
 *
 * These tests exercise the REAL chain end-to-end: the Rust mock (the real
 * `ah-rest-server` binary) runs the recorder's REAL annotation stage
 * (`ah_recorder::annotation_stage`) over the agent's thought text and pushes a
 * genuine `SessionEvent::LinkSpans` onto the session's `/events` SSE stream
 * (`context.emitLinkSpans`, no hand-authored spans). The WebUI receives that
 * server-produced source map over the real EventSource/SSE parse path,
 * linkifies the cited path in the activity timeline, and — on click — opens the
 * file in the files sidebar.
 *
 * See specs/Clickable-Identifiers.md and
 * milestones/Session-Viewer-UI-Extensions.milestones.org (M6).
 */

import { expect, test, type Page } from '@playwright/test';
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import nodePath from 'node:path';
import { MockServerClient, TestContext } from '../test-helpers/mock-server';
import { ScenarioTimingValidator } from '../test-helpers/scenario-timing';

const FILE_CONTENT = 'pub fn foo() -> u32 {\n    42\n}\n';

/**
 * Create a real workspace directory containing `src/foo.rs` — the resolver
 * indexes this to resolve the cited path to a real target.
 */
async function makeWorkspace(): Promise<string> {
  const dir = await mkdtemp(nodePath.join(tmpdir(), 'm6-click-open-'));
  await mkdir(nodePath.join(dir, 'src'), { recursive: true });
  await writeFile(nodePath.join(dir, 'src', 'foo.rs'), FILE_CONTENT, 'utf-8');
  return dir;
}

/**
 * Stub the common Task Details endpoints and seed a single running session whose
 * `recent_events` carry the agent thought (the text the link spans index into).
 * Leaves `/events` UNSTUBBED so the real mock streams the server-produced
 * `link_spans`.
 */
async function setupSession(
  page: Page,
  context: TestContext,
  opts: { taskId: string; sessionId: string; workspaceDir: string; thought: string },
): Promise<void> {
  const { taskId, sessionId, workspaceDir, thought } = opts;

  await context.setSessionsState([
    {
      id: sessionId,
      status: 'running',
      prompt: 'M6 click-to-open',
      workspace: { snapshotProvider: 'git', mountPath: workspaceDir },
    },
  ]);

  const thinkingEvent = {
    type: 'thinking',
    sessionId,
    ts: '2026-07-14T10:00:00Z',
    thought,
  };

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
  const sessionBody = {
    id: sessionId,
    status: 'running',
    createdAt: '2026-07-14T10:00:00Z',
    prompt: 'M6 click-to-open',
    vcs: { repo_url: 'https://github.com/acme/project', branch: 'm6' },
    runtime: { type: 'local' },
    agent: { type: 'claude-code', version: 'latest' },
    workspace: { snapshotProvider: 'git', mountPath: workspaceDir },
    links: {
      self: `/api/v1/sessions/${sessionId}`,
      events: `/api/v1/sessions/${sessionId}/events`,
      logs: `/api/v1/sessions/${sessionId}/logs`,
    },
    recent_events: [thinkingEvent],
  };
  await page.route(`**/api/v1/sessions/${sessionId}`, route =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify(sessionBody),
    }),
  );
  // Read-only file content for the click-to-open sidebar view.
  await page.route(`**/api/v1/sessions/${sessionId}/files/**`, route => {
    const url = route.request().url();
    if (url.includes('/files/content/')) {
      route.fulfill({
        status: 200,
        headers: {
          'content-type': 'text/x-rust',
          'x-ah-snapshot-id': 'snap-1',
          'content-length': String(FILE_CONTENT.length),
        },
        body: FILE_CONTENT,
      });
      return;
    }
    // File metadata.
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        path: 'src/foo.rs',
        binary: false,
        contentType: 'text/x-rust',
        sizeBytes: FILE_CONTENT.length,
        snapshot: { id: 'snap-1' },
      }),
    });
  });
  // Empty modified-files / diff surfaces (unmodified target → read-only).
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

/**
 * Drive the full click-to-open flow: render the thought, wait for the
 * server-produced link, click it, and assert the file opens read-only in the
 * sidebar.
 */
async function assertClickOpensFile(
  page: Page,
  context: TestContext,
  opts: { taskId: string; sessionId: string; workspaceDir: string; thought: string },
): Promise<void> {
  await setupSession(page, context, opts);

  // Run the REAL resolver server-side and push a genuine link_spans event onto
  // the session's /events stream. Assert the resolver actually produced a span.
  const emitted = await context.emitLinkSpans({
    sessionId: opts.sessionId,
    workspaceDir: opts.workspaceDir,
    text: opts.thought,
    modifiedPaths: [],
  });
  expect(emitted.spans_emitted).toBeGreaterThan(0);
  expect(emitted.targets).toContain('src/foo.rs');

  await context.gotoWithMockData(page, `/tasks/${opts.taskId}`, '[data-testid="task-details"]');
  // A coding session opens on its terminal (specs/WebUI-PRD.md, "View switch
  // (Activity ⇄ Terminal, Coding Sessions)"); the thought is on the Activity
  // timeline, so show it as a user would.
  await page.getByTestId('center-view-tab-activity').click();

  // The thought renders, and the server-produced span turns the cited path into
  // a link (linkification of a real LinkSpans event that reached the browser).
  const link = page.getByTestId('activity-file-link').first();
  await expect(link).toBeVisible({ timeout: 15000 });
  await expect(link).toHaveText('src/foo.rs');

  await link.click();

  // The file opens read-only in the files sidebar.
  const panel = page.getByTestId('opened-file-readonly');
  await expect(panel).toBeVisible({ timeout: 10000 });
  await expect(panel).toHaveAttribute('data-file-path', 'src/foo.rs');
  await expect(page.getByTestId('opened-file-readonly-content')).toContainText('pub fn foo()');
}

test.describe('M6 WebUI click-to-open-file', () => {
  let client: MockServerClient;
  let context: TestContext;
  const workspaces: string[] = [];

  test.beforeAll(() => {
    client = new MockServerClient();
  });

  test.afterEach(async () => {
    await context?.cleanup();
    await Promise.all(workspaces.splice(0).map(dir => rm(dir, { recursive: true, force: true })));
  });

  test('e2e_webui_click_path_opens_file_in_sidebar', async ({ page }) => {
    // Cold SSR compile + first Chromium navigation + real SSE catch-up can
    // exceed the 30s default on the first spec to run.
    test.setTimeout(90_000);
    context = await client.createTestContext('m6-click-open');
    const workspaceDir = await makeWorkspace();
    workspaces.push(workspaceDir);

    await assertClickOpensFile(page, context, {
      taskId: 'm6-click-open-session',
      sessionId: 'm6-click-open-session',
      workspaceDir,
      thought: 'Edited src/foo.rs during this pass.',
    });
  });

  test('e2e_click_to_open_parity_same_scenario_tui_and_webui', async ({ page }) => {
    test.setTimeout(90_000);
    context = await client.createTestContext('m6-parity');
    const workspaceDir = await makeWorkspace();
    workspaces.push(workspaceDir);

    // Reuse the SAME scenario file that describes the cross-surface click-to-open
    // input (the TUI click-to-open E2E, crates/ah-tui/tests/e2e_click_to_open.rs,
    // cites a workspace file the same way). The WebUI is driven from the
    // scenario's think text, asserting a file-path click opens the file here too.
    const scenarioPath = nodePath.resolve(
      __dirname,
      '../../../tests/scenarios/webui/click-to-open.yaml',
    );
    const validator = new ScenarioTimingValidator();
    validator.loadScenario(scenarioPath);
    const events = validator.getExpectedEvents();
    const think = events.find(e => e.type === 'thinking');
    expect(think, 'scenario has a think step').toBeTruthy();
    const thought = String(think!.data.thought);
    expect(thought).toContain('src/foo.rs');

    await assertClickOpensFile(page, context, {
      taskId: 'm6-parity-session',
      sessionId: 'm6-parity-session',
      workspaceDir,
      thought,
    });
  });
});
