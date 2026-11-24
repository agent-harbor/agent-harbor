/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Phase S.8 / Wave D: WebUI Scheduled Task detail ViewModel coverage.
 *
 * Mirrors the list VM test surface but exercises the detail view's
 * task + run-history co-load, the per-task lifecycle actions, and
 * the per-run cancel action.
 */

import { describe, it, expect, beforeEach, vi } from 'vitest';

import { ScheduledTaskDetailVM } from '@agent-harbor/webui-shared/viewmodel/scheduled-task-detail-vm';
import type { ScheduledTasksDetailClient } from '@agent-harbor/webui-shared/viewmodel/scheduled-task-detail-vm';
import type {
  ScheduledTaskDto,
  ScheduledTaskRunDto,
  ScheduledTaskRunListResponse,
} from '@agent-harbor/webui-shared/services/scheduled-tasks-client';

// =============================================================================
// Fixtures
// =============================================================================

function task(id: string, status: 'Enabled' | 'Paused' | 'Disabled'): ScheduledTaskDto {
  return {
    id,
    tenant_id: 't-test',
    name: id,
    description: null,
    status,
    paused_until: null,
    schedule: {
      trigger: { kind: 'cron', expression: '0 * * * *' },
      timezone: 'UTC',
      jitter_secs: 0,
    },
    target: { kind: 'task', task_payload_json: {} },
    concurrency_policy: 'Allow',
    misfire_policy: { kind: 'run_once' },
    history_retention: {},
    next_fire_at: '2026-06-13T01:00:00Z',
    last_fire_at: '2026-06-13T00:00:00Z',
    last_run_state: 'Succeeded',
    consecutive_failure_count: 0,
    timeout_secs: null,
    notify_on_failure: false,
    created_at: '2026-06-12T00:00:00Z',
    updated_at: '2026-06-12T00:00:00Z',
  };
}

function run(
  id: string,
  state: 'Pending' | 'Running' | 'Succeeded' | 'Failed',
): ScheduledTaskRunDto {
  return {
    id,
    scheduled_task_id: 'stk-hourly',
    tenant_id: 't-test',
    fire_at: '2026-06-13T00:00:00Z',
    started_at: state === 'Pending' ? null : '2026-06-13T00:00:01Z',
    ended_at: state === 'Succeeded' || state === 'Failed' ? '2026-06-13T00:00:05Z' : null,
    state,
    target_session_id: null,
    target_task_id: state === 'Succeeded' ? 'task-1' : null,
    error: state === 'Failed' ? 'boom' : null,
    skipped_reason: null,
    failure_reason: null,
    metadata_json: null,
    created_at: '2026-06-13T00:00:00Z',
  };
}

// =============================================================================
// Mock client
// =============================================================================

interface MockDetailClient extends ScheduledTasksDetailClient {
  __getCalls: number;
  __runsCalls: number;
  __pauseCalls: number;
  __resumeCalls: number;
  __triggerCalls: number;
  __deleteCalls: number;
  __cancelCalls: string[];
}

function makeMock(initial: ScheduledTaskDto, runs: ScheduledTaskRunDto[]): MockDetailClient {
  const state = {
    task: initial,
    runs: [...runs],
  };
  const client: MockDetailClient = {
    __getCalls: 0,
    __runsCalls: 0,
    __pauseCalls: 0,
    __resumeCalls: 0,
    __triggerCalls: 0,
    __deleteCalls: 0,
    __cancelCalls: [],
    async getScheduledTask(): Promise<ScheduledTaskDto> {
      client.__getCalls += 1;
      return { ...state.task };
    },
    async listRuns(): Promise<ScheduledTaskRunListResponse> {
      client.__runsCalls += 1;
      return { items: [...state.runs] };
    },
    async pauseScheduledTask(): Promise<void> {
      client.__pauseCalls += 1;
      state.task = { ...state.task, status: 'Paused' };
    },
    async resumeScheduledTask(): Promise<void> {
      client.__resumeCalls += 1;
      state.task = { ...state.task, status: 'Enabled' };
    },
    async triggerScheduledTask(): Promise<Record<string, unknown>> {
      client.__triggerCalls += 1;
      return { run_id: 'run-new' };
    },
    async deleteScheduledTask(): Promise<void> {
      client.__deleteCalls += 1;
      state.task = { ...state.task, status: 'Disabled' };
    },
    async cancelRun(_id: string, runId: string): Promise<void> {
      client.__cancelCalls.push(runId);
      const idx = state.runs.findIndex(r => r.id === runId);
      if (idx >= 0) {
        state.runs[idx] = { ...state.runs[idx], state: 'Cancelled' } as ScheduledTaskRunDto;
      }
    },
  };
  return client;
}

