/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Phase S.8 / Wave G: Playwright pass for the WebUI Scheduled Tasks
 * dashboard pages (list + detail).
 *
 * The Wave D code under
 * =webui/shared/src/components/scheduled-tasks/= ships stable
 * =data-testid= attributes specifically for this pass.  The spec stubs
 * every relevant =/api/v1/scheduled-tasks*= REST call via
 * =page.route= so the dashboard surface is exercised end-to-end without
 * a real scheduled-tasks backend.
 *
 * Verification entries: the "WebUI dashboard 'Scheduled Tasks' page"
 * deferred-work item in specs/Public/Scheduled-Tasks.milestones.org §S.8.
 */

import { expect, test, type Page } from '@playwright/test';
import { MockServerClient } from '../test-helpers/mock-server';

type ScheduledTaskFixture = {
  id: string;
  name: string;
  status: 'Enabled' | 'Paused' | 'Disabled';
  cron: string;
};

function makeTask(input: ScheduledTaskFixture) {
  return {
    id: input.id,
    tenant_id: 'test-tenant',
    name: input.name,
    description: null,
    status: input.status,
    paused_until: null,
    schedule: {
      trigger: { kind: 'cron', expression: input.cron },
      timezone: 'UTC',
      jitter_secs: 0,
    },
    target: {},
    concurrency_policy: 'Allow',
    misfire_policy: { kind: 'RunOnce' },
    history_retention: { max_runs: 100, max_age_days: 30 },
    next_fire_at: '2026-06-13T01:00:00Z',
    last_fire_at: '2026-06-13T00:00:00Z',
    last_run_state: 'Succeeded',
    consecutive_failure_count: 0,
    timeout_secs: null,
    notify_on_failure: false,
    created_at: '2026-06-10T00:00:00Z',
    updated_at: '2026-06-12T00:00:00Z',
  };
}

function makeRun(id: string, state: string, taskId: string) {
  return {
    id,
    scheduled_task_id: taskId,
    tenant_id: 'test-tenant',
    fire_at: '2026-06-13T00:00:00Z',
    started_at: state === 'Pending' ? null : '2026-06-13T00:00:00Z',
    ended_at: state === 'Succeeded' || state === 'Failed' ? '2026-06-13T00:00:05Z' : null,
    state,
    target_session_id: null,
    target_task_id: 'task-' + id,
    error: null,
    skipped_reason: null,
    failure_reason: null,
    metadata_json: null,
    created_at: '2026-06-13T00:00:00Z',
  };
}

/** Helper that installs a mutable list-state for the GET /scheduled-tasks route. */
async function installListRoute(
  page: Page,
  ref: { tasks: ReturnType<typeof makeTask>[] },
): Promise<{ calls: number }> {
  const counter = { calls: 0 };
  await page.route('**/api/v1/scheduled-tasks**', async (route, req) => {
    const url = req.url();
    // Only handle the bare list endpoint (no /:id suffix, no sub-resources).
    // The list endpoint matches "/scheduled-tasks" or "/scheduled-tasks?...".
    const m = url.match(/\/scheduled-tasks(\?.*)?$/);
    if (!m || req.method() !== 'GET') {
      return route.fallback();
    }
    counter.calls += 1;
    await route.fulfill({
      status: 200,
      contentType: 'application/json',
      body: JSON.stringify({ items: ref.tasks }),
    });
  });
  return counter;
}

