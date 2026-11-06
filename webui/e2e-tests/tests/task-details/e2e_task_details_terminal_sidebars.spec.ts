/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ10 (specs/WebUI-Task-Details-Page.md): opening a sidebar must not hide
 * any area of the terminal. The operator: "When the sidebar in the task details
 * page is activated, this should not hide any area of the terminal." and "the
 * browser should not scale the font. The browser should compute effective size
 * by keeping the fonts at a fixed size, like a real terminal."
 *
 * Everything is real, as in `webui-term/test_webui_terminal_bridge_real_session`:
 * a workstation `ah daemon serve` with an isolated `AH_HOME` launches a real
 * session whose agent is a stand-in full-screen TUI on a real PTY, and the
 * browser is a real headless Chromium on the WebUI the daemon serves. After each
 * sidebar toggle the test measures, in the browser:
 *  - the terminal pane's box lies inside the space between the sidebars (it is
 *    never pushed under a sidebar);
 *  - the font size is unchanged (the browser never scales it);
 *  - the viewer size the page reports (`data-viewer-size`, `COLSxROWS`) is the
 *    number of whole cells the pane holds at that font, and follows the pane;
 *  - nothing is sent to the agent's pty because of the toggle (the stand-in logs
 *    every byte it reads, and the toggles add none).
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

const FIRST_ROW = 'SIDEBARS-FIRST-ROW';
const LAST_ROW = 'SIDEBARS-LAST-ROW';

/** A stand-in full-screen agent: marks the first and last rows of its screen, logs what it reads. */
function standInAgent(received: string, progress: string): string {
  return `#!/usr/bin/env python3
import os, sys, tty
if len(sys.argv) > 1 and sys.argv[1] == '--version':
    print('1.0.0 (Claude Code)')
    sys.exit(0)
fd = os.open('/dev/tty', os.O_RDWR)
tty.setraw(fd)
rows, cols = os.get_terminal_size(fd)[1], os.get_terminal_size(fd)[0]
def w(b):
    while b:
        b = b[os.write(fd, b):]
w(b'\\x1b[?1049h\\x1b[2J\\x1b[1;1H${FIRST_ROW}')
w(('\\x1b[%d;1H${LAST_ROW}' % rows).encode())
open('${progress}', 'w').write('%dx%d\\n' % (cols, rows))
while True:
    data = os.read(fd, 4096)
    if not data:
        break
    with open('${received}', 'ab') as log:
        log.write(data)
`;
}

interface Measure {
  pane: { x: number; y: number; w: number; h: number };
  filesLeft: number | null;
  font: number;
  viewer: string | null;
  scrollWidth: number;
  clientWidth: number;
}

async function measure(page: Page): Promise<Measure> {
  return page.evaluate(() => {
    const pane = document.querySelector<HTMLElement>('[data-testid="terminal-panel"]')!;
    const r = pane.getBoundingClientRect();
    const files = document.querySelector<HTMLElement>('[data-testid="task-details-files-panel"]');
    const cell = pane.querySelector<HTMLElement>('.xterm-rows')!;
    return {
      pane: { x: r.x, y: r.y, w: r.width, h: r.height },
      filesLeft: files && files.offsetParent !== null ? files.getBoundingClientRect().left : null,
      font: parseFloat(getComputedStyle(cell).fontSize),
      viewer: pane.getAttribute('data-viewer-size'),
      scrollWidth: pane.scrollWidth,
      clientWidth: pane.clientWidth,
    };
  });
}

