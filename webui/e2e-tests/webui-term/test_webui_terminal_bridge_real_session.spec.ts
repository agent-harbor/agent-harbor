/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The WebUI terminal bridge against a real session —
 * `test_webui_terminal_bridge_real_session` (specs/WebUI-PRD.md, "Terminal
 * bridge decisions", Tests).
 *
 * A real workstation `ah daemon serve` with an isolated `AH_HOME` launches a
 * real session; the session's agent is a stand-in TUI (below) on a real PTY
 * under the real recorder, and the browser is a real headless Chromium on the
 * WebUI the daemon serves. Nothing is mocked.
 *
 * The stand-in behaves like a full-screen agent that has been running a
 * while: at its start it switches to the alternate screen, turns on
 * bracketed paste and application cursor keys, and draws a header once; then
 * it redraws one status line incrementally until well over the daemon's
 * in-memory terminal backlog (4 MiB) has gone by, so the bytes that drew the
 * header and set the modes are no longer in it. Only then is the page opened.
 *
 * It asserts, where things arrive:
 * - the task page opens on the Terminal, without a click (the default);
 * - the screen painted is the whole current screen — the header drawn before
 *   the backlog's horizon included (the screen snapshot);
 * - typed keys reach the agent, which answers on screen;
 * - the arrow keys arrive in application-cursor encoding (`ESC O A`) and a
 *   paste arrives wrapped in bracketed-paste markers: the modes the agent set
 *   at its start were restored in the browser's terminal;
 * - the session's own record of the raw bytes it read is exactly that.
 */

import * as fs from 'node:fs';
import * as path from 'node:path';

import { expect, test } from '@playwright/test';

import {
  TestLog,
  ensure,
  removeRoot,
  startWorkstation,
  tempRoot,
  waitFor,
} from '../shf-m14/fleet-harness';

const HEADER = 'WEBUI-TERM-HEADER-DRAWN-ONCE';
const READY = 'READY-FOR-INPUT';
const TYPED = 'typed-in-the-browser';
/** Total bytes of incremental redraws, comfortably past the 4 MiB backlog. */
const FLOOD_BYTES = 6 * 1024 * 1024;

/** The stand-in agent: a full-screen TUI that logs every byte it reads. */
function standInAgent(received: string, progress: string): string {
  return `#!/usr/bin/env python3
import os, sys, termios, tty
if len(sys.argv) > 1 and sys.argv[1] == '--version':
    print('1.0.0 (Claude Code)')
    sys.exit(0)
fd = os.open('/dev/tty', os.O_RDWR)
tty.setraw(fd)
def w(b):
    while b:
        b = b[os.write(fd, b):]
w(b'\\x1b[?1049h\\x1b[?2004h\\x1b[?1h\\x1b[2J\\x1b[H\\x1b[1m${HEADER}\\x1b[0m')
line = b'x' * 64
sent = 0
i = 0
while sent < ${FLOOD_BYTES}:
    chunk = b'\\x1b[5;1Hstatus %07d ' % i + line
    w(chunk)
    sent += len(chunk)
    i += 1
w(b'\\x1b[5;1H\\x1b[2Kstatus done\\x1b[3;1H${READY}\\x1b[10;1H> ')
open('${progress}', 'w').write('ready\\n')
buf = b''
while True:
    data = os.read(fd, 4096)
    if not data:
        break
    with open('${received}', 'ab') as log:
        log.write(data)
    buf += data
    while b'\\r' in buf:
        typed, buf = buf.split(b'\\r', 1)
        shown = typed.replace(b'\\x1b', b'^[')
        w(b'\\x1b[12;1H\\x1b[2Kgot:' + shown + b'\\x1b[10;3H')
`;
}

test('test_webui_terminal_bridge_real_session', async ({ page }) => {
  const log = new TestLog('test_webui_terminal_bridge_real_session', 'webui-term');
  const root = tempRoot('webui-term');
  const received = path.join(root, 'received.bytes');
  const progress = path.join(root, 'agent.progress');
  const binDir = path.join(root, 'bin');
  fs.mkdirSync(binDir, { recursive: true });
  fs.writeFileSync(path.join(binDir, 'claude'), standInAgent(received, progress), {
    mode: 0o755,
  });
  const pageErrors: string[] = [];
  page.on('pageerror', error => {
    pageErrors.push(String(error));
    log.record(`pageerror: ${String(error)}`);
  });
  const procs: Array<{ stop: () => Promise<void> }> = [];
  try {
    const workstation = await startWorkstation(root, undefined, log, {
      PATH: `${binDir}:${process.env.PATH ?? ''}`,
      // The stand-in, by name as well as on PATH, so no configured Claude
      // binary is launched instead.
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
        prompt: 'WebUI terminal bridge probe',
        repo: { mode: 'none' },
        runtime: { type: 'local' },
        agents: [{ type: 'claude', version: 'latest' }],
        // The agent's own TUI, under a PTY: what the terminal panel shows.
        output: { format: 'text', flavor: 'native' },
      }),
    });
    const createdBody = await created.text();
    log.record(`POST /api/v1/tasks: ${created.status} ${createdBody}`);
    ensure(created.ok, `the daemon creates the task (${created.status})`, log);
    const parsed = JSON.parse(createdBody) as { session_ids?: string[]; sessionIds?: string[] };
    const sessionId = (parsed.session_ids ?? parsed.sessionIds ?? [])[0];
    ensure(sessionId, 'the daemon names the session', log);

    // The page opens only after the start of the stream left the backlog.
    await waitFor('the agent to finish its redraws', 300_000, log, async () =>
      fs.existsSync(progress) ? true : undefined,
    );
    log.record('the agent drew its screen and redrew past the backlog');

    await page.goto(await workstation.loginUrl());
    await page.goto(`${workstation.restUrl}/tasks/${sessionId}`, {
      waitUntil: 'domcontentloaded',
    });
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 120_000,
    });

    // The default view is the Terminal: no tab is clicked.
    const panel = page.locator('[data-testid="terminal-panel"]');
    await expect(panel).toBeVisible({ timeout: 120_000 });
    await expect(page.locator('[data-testid="center-view-tab-terminal"]')).toHaveAttribute(
      'aria-selected',
      'true',
    );
    await expect(panel).toHaveAttribute('data-readonly', 'false');
    const screen = panel.locator('.xterm-rows');
    await expect(screen).toContainText(READY, { timeout: 120_000 });
    await expect(screen, 'the header drawn before the backlog horizon').toContainText(HEADER);
    await expect(screen).toContainText('status done');
    log.record('the panel painted the whole screen');

    // Typing reaches the agent, which answers on screen.
    await panel.click();
    await page.keyboard.type(TYPED);
    await page.keyboard.press('Enter');
    await expect(screen).toContainText(`got:${TYPED}`, { timeout: 60_000 });

    // Application cursor keys: ArrowUp is ESC O A, not ESC [ A.
    await page.keyboard.press('ArrowUp');
    await page.keyboard.press('Enter');
    await expect(screen).toContainText('got:^[OA', { timeout: 60_000 });

    // A paste is bracketed, because the agent asked for it at its start.
    await page.evaluate(text => {
      const area = document.querySelector<HTMLTextAreaElement>(
        '[data-testid="terminal-panel"] .xterm-helper-textarea',
      );
      if (!area) throw new Error('no xterm input element');
      const data = new DataTransfer();
      data.setData('text/plain', text);
      area.dispatchEvent(
        new ClipboardEvent('paste', { clipboardData: data, bubbles: true, cancelable: true }),
      );
    }, 'pasted-one\npasted-two');
    await page.keyboard.press('Enter');
    // The stand-in answers each line on the same row, so the paste's first
    // line (`ESC [200~pasted-one`) is on screen only until the Enter's line
    // replaces it: wait for that last line, which ends with the closing
    // marker. The bytes below show both markers, in order.
    await expect(screen).toContainText('got:pasted-two^[[201~', { timeout: 60_000 });

    // Server side: the bytes the session read, exactly.
    const bytes = await waitFor('the session to record the paste', 60_000, log, async () => {
      const read = fs.existsSync(received) ? fs.readFileSync(received, 'latin1') : '';
      return read.includes('\x1b[201~') ? read : undefined;
    });
    log.record(`the session read ${JSON.stringify(bytes)}`);
    // What the launch itself may have typed (its prompt) comes first.
    expect(
      bytes.endsWith(`${TYPED}\r` + '\x1bOA\r' + '\x1b[200~pasted-one\rpasted-two\x1b[201~\r'),
      `the session read the keys, the arrow and the paste, in order: ${JSON.stringify(bytes)}`,
    ).toBe(true);
    expect(pageErrors, `no page error; ${log.context()}`).toEqual([]);
    log.record('passed');
  } catch (error) {
    log.record(`FAILED: ${String(error)}`);
    throw new Error(`${String(error)}; ${log.context()}`);
  } finally {
    for (const proc of procs.reverse()) {
      await proc.stop();
    }
    removeRoot(root);
  }
});
