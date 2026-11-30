/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Clickable identifiers in the WebUI, on a session a REAL agent ran
 * (specs/Clickable-Identifiers.md, CLK-AREQ1, CLK-AREQ4, CLK-AREQ9).
 *
 * The WebUI half of
 * `tests/e2e-tests/acp-client-runs-scenario/tests/clickable_identifiers_matrix.rs`
 * (`e2e_file_path_click_still_opens_on_every_surface`). That test runs a real
 * agent (Codex, in its native terminal UI, the LLM mocked through the LLM API
 * Proxy) through the scenario `tests/scenarios/clickable-identifiers/file-path.yaml`
 * under the production recorder, whose annotation stage marks the file the
 * agent cites. It then writes what the recording holds into a bundle (the path
 * is in `AH_CLK_RECORDED_SESSION`): every recorded session event (the agent's
 * messages and the stage's span batches, in recorded order, exactly as the
 * recorder wrote them) and the recorded PTY bytes. Without that variable this
 * spec has nothing to show: `playwright.config.ts` collects it only when the
 * variable is set, and the Rust test fails when it does not see both surfaces
 * pass.
 *
 * This spec hands the recording to the broker, the real `ah-rest-server`
 * binary of the WebUI E2E stack, through its mock control API (`push-events`,
 * `push-pty`), and the broker relays it to the browser over the real
 * `/events` SSE stream and terminal WebSocket, as it relays a live session.
 * Then it asserts, on each WebUI surface:
 *
 * - the activity timeline: the agent's message shows the cited path as a link
 *   (the WebUI recognizes nothing; the link exists only because the recorder
 *   wrote a span), the path that names no file is not a link, and a click
 *   opens the file in the files sidebar with its content; the path the
 *   agent's shell command printed is a link in that tool's output, and a
 *   click opens its file;
 * - the terminal panel: hovering the cited path on the agent's own screen
 *   offers to open it, the path that names no file offers nothing, and a click
 *   opens the file; the same for the path in the command's output.
 *
 * Stand-ins, and why each is needed:
 *
 * - The session itself is seeded into the broker's mock state rather than
 *   launched by it: the broker's task launch is not what is under test, and
 *   the events and bytes it relays are the ones the real recorder wrote.
 * - The REST routes the Task Details page reads besides the session's streams
 *   (capabilities, the task's session list, the session record, feedback,
 *   milestones, search status, diffs) are answered by `page.route`, as in the
 *   other Task Details specs, because the mock tenant does not carry them.
 * - `GET /files/*` and `GET /files/content/*`, the routes the WebUI opens a
 *   clicked file through, are answered from the real workspace the agent ran
 *   in, at the path the click asked for, so the content shown proves which
 *   file the click opened. The broker serves a file the session did not
 *   change from those same routes, described with status `unchanged`, but
 *   only for a session it launched into a workspace it holds; this session
 *   is seeded, so the broker has no workspace to read. The answer has the
 *   shape the broker gives for such a file (`status: 'unchanged'`).
 * - `POST /resolve-path` answers "no candidates" and is counted. The terminal
 *   panel still has matchers of its own that resolve hovered text through that
 *   endpoint; answering nothing means any link on the terminal is one the
 *   recorder's spans placed, which is what this test is about.
 */

import { expect, test, type Page, type TestInfo } from '@playwright/test';
import { appendFileSync, readFileSync } from 'node:fs';
import nodePath from 'node:path';
import { WebSocket } from 'ws';

import { MockServerClient, TestContext, getMockApiBaseUrl } from '../test-helpers/mock-server';

