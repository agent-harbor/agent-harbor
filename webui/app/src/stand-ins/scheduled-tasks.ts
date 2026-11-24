/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Stand-in scheduled-task client (WTA-AREQ10) for the Scheduled Tasks pages:
 * an in-memory tenant holding a manual nightly task, a paused one and a
 * practice-owned one. Mutations change the held tasks the way the server
 * does, and deleting the practice-owned task is refused with the server's
 * `409 scheduled_task_managed` explanation (Enabled-Practices EP5).
 */

import {
  ScheduledTasksClientError,
  type ScheduledTaskDto,
  type ScheduledTaskRunDto,
} from '@agent-harbor/webui-shared/services/scheduled-tasks-client';

import type { ScheduledTasksClientPort } from '../pages/scheduled-tasks/services';

const CREATED = '2026-11-20T09:00:00Z';

function scheduledTask(
  overrides: Partial<ScheduledTaskDto> & Pick<ScheduledTaskDto, 'id' | 'name'>,
): ScheduledTaskDto {
  return {
    tenant_id: 'org',
    description: null,
    status: 'Enabled',
    paused_until: null,
    schedule: {
      trigger: { kind: 'cron', expression: '0 2 * * *' },
      timezone: 'UTC',
      jitter_secs: 0,
    },
    target: { kind: 'task', task_payload_json: {} },
    concurrency_policy: 'Forbid',
    misfire_policy: { kind: 'run_once' },
    history_retention: { max_runs: 50 },
    next_fire_at: '2026-11-25T02:00:00Z',
    last_fire_at: '2026-11-24T02:00:00Z',
    last_run_state: 'Succeeded',
    consecutive_failure_count: 0,
    timeout_secs: 3600,
    notify_on_failure: true,
    created_at: CREATED,
    updated_at: CREATED,
    workspace_uid: null,
    repository_id: null,
    owner: null,
    retired_at: null,
    ...overrides,
  };
}

/** The tenant's scheduled tasks as the stand-in first holds them. */
export const STAND_IN_SCHEDULED_TASKS: readonly ScheduledTaskDto[] = [
  scheduledTask({
    id: 'st-nightly-deps',
    name: 'nightly-dependency-update',
    description: 'Bump dependencies and open a PR when the tests pass.',
  }),
  scheduledTask({
    id: 'st-weekly-audit',
    name: 'weekly-security-audit',
    status: 'Paused',
    paused_until: '2026-12-01T00:00:00Z',
    schedule: {
      trigger: { kind: 'cron', expression: '0 6 * * 1' },
      timezone: 'UTC',
      jitter_secs: 300,
    },
    last_run_state: 'Failed',
    consecutive_failure_count: 2,
  }),
  scheduledTask({
    id: 'st-practice-check',
    name: 'practice:release-checks/schedule/check@workspace:ws_A',
    schedule: { trigger: { kind: 'interval', every_secs: 1800 }, timezone: 'UTC', jitter_secs: 0 },
    next_fire_at: '2026-11-24T12:30:00Z',
    workspace_uid: 'ws_A',
    owner: {
      extension: 'release-checks',
      part_kind: 'schedule',
      part_id: 'check',
      scope: { kind: 'workspace', workspace_id: 'ws_A' },
      extension_title: 'Release checks',
      on_retire: 'finish',
      controls: { recurrence: 'interval' },
      error: null,
    },
  }),
];

function runsOf(task: ScheduledTaskDto): ScheduledTaskRunDto[] {
  const states = ['Succeeded', 'Succeeded', 'Failed', 'Skipped'] as const;
  return states.map((state, index) => {
    const day = String(24 - index).padStart(2, '0');
    return {
      id: `${task.id}-run-${index + 1}`,
      scheduled_task_id: task.id,
      tenant_id: task.tenant_id,
      fire_at: `2026-11-${day}T02:00:00Z`,
      started_at: `2026-11-${day}T02:00:04Z`,
      ended_at: state === 'Skipped' ? null : `2026-11-${day}T02:11:30Z`,
      state,
      target_session_id: state === 'Skipped' ? null : `sess-${task.id}-${index + 1}`,
      error: state === 'Failed' ? 'tests failed after the dependency bump' : null,
      skipped_reason: state === 'Skipped' ? 'previous run still active (Forbid)' : null,
      created_at: `2026-11-${day}T02:00:00Z`,
    };
  });
}

function refusal(task: ScheduledTaskDto): ScheduledTasksClientError {
  const owner = task.owner!;
  const title = owner.extension_title ?? owner.extension;
  return new ScheduledTasksClientError(409, {
    error: 'scheduled_task_managed',
    detail:
      `this scheduled task is managed by practice ${title} (Extension '${owner.extension}', ` +
      `part '${owner.part_id}'): it cannot be deleted; disable the Extension ` +
      `(extensions.${owner.extension}.enabled = false) to retire it, or pause it`,
  });
}

export interface StandInScheduledTasksOptions {
  /** The tasks the tenant holds (default: {@link STAND_IN_SCHEDULED_TASKS}). */
  tasks?: readonly ScheduledTaskDto[];
  /** When set, every read fails with this message (the server is unreachable). */
  failWith?: string;
}

export function createStandInScheduledTasksClient(
  options: StandInScheduledTasksOptions = {},
): ScheduledTasksClientPort {
  const tasks = new Map(
    (options.tasks ?? STAND_IN_SCHEDULED_TASKS).map(task => [task.id, { ...task }]),
  );
  const runs = new Map([...tasks.values()].map(task => [task.id, runsOf(task)]));

  const find = (id: string): ScheduledTaskDto => {
    if (options.failWith) throw new Error(options.failWith);
    const task = tasks.get(id);
    if (!task) throw new ScheduledTasksClientError(404, { error: 'not_found', detail: id });
    return task;
  };
  const setStatus = (id: string, status: ScheduledTaskDto['status']) => {
    const task = find(id);
    tasks.set(id, { ...task, status, paused_until: null });
  };

  return {
    listScheduledTasks: async () => {
      if (options.failWith) throw new Error(options.failWith);
      return { items: [...tasks.values()] };
    },
    getScheduledTask: async id => find(id),
    listRuns: async id => {
      find(id);
      return { items: runs.get(id) ?? [] };
    },
    pauseScheduledTask: async id => setStatus(id, 'Paused'),
    resumeScheduledTask: async id => setStatus(id, 'Enabled'),
    triggerScheduledTask: async id => {
      const task = find(id);
      const run: ScheduledTaskRunDto = {
        id: `${id}-run-manual-${(runs.get(id)?.length ?? 0) + 1}`,
        scheduled_task_id: id,
        tenant_id: task.tenant_id,
        fire_at: '2026-11-24T12:00:00Z',
        started_at: null,
        state: 'Pending',
        created_at: '2026-11-24T12:00:00Z',
      };
      runs.set(id, [run, ...(runs.get(id) ?? [])]);
      return { run_id: run.id };
    },
    deleteScheduledTask: async id => {
      const task = find(id);
      if (task.owner) throw refusal(task);
      tasks.delete(id);
    },
    cancelRun: async (id, runId) => {
      find(id);
      runs.set(
        id,
        (runs.get(id) ?? []).map(run => (run.id === runId ? { ...run, state: 'Cancelled' } : run)),
      );
    },
  };
}