test.describe('S.8 — Scheduled Tasks dashboard page', () => {
  test('e2e_scheduled_tasks_list_renders_seeded_rows', async ({ page }) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('scheduled-tasks-list-render');

    const tasksRef = {
      tasks: [
        makeTask({ id: 'st-1', name: 'Daily report', status: 'Enabled', cron: '0 9 * * *' }),
        makeTask({ id: 'st-2', name: 'Hourly scan', status: 'Paused', cron: '0 * * * *' }),
        makeTask({ id: 'st-3', name: 'Weekly digest', status: 'Enabled', cron: '0 12 * * 1' }),
      ],
    };
    await installListRoute(page, tasksRef);

    try {
      const params = new URLSearchParams(context.getQueryParams());
      await page.goto(`/scheduled-tasks?${params.toString()}`, { waitUntil: 'domcontentloaded' });

      await expect(page.getByTestId('scheduled-tasks-list')).toBeVisible({ timeout: 15_000 });
      await expect(page.getByTestId('scheduled-task-row-st-1')).toBeVisible();
      await expect(page.getByTestId('scheduled-task-row-st-2')).toBeVisible();
      await expect(page.getByTestId('scheduled-task-row-st-3')).toBeVisible();
      await expect(page.getByTestId('scheduled-task-row-st-1')).toContainText('Daily report');
      await expect(page.getByTestId('scheduled-task-row-st-2')).toContainText('Hourly scan');
      await expect(page.getByTestId('scheduled-task-row-st-3')).toContainText('Weekly digest');
    } finally {
      await context.cleanup();
    }
  });

  test('e2e_scheduled_tasks_pause_action_flips_status', async ({ page }) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('scheduled-tasks-pause');

    const tasksRef = {
      tasks: [
        makeTask({ id: 'st-pause-1', name: 'Pauseable', status: 'Enabled', cron: '0 * * * *' }),
      ],
    };
    await installListRoute(page, tasksRef);

    let pauseCalls = 0;
    await page.route('**/api/v1/scheduled-tasks/st-pause-1/pause', async route => {
      pauseCalls += 1;
      // Mutate the list state so the next GET reflects the new status.
      tasksRef.tasks = tasksRef.tasks.map(t =>
        t.id === 'st-pause-1' ? { ...t, status: 'Paused' as const } : t,
      );
      await route.fulfill({
        status: 204,
        contentType: 'application/json',
        body: '',
      });
    });

    try {
      const params = new URLSearchParams(context.getQueryParams());
      await page.goto(`/scheduled-tasks?${params.toString()}`, { waitUntil: 'domcontentloaded' });
      await expect(page.getByTestId('pause-button-st-pause-1')).toBeVisible({ timeout: 15_000 });

      await page.getByTestId('pause-button-st-pause-1').click();
      await expect.poll(() => pauseCalls, { timeout: 5_000 }).toBe(1);

      // After re-fetch, the row should display "Paused" + show a resume button.
      await expect(page.getByTestId('resume-button-st-pause-1')).toBeVisible({ timeout: 5_000 });
      await expect(page.getByTestId('scheduled-task-row-st-pause-1')).toContainText('Paused');
    } finally {
      await context.cleanup();
    }
  });

  test('e2e_scheduled_tasks_resume_action_flips_status', async ({ page }) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('scheduled-tasks-resume');

    const tasksRef = {
      tasks: [
        makeTask({ id: 'st-resume-1', name: 'Resumable', status: 'Paused', cron: '0 * * * *' }),
      ],
    };
    await installListRoute(page, tasksRef);

    let resumeCalls = 0;
    await page.route('**/api/v1/scheduled-tasks/st-resume-1/resume', async route => {
      resumeCalls += 1;
      tasksRef.tasks = tasksRef.tasks.map(t =>
        t.id === 'st-resume-1' ? { ...t, status: 'Enabled' as const } : t,
      );
      await route.fulfill({ status: 204, contentType: 'application/json', body: '' });
    });

    try {
      const params = new URLSearchParams(context.getQueryParams());
      await page.goto(`/scheduled-tasks?${params.toString()}`, { waitUntil: 'domcontentloaded' });
      await expect(page.getByTestId('resume-button-st-resume-1')).toBeVisible({ timeout: 15_000 });

      await page.getByTestId('resume-button-st-resume-1').click();
      await expect.poll(() => resumeCalls, { timeout: 5_000 }).toBe(1);

      // After re-fetch, the row should display "Enabled" + show a pause button.
      await expect(page.getByTestId('pause-button-st-resume-1')).toBeVisible({ timeout: 5_000 });
      await expect(page.getByTestId('scheduled-task-row-st-resume-1')).toContainText('Enabled');
    } finally {
      await context.cleanup();
    }
  });

  test('e2e_scheduled_tasks_trigger_action_records_run', async ({ page }) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('scheduled-tasks-trigger');

    const tasksRef = {
      tasks: [
        makeTask({ id: 'st-trigger-1', name: 'Triggerable', status: 'Enabled', cron: '0 * * * *' }),
      ],
    };
    await installListRoute(page, tasksRef);

    let triggerCalls = 0;
    let triggerBody: unknown = null;
    await page.route('**/api/v1/scheduled-tasks/st-trigger-1/trigger', async route => {
      triggerCalls += 1;
      triggerBody = route.request().postDataJSON();
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ run_id: 'run-1' }),
      });
    });

    try {
      const params = new URLSearchParams(context.getQueryParams());
      await page.goto(`/scheduled-tasks?${params.toString()}`, { waitUntil: 'domcontentloaded' });
      await expect(page.getByTestId('trigger-button-st-trigger-1')).toBeVisible({
        timeout: 15_000,
      });

      await page.getByTestId('trigger-button-st-trigger-1').click();
      await expect.poll(() => triggerCalls, { timeout: 5_000 }).toBe(1);
      expect(triggerBody).toEqual({});
      // Row still present after the action's auto re-fetch.
      await expect(page.getByTestId('scheduled-task-row-st-trigger-1')).toBeVisible();
    } finally {
      await context.cleanup();
    }
  });

  test('e2e_scheduled_tasks_delete_action_removes_row', async ({ page }) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('scheduled-tasks-delete');

    const tasksRef = {
      tasks: [
        makeTask({ id: 'st-del-1', name: 'Doomed', status: 'Enabled', cron: '0 * * * *' }),
        makeTask({ id: 'st-keep', name: 'Survivor', status: 'Enabled', cron: '0 * * * *' }),
      ],
    };
    await installListRoute(page, tasksRef);

    let deleteCalls = 0;
    await page.route('**/api/v1/scheduled-tasks/st-del-1', async (route, req) => {
      if (req.method() !== 'DELETE') {
        return route.fallback();
      }
      deleteCalls += 1;
      tasksRef.tasks = tasksRef.tasks.filter(t => t.id !== 'st-del-1');
      await route.fulfill({ status: 204, contentType: 'application/json', body: '' });
    });

    try {
      const params = new URLSearchParams(context.getQueryParams());
      await page.goto(`/scheduled-tasks?${params.toString()}`, { waitUntil: 'domcontentloaded' });
      await expect(page.getByTestId('delete-button-st-del-1')).toBeVisible({ timeout: 15_000 });

      await page.getByTestId('delete-button-st-del-1').click();
      await expect.poll(() => deleteCalls, { timeout: 5_000 }).toBe(1);

      // The doomed row is gone after the re-fetch; the survivor remains.
      await expect(page.getByTestId('scheduled-task-row-st-del-1')).toHaveCount(0, {
        timeout: 5_000,
      });
      await expect(page.getByTestId('scheduled-task-row-st-keep')).toBeVisible();
    } finally {
      await context.cleanup();
    }
  });

  test('e2e_scheduled_task_detail_renders_runs_history', async ({ page }) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('scheduled-tasks-detail');

    const task = makeTask({
      id: 'st-detail-1',
      name: 'Detailed task',
      status: 'Enabled',
      cron: '0 * * * *',
    });
    const runs = [
      makeRun('run-a', 'Succeeded', task.id),
      makeRun('run-b', 'Succeeded', task.id),
      makeRun('run-c', 'Failed', task.id),
      makeRun('run-d', 'Succeeded', task.id),
      makeRun('run-e', 'Succeeded', task.id),
    ];

    await page.route('**/api/v1/scheduled-tasks/st-detail-1', async (route, req) => {
      if (req.method() !== 'GET') {
        return route.fallback();
      }
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(task),
      });
    });
    await page.route('**/api/v1/scheduled-tasks/st-detail-1/runs**', async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ items: runs }),
      });
    });

    try {
      const params = new URLSearchParams(context.getQueryParams());
      await page.goto(`/scheduled-tasks/st-detail-1?${params.toString()}`, {
        waitUntil: 'domcontentloaded',
      });

      await expect(page.getByTestId('scheduled-task-detail')).toBeVisible({ timeout: 15_000 });
      await expect(page.getByTestId('scheduled-task-detail')).toContainText('Detailed task');

      const panel = page.getByTestId('run-history-panel');
      await expect(panel).toBeVisible();
      for (const r of runs) {
        await expect(page.getByTestId(`scheduled-task-run-row-${r.id}`)).toBeVisible();
      }
    } finally {
      await context.cleanup();
    }
  });

  test('e2e_scheduled_task_cancel_run_calls_endpoint', async ({ page }) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('scheduled-tasks-cancel-run');

    const task = makeTask({
      id: 'st-cancel-1',
      name: 'Cancel host',
      status: 'Enabled',
      cron: '0 * * * *',
    });
    const runs = [
      makeRun('run-pending', 'Pending', task.id),
      makeRun('run-running', 'Running', task.id),
      makeRun('run-done', 'Succeeded', task.id),
    ];

    await page.route('**/api/v1/scheduled-tasks/st-cancel-1', async (route, req) => {
      if (req.method() !== 'GET') {
        return route.fallback();
      }
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify(task),
      });
    });

    let _runsCalls = 0;
    let cancelCalls = 0;
    let cancelledRunId: string | null = null;
    await page.route('**/api/v1/scheduled-tasks/st-cancel-1/runs**', async (route, req) => {
      // Distinguish between GET /runs and POST /runs/{id}/cancel by URL shape.
      if (req.url().match(/\/runs\/[^/]+\/cancel$/)) {
        cancelCalls += 1;
        const m = req.url().match(/\/runs\/([^/]+)\/cancel$/);
        cancelledRunId = m ? m[1] : null;
        // Flip the cancelled run to "Cancelled" so the subsequent re-fetch
        // would surface the new state.
        for (const r of runs) {
          if (r.id === cancelledRunId) {
            r.state = 'Cancelled';
          }
        }
        return route.fulfill({ status: 204, contentType: 'application/json', body: '' });
      }
      _runsCalls += 1;
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ items: runs }),
      });
    });

    try {
      const params = new URLSearchParams(context.getQueryParams());
      await page.goto(`/scheduled-tasks/st-cancel-1?${params.toString()}`, {
        waitUntil: 'domcontentloaded',
      });
      await expect(page.getByTestId('scheduled-task-detail')).toBeVisible({ timeout: 15_000 });

      // The Pending + Running runs each expose a cancel button.
      const pendingCancel = page.getByTestId('scheduled-task-cancel-run-run-pending');
      await expect(pendingCancel).toBeVisible();

      await pendingCancel.click();
      await expect.poll(() => cancelCalls, { timeout: 5_000 }).toBe(1);
      expect(cancelledRunId).toBe('run-pending');
    } finally {
      await context.cleanup();
    }
  });
});