/** What `clickable_identifiers_matrix.rs` writes for this spec. */
interface RecordedSessionBundle {
  /** The workspace the agent ran in. */
  workspace: string;
  /** The recorded session events, as the recorder wrote them, in order. */
  events: unknown[];
  /** The recorded PTY stream: data (base64) and resizes, in order. */
  pty: Array<{ kind: 'data'; data: string } | { kind: 'resize'; cols: number; rows: number }>;
  /** The workspace-relative path the agent cites. */
  cited: string;
  /** Text of the cited file, shown once it is opened. */
  content: string;
  /** A path the agent cites that names no file. */
  missing: string;
  /** The workspace-relative path the agent's shell command printed (a tool result). */
  toolCited: string;
  /** Text of that file, shown once it is opened. */
  toolContent: string;
  /** Where each surface's outcome is appended, one JSON object per line. */
  results: string;
}

const bundlePath = process.env.AH_CLK_RECORDED_SESSION;
if (!bundlePath) {
  // The config collects this spec only when the variable is set.
  throw new Error(
    'AH_CLK_RECORDED_SESSION is unset: clickable_identifiers_matrix.rs records the session this spec shows',
  );
}
const bundle = JSON.parse(readFileSync(bundlePath, 'utf-8')) as RecordedSessionBundle;

/**
 * Bridge the browser's same-origin terminal WebSocket to the real broker's,
 * verbatim in both directions (the SSR dev proxy does not upgrade it; see
 * `session-viewer-m8-terminal.spec.ts`).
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
        /* the upstream is already gone */
      }
    });
  });
}

/** Requests the page made that this spec answers itself. */
interface Answered {
  /** Paths whose content was asked for. */
  contentPaths: string[];
  /** Tokens sent to `resolve-path`. */
  resolveTokens: string[];
}

/**
 * Seed the recorded session into the broker and answer the page's other REST
 * reads (see the header for each).
 */
async function showRecordedSession(
  page: Page,
  context: TestContext,
  recorded: RecordedSessionBundle,
  ids: { taskId: string; sessionId: string },
): Promise<Answered> {
  const { taskId, sessionId } = ids;
  const answered: Answered = { contentPaths: [], resolveTokens: [] };

  await context.setSessionsState([
    {
      id: sessionId,
      status: 'running',
      prompt: 'Where is the parser defined?',
      workspace: { snapshotProvider: 'git', mountPath: recorded.workspace },
    },
  ]);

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
            started_at: '2026-11-17T10:00:00Z',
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
        createdAt: '2026-11-17T10:00:00Z',
        prompt: 'Where is the parser defined?',
        vcs: {},
        runtime: { type: 'local' },
        agent: { type: 'codex', version: 'latest' },
        workspace: { snapshotProvider: 'git', mountPath: recorded.workspace },
        links: {
          self: `/api/v1/sessions/${sessionId}`,
          events: `/api/v1/sessions/${sessionId}/events`,
          logs: `/api/v1/sessions/${sessionId}/logs`,
        },
      }),
    }),
  );
  // File content, read from the workspace at the path the click asked for.
  await page.route(`**/api/v1/sessions/${sessionId}/files/**`, route => {
    const url = new URL(route.request().url());
    const marker = '/files/content/';
    const at = url.pathname.indexOf(marker);
    const rel = decodeURIComponent(
      at >= 0
        ? url.pathname.slice(at + marker.length)
        : url.pathname.slice(url.pathname.indexOf('/files/') + '/files/'.length),
    );
    const abs = nodePath.resolve(recorded.workspace, rel);
    if (!abs.startsWith(nodePath.resolve(recorded.workspace) + nodePath.sep)) {
      void route.fulfill({ status: 400, body: 'outside the workspace' });
      return;
    }
    let text: string;
    try {
      text = readFileSync(abs, 'utf-8');
    } catch {
      void route.fulfill({ status: 404, body: `no file ${rel}` });
      return;
    }
    if (at >= 0) {
      answered.contentPaths.push(rel);
      void route.fulfill({
        status: 200,
        headers: {
          'content-type': 'text/plain',
          'x-ah-snapshot-id': 'recorded',
          'content-length': String(Buffer.byteLength(text)),
        },
        body: text,
      });
      return;
    }
    void route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        path: rel,
        status: 'unchanged',
        binary: false,
        contentType: 'text/plain',
        sizeBytes: Buffer.byteLength(text),
        snapshot: { id: 'recorded' },
      }),
    });
  });
  await page.route('**/api/v1/sessions/*/resolve-path', async route => {
    const body = route.request().postDataJSON() as { token?: string } | null;
    answered.resolveTokens.push(String(body?.token ?? ''));
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ candidates: [], resolution: 'none' }),
    });
  });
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
  await bridgeTerminalWsToMock(page);

  // The recording, as the recorder wrote it: the terminal stream (so byte
  // offsets match the spans' `anchor_byte`), then the session events.
  for (const frame of recorded.pty) {
    if (frame.kind === 'resize') {
      await context.pushPty({ sessionId, kind: 'resize', cols: frame.cols, rows: frame.rows });
    } else {
      await context.pushPty({ sessionId, data: frame.data });
    }
  }
  await context.pushEvents(sessionId, recorded.events);

  await context.gotoWithMockData(page, `/tasks/${taskId}`, '[data-testid="task-details"]');
  return answered;
}

