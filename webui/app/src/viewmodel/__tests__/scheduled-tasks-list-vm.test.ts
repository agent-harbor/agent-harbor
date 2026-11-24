/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Phase S.8 / Wave D: WebUI Scheduled Tasks list ViewModel coverage.
 *
 * Drives =ScheduledTasksListVM= against a vitest-mocked
 * =ScheduledTasksListClient= so every assertion runs without a
 * browser session.  Backend integration tests live in
 * =crates/ah-rest-server/tests/scheduled_tasks_*.rs=.
 */

import { describe, it, expect, beforeEach, vi } from 'vitest';

import { ScheduledTasksListVM } from '@agent-harbor/webui-shared/viewmodel/scheduled-tasks-list-vm';
import type { ScheduledTasksListClient } from '@agent-harbor/webui-shared/viewmodel/scheduled-tasks-list-vm';
import type {
  ScheduledTaskDto,
  ScheduledTaskListResponse,
} from '@agent-harbor/webui-shared/services/scheduled-tasks-client';

// =============================================================================
// Mock client + fixture rows
// =============================================================================

function row(name: string, status: 'Enabled' | 'Paused' | 'Disabled'): ScheduledTaskDto {
  return {
    id: `stk-${name}`,
    tenant_id: 't-test',
    name,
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

interface MockClient extends ScheduledTasksListClient {
  __rows: ScheduledTaskDto[];
  __listCalls: number;
  __pauseCalls: string[];
  __resumeCalls: string[];
  __triggerCalls: string[];
  __deleteCalls: string[];
}

function makeMock(initialRows: ScheduledTaskDto[]): MockClient {
  const state = {
    rows: [...initialRows],
    listCalls: 0,
    pauseCalls: [] as string[],
    resumeCalls: [] as string[],
    triggerCalls: [] as string[],
    deleteCalls: [] as string[],
  };
  const client: MockClient = {
    __rows: state.rows,
    __listCalls: 0,
    __pauseCalls: state.pauseCalls,
    __resumeCalls: state.resumeCalls,
    __triggerCalls: state.triggerCalls,
    __deleteCalls: state.deleteCalls,
    async listScheduledTasks(): Promise<ScheduledTaskListResponse> {
      client.__listCalls += 1;
      return { items: [...state.rows] };
    },
    async pauseScheduledTask(id: string): Promise<void> {
      state.pauseCalls.push(id);
      const idx = state.rows.findIndex(r => r.id === id);
      if (idx >= 0) {
        state.rows[idx] = { ...state.rows[idx], status: 'Paused' } as ScheduledTaskDto;
      }
    },
    async resumeScheduledTask(id: string): Promise<void> {
      state.resumeCalls.push(id);
      const idx = state.rows.findIndex(r => r.id === id);
      if (idx >= 0) {
        state.rows[idx] = { ...state.rows[idx], status: 'Enabled' } as ScheduledTaskDto;
      }
    },
    async triggerScheduledTask(id: string): Promise<Record<string, unknown>> {
      state.triggerCalls.push(id);
      return { run_id: `run-${id}` };
    },
    async deleteScheduledTask(id: string): Promise<void> {
      state.deleteCalls.push(id);
      state.rows = state.rows.filter(r => r.id !== id);
      client.__rows = state.rows;
    },
  };
  return client;
}

// =============================================================================
// Tests
// =============================================================================

describe('ScheduledTasksListVM (Wave D)', () => {
  let mock: MockClient;
  let vm: ScheduledTasksListVM;

  beforeEach(() => {
    mock = makeMock([row('hourly', 'Enabled'), row('nightly', 'Paused'), row('weekly', 'Enabled')]);
    vm = new ScheduledTasksListVM({ client: mock });
  });

  it('list_view_renders_seeded_tasks', async () => {
    await vm.refresh();
    const state = vm.getState();
    expect(state.loading).toBe(false);
    expect(state.error).toBeUndefined();
    expect(state.items.map(r => r.name)).toEqual(['hourly', 'nightly', 'weekly']);
    expect(mock.__listCalls).toBe(1);
  });

  it('pause_action_calls_pause_endpoint_then_refetches', async () => {
    await vm.refresh();
    expect(mock.__listCalls).toBe(1);
    await vm.pause('stk-hourly');
    expect(mock.__pauseCalls).toEqual(['stk-hourly']);
    // The mutation triggers a refresh, so listCalls bumps to 2.
    expect(mock.__listCalls).toBe(2);
    const updated = vm.getState().items.find(r => r.id === 'stk-hourly');
    expect(updated?.status).toBe('Paused');
  });

  it('resume_action_calls_resume_endpoint', async () => {
    await vm.refresh();
    await vm.resume('stk-nightly');
    expect(mock.__resumeCalls).toEqual(['stk-nightly']);
    expect(mock.__listCalls).toBe(2);
    const updated = vm.getState().items.find(r => r.id === 'stk-nightly');
    expect(updated?.status).toBe('Enabled');
  });

  it('trigger_action_calls_trigger_endpoint', async () => {
    await vm.refresh();
    await vm.trigger('stk-hourly');
    expect(mock.__triggerCalls).toEqual(['stk-hourly']);
    expect(mock.__listCalls).toBe(2);
  });

  it('delete_action_calls_delete_endpoint_with_confirm', async () => {
    const confirm = vi.fn(() => true);
    const customVM = new ScheduledTasksListVM({ client: mock, confirmDelete: confirm });
    await customVM.refresh();
    await customVM.delete('stk-hourly');
    expect(confirm).toHaveBeenCalledTimes(1);
    expect(mock.__deleteCalls).toEqual(['stk-hourly']);
    // After delete, the refreshed list omits the deleted row.
    expect(customVM.getState().items.map(r => r.id)).not.toContain('stk-hourly');
  });

  it('delete_action_skips_when_confirm_returns_false', async () => {
    const confirm = vi.fn(() => false);
    const customVM = new ScheduledTasksListVM({ client: mock, confirmDelete: confirm });
    await customVM.refresh();
    await customVM.delete('stk-hourly');
    expect(confirm).toHaveBeenCalledTimes(1);
    expect(mock.__deleteCalls).toEqual([]);
    // No refresh fires because the action was skipped before the
    // network call.
    expect(mock.__listCalls).toBe(1);
  });

  it('refresh_surfaces_client_errors_without_dropping_existing_items', async () => {
    // First refresh seeds the items.
    await vm.refresh();
    expect(vm.getState().items).toHaveLength(3);
    // Now make the next list call reject.
    mock.listScheduledTasks = vi.fn(async () => {
      throw new Error('network down');
    });
    await vm.refresh();
    const state = vm.getState();
    expect(state.error).toMatch(/network down/);
    expect(state.items).toHaveLength(3);
    expect(state.loading).toBe(false);
  });

  it('pause_marks_row_pending_during_in_flight_request', async () => {
    await vm.refresh();
    let pauseResolve: () => void = () => {};
    mock.pauseScheduledTask = vi.fn(
      (_id: string) =>
        new Promise<void>(resolve => {
          pauseResolve = resolve;
        }),
    );
    const promise = vm.pause('stk-hourly');
    // Mid-flight: pendingActions contains the row id.
    expect(vm.getState().pendingActions.has('stk-hourly')).toBe(true);
    pauseResolve();
    await promise;
    expect(vm.getState().pendingActions.has('stk-hourly')).toBe(false);
  });
});
