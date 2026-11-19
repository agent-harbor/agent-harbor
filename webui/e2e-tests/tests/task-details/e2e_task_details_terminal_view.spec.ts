/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Terminal view of the task details page against a real session
 * (specs/WebUI-Task-Details-Page.md):
 *
 * - TDP-AREQ4: with the Instructions Card gone, the terminal takes the freed
 *   height, so its bottom edge reaches the footer's top edge.
 * - TDP-AREQ11: switching between Activity and Terminal is a visibility swap.
 *   The terminal keeps its DOM node, its xterm instance and its one WebSocket;
 *   switching creates no connection.
 *
 * Everything is real, as in `e2e_task_details_terminal_sidebars.spec.ts`: a
 * workstation `ah daemon serve` with an isolated `AH_HOME` launches a real
 * session whose agent is a stand-in full-screen TUI on a real PTY, and the
 * browser is a real headless Chromium on the WebUI the daemon serves. The
 * WebSocket constructor is wrapped before the page loads, so a connection is
 * counted when it is made.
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
} from '../../shf-m14/fleet-harness';

const LAST_ROW = 'TERMINAL-VIEW-LAST-ROW';

/** A stand-in full-screen agent that marks the last row of its screen and then waits. */
function standInAgent(progress: string): string {
  return `#!/usr/bin/env python3
import os, sys, tty
if len(sys.argv) > 1 and sys.argv[1] == '--version':
    print('1.0.0 (Claude Code)')
    sys.exit(0)
fd = os.open('/dev/tty', os.O_RDWR)
tty.setraw(fd)
rows = os.get_terminal_size(fd)[1]
def w(b):
    while b:
        b = b[os.write(fd, b):]
w(b'\\x1b[?1049h\\x1b[2J\\x1b[1;1HTERMINAL-VIEW-FIRST-ROW')
w(('\\x1b[%d;1H${LAST_ROW}' % rows).encode())
open('${progress}', 'w').write('drawn\\n')
while True:
    if not os.read(fd, 4096):
        break
`;
}

/** Starts a real session and opens its task page, counting terminal WebSockets from the first load. */
async function openSession(
  page: Page,
  name: string,
): Promise<{ stop: () => Promise<void>; log: TestLog }> {
  const log = new TestLog(name, 'task-details');
  const root = tempRoot('task-details-terminal-view');
  const progress = path.join(root, 'agent.progress');
  const binDir = path.join(root, 'bin');
  fs.mkdirSync(binDir, { recursive: true });
  fs.writeFileSync(path.join(binDir, 'claude'), standInAgent(progress), { mode: 0o755 });
  const workstation = await startWorkstation(root, undefined, log, {
    PATH: `${binDir}:${process.env.PATH ?? ''}`,
    AH_CLAUDE_BINARY: path.join(binDir, 'claude'),
    ANTHROPIC_API_KEY: 'sk-ant-task-details-stand-in-not-a-key',
  });
  const created = await fetch(`${workstation.restUrl}/api/v1/tasks`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      prompt: 'Task details terminal view probe',
      repo: { mode: 'none' },
      runtime: { type: 'local' },
      agents: [{ type: 'claude', version: 'latest' }],
      output: { format: 'text', flavor: 'native' },
    }),
  });
  ensure(created.ok, `the daemon creates the task (${created.status})`, log);
  const parsed = (await created.json()) as { session_ids?: string[]; sessionIds?: string[] };
  const sessionId = (parsed.session_ids ?? parsed.sessionIds ?? [])[0];
  ensure(sessionId, 'the daemon names the session', log);
  await waitFor('the agent to draw its screen', 120_000, log, async () =>
    fs.existsSync(progress) ? true : undefined,
  );

  // Count every WebSocket made to a terminal URL, when it is made.
  await page.addInitScript(() => {
    const w = window as unknown as { __terminalSockets: string[] };
    w.__terminalSockets = [];
    const RealWebSocket = window.WebSocket;
    window.WebSocket = class extends RealWebSocket {
      constructor(url: string | URL, protocols?: string | string[]) {
        if (String(url).includes('/terminal')) w.__terminalSockets.push(String(url));
        super(url, protocols);
      }
    } as typeof WebSocket;
  });
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto(await workstation.loginUrl());
  await page.goto(`${workstation.restUrl}/tasks/${sessionId}`, { waitUntil: 'domcontentloaded' });
  await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', { timeout: 120_000 });
  await expect(page.locator('[data-testid="terminal-panel"] .xterm-rows')).toContainText(LAST_ROW, {
    timeout: 120_000,
  });
  return {
    log,
    stop: async () => {
      await workstation.proc.stop();
      removeRoot(root);
    },
  };
}

