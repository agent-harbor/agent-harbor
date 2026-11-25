/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Enabled-Practices EP5: the WebUI shows a practice-owned scheduled task as
 * managed by its practice, and relays the server's refusal to delete it.
 *
 * # What is real and what is replaced (and why)
 *
 * Real: the list and detail components, their view-models and the real
 * `ScheduledTasksClient`, so the URLs, verbs and the error path a refusal
 * takes are the production ones.
 *
 * Replaced, at the process boundary only: `globalThis.fetch`. The browser
 * would call a running Agent Harbor server; these answers are shaped exactly
 * like that server's (an owned task carries `owner`; deleting it answers
 * `409 scheduled_task_managed` with a `detail` naming the Extension and the
 * option). The server side of the refusal is tested against a real server in
 * `tests/e2e-tests/acp-client-runs-scenario/tests/practice_schedules_e2e.rs`
 * (`e2e_practices_schedule_owned_edit_refusals`).
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';

import { ScheduledTasksList } from '@agent-harbor/webui-shared/components/scheduled-tasks/ScheduledTasksList';
import { ScheduledTaskDetail } from '@agent-harbor/webui-shared/components/scheduled-tasks/ScheduledTaskDetail';
import {
  ScheduledTasksClient,
  managedByLabel,
  type ScheduledTaskDto,
} from '@agent-harbor/webui-shared/services/scheduled-tasks-client';
import { ScheduledTasksListVM } from '@agent-harbor/webui-shared/viewmodel/scheduled-tasks-list-vm';
import { ScheduledTaskDetailVM } from '@agent-harbor/webui-shared/viewmodel/scheduled-task-detail-vm';

const BASE = 'http://server.test/api/v1';

const REFUSAL =
  "this scheduled task is managed by practice Fixture practice (Extension 'fixture-practice', " +
  "part 'check'): it cannot be deleted; disable the Extension " +
  '(extensions.fixture-practice.enabled = false) to retire it, or pause it';

function task(id: string, owned: boolean): ScheduledTaskDto {
  return {
    id,
    tenant_id: 'org',
    name: owned ? `practice:fixture-practice/schedule/check@workspace:ws_A` : 'manual-check',
    description: null,
    status: 'Enabled',
    paused_until: null,
    schedule: { trigger: { kind: 'interval', every_secs: 1800 }, timezone: 'UTC', jitter_secs: 0 },
    target: { kind: 'task', task_payload_json: {} },
    concurrency_policy: 'Forbid',
    misfire_policy: { kind: 'run_once' },
    history_retention: {},
    next_fire_at: '2026-10-04T12:50:00Z',
    last_fire_at: null,
    last_run_state: null,
    consecutive_failure_count: 0,
    timeout_secs: null,
    notify_on_failure: false,
    created_at: '2026-10-04T12:20:00Z',
    updated_at: '2026-10-04T12:20:00Z',
    workspace_uid: owned ? 'ws_A' : null,
    repository_id: null,
    retired_at: null,
    owner: owned
      ? {
          extension: 'fixture-practice',
          part_kind: 'schedule',
          part_id: 'check',
          scope: { kind: 'workspace', workspace_id: 'ws_A' },
          extension_title: 'Fixture practice',
          on_retire: 'finish',
          controls: { recurrence: 'interval' },
          error:
            "extension 'fixture-practice' schedule 'check': every (option 'interval'): '90s' is not a whole number of minutes",
        }
      : null,
  };
}

/** A fetch answering like the server: the owned task refuses deletion. */
function serverFetch(calls: string[]) {
  return vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    const method = init?.method ?? 'GET';
    calls.push(`${method} ${url.replace(BASE, '')}`);
    const json = (status: number, body: unknown) =>
      new Response(JSON.stringify(body), {
        status,
        headers: { 'Content-Type': 'application/json' },
      });
    if (method === 'GET' && url === `${BASE}/scheduled-tasks`) {
      return json(200, { items: [task('owned', true), task('manual', false)] });
    }
    if (method === 'GET' && url === `${BASE}/scheduled-tasks/owned`) {
      return json(200, task('owned', true));
    }
    if (method === 'GET' && url.startsWith(`${BASE}/scheduled-tasks/owned/runs`)) {
      return json(200, { items: [] });
    }
    if (method === 'DELETE' && url === `${BASE}/scheduled-tasks/owned`) {
      return json(409, {
        error: 'scheduled_task_managed',
        id: 'owned',
        field: 'delete',
        extension: 'fixture-practice',
        option: null,
        detail: REFUSAL,
      });
    }
    if (method === 'POST' && url === `${BASE}/scheduled-tasks/owned/pause`) {
      return json(200, { ...task('owned', true), status: 'Paused' });
    }
    return json(404, { error: 'unexpected', detail: `${method} ${url}` });
  });
}

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe('practice-owned scheduled tasks in the WebUI', () => {
  it('labels only owned tasks as managed by their practice', () => {
    expect(managedByLabel(task('owned', true))).toBe('practice Fixture practice');
    expect(managedByLabel(task('manual', false))).toBeUndefined();
  });

  it('the list marks the owned row and relays the refusal to delete it', async () => {
    const calls: string[] = [];
    const client = new ScheduledTasksClient({ baseUrl: BASE, fetch: serverFetch(calls) });
    const vm = new ScheduledTasksListVM({ client });
    render(() => <ScheduledTasksList vm={vm} />);

    const badge = await screen.findByTestId('managed-badge-owned');
    expect(badge.textContent).toContain('Managed by practice Fixture practice');
    expect(screen.queryByTestId('managed-badge-manual')).toBeNull();

    fireEvent.click(screen.getByTestId('delete-button-owned'));
    const banner = await screen.findByTestId('scheduled-tasks-error');
    expect(banner.textContent).toBe(REFUSAL);
    expect(calls).toContain('DELETE /scheduled-tasks/owned');
    // The row is still listed: nothing was deleted.
    expect(screen.getByTestId('scheduled-task-row-owned')).toBeTruthy();
  });

  it('the detail page shows the managing practice, its options and the part error, and still pauses', async () => {
    const calls: string[] = [];
    const client = new ScheduledTasksClient({ baseUrl: BASE, fetch: serverFetch(calls) });
    const vm = new ScheduledTaskDetailVM({ client, taskId: 'owned' });
    render(() => <ScheduledTaskDetail vm={vm} />);

    const panel = await screen.findByTestId('scheduled-task-managed');
    expect(panel.textContent).toContain('Managed by practice Fixture practice');
    expect(screen.getByTestId('scheduled-task-control-recurrence').textContent).toContain(
      'option interval',
    );
    expect(screen.getByTestId('scheduled-task-owner-error').textContent).toContain(
      "option 'interval'",
    );

    fireEvent.click(screen.getByTestId('scheduled-task-delete-action'));
    await waitFor(() =>
      expect(screen.getByTestId('scheduled-task-detail-error').textContent).toBe(REFUSAL),
    );

    fireEvent.click(screen.getByTestId('scheduled-task-pause-action'));
    await waitFor(() => expect(calls).toContain('POST /scheduled-tasks/owned/pause'));
  });
});
