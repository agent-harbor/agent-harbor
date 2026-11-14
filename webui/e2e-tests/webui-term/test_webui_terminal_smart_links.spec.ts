/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Smart links in the WebUI terminal against real sessions —
 * `tlink_areq3_click_path_opens_sidebar_and_session_id_navigates`
 * (specs/WebUI-Terminal-Links.md, TLINK-AREQ2, TLINK-AREQ3, TLINK-AREQ7).
 *
 * A real workstation `ah daemon serve` with an isolated `AH_HOME` launches two
 * real sessions, each in a workspace of its own; each session's agent is a
 * stand-in TUI on a real PTY under the real recorder, and the browser is a
 * real headless Chromium on the WebUI the daemon serves. Nothing is mocked:
 * paths resolve through the daemon's `resolve-path` against the session's real
 * workspace, the session id through its real `GET /api/v1/sessions`, and the
 * file opens through the real file-content route.
 *
 * The first session's stand-in prints, once the test has written them into
 * its workspace (it only learns the other session's id then): a Claude
 * Code-shaped tool line citing a workspace file with a line number, a path
 * long enough to wrap onto a second terminal row, the other session's short
 * id, and near-misses that must not link.
 *
 * It asserts:
 * - hovering the path shows what a click does, and clicking it opens the file
 *   in the files sidebar, with its content;
 * - the wrapped path is one link, followed from its second row;
 * - near-misses (a version, a ratio, a hex word no session has, a method call)
 *   are not links;
 * - clicking the other session's short id switches the page to that session
 *   by a client-side route change: the URL is the other session's and the
 *   document is the same one (a marker set on `window` survives).
 */

import { execFileSync } from 'node:child_process';
import * as fs from 'node:fs';
import * as path from 'node:path';

import { expect, test, type Page } from '@playwright/test';

import { TestLog, ensure, removeRoot, startWorkstation, tempRoot } from '../shf-m14/fleet-harness';

const READY = 'TLINK-READY';
const FILE_TEXT = 'hello from the workspace file';
const NOTES_TEXT = 'notes edited by the session';
const WRAPPED_DIR = 'docs/a/very/long/directory/name/that/keeps/going/and/going/until/it/wraps';

/**
 * The stand-in agent: a TUI that waits for `links.txt` in its working
 * directory, prints it, and then reads (and ignores) its input.
 */
function standInAgent(progressDir: string): string {
  return `#!/usr/bin/env python3
import os, sys, time, tty
if len(sys.argv) > 1 and sys.argv[1] == '--version':
    print('1.0.0 (Claude Code)')
    sys.exit(0)
cwd = os.getcwd()
open(os.path.join('${progressDir}', 'started-' + str(os.getpid())), 'w').write(cwd + '\\n')
fd = os.open('/dev/tty', os.O_RDWR)
tty.setraw(fd)
def w(b):
    while b:
        b = b[os.write(fd, b):]
w(b'\\x1b[2J\\x1b[Hwaiting for links\\r\\n')
links = os.path.join(cwd, 'links.txt')
while not os.path.exists(links):
    time.sleep(0.1)
text = open(links, 'rb').read()
w(text.replace(b'\\n', b'\\r\\n') + b'${READY}\\r\\n')
while os.read(fd, 4096):
    pass
`;
}

interface Created {
  sessionId: string;
  workspace: string;
}

async function createSession(restUrl: string, workspace: string, log: TestLog): Promise<Created> {
  fs.mkdirSync(workspace, { recursive: true });
  const response = await fetch(`${restUrl}/api/v1/tasks`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      prompt: 'WebUI terminal links probe',
      repo: { mode: 'none' },
      runtime: { type: 'local' },
      workspace_path: workspace,
      working_copy_mode: 'in_place',
      agents: [{ type: 'claude', version: 'latest' }],
      output: { format: 'text', flavor: 'native' },
    }),
  });
  const body = await response.text();
  log.record(`POST /api/v1/tasks: ${response.status} ${body}`);
  ensure(response.ok, `the daemon creates the task (${response.status})`, log);
  const parsed = JSON.parse(body) as { session_ids?: string[]; sessionIds?: string[] };
  const sessionId = (parsed.session_ids ?? parsed.sessionIds ?? [])[0];
  ensure(sessionId, 'the daemon names the session', log);
  return { sessionId, workspace };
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

