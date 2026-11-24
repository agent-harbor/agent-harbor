/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ4, "Questions" (specs/WebUI-Task-Details-Page.md): the Terminal is the
 * default view of every coding session, a session that waits on a question
 * included, and with the terminal displayed the agent's native TUI owns input,
 * so the question is answered in the terminal. The manager's call, 2026-11-05:
 * "keep Terminal as the default, questions included ... no special case".
 *
 * Everything is real, as in `webui-term/test_webui_terminal_bridge_real_session`:
 * a workstation `ah daemon serve` with an isolated `AH_HOME` launches a real
 * session whose agent is a stand-in full-screen TUI on a real PTY, and the
 * browser is a real headless Chromium on the WebUI the daemon serves. The
 * stand-in draws a question with two options in its own TUI and waits for a line
 * on its terminal. No tab is clicked; the test checks that
 *  - the page opens on the Terminal;
 *  - the Instructions Card offers no second input (it is hidden and inert);
 *  - the question is on the terminal screen;
 *  - the answer typed into the terminal reaches the agent, which acts on it
 *    (the stand-in prints what it received), and the bytes it read are exactly
 *    the typed answer and its Enter.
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
} from '../../shf-m14/fleet-harness';

const QUESTION = 'WHICH-OPTION-SHALL-I-TAKE';
const ANSWER = 'beta';

/** A stand-in agent whose TUI asks a question and acts on the line typed in answer. */
function standInAgent(received: string, progress: string): string {
  return `#!/usr/bin/env python3
import os, sys, tty
if len(sys.argv) > 1 and sys.argv[1] == '--version':
    print('1.0.0 (Claude Code)')
    sys.exit(0)
fd = os.open('/dev/tty', os.O_RDWR)
tty.setraw(fd)
def w(b):
    while b:
        b = b[os.write(fd, b):]
w(b'\\x1b[?1049h\\x1b[2J\\x1b[1;1H${QUESTION}')
w(b'\\x1b[3;1H1) alpha    2) beta')
w(b'\\x1b[5;1H> ')
open('${progress}', 'w').write('asked\\n')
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
        w(b'\\x1b[7;1HYOU-CHOSE:' + typed + b'\\x1b[5;3H')
`;
}

test('tdp_areq4_a_question_is_answered_in_the_terminal_the_page_opens_on', async ({ page }) => {
  const log = new TestLog('tdp_areq4_a_question_is_answered_in_the_terminal', 'task-details');
  const root = tempRoot('task-details-question');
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
        prompt: 'Task details question probe',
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
    await waitFor('the agent to ask its question', 120_000, log, async () =>
      fs.existsSync(progress) ? true : undefined,
    );

    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto(await workstation.loginUrl());
    await page.goto(`${workstation.restUrl}/tasks/${sessionId}`, { waitUntil: 'domcontentloaded' });
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 120_000,
    });

    // The page opens on the Terminal. No tab is clicked.
    const pane = page.locator('[data-testid="terminal-panel"]');
    await expect(pane).toBeVisible({ timeout: 120_000 });
    await expect(page.locator('[data-testid="center-view-tab-terminal"]')).toHaveAttribute(
      'aria-selected',
      'true',
    );
    // The Instructions Card gives no second place to type: collapsed to its bottom row.
    const card = page.locator('[data-testid="instructions-card-host"]');
    await expect(card).toHaveAttribute('data-collapsed', '');
    await expect(card.getByTestId('instructions-input')).toHaveCount(0);

    // The agent's own TUI shows the question.
    const screen = pane.locator('.xterm-rows');
    await expect(screen).toContainText(QUESTION, { timeout: 120_000 });
    await expect(screen).toContainText('1) alpha');

    // The question is answered in the terminal.
    await pane.click();
    await page.keyboard.type(ANSWER);
    await page.keyboard.press('Enter');
    await expect(screen).toContainText(`YOU-CHOSE:${ANSWER}`, { timeout: 60_000 });

    // Server side: the agent read exactly the answer and its Enter.
    const bytes = await waitFor('the agent to record the answer', 60_000, log, async () => {
      const read = fs.existsSync(received) ? fs.readFileSync(received, 'latin1') : '';
      return read.includes(`${ANSWER}\r`) ? read : undefined;
    });
    log.record(`the agent read ${JSON.stringify(bytes)}`);
    expect(
      bytes.endsWith(`${ANSWER}\r`),
      `the agent's last bytes are the answer and its Enter: ${JSON.stringify(bytes)}`,
    ).toBe(true);
    log.record('passed');
  } catch (error) {
    log.record(`FAILED: ${String(error)}`);
    throw new Error(`${String(error)}; ${log.context()}`);
  } finally {
    for (const proc of procs.reverse()) await proc.stop();
    removeRoot(root);
  }
});
