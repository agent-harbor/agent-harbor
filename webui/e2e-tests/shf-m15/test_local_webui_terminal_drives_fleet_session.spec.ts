/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Self-Hosted-Fleet M15 — `test_local_webui_terminal_drives_fleet_session`.
 *
 * A session the hub placed on an enrolled executor appears in the
 * workstation's local session list with its origin (server and executor);
 * opening it and its terminal panel attaches to its PTY through the
 * workstation daemon: what is typed into the panel reaches the session, which
 * answers on screen. With "Watch only" the panel reopens read-only: it still
 * shows the session, and nothing typed reaches it.
 *
 * Everything is real (`../shf-m14/fleet-harness.ts`): an `ah server start`
 * hub, an `ah server enrollment-agent` executor enrolled through
 * `ah login --bootstrap-token-file`, and the workstation's `ah daemon serve` whose catalog
 * names the hub, serving the CSR WebUI this test drives. The session is
 * created at the hub directly, so the workstation learns of it only from the
 * hub; the browser talks to the workstation daemon only. The stand-in agent
 * on the executor reads its terminal, records each line it reads and answers
 * `pty-answered:<line>`, which only the session can print. The assertions
 * are made where things arrive: the session's own record of what it read,
 * the hub's record of the placement, and the logs of the workstation daemon
 * (the attach and the session's elevation) and of the executor's enrollment
 * daemon (the attach it served).
 */

import * as fs from 'node:fs';
import * as path from 'node:path';

import { expect, test } from '@playwright/test';

import {
  TestLog,
  enrollExecutor,
  ensure,
  removeRoot,
  startHub,
  startWorkstation,
  tempRoot,
  waitFor,
} from '../shf-m14/fleet-harness';

const MARKER = 'M15-BROWSER-TERMINAL-IS-UP';
const TYPED = 'm15-typed-in-the-browser';
const WATCHED = 'm15-typed-while-watching';

/** A file's lines, or none while it does not exist. */
function linesOf(file: string): string[] {
  return fs.existsSync(file) ? fs.readFileSync(file, 'utf8').split('\n').filter(Boolean) : [];
}

/** How often `needle` occurs in a process log. */
function occurrences(file: string, needle: string): number {
  return fs.existsSync(file) ? fs.readFileSync(file, 'utf8').split(needle).length - 1 : 0;
}

test('test_local_webui_terminal_drives_fleet_session', async ({ page }) => {
  const log = new TestLog('test_local_webui_terminal_drives_fleet_session', 'shf-m15');
  const root = tempRoot('m15-webui');
  const received = path.join(root, 'received.lines');
  const pageErrors: string[] = [];
  page.on('pageerror', error => {
    pageErrors.push(String(error));
    log.record(`pageerror: ${String(error)}`);
  });
  const procs: Array<{ stop: () => Promise<void> }> = [];
  try {
    const hub = await startHub(root, log);
    procs.push(hub.proc);
    const executor = await enrollExecutor(hub, root, 'm15-term', log, {
      // The terminal itself, not stdin: a non-interactive placed launch may
      // hand the agent its prompt on stdin, which then ends.
      agentBody:
        `exec </dev/tty; echo ${MARKER}; ` +
        `while read line; do echo "$line" >> '${received}'; echo "pty-answered:$line"; done`,
    });
    procs.push(executor.proc);
    const workstation = await startWorkstation(root, hub, log);
    procs.push(workstation.proc);

    // Placed on the executor at the hub itself, never through the workstation.
    const created = await fetch(`${hub.restBase}/api/v1/tasks`, {
      method: 'POST',
      headers: { Authorization: `ApiKey ${hub.apiKey}`, 'Content-Type': 'application/json' },
      body: JSON.stringify({
        prompt: 'Self-Hosted-Fleet M15 browser terminal probe',
        repo: { mode: 'none' },
        runtime: { type: 'local' },
        agents: [{ type: 'claude', version: 'latest' }],
        output: { format: 'text', flavor: 'native', nonInteractive: true },
        labels: { 'agentHarbor.executorId': executor.executorId },
      }),
    });
    const createdBody = await created.text();
    log.record(`POST /api/v1/tasks at the hub: ${created.status} ${createdBody}`);
    ensure(created.ok, `the hub creates the task (${created.status})`, log);
    const parsed = JSON.parse(createdBody) as { session_ids?: string[]; sessionIds?: string[] };
    const sessionId = (parsed.session_ids ?? parsed.sessionIds ?? [])[0];
    ensure(sessionId, 'the hub names the session', log);

    const info = await waitFor('the hub to run the placed session', 240_000, log, async () => {
      const body = await hub.getJson(`/api/v1/sessions/${sessionId}/info`);
      return body.executorId && body.status === 'running' ? body : undefined;
    });
    log.record(`hub session info: ${JSON.stringify(info)}`);
    expect(info.executorId).toBe(executor.executorId);
    await waitFor('the executor to bind the session socket', 240_000, log, async () =>
      fs.existsSync(path.join(executor.socketDir, `${sessionId}.sock`)) ? true : undefined,
    );
    // The workstation knows the session from the hub's lifecycle feed.
    await waitFor('the workstation to list the fleet session', 120_000, log, async () => {
      const response = await fetch(`${workstation.restUrl}/api/v1/sessions?perPage=50`);
      const list = (await response.json()) as { items: Array<{ id: string }> };
      return list.items.some(item => item.id === sessionId) ? true : undefined;
    });

    // --- the merged session list, with the origin badge -----------------
    await page.goto(await workstation.loginUrl());
    await page.goto(`${workstation.restUrl}/dashboard`, { waitUntil: 'domcontentloaded' });
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 120_000,
    });
    const card = page.locator(`[data-testid="task-card"][data-task-id="${sessionId}"]`);
    await expect(card).toBeVisible();
    const origin = card.locator('[data-testid="session-origin"]');
    await expect(origin).toHaveAttribute('data-server', 'hub');
    await expect(origin).toHaveAttribute('data-executor', executor.executorId);
    log.record(`the card shows its origin: ${await origin.textContent()}`);

    // --- the terminal panel drives the session ---------------------------
    await card.locator('[data-testid="task-title-link"]').click();
    await expect(page).toHaveURL(new RegExp(`/tasks/${sessionId}`));
    await page.locator('[data-testid="center-view-tab-terminal"]').click();
    const panel = page.locator('[data-testid="terminal-panel"]');
    await expect(panel).toHaveAttribute('data-readonly', 'false');
    const screen = panel.locator('.xterm-rows');
    await expect(screen).toContainText(MARKER, { timeout: 120_000 });
    log.record('the panel repainted the session');
    await panel.click();
    await page.keyboard.type(TYPED);
    await page.keyboard.press('Enter');
    await expect(screen).toContainText(`pty-answered:${TYPED}`, { timeout: 120_000 });
    log.record('the session answered the typed line');
    // Server side: the session read exactly that line from its terminal.
    await waitFor('the session to record the typed line', 60_000, log, async () =>
      linesOf(received).includes(TYPED) ? true : undefined,
    );
    expect(linesOf(received)).toEqual([TYPED]);

    // --- watch only: shown, never driven ---------------------------------
    await page.locator('[data-testid="terminal-watch-only-toggle"]').click();
    const watcher = page.locator('[data-testid="terminal-panel"][data-readonly="true"]');
    await expect(watcher).toBeVisible();
    await expect(page.locator('[data-testid="terminal-readonly-reason"]')).toBeVisible();
    await expect(watcher.locator('.xterm-rows')).toContainText(`pty-answered:${TYPED}`, {
      timeout: 120_000,
    });
    await watcher.click();
    await page.keyboard.type(WATCHED);
    await page.keyboard.press('Enter');
    await page.waitForTimeout(8_000);
    await expect(watcher.locator('.xterm-rows')).not.toContainText(`pty-answered:${WATCHED}`);
    expect(linesOf(received), `the watching panel's keys never reached the session`).toEqual([
      TYPED,
    ]);

    // Server side: the workstation attached the session's terminal through
    // its connection to the hub, interactive then read-only, raising the
    // session to its full stream; the executor served each attach.
    const daemonLog = log.path.replace(/\.log$/, '-workstation-daemon.log');
    const executorLog = log.path.replace(/\.log$/, '-enrollment-agent-m15-term.log');
    await waitFor('the daemon to log both attaches', 60_000, log, async () =>
      occurrences(daemonLog, 'attaching the local WebUI terminal to a fleet session') >= 2
        ? true
        : undefined,
    );
    ensure(
      occurrences(daemonLog, 'elevating remote session') >= 1,
      `the open panel raised the session to its full stream (${daemonLog})`,
      log,
    );
    await waitFor('the executor to serve both attaches', 60_000, log, async () =>
      occurrences(executorLog, 'attach requested') >= 2 ? true : undefined,
    );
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