/** Move the pointer onto `needle` and return the tooltip text shown, if any. */
async function hover(page: Page, needle: string, offset = 0): Promise<void> {
  // Leave the row first, so xterm.js asks the link provider afresh.
  await page.mouse.move(1, 1);
  const point = await cellOf(page, needle, offset);
  await page.mouse.move(point.x, point.y, { steps: 3 });
}

test('tlink_areq3_click_path_opens_sidebar_and_session_id_navigates', async ({ page }) => {
  const log = new TestLog(
    'tlink_areq3_click_path_opens_sidebar_and_session_id_navigates',
    'webui-term',
  );
  const root = tempRoot('webui-term-links');
  const progressDir = path.join(root, 'progress');
  const binDir = path.join(root, 'bin');
  fs.mkdirSync(progressDir, { recursive: true });
  fs.mkdirSync(binDir, { recursive: true });
  fs.writeFileSync(path.join(binDir, 'claude'), standInAgent(progressDir), { mode: 0o755 });
  const pageErrors: string[] = [];
  page.on('pageerror', error => {
    pageErrors.push(String(error));
    log.record(`pageerror: ${String(error)}`);
  });
  const procs: Array<{ stop: () => Promise<void> }> = [];
  try {
    const workstation = await startWorkstation(root, undefined, log, {
      PATH: `${binDir}:${process.env.PATH ?? ''}`,
      AH_CLAUDE_BINARY: path.join(binDir, 'claude'),
      // `ah claude` requires a credential before it starts the agent; the
      // stand-in uses none. Not a key.
      ANTHROPIC_API_KEY: 'sk-ant-webui-term-stand-in-not-a-key',
    });
    procs.push(workstation.proc);

    // The viewed session's workspace is a git repository whose launch commit
    // holds the files its output cites; the session then changes both. The
    // files sidebar opens a changed file as its diff. (An unchanged file
    // would open read-only, which no server route serves yet:
    // issues/2026-11-05-session-file-content-refuses-unchanged-files.org.)
    const viewedWorkspace = path.join(root, 'ws-viewed');
    fs.mkdirSync(path.join(viewedWorkspace, 'src'), { recursive: true });
    fs.mkdirSync(path.join(viewedWorkspace, WRAPPED_DIR), { recursive: true });
    fs.writeFileSync(path.join(viewedWorkspace, 'src', 'greeting.txt'), 'first\n');
    fs.writeFileSync(path.join(viewedWorkspace, WRAPPED_DIR, 'notes.md'), '# wrapped notes\n');
    const git = (...args: string[]) =>
      execFileSync(
        'git',
        ['-c', 'user.name=Test', '-c', 'user.email=test@example.invalid', ...args],
        {
          cwd: viewedWorkspace,
          stdio: 'pipe',
        },
      );
    git('init', '-q');
    git('add', '-A');
    git('commit', '-q', '-m', 'launch');

    const other = await createSession(workstation.restUrl, path.join(root, 'ws-other'), log);
    const viewed = await createSession(workstation.restUrl, viewedWorkspace, log);
    // What the session changed after its launch.
    fs.writeFileSync(path.join(viewed.workspace, 'src', 'greeting.txt'), `first\n${FILE_TEXT}\n`);
    fs.writeFileSync(
      path.join(viewed.workspace, WRAPPED_DIR, 'notes.md'),
      `# wrapped notes\n${NOTES_TEXT}\n`,
    );
    const shortId = other.sessionId.slice(0, 8);
    fs.writeFileSync(
      path.join(viewed.workspace, 'links.txt'),
      [
        '⏺ Read(src/greeting.txt:2)',
        '  ⎿  near misses: v1.2.3 and/or 3/4 deadbeef term.write(x)',
        `see session ${shortId} for the other task`,
        `the long one, printed by the agent at the full width: ${WRAPPED_DIR}/notes.md`,
        '',
      ].join('\n'),
    );

    await page.goto(await workstation.loginUrl());
    await page.goto(`${workstation.restUrl}/tasks/${viewed.sessionId}`, {
      waitUntil: 'domcontentloaded',
    });
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 120_000,
    });
    const panel = page.locator('[data-testid="terminal-panel"]');
    await expect(panel).toBeVisible({ timeout: 120_000 });
    const screen = panel.locator('.xterm-rows');
    await expect(screen).toContainText(READY, { timeout: 180_000 });
    log.record('the viewed session printed its links');
    const tooltip = page.locator('[data-testid="terminal-link-tooltip"]');

    // The path: hover says what a click does; the click opens the file.
    await hover(page, 'src/greeting.txt:2', 2);
    await expect(tooltip).toHaveText('Open src/greeting.txt:2 in the sidebar', { timeout: 30_000 });
    await page.mouse.down();
    await page.mouse.up();
    // The sidebar shows the file's diff, which is fetched only when it opens.
    await expect(page.getByText(FILE_TEXT).first()).toBeVisible({ timeout: 30_000 });
    await expect(page.locator('[data-testid="opened-file-readonly-error"]')).toHaveCount(0);
    log.record('the path opened the file in the sidebar');

    // The wrapped path, followed from its second row.
    const tail = 'notes.md';
    await hover(page, tail, 1);
    await expect(tooltip).toHaveText(`Open ${WRAPPED_DIR}/notes.md in the sidebar`, {
      timeout: 30_000,
    });
    await page.mouse.down();
    await page.mouse.up();
    await expect(page.getByText(NOTES_TEXT).first()).toBeVisible({ timeout: 30_000 });
    log.record('the wrapped path opened from its second row');

    // Near-misses are not links: no tooltip appears over them.
    for (const nearMiss of ['v1.2.3', '3/4', 'deadbeef', 'term.write']) {
      await hover(page, nearMiss, 1);
      // Long enough for a resolution round trip to the daemon to come back.
      await page.waitForTimeout(1_500);
      await expect(tooltip, `${nearMiss} is not a link`).toHaveCount(0);
    }
    log.record('the near-misses are not links');

    // The other session's short id switches the page, without a document load.
    await page.evaluate(() => {
      (window as unknown as { __tlinkSameDocument?: boolean }).__tlinkSameDocument = true;
    });
    await hover(page, shortId, 3);
    await expect(tooltip).toContainText(`Switch to session ${shortId}`, { timeout: 30_000 });
    await page.mouse.down();
    await page.mouse.up();
    await expect(page).toHaveURL(new RegExp(`/tasks/${other.sessionId}(?:[?#].*)?$`), {
      timeout: 30_000,
    });
    expect(
      await page.evaluate(
        () => (window as unknown as { __tlinkSameDocument?: boolean }).__tlinkSameDocument === true,
      ),
      'the switch was a client-side route change, not a document load',
    ).toBe(true);
    await expect(page.locator('[data-testid="terminal-panel"]')).toHaveAttribute(
      'data-session-id',
      other.sessionId,
      { timeout: 60_000 },
    );
    log.record('the short id switched to the other session');

    expect(pageErrors, `no page error; ${log.context()}`).toEqual([]);
    log.record('passed');
  } catch (error) {
    log.record(`FAILED: ${String(error)}`);
    const started = fs.existsSync(progressDir) ? fs.readdirSync(progressDir) : [];
    log.record(`stand-ins started: ${started.join(', ')}`);
    throw new Error(`${String(error)}; ${log.context()}`);
  } finally {
    for (const proc of procs.reverse()) {
      await proc.stop();
    }
    removeRoot(root);
  }
});