/** The opened-file sidebar shows the file at `path`, with `content`. */
async function expectFileOpen(page: Page, path: string, content: string): Promise<void> {
  const panel = page.getByTestId('opened-file-readonly');
  await expect(panel).toBeVisible({ timeout: 15_000 });
  await expect(panel).toHaveAttribute('data-file-path', path);
  await expect(page.getByTestId('opened-file-readonly-content')).toContainText(content);
}

/** The opened-file sidebar shows the cited file's content. */
async function expectCitedFileOpen(page: Page, recorded: RecordedSessionBundle): Promise<void> {
  await expectFileOpen(page, recorded.cited, recorded.content);
}

/**
 * The page coordinates of the cell holding character `offset` of `needle` on
 * the terminal row that contains it, read from xterm.js's DOM renderer.
 */
async function cellOf(page: Page, needle: string, offset = 0): Promise<{ x: number; y: number }> {
  return page.evaluate(
    ({ needle, offset }) => {
      const panel = document.querySelector('[data-testid="terminal-panel"]');
      const screen = panel?.querySelector<HTMLElement>('.xterm-screen');
      const rows = Array.from(panel?.querySelectorAll<HTMLElement>('.xterm-rows > div') ?? []);
      const cols = Number(
        document
          .querySelector('[data-testid="center-view-terminal"]')
          ?.getAttribute('data-terminal-grid-cols'),
      );
      if (!screen || rows.length === 0 || !(cols > 0)) throw new Error('no terminal grid');
      const row = rows.find(candidate => (candidate.textContent ?? '').includes(needle));
      if (!row) throw new Error(`no terminal row shows ${needle}`);
      const column = (row.textContent ?? '').indexOf(needle) + offset;
      const box = row.getBoundingClientRect();
      const cell = screen.getBoundingClientRect().width / cols;
      return { x: box.left + (column + 0.5) * cell, y: box.top + box.height / 2 };
    },
    { needle, offset },
  );
}

/** Move the pointer onto character `offset` of `needle` on the terminal. */
async function hover(page: Page, needle: string, offset = 0): Promise<void> {
  // Leave the row first, so xterm.js asks the link provider afresh.
  await page.mouse.move(1, 1);
  const point = await cellOf(page, needle, offset);
  await page.mouse.move(point.x, point.y, { steps: 3 });
}

/**
 * Append a test's outcome to the bundle's results file. Called from
 * `afterEach`, where the outcome is final.
 */
function report(recorded: RecordedSessionBundle, info: TestInfo): void {
  appendFileSync(
    recorded.results,
    `${JSON.stringify({
      surface: info.title,
      status: info.status,
      error: info.error?.message ?? null,
    })}\n`,
  );
}

