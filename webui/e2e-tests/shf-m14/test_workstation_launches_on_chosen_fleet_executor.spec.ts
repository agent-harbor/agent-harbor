/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Self-Hosted-Fleet M14 — `test_workstation_launches_on_chosen_fleet_executor`.
 *
 * A task launched from the workstation's local WebUI with a connected server
 * and one of its executors selected in the launch options runs on that
 * enrolled executor of the hub, and the page reports it with its origin.
 *
 * Everything is real (`fleet-harness.ts`): an `ah server start` hub, two
 * `ah server enrollment-agent` executors enrolled through `ah login --bootstrap-token-file`,
 * and the workstation's `ah daemon serve` whose catalog names the hub, which
 * serves the CSR WebUI this test drives. The browser talks to the workstation
 * daemon only; the daemon creates the task on the hub over its connection.
 * The assertions are made where the task arrived: the hub's own record of
 * which executor it placed the session on, and the stand-in agent's run
 * marker on that executor (and its absence on the other one).
 */

import { expect, test } from '@playwright/test';

import {
  type Executor,
  TestLog,
  enrollExecutor,
  ensure,
  removeRoot,
  runs,
  startHub,
  startWorkstation,
  tempRoot,
  waitFor,
} from './fleet-harness';

test('test_workstation_launches_on_chosen_fleet_executor', async ({ page }) => {
  const log = new TestLog('test_workstation_launches_on_chosen_fleet_executor');
  const root = tempRoot('m14-webui');
  const pageErrors: string[] = [];
  page.on('pageerror', error => {
    pageErrors.push(String(error));
    log.record(`pageerror: ${String(error)}`);
  });
  const procs: Array<{ stop: () => Promise<void> }> = [];
  try {
    const hub = await startHub(root, log);
    procs.push(hub.proc);
    const execA: Executor = await enrollExecutor(hub, root, 'm14-webui-a', log);
    procs.push(execA.proc);
    const execB: Executor = await enrollExecutor(hub, root, 'm14-webui-b', log);
    procs.push(execB.proc);
    const workstation = await startWorkstation(root, hub, log);
    procs.push(workstation.proc);

    // Signed in to the workstation's WebUI with a one-time link.
    await page.goto(await workstation.loginUrl());

    // A draft through the daemon's draft contract: no repository (the
    // portable baseline for an enrolled executor) and the stand-in's agent.
    const seeded = await page.request.post(`${workstation.restUrl}/api/v1/drafts`, {
      data: {
        prompt: 'Self-Hosted-Fleet M14 browser launch probe',
        repo: { mode: 'none' },
        agents: [{ type: 'claude', version: 'latest', instances: 1 }],
        runtime: { type: 'local' },
        delivery: { mode: 'patch' },
      },
    });
    ensure(seeded.ok(), `seeding the draft answered ${seeded.status()}`, log);
    const draftId = ((await seeded.json()) as { id: string }).id;
    log.record(`seeded draft ${draftId}`);

    await page.goto(`${workstation.restUrl}/dashboard`, { waitUntil: 'domcontentloaded' });
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 120_000,
    });
    const draft = page.locator(`#draft-task-${draftId}`);
    await expect(draft).toBeVisible();
    await expect(draft.locator('[data-testid="draft-task-textarea"]')).toHaveValue(
      'Self-Hosted-Fleet M14 browser launch probe',
    );

    // The advanced launch options offer the hub, then its executors.
    await draft.getByRole('button', { name: 'Launch options' }).click();
    const fleet = page.locator('[data-testid="launch-fleet-section"]');
    await expect(fleet).toBeVisible();
    await page.locator('[data-testid="launch-fleet-server"]').selectOption('hub');
    const executorPicker = page.locator('[data-testid="launch-fleet-executor"]');
    await expect(executorPicker.locator(`option[value="${execB.executorId}"]`)).toHaveCount(1);
    await expect(executorPicker.locator(`option[value="${execA.executorId}"]`)).toHaveCount(1);
    await executorPicker.selectOption(execB.executorId);
    log.record(`chose hub / ${execB.executorId}`);
    await page.locator('[data-testid="launch-options-apply"]').click();

    // The page reports the launch with its origin: the server and executor.
    const notice = page.locator('[data-testid="fleet-launch-notice"]').first();
    await expect(notice).toBeVisible();
    await expect(notice).toHaveAttribute('data-server', 'hub');
    await expect(notice).toHaveAttribute('data-executor', execB.executorId);
    const sessionId = await notice.getAttribute('data-session-id');
    ensure(sessionId, 'the notice names the session', log);
    log.record(`launched session ${sessionId}`);

    // Server side: the hub placed the session on the chosen executor ...
    const info = await waitFor('the hub to report the placement', 120_000, log, async () => {
      const body = await hub.getJson(`/api/v1/sessions/${sessionId}/info`);
      return body.executorId ? body : undefined;
    });
    log.record(`hub session info: ${JSON.stringify(info)}`);
    expect(info.executorId).toBe(execB.executorId);

    // ... and that executor ran it, while the other one ran nothing.
    await waitFor('the chosen executor to run the session', 240_000, log, async () =>
      runs(execB).length > 0 ? true : undefined,
    );
    log.record(`runs on ${execB.executorId}: ${JSON.stringify(runs(execB))}`);
    expect(runs(execA)).toEqual([]);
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