test.describe('The Terminal view of a real session', () => {
  test.describe.configure({ mode: 'serial' });

  test('tdp_areq4_terminal_fills_to_footer', async ({ page }) => {
    const session = await openSession(page, 'tdp_areq4_terminal_fills_to_footer');
    try {
      // The Instructions Card collapses to its bottom row in the Terminal view
      // (operator, 2026-11-19), so the terminal takes the freed height down to it.
      await expect(page.locator('[data-testid="instructions-card-host"]')).toHaveAttribute(
        'data-collapsed',
        '',
      );
      const gap = await page.evaluate(() => {
        const host = document.querySelector<HTMLElement>('[data-testid="center-view-terminal"]')!;
        // The collapsed card's bottom row is right under the terminal.
        const footer = document.querySelector<HTMLElement>(
          '[data-testid="instructions-card-host"]',
        )!;
        const panel = document.querySelector<HTMLElement>('[data-testid="terminal-panel"]')!;
        return {
          hostBottom: host.getBoundingClientRect().bottom,
          panelBottom: panel.getBoundingClientRect().bottom,
          footerTop: footer.getBoundingClientRect().top,
        };
      });
      session.log.record(`terminal bottom edges and footer top: ${JSON.stringify(gap)}`);
      // The terminal pane's bottom edge reaches the footer's top edge (a pixel or two
      // for the borders between them), and nothing sits between them.
      expect(
        Math.abs(gap.footerTop - gap.hostBottom),
        'host bottom edge reaches the collapsed card',
      ).toBeLessThanOrEqual(2);
      expect(gap.panelBottom, 'the panel is inside its host').toBeLessThanOrEqual(
        gap.hostBottom + 1,
      );
      session.log.record('passed');
    } finally {
      await session.stop();
    }
  });

  test('tdp_areq11_toggle_creates_no_websocket_and_keeps_node', async ({ page }) => {
    const session = await openSession(
      page,
      'tdp_areq11_toggle_creates_no_websocket_and_keeps_node',
    );
    try {
      const sockets = () =>
        page.evaluate(
          () => (window as unknown as { __terminalSockets: string[] }).__terminalSockets,
        );
      // One terminal socket so far; tag the terminal's nodes to see them again after the switches.
      expect(await sockets(), 'one terminal socket after the page opened').toHaveLength(1);
      await page.evaluate(() => {
        document
          .querySelector('[data-testid="terminal-panel"]')!
          .setAttribute('data-keep', 'panel');
        document
          .querySelector('[data-testid="terminal-panel"] .xterm')!
          .setAttribute('data-keep', 'xterm');
      });

      for (let round = 0; round < 3; round += 1) {
        await page.locator('[data-testid="center-view-tab-activity"]:visible').click();
        await expect(page.locator('[data-testid="activity-timeline"]')).toBeVisible();
        await expect(page.locator('[data-testid="terminal-panel"]')).toBeHidden();
        await page.locator('[data-testid="center-view-tab-terminal"]:visible').click();
        await expect(page.locator('[data-testid="terminal-panel"]')).toBeVisible();
      }

      // The very same nodes came back, still showing the screen, and no socket was made.
      await expect(page.locator('[data-testid="terminal-panel"][data-keep="panel"]')).toHaveCount(
        1,
      );
      await expect(
        page.locator('[data-testid="terminal-panel"] .xterm[data-keep="xterm"]'),
      ).toHaveCount(1);
      await expect(page.locator('[data-testid="terminal-panel"] .xterm-rows')).toContainText(
        LAST_ROW,
      );
      expect(await sockets(), 'no terminal socket was made by switching').toHaveLength(1);
      session.log.record('passed');
    } finally {
      await session.stop();
    }
  });
});