test.describe('Clickable identifiers on a recorded real-agent session', () => {
  let client: MockServerClient;
  let context: TestContext | undefined;

  test.beforeAll(() => {
    client = new MockServerClient();
  });

  // Playwright requires the first hook argument to be an object pattern; this
  // hook uses no fixtures, only the test info.
  // eslint-disable-next-line no-empty-pattern
  test.afterEach(async ({}, info) => {
    await context?.cleanup();
    context = undefined;
    report(bundle, info);
  });

  test('webui_timeline_opens_the_cited_file', async ({ page }) => {
    const recorded = bundle;
    test.setTimeout(120_000);
    context = client.createTestContext('clk-timeline');
    const sessionId = `clk-timeline-${Date.now()}`;
    await showRecordedSession(page, context, recorded, { taskId: sessionId, sessionId });
    // A coding session opens on its terminal (specs/WebUI-PRD.md, "View
    // switch (Activity ⇄ Terminal, Coding Sessions)"); show the timeline.
    await page.getByTestId('center-view-tab-activity').click();

    // The cited path is a link in the agent's message: the WebUI recognizes
    // nothing, so the link is the recorder's span.
    const link = page.getByTestId('activity-file-link').filter({ hasText: recorded.cited }).first();
    await expect(link).toBeVisible({ timeout: 30_000 });
    await expect(link).toHaveText(recorded.cited);
    // The message is shown, and the path that names no file in it is plain.
    await expect(page.getByText(recorded.missing).first()).toBeVisible();
    await expect(
      page.getByTestId('activity-file-link').filter({ hasText: recorded.missing }),
    ).toHaveCount(0);

    await link.click();
    await expectCitedFileOpen(page, recorded);

    // The path in the shell command's output is a link in that tool's row.
    // Open every row that folds its content away, so the output is shown.
    const toolLink = page
      .getByTestId('activity-file-link')
      .filter({ hasText: recorded.toolCited })
      .first();
    for (let pass = 0; pass < 4 && (await toolLink.count()) === 0; pass++) {
      const closed = page.locator('[data-af-disclosure][aria-expanded="false"]');
      const count = await closed.count();
      for (let i = 0; i < count; i++) await closed.nth(0).click();
    }
    await expect(toolLink, `${recorded.toolCited} in the tool output is a link`).toBeVisible({
      timeout: 15_000,
    });
    await toolLink.click();
    await expectFileOpen(page, recorded.toolCited, recorded.toolContent);
  });

  test('webui_terminal_opens_the_cited_file', async ({ page }) => {
    const recorded = bundle;
    test.setTimeout(120_000);
    context = client.createTestContext('clk-terminal');
    const sessionId = `clk-terminal-${Date.now()}`;
    const answered = await showRecordedSession(page, context, recorded, {
      taskId: sessionId,
      sessionId,
    });

    await page.getByTestId('center-view-tab-terminal').click();
    const panel = page.getByTestId('terminal-panel');
    await expect(panel).toBeVisible({ timeout: 15_000 });
    await expect(panel.locator('.xterm-rows')).toContainText(recorded.cited, {
      timeout: 30_000,
    });

    const tooltip = page.locator('[data-testid="terminal-link-tooltip"]');
    // The path that names no file offers nothing.
    await hover(page, recorded.missing, 2);
    await page.waitForTimeout(500);
    await expect(tooltip, `${recorded.missing} is not a link`).toHaveCount(0);

    // The cited path offers to open the file; the click opens it.
    await hover(page, recorded.cited, 2);
    await expect(tooltip).toContainText(recorded.cited, { timeout: 15_000 });
    await page.mouse.down();
    await page.mouse.up();
    await expectCitedFileOpen(page, recorded);
    expect(answered.contentPaths).toContain(recorded.cited);

    // The path the shell command printed, on the agent's screen.
    await hover(page, recorded.toolCited, 2);
    await expect(tooltip).toContainText(recorded.toolCited, { timeout: 15_000 });
    await page.mouse.down();
    await page.mouse.up();
    await expectFileOpen(page, recorded.toolCited, recorded.toolContent);
    expect(answered.contentPaths).toContain(recorded.toolCited);
  });
});
