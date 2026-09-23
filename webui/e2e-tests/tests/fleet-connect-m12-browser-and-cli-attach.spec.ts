/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Fleet-Connect M12 — a browser and a CLI attached to ONE live session.
 *
 * The specs claim CLI and browser attachment cannot diverge, because they are
 * the same endpoint carrying the same frames. That claim is only testable by
 * attaching both AT ONCE to one session and comparing, which is what this
 * does: a real Chromium rendering the real xterm.js panel, and the real `ah`
 * binary running `ah session attach`, against one real `ah-rest-server`.
 *
 * The two speak different framings of the same session — the panel takes the
 * JSON envelope it has always used, the CLI asks for `framing=binary` — and
 * that difference is the point. Both must see the agent's output and both
 * must be able to type into it; if the server's two representations of the
 * same frames disagreed, one of these legs would go quiet.
 */

import { spawn, type ChildProcessWithoutNullStreams } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { expect, test, type Page } from '@playwright/test';
import { WebSocket } from 'ws';
import { MockServerClient, TestContext, getMockApiBaseUrl } from '../test-helpers/mock-server';

/**
 * Bridge the browser's same-origin terminal WebSocket to the real mock server.
 *
 * Identical in purpose to the M8 spec's bridge: the E2E dev proxy does not
 * reliably upgrade arbitrary WebSockets, so only the proxy is bypassed. The
 * server relay — the real `TaskSocketHub` fan-out and the real `InjectInput`
 * sink — is still what both legs of this test meet.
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
        /* ignore */
      }
    });
  });
}

/** The `ah` binary, in whichever target directory this checkout builds into. */
function ahBinary(): string {
  const repoRoot = path.resolve(__dirname, '..', '..', '..');
  const configured = process.env.CARGO_TARGET_DIR;
  const targetRoot = !configured
    ? path.join(repoRoot, 'target')
    : path.isAbsolute(configured)
      ? configured
      : path.join(repoRoot, configured);
  return path.join(targetRoot, 'debug', process.platform === 'win32' ? 'ah.exe' : 'ah');
}

/** `ah session attach`, with its output accumulating into a string. */
class CliAttachment {
  readonly child: ChildProcessWithoutNullStreams;
  private output = '';

  constructor(sessionId: string, home: string) {
    // `ah` reads and writes under HOME; pointing it at a directory that does
    // not exist makes it fail for a reason unrelated to what is being tested.
    fs.mkdirSync(home, { recursive: true });
    this.child = spawn(
      ahBinary(),
      ['session', 'attach', '--server', getMockApiBaseUrl(), sessionId],
      {
        env: {
          ...process.env,
          HOME: home,
          AH_HOME: home,
          // An empty runtime dir, so the CLI's local-session lookup genuinely
          // misses and it takes the server path this test is about.
          XDG_RUNTIME_DIR: home,
        },
        stdio: ['pipe', 'pipe', 'pipe'],
      },
    ) as ChildProcessWithoutNullStreams;
    this.child.stdout.on('data', (chunk: Buffer) => {
      this.output += chunk.toString('utf-8');
    });
  }

  seen(): string {
    return this.output;
  }

  type(text: string): void {
    this.child.stdin.write(text);
  }

  kill(): void {
    try {
      this.child.kill();
    } catch {
      /* already gone */
    }
  }
}

async function setupRunningSession(
  page: Page,
  context: TestContext,
  opts: { taskId: string; sessionId: string },
): Promise<void> {
  const { taskId, sessionId } = opts;

  await context.setSessionsState([{ id: sessionId, status: 'running', prompt: 'M12 attach' }]);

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
  await page.route(`**/api/v1/sessions/${sessionId}`, route =>
    route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({
        id: sessionId,
        status: 'running',
        createdAt: '2026-07-14T10:00:00Z',
        prompt: 'M12 attach',
        vcs: {},
        runtime: { type: 'local' },
        agent: { type: 'claude-code', version: 'latest' },
        workspace: { snapshotProvider: 'in_place', mountPath: '/work/project' },
        links: {
          self: `/api/v1/sessions/${sessionId}`,
          events: `/api/v1/sessions/${sessionId}/events`,
          logs: `/api/v1/sessions/${sessionId}/logs`,
        },
      }),
    }),
  );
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

/** Every byte the agent received, from every attachment, decoded. */
async function inputReceivedByAgent(context: TestContext, sessionId: string): Promise<string> {
  const frames = await context.getTerminalInput(sessionId);
  return frames
    .filter(f => f.kind === 'bytes' && typeof f.data === 'string')
    .map(f => Buffer.from(f.data as string, 'base64').toString('utf-8'))
    .join('');
}

test.describe('Fleet-Connect M12: one session, two attachments', () => {
  let client: MockServerClient;
  let context: TestContext;
  let cli: CliAttachment | undefined;

  test.beforeAll(() => {
    client = new MockServerClient();
  });

  test.beforeEach(() => {
    context = client.createTestContext('m12-attach');
  });

  test.afterEach(async () => {
    cli?.kill();
    cli = undefined;
    await context.cleanup();
  });

  test('e2e_webui_terminal_and_cli_attach_share_one_session', async ({ page }, testInfo) => {
    const taskId = 'task-m12-attach';
    const sessionId = `sess-m12-${Date.now()}`;
    const marker = `SHARED-OUTPUT-${Date.now()}`;

    await setupRunningSession(page, context, { taskId, sessionId });
    await bridgeTerminalWsToMock(page);

    await context.pushPty({ sessionId, kind: 'resize', cols: 80, rows: 24 });
    await context.pushPty({
      sessionId,
      data: Buffer.from(`${marker}\r\n`, 'utf-8').toString('base64'),
    });

    // --- The browser leg: the real panel, in a real browser. ---
    await context.gotoWithMockData(page, `/tasks/${taskId}`, '[data-testid="task-details"]');
    await page.getByTestId('center-view-tab-terminal').click();
    const panel = page.getByTestId('terminal-panel');
    await expect(panel).toBeVisible({ timeout: 15000 });
    await expect(panel).toContainText(marker, { timeout: 15000 });

    // --- The CLI leg: the real command, on the same session. ---
    cli = new CliAttachment(sessionId, testInfo.outputPath('cli-home'));
    await expect
      .poll(() => cli!.seen(), {
        timeout: 30000,
        message:
          'the CLI attachment must see the same session output the browser sees — ' +
          'one session, one set of frames',
      })
      .toContain(marker);

    // --- Both can type, and both reach the one agent. ---
    await panel.click();
    await page.keyboard.type('from-the-browser\r');
    await expect
      .poll(() => inputReceivedByAgent(context, sessionId), {
        timeout: 15000,
        message: "the browser's keystrokes must reach the agent",
      })
      .toContain('from-the-browser');

    cli.type('from-the-cli\r');
    await expect
      .poll(() => inputReceivedByAgent(context, sessionId), {
        timeout: 30000,
        message:
          "the CLI's keystrokes must reach the SAME agent — if only one " +
          'attachment could type, the two paths have diverged',
      })
      .toContain('from-the-cli');

    // Output produced after both are attached fans out to both, which is the
    // property a second attachment could quietly break by stealing the stream.
    const live = `LIVE-TO-BOTH-${Date.now()}`;
    await context.pushPty({
      sessionId,
      data: Buffer.from(`${live}\r\n`, 'utf-8').toString('base64'),
    });
    await expect(panel).toContainText(live, { timeout: 15000 });
    await expect
      .poll(() => cli!.seen(), {
        timeout: 30000,
        message: 'live output must fan out to the CLI attachment too',
      })
      .toContain(live);
  });
});
