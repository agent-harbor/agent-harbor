/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The hub's own WebUI drives a fleet session —
 * `test_hub_webui_drives_fleet_session` (agent-harbor#664;
 * specs/Self-Hosted-Fleet.md §3.9; specs/WebUI-PRD.md, "Terminal bridge
 * decisions" and the OSS single-user hub note).
 *
 * A browser on another computer opens the hub's WebUI, not a workstation's:
 * it signs in with the hub's password at `/auth/password`, sees the session
 * the hub placed on an enrolled executor in the dashboard, opens it on its
 * native terminal and types into it. Before signing in it visits `/webui/`,
 * the address #664 was reported at, which names no page: it must show a
 * "page not found" page that leads to the dashboard and to sign-in, never an
 * empty application shell.
 *
 * Everything is real (`../shf-m14/fleet-harness.ts`): an `ah server start`
 * hub serving the CSR WebUI build (`AH_WEBUI_DIR`), its password set with
 * `ah server set-password`, and an `ah server enrollment-agent` executor
 * enrolled through `ah login --bootstrap-token-file`. No workstation daemon takes part: the
 * browser talks to the hub only, with the cookie its password sign-in set.
 * The stand-in agent on the executor reads its terminal, records each line
 * and answers `pty-answered:<line>`, which only the session can print.
 */

import * as fs from 'node:fs';
import * as path from 'node:path';

import { expect, test } from '@playwright/test';

import {
  TestLog,
  enrollExecutor,
  ensure,
  removeRoot,
  runAh,
  startHub,
  tempRoot,
  waitFor,
} from '../shf-m14/fleet-harness';

const MARKER = 'HUB-WEBUI-TERMINAL-IS-UP';
const TYPED = 'typed-into-the-hub-webui';
/** A test password; it guards a hub that lives only for this test. */
const PASSWORD = 'hub-webui-test-password-664';

/** A file's lines, or none while it does not exist. */
function linesOf(file: string): string[] {
  return fs.existsSync(file) ? fs.readFileSync(file, 'utf8').split('\n').filter(Boolean) : [];
}

test('test_hub_webui_drives_fleet_session', async ({ page }) => {
  const log = new TestLog('test_hub_webui_drives_fleet_session', 'webui-term');
  const root = tempRoot('hub-webui');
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

    // The operator sets the hub's password on the hub's own computer.
    const passwordFile = path.join(root, 'webui-password.txt');
    fs.writeFileSync(passwordFile, `${PASSWORD}\n`, { mode: 0o600 });
    await runAh(
      'set-password',
      ['server', 'set-password', '--password-file', passwordFile],
      {
        AH_HOME: hub.home,
        HOME: hub.home,
        AH_DAEMON_DB_PATH: path.join(hub.home, 'daemon.sqlite'),
      },
      log,
    );

    const executor = await enrollExecutor(hub, root, 'hub-webui', log, {
      // The terminal itself, not stdin: a non-interactive placed launch may
      // hand the agent its prompt on stdin, which then ends.
      agentBody:
        `exec </dev/tty; echo ${MARKER}; ` +
        `while read line; do echo "$line" >> '${received}'; echo "pty-answered:$line"; done`,
    });
    procs.push(executor.proc);

    // Placed on the executor at the hub, as a fleet session is.
    const created = await fetch(`${hub.restBase}/api/v1/tasks`, {
      method: 'POST',
      headers: { Authorization: `ApiKey ${hub.apiKey}`, 'Content-Type': 'application/json' },
      body: JSON.stringify({
        prompt: 'Hub WebUI terminal probe',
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
    const parsed = JSON.parse(createdBody) as { task_id?: string; session_ids?: string[] };
    const taskId = parsed.task_id;
    const sessionId = (parsed.session_ids ?? [])[0];
    ensure(taskId && sessionId, 'the hub names the task and its session', log);
    await waitFor('the hub to run the placed session', 240_000, log, async () => {
      const body = await hub.getJson(`/api/v1/sessions/${sessionId}/info`);
      return body.executorId && body.status === 'running' ? body : undefined;
    });
    await waitFor('the executor to bind the session socket', 240_000, log, async () =>
      fs.existsSync(path.join(executor.socketDir, `${sessionId}.sock`)) ? true : undefined,
    );

    // --- an address that names no page is not an empty shell ------------
    await page.goto(`${hub.restBase}/webui/`, { waitUntil: 'domcontentloaded' });
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 120_000,
    });
    const notFound = page.locator('[data-testid="page-not-found"]');
    await expect(notFound).toBeVisible({ timeout: 60_000 });
    await expect(notFound.locator('a[href="/"]')).toBeVisible();
    await notFound.locator('a[href="/auth/password"]').click();
    log.record('/webui/ showed the not-found page, which led to sign-in');

    // --- the hub's password sign-in --------------------------------------
    await expect(page).toHaveURL(new RegExp('/auth/password$'));
    await page.locator('#webui-password').fill(PASSWORD);
    await page.getByRole('button', { name: 'Sign in' }).click();
    await expect(page).toHaveURL(`${hub.restBase}/`, { timeout: 60_000 });
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 120_000,
    });

    // --- the dashboard lists the fleet session ---------------------------
    // The hub knows the task the session belongs to, so its dashboard lists
    // the task, which opens on the task's active session.
    const row = page.getByRole('button', { name: /Open task .*Hub WebUI terminal probe/ });
    await expect(row).toBeVisible({ timeout: 120_000 });
    log.record('the hub dashboard lists the placed session');

    // --- it opens on its native terminal, which drives it -----------------
    await row.click();
    await expect(page).toHaveURL(new RegExp(`/tasks/(${taskId}|${sessionId})`));
    await expect(page.locator('[data-testid="center-view-tab-terminal"]')).toHaveAttribute(
      'aria-selected',
      'true',
    );
    const panel = page.locator('[data-testid="terminal-panel"]');
    await expect(panel).toHaveAttribute('data-readonly', 'false', { timeout: 60_000 });
    const screen = panel.locator('.xterm-rows');
    await expect(screen).toContainText(MARKER, { timeout: 120_000 });
    log.record('the panel painted the session');
    await panel.click();
    await page.keyboard.type(TYPED);
    await page.keyboard.press('Enter');
    await expect(screen).toContainText(`pty-answered:${TYPED}`, { timeout: 120_000 });
    // Server side: the session read exactly that line from its terminal.
    await waitFor('the session to record the typed line', 60_000, log, async () =>
      linesOf(received).includes(TYPED) ? true : undefined,
    );
    expect(linesOf(received)).toEqual([TYPED]);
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