// =============================================================================
// Tests
// =============================================================================

describe('ScheduledTaskDetailVM (Wave D)', () => {
  let mock: MockDetailClient;
  let vm: ScheduledTaskDetailVM;

  beforeEach(() => {
    mock = makeMock(task('stk-hourly', 'Enabled'), [
      run('run-1', 'Succeeded'),
      run('run-2', 'Failed'),
      run('run-3', 'Running'),
    ]);
    vm = new ScheduledTaskDetailVM({ client: mock, taskId: 'stk-hourly' });
  });

  it('detail_view_loads_task_plus_recent_runs', async () => {
    await vm.refresh();
    const state = vm.getState();
    expect(state.loading).toBe(false);
    expect(state.runsLoading).toBe(false);
    expect(state.task?.id).toBe('stk-hourly');
    expect(state.runs).toHaveLength(3);
    expect(mock.__getCalls).toBe(1);
    expect(mock.__runsCalls).toBe(1);
  });

  it('cancel_run_action_calls_cancel_run_endpoint', async () => {
    await vm.refresh();
    expect(mock.__runsCalls).toBe(1);
    await vm.cancelRun('run-3');
    expect(mock.__cancelCalls).toEqual(['run-3']);
    // Cancel triggers a refresh, so getCalls / runsCalls bump by one.
    expect(mock.__getCalls).toBe(2);
    expect(mock.__runsCalls).toBe(2);
    const cancelled = vm.getState().runs.find(r => r.id === 'run-3');
    expect(cancelled?.state).toBe('Cancelled');
  });

  it('pause_action_then_refresh_shows_new_status', async () => {
    await vm.refresh();
    await vm.pause();
    expect(mock.__pauseCalls).toBe(1);
    expect(mock.__getCalls).toBe(2);
    expect(vm.getState().task?.status).toBe('Paused');
  });

  it('resume_action_then_refresh_shows_new_status', async () => {
    await vm.refresh();
    await vm.resume();
    expect(mock.__resumeCalls).toBe(1);
    expect(vm.getState().task?.status).toBe('Enabled');
  });

  it('trigger_action_calls_trigger_endpoint', async () => {
    await vm.refresh();
    await vm.trigger();
    expect(mock.__triggerCalls).toBe(1);
    // The refresh after trigger picks up any new run; we only assert
    // the round-trip happened.
    expect(mock.__getCalls).toBe(2);
  });

  it('delete_action_invokes_confirm_hook', async () => {
    const confirm = vi.fn(() => true);
    const customVM = new ScheduledTaskDetailVM({
      client: mock,
      taskId: 'stk-hourly',
      confirmDelete: confirm,
    });
    await customVM.refresh();
    await customVM.delete();
    expect(confirm).toHaveBeenCalledTimes(1);
    expect(mock.__deleteCalls).toBe(1);
    expect(customVM.getState().task?.status).toBe('Disabled');
  });

  it('delete_action_skips_when_confirm_returns_false', async () => {
    const confirm = vi.fn(() => false);
    const customVM = new ScheduledTaskDetailVM({
      client: mock,
      taskId: 'stk-hourly',
      confirmDelete: confirm,
    });
    await customVM.refresh();
    await customVM.delete();
    expect(confirm).toHaveBeenCalledTimes(1);
    expect(mock.__deleteCalls).toBe(0);
  });
});