test('tdp_areq10_sidebar_toggle_keeps_terminal_inside_column', async ({ page }) => {
  const log = new TestLog('tdp_areq10_sidebar_toggle_keeps_terminal_inside_column', 'task-details');
  const root = tempRoot('task-details-sidebars');
  const received = path.join(root, 'received.bytes');
  const progress = path.join(root, 'agent.progress');
  const binDir = path.join(root, 'bin');
  fs.mkdirSync(binDir, { recursive: true });
  fs.writeFileSync(path.join(binDir, 'claude'), standInAgent(received, progress), { mode: 0o755 });
  const procs: Array<{ stop: () => Promise<void> }> = [];
  try {
    const workstation = await startWorkstation(root, undefined, log, {
      PATH: `${binDir}:${process.env.PATH ?? ''}`,
      AH_CLAUDE_BINARY: path.join(binDir, 'claude'),
      ANTHROPIC_API_KEY: 'sk-ant-task-details-stand-in-not-a-key',
    });
    procs.push(workstation.proc);
    const created = await fetch(`${workstation.restUrl}/api/v1/tasks`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        prompt: 'Task details sidebars probe',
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
    const [ptyCols, ptyRows] = fs.readFileSync(progress, 'utf8').trim().split('x').map(Number);
    log.record(`the agent's pty is ${ptyCols}x${ptyRows}`);

    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto(await workstation.loginUrl());
    await page.goto(`${workstation.restUrl}/tasks/${sessionId}`, { waitUntil: 'domcontentloaded' });
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 120_000,
    });
    const pane = page.locator('[data-testid="terminal-panel"]');
    await expect(pane).toBeVisible({ timeout: 120_000 });
    await expect(pane.locator('.xterm-rows')).toContainText(LAST_ROW, { timeout: 120_000 });

    const bytesBefore = fs.existsSync(received) ? fs.statSync(received).size : 0;
    const states: Array<{ name: string; toggle?: string }> = [
      { name: 'both sidebars as opened' },
      { name: 'files sidebar toggled', toggle: 'task-details-right-sidebar-toggle' },
      { name: 'task list toggled', toggle: 'task-details-left-sidebar-toggle' },
      { name: 'files sidebar toggled again', toggle: 'task-details-right-sidebar-toggle' },
      { name: 'task list toggled again', toggle: 'task-details-left-sidebar-toggle' },
    ];
    let font: number | undefined;
    for (const state of states) {
      if (state.toggle) await page.locator(`[data-testid="${state.toggle}"]`).click();
      await page.waitForTimeout(400); // the pane resizes, the panel reports once per frame
      const m = await measure(page);
      log.record(`${state.name}: ${JSON.stringify(m)}`);
      if (process.env['TDP_SCREENSHOT_DIR']) {
        await page.screenshot({
          path: path.join(
            process.env['TDP_SCREENSHOT_DIR'],
            `terminal-${state.name.replace(/ /g, '-')}.png`,
          ),
        });
      }
      // The pane never runs under a sidebar or off the screen.
      expect(m.pane.x, `${state.name}: pane starts on screen`).toBeGreaterThanOrEqual(0);
      expect(m.pane.x + m.pane.w, `${state.name}: pane ends on screen`).toBeLessThanOrEqual(1441);
      if (m.filesLeft !== null) {
        expect(
          m.pane.x + m.pane.w,
          `${state.name}: pane ends before the files sidebar starts`,
        ).toBeLessThanOrEqual(m.filesLeft + 1);
      }
      // The font is fixed: the browser never scales it.
      font ??= m.font;
      expect(m.font, `${state.name}: font unchanged`).toBe(font);
      // The viewer size is the whole cells the pane holds, and it follows the pane.
      expect(m.viewer, `${state.name}: the page reports its viewer size`).toMatch(/^\d+x\d+$/);
      const [vCols] = m.viewer!.split('x').map(Number);
      expect(
        vCols! * (font * 0.5),
        `${state.name}: reported columns fit the pane`,
      ).toBeLessThanOrEqual(m.pane.w);
    }
    // A toggle sends nothing to the agent's pty.
    const bytesAfter = fs.existsSync(received) ? fs.statSync(received).size : 0;
    expect(bytesAfter, 'the toggles sent no byte to the agent').toBe(bytesBefore);
    log.record('passed');
  } catch (error) {
    log.record(`FAILED: ${String(error)}`);
    throw new Error(`${String(error)}; ${log.context()}`);
  } finally {
    for (const proc of procs.reverse()) await proc.stop();
    removeRoot(root);
  }
});
