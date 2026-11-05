/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The hub's dashboard lists every session it knows —
 * `test_hub_dashboard_lists_direct_sessions` (specs/WebUI-PRD.md, "Sessions
 * beside tasks"; operator decision of 2026-11-05).
 *
 * Most sessions a fleet hub knows have no task on it: they were launched
 * directly on fleet hosts (`ai --ah-lite`) and registered with the hub by
 * each host's daemon, which tells it their agent, host, times and status,
 * never their prompt. The dashboard used to list the hub's tasks and, below
 * them, only fleet-origin sessions, so as soon as the hub had one task every
 * direct session disappeared from it.
 *
 * Everything is real (`../shf-m14/fleet-harness.ts`): an `ah server start`
 * hub with its password set, one task created on the hub itself, and two
 * workstation daemons (`ah daemon serve`, `AH_DEVICE_NAME` naming them as two
 * hosts) connected to it, each launching sessions of its own that reach the
 * hub only as direct registrations. The browser signs in to the hub and
 * checks that the task and every direct session are listed, each session
 * titled by its agent and host with its host shown, that the status filter
 * (applied by the server) narrows them, and that a session's card opens its
 * task-details page.
 */

import { execFileSync } from 'node:child_process';
import * as fs from 'node:fs';
import * as path from 'node:path';

import { expect, test } from '@playwright/test';

import {
  type Hub,
  TestLog,
  ensure,
  removeRoot,
  runAh,
  startHub,
  startWorkstation,
  tempRoot,
  waitFor,
} from '../shf-m14/fleet-harness';

/** A test password; it guards a hub that lives only for this test. */
const PASSWORD = 'hub-dashboard-test-password-a';

/** A stand-in agent: records its session id, draws one line, waits on its terminal. */
function standIn(dir: string, host: string, ids: string): string {
  fs.mkdirSync(dir, { recursive: true });
  const file = path.join(dir, 'claude');
  fs.writeFileSync(
    file,
    `#!/bin/sh\ncase "$1" in --version) echo '1.0.0 (Claude Code)'; exit 0;; esac\n` +
      `printf '%s\\n' "$AH_SESSION_ID" >> '${ids}'\n` +
      // Never outlive the test, whatever becomes of it.
      `( sleep 600; kill $$ 2>/dev/null ) &\n` +
      `echo "DIRECT-SESSION-ON-${host}"\n` +
      `while IFS= read -r line; do echo "answered:$line"; done\n`,
    { mode: 0o755 },
  );
  return file;
}

/**
 * Launch a session from the CLI on a workstation, detached, as `ai --ah-lite`
 * launches `ah claude`: a direct launch, which the machine's daemon registers
 * with every server it is connected to. Returns the new session's id.
 */
async function launch(
  env: Record<string, string>,
  work: string,
  ids: string,
  log: TestLog,
): Promise<string> {
  const before = fs.existsSync(ids) ? fs.readFileSync(ids, 'utf8') : '';
  await runAh(
    'claude-detach',
    [
      'claude',
      '--detach',
      '--no-viewer',
      '--no-sandbox',
      '--working-copy',
      'in-place',
      '--cwd',
      work,
    ],
    env,
    log,
  );
  return waitFor('the launched session to start its agent', 120_000, log, async () => {
    const seen = fs.existsSync(ids) ? fs.readFileSync(ids, 'utf8') : '';
    const fresh = seen.split('\n').filter(id => id && !before.split('\n').includes(id));
    return fresh[0];
  });
}

/** The hub's own records of `ids`, once it has every one of them. */
async function hubLists(hub: Hub, ids: string[], log: TestLog) {
  return waitFor('the hub to list every direct session', 240_000, log, async () => {
    const list = (await hub.getJson('/api/v1/sessions?perPage=200')) as {
      items: Array<{ id: string; status: string; workspace?: { host?: string } }>;
    };
    const found = ids.map(id => list.items.find(item => item.id === id));
    return found.every(item => item && item.status === 'running') ? found : undefined;
  });
}

test('test_hub_dashboard_lists_direct_sessions', async ({ page }) => {
  const log = new TestLog('test_hub_dashboard_lists_direct_sessions', 'webui-term');
  const root = tempRoot('hub-dash');
  const pageErrors: string[] = [];
  page.on('pageerror', error => {
    pageErrors.push(String(error));
    log.record(`pageerror: ${String(error)}`);
  });
  const procs: Array<{ stop: () => Promise<void> }> = [];
  let stopSessions: () => Promise<void> = async () => undefined;
  try {
    const hub = await startHub(root, log);
    procs.push(hub.proc);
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

    // A task created on the hub itself: with one task listed, the dashboard
    // shows its task view. Whatever becomes of its own session, the task is
    // listed, as the real hub's tasks are, and its session is the task's.
    const hubTask = await fetch(`${hub.restBase}/api/v1/tasks`, {
      method: 'POST',
      headers: { Authorization: `ApiKey ${hub.apiKey}`, 'Content-Type': 'application/json' },
      body: JSON.stringify({
        prompt: 'A task created on the hub',
        repo: { mode: 'none' },
        runtime: { type: 'local' },
        agents: [{ type: 'claude', version: 'latest' }],
        output: { format: 'text', flavor: 'native', nonInteractive: true },
      }),
    });
    log.record(`POST /api/v1/tasks at the hub: ${hubTask.status} ${await hubTask.text()}`);
    ensure(hubTask.ok, `the hub creates its task (${hubTask.status})`, log);

    // Two hosts, each with direct sessions the hub learns of only from it.
    const hosts = [
      { name: 'host-a', sessions: 2 },
      { name: 'host-b', sessions: 1 },
    ];
    const direct: Array<{ id: string; host: string; restUrl: string }> = [];
    stopSessions = async () => {
      // A detached session outlives its daemon: stop each one this test made.
      for (const session of direct) {
        await fetch(`${session.restUrl}/api/v1/sessions/${session.id}/stop`, {
          method: 'POST',
        }).catch(() => undefined);
      }
    };
    for (const host of hosts) {
      const hostRoot = path.join(root, host.name);
      const work = path.join(hostRoot, 'work');
      fs.mkdirSync(work, { recursive: true });
      for (const args of [
        ['init', '-q', '-b', 'main'],
        [
          '-c',
          'user.email=fixture@test.invalid',
          '-c',
          'user.name=Fixture',
          'commit',
          '-q',
          '--allow-empty',
          '-m',
          'base',
        ],
      ]) {
        execFileSync('git', args, { cwd: work });
      }
      const ids = path.join(hostRoot, 'session-ids');
      const binDir = path.join(hostRoot, 'bin');
      const claude = standIn(binDir, host.name, ids);
      const agentEnv = {
        PATH: `${binDir}:${process.env.PATH ?? ''}`,
        AH_CLAUDE_BINARY: claude,
        // `ah claude` requires a credential before it starts the agent; the
        // stand-in uses none. Not a key.
        ANTHROPIC_API_KEY: 'sk-ant-hub-dashboard-stand-in-not-a-key',
        AH_DEVICE_NAME: host.name,
      };
      const workstation = await startWorkstation(hostRoot, hub, log, agentEnv);
      procs.push(workstation.proc);
      for (let i = 0; i < host.sessions; i++) {
        const id = await launch({ ...workstation.env, ...agentEnv }, work, ids, log);
        direct.push({ id, host: host.name, restUrl: workstation.restUrl });
      }
    }
    const records = await hubLists(
      hub,
      direct.map(session => session.id),
      log,
    );
    log.record(`the hub's records: ${JSON.stringify(records)}`);
    for (const [index, session] of direct.entries()) {
      expect(records[index]?.workspace?.host, 'the hub knows each session by its host').toBe(
        session.host,
      );
    }

    // --- signed in, the dashboard lists the task and every direct session --
    await page.goto(`${hub.restBase}/auth/password`, { waitUntil: 'domcontentloaded' });
    await page.locator('#webui-password').fill(PASSWORD);
    await page.getByRole('button', { name: 'Sign in' }).click();
    await expect(page).toHaveURL(`${hub.restBase}/`, { timeout: 60_000 });
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 120_000,
    });
    await expect(
      page.getByRole('button', { name: /Open task .*A task created on the hub/ }),
    ).toBeVisible({ timeout: 120_000 });
    for (const session of direct) {
      const card = page.locator(`[data-testid="task-card"][data-task-id="${session.id}"]`);
      await expect(card, `direct session ${session.id} on ${session.host}`).toBeVisible({
        timeout: 120_000,
      });
      await expect(card.locator('[data-testid="task-title-link"]')).toHaveText(
        `Claude on ${session.host}`,
      );
      await expect(card.locator('[data-testid="session-host"]')).toHaveText(session.host);
    }
    log.record('the dashboard lists the hub task and every direct session');

    // --- the status filter is the server's ---------------------------------
    const status = page.getByRole('combobox', { name: 'Filter sessions by status' });
    // The server applies the filter: the list is fetched again with it.
    const filtered = page.waitForRequest(request =>
      /\/api\/v1\/sessions\?.*status=completed/.test(request.url()),
    );
    await status.selectOption('completed');
    await filtered;
    for (const session of direct) {
      await expect(
        page.locator(`[data-testid="task-card"][data-task-id="${session.id}"]`),
      ).toHaveCount(0, { timeout: 60_000 });
    }
    await status.selectOption('running');
    for (const session of direct) {
      await expect(
        page.locator(`[data-testid="task-card"][data-task-id="${session.id}"]`),
      ).toBeVisible({ timeout: 60_000 });
    }
    log.record('the status filter narrows the direct sessions');

    // --- a card opens its session's task-details page ----------------------
    const first = direct[0]!;
    await page
      .locator(`[data-testid="task-card"][data-task-id="${first.id}"]`)
      .locator('[data-testid="task-title-link"]')
      .click();
    await expect(page).toHaveURL(new RegExp(`/tasks/${first.id}$`));
    await expect(page.locator('[data-testid="center-view-tab-terminal"]')).toBeVisible({
      timeout: 120_000,
    });
    expect(pageErrors, `no page error; ${log.context()}`).toEqual([]);
    log.record('passed');
  } catch (error) {
    log.record(`FAILED: ${String(error)}`);
    throw new Error(`${String(error)}; ${log.context()}`);
  } finally {
    await stopSessions();
    for (const proc of procs.reverse()) {
      await proc.stop();
    }
    removeRoot(root);
  }
});
