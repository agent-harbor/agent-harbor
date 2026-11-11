/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `test_webui_terminal_sizes_to_the_smallest_active_viewer`
 * (specs/WebUI-Terminal-Size.md, TSIZE-AREQ4 and TSIZE-AREQ5; milestone M4 of
 * milestones/2026-11-05-WebUI-Terminal-Size.milestones.org).
 *
 * The operator's rule, tmux-like: the agent's PTY is as large as the smallest
 * *active* viewer, measured at a fixed font. Two real browser windows of
 * different sizes watch one real session:
 *
 * - with both shown, the PTY takes the smaller window's columns and the
 *   smaller window's rows (each dimension separately);
 * - when the smaller window's page is hidden (`visibilitychange`, as a
 *   background tab is), it stops counting and the PTY grows to the larger
 *   window's grid;
 * - shown again, it counts again and the PTY shrinks back.
 *
 * Nothing is mocked: a real workstation `ah daemon serve` with an isolated
 * `AH_HOME` launches a real session whose agent is a stand-in on a real PTY
 * under the real recorder; the stand-in writes its window size (the PTY's,
 * from `TIOCGWINSZ`) at start and on every `SIGWINCH`, which is the only
 * ground truth the test reads for the PTY. The browser's own grid is read from
 * the pane's `data-viewer-size`, the cols x rows each page reports
 * (TSIZE-AREQ2). The one emulated thing is the hidden page: headless Chromium
 * never backgrounds a page by itself, so the test sets the page's
 * `document.visibilityState` to `hidden` and fires `visibilitychange`, which
 * is exactly what a browser does when a tab goes to the background.
 */

import * as fs from 'node:fs';
import * as path from 'node:path';

import { expect, test, type Page } from '@playwright/test';

import {
  TestLog,
  ensure,
  removeRoot,
  startWorkstation,
  tempRoot,
  waitFor,
} from '../shf-m14/fleet-harness';

const READY = 'SIZE-PROBE-READY';

/** The stand-in agent: reports its PTY's size at start and on every resize. */
function standInAgent(sizes: string): string {
  return `#!/usr/bin/env python3
import os, signal, sys, tty
if len(sys.argv) > 1 and sys.argv[1] == '--version':
    print('1.0.0 (Claude Code)')
    sys.exit(0)
fd = os.open('/dev/tty', os.O_RDWR)
tty.setraw(fd)
def w(b):
    while b:
        b = b[os.write(fd, b):]
def report(*_):
    size = os.get_terminal_size(fd)
    with open('${sizes}', 'a') as log:
        log.write('%dx%d\\n' % (size.columns, size.lines))
    w(b'\\x1b[2J\\x1b[H${READY} %dx%d' % (size.columns, size.lines))
signal.signal(signal.SIGWINCH, report)
report()
while True:
    try:
        if not os.read(fd, 4096):
            break
    except InterruptedError:
        pass
`;
}

/** The last size the PTY was set to, from the stand-in's own log. */
function lastPtySize(sizes: string): string | undefined {
  if (!fs.existsSync(sizes)) return undefined;
  const lines = fs.readFileSync(sizes, 'utf8').trim().split('\n');
  return lines.at(-1) || undefined;
}

/** The grid a page reports as its viewer size, `COLSxROWS`. */
async function viewerSize(page: Page): Promise<{ cols: number; rows: number }> {
  const panel = page.locator('[data-testid="terminal-panel"]');
  await expect(panel).toHaveAttribute('data-viewer-size', /^\d+x\d+$/, { timeout: 60_000 });
  const text = (await panel.getAttribute('data-viewer-size')) ?? '';
  const [cols, rows] = text.split('x').map(Number);
  return { cols: cols!, rows: rows! };
}

/** Background or foreground the page, as a browser does for a tab. */
async function setHidden(page: Page, hidden: boolean): Promise<void> {
  await page.evaluate(value => {
    Object.defineProperty(document, 'visibilityState', {
      configurable: true,
      get: () => (value ? 'hidden' : 'visible'),
    });
    Object.defineProperty(document, 'hidden', { configurable: true, get: () => value });
    document.dispatchEvent(new Event('visibilitychange'));
  }, hidden);
}

test('test_webui_terminal_sizes_to_the_smallest_active_viewer', async ({ browser }) => {
  const log = new TestLog('test_webui_terminal_sizes_to_the_smallest_active_viewer', 'webui-term');
  const root = tempRoot('webui-term-size');
  const sizes = path.join(root, 'pty.sizes');
  const binDir = path.join(root, 'bin');
  fs.mkdirSync(binDir, { recursive: true });
  fs.writeFileSync(path.join(binDir, 'claude'), standInAgent(sizes), { mode: 0o755 });
  const procs: Array<{ stop: () => Promise<void> }> = [];
  const contexts: Array<{ close: () => Promise<void> }> = [];
  try {
    const workstation = await startWorkstation(root, undefined, log, {
      PATH: `${binDir}:${process.env.PATH ?? ''}`,
      AH_CLAUDE_BINARY: path.join(binDir, 'claude'),
      // `ah claude` requires a credential before it starts the agent; the
      // stand-in uses none. Not a key.
      ANTHROPIC_API_KEY: 'sk-ant-webui-term-stand-in-not-a-key',
    });
    procs.push(workstation.proc);

    const created = await fetch(`${workstation.restUrl}/api/v1/tasks`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        prompt: 'WebUI terminal size probe',
        repo: { mode: 'none' },
        runtime: { type: 'local' },
        agents: [{ type: 'claude', version: 'latest' }],
        output: { format: 'text', flavor: 'native' },
      }),
    });
    const createdBody = await created.text();
    log.record(`POST /api/v1/tasks: ${created.status} ${createdBody}`);
    ensure(created.ok, `the daemon creates the task (${created.status})`, log);
    const parsed = JSON.parse(createdBody) as { session_ids?: string[]; sessionIds?: string[] };
    const sessionId = (parsed.session_ids ?? parsed.sessionIds ?? [])[0];
    ensure(sessionId, 'the daemon names the session', log);
    await waitFor('the agent to report its first size', 120_000, log, async () =>
      lastPtySize(sizes),
    );

    // Two windows of clearly different sizes, each its own browser session.
    const open = async (width: number, height: number) => {
      const context = await browser.newContext({ viewport: { width, height } });
      contexts.push(context);
      const page = await context.newPage();
      page.on('pageerror', error => log.record(`pageerror (${width}x${height}): ${error}`));
      await page.goto(await workstation.loginUrl());
      await page.goto(`${workstation.restUrl}/tasks/${sessionId}`, {
        waitUntil: 'domcontentloaded',
      });
      await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
        timeout: 120_000,
      });
      await expect(page.locator('[data-testid="terminal-panel"] .xterm-rows')).toContainText(
        READY,
        { timeout: 120_000 },
      );
      return page;
    };
    const large = await open(1600, 1000);
    const small = await open(900, 640);
    const largeGrid = await viewerSize(large);
    const smallGrid = await viewerSize(small);
    log.record(`large reports ${JSON.stringify(largeGrid)}, small ${JSON.stringify(smallGrid)}`);
    ensure(
      smallGrid.cols < largeGrid.cols && smallGrid.rows < largeGrid.rows,
      'the two windows hold different grids',
      log,
    );

    const ptyBecomes = async (what: string, cols: number, rows: number) => {
      const expected = `${cols}x${rows}`;
      const reached = await waitFor(what, 30_000, log, async () =>
        lastPtySize(sizes) === expected ? expected : undefined,
      );
      log.record(`${what}: the PTY is ${reached}`);
    };

    // Both shown: the smaller of each dimension.
    await ptyBecomes(
      'both windows shown',
      Math.min(largeGrid.cols, smallGrid.cols),
      Math.min(largeGrid.rows, smallGrid.rows),
    );

    // The small window's page goes to the background: it no longer counts.
    await setHidden(small, true);
    await ptyBecomes('the small window hidden', largeGrid.cols, largeGrid.rows);

    // Back to the foreground: it counts again.
    await setHidden(small, false);
    await ptyBecomes('the small window shown again', smallGrid.cols, smallGrid.rows);

    // And the panels' font never changed: each page still reports its own grid.
    expect(await viewerSize(large)).toEqual(largeGrid);
    expect(await viewerSize(small)).toEqual(smallGrid);
    log.record('passed');
  } catch (error) {
    log.record(`FAILED: ${String(error)}`);
    throw new Error(`${String(error)}; ${log.context()}`);
  } finally {
    for (const context of contexts) {
      await context.close().catch(() => undefined);
    }
    for (const proc of procs.reverse()) {
      await proc.stop();
    }
    removeRoot(root);
  }
});
