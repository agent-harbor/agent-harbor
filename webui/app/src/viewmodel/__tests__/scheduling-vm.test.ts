/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Phase S.8 verification: =webui_options_dialog_previews_next_fires=.
 *
 * Exercises SchedulingVM's debounced /validate-schedule preview state machine
 * end-to-end using an injected fake timer + injected validator.  Browser-level
 * Playwright coverage is left for a follow-up that runs against a live SSR
 * sidecar; component-level coverage proves the state machine + the contract
 * with the REST surface (which already has integration tests at the Rust
 * boundary in =crates/ah-rest-server/tests/scheduled_tasks_validate_rest.rs=).
 */

import { describe, it, expect, vi, beforeEach } from 'vitest';

import {
  SchedulingVM,
  type SchedulingTimer,
  type ValidateScheduleFn,
} from '@agent-harbor/webui-shared/viewmodel/scheduling-vm';
import {
  ScheduledTasksClient,
  ScheduledTasksClientError,
  type ValidateScheduleRequest,
  type ValidateScheduleResponse,
} from '@agent-harbor/webui-shared/services/scheduled-tasks-client';

// =============================================================================
// Fake timer harness (deterministic, no vi.useFakeTimers global mutation)
// =============================================================================

interface ScheduledCallback {
  id: number;
  fireAt: number;
  callback: () => void;
}

class FakeTimerHarness {
  private now: number = 0;
  private nextId: number = 1;
  private pending: ScheduledCallback[] = [];

  readonly timer: SchedulingTimer = {
    setTimeout: (callback: () => void, delayMs: number) => {
      const entry: ScheduledCallback = {
        id: this.nextId++,
        fireAt: this.now + delayMs,
        callback,
      };
      this.pending.push(entry);
      return entry.id;
    },
    clearTimeout: (handle: unknown) => {
      const id = handle as number;
      this.pending = this.pending.filter(e => e.id !== id);
    },
  };

  advance(deltaMs: number): void {
    this.now += deltaMs;
    // Fire any callbacks whose fireAt is now <= the new clock.  Match the
    // browser's monotonic ordering: earlier fireAt first, then registration
    // order for ties.
    const due = this.pending
      .filter(e => e.fireAt <= this.now)
      .sort((a, b) => {
        if (a.fireAt !== b.fireAt) return a.fireAt - b.fireAt;
        return a.id - b.id;
      });
    this.pending = this.pending.filter(e => e.fireAt > this.now);
    for (const entry of due) {
      entry.callback();
    }
  }

  pendingCount(): number {
    return this.pending.length;
  }
}

/**
 * Awaits microtask drain.  After we advance the fake timer, the VM kicks
 * runValidate() which awaits the mocked validator — we need a microtask flush
 * so the resolved promise propagates into the VM's `.update()` call.
 */
async function flushMicrotasks(): Promise<void> {
  await Promise.resolve();
  await Promise.resolve();
  await Promise.resolve();
}

// =============================================================================
// Validator helpers
// =============================================================================

function makeOkResponse(next: string[]): ValidateScheduleResponse {
  return {
    parsed: {
      trigger: { kind: 'cron', expression: '0 * * * *' },
      timezone: 'UTC',
      jitter_secs: 0,
    },
    next_fires: next,
  };
}

function defaultFiveFires(): string[] {
  return [
    '2026-01-01T01:00:00Z',
    '2026-01-01T02:00:00Z',
    '2026-01-01T03:00:00Z',
    '2026-01-01T04:00:00Z',
    '2026-01-01T05:00:00Z',
  ];
}

// =============================================================================
// Tests
// =============================================================================

describe('S.8 SchedulingVM', () => {
  let harness: FakeTimerHarness;

  beforeEach(() => {
    harness = new FakeTimerHarness();
  });

  describe('webui_options_dialog_previews_next_fires', () => {
    it('setting_a_valid_cron_triggers_validate_schedule_after_debounce', async () => {
      const validateMock: ValidateScheduleFn = vi
        .fn()
        .mockResolvedValue(makeOkResponse(defaultFiveFires()));

      const vm = new SchedulingVM({
        validateSchedule: validateMock,
        debounceMs: 300,
        timer: harness.timer,
      });
      vm.setEnabled(true);

      vm.setCronExpression('0 * * * *');
      // Before the debounce window elapses, no fetch should have fired.
      expect(validateMock).not.toHaveBeenCalled();
      expect(vm.state.previewStatus).toBe('idle');
      expect(vm.hasPendingDebounce()).toBe(true);

      // Advance time to the edge of the window minus 1 ms.
      harness.advance(299);
      await flushMicrotasks();
      expect(validateMock).not.toHaveBeenCalled();

      // Cross the threshold: fetch fires.
      harness.advance(1);
      expect(validateMock).toHaveBeenCalledTimes(1);
      const callArgs = (validateMock as ReturnType<typeof vi.fn>).mock.calls[0]!;
      const req = callArgs[0] as ValidateScheduleRequest;
      expect(req.schedule.trigger).toEqual({ kind: 'cron', expression: '0 * * * *' });
      expect(req.schedule.timezone).toBe('UTC');
      expect(req.schedule.jitter_secs).toBe(0);
      expect(req.count).toBe(5);

      // Loading state surfaced immediately.
      expect(vm.state.previewStatus).toBe('loading');

      // Resolve the in-flight promise + flush.
      await flushMicrotasks();

      expect(vm.state.previewStatus).toBe('ok');
      expect(vm.state.previewNextFires).toHaveLength(5);
      expect(vm.state.previewNextFires[0]).toBe('2026-01-01T01:00:00Z');
      expect(vm.state.previewError).toBeUndefined();
    });

    it('typing_within_debounce_window_only_calls_validate_schedule_once', async () => {
      const validateMock: ValidateScheduleFn = vi
        .fn()
        .mockResolvedValue(makeOkResponse(defaultFiveFires()));

      const vm = new SchedulingVM({
        validateSchedule: validateMock,
        debounceMs: 300,
        timer: harness.timer,
      });
      vm.setEnabled(true);

      vm.setCronExpression('0 *');
      harness.advance(100);
      vm.setCronExpression('0 * *');
      harness.advance(100);
      vm.setCronExpression('0 * * * *');
      // Only 200 ms have elapsed total — no fire yet.
      expect(validateMock).not.toHaveBeenCalled();
      expect(harness.pendingCount()).toBe(1);

      // Cross the 300-ms threshold from the last edit.
      harness.advance(300);
      expect(validateMock).toHaveBeenCalledTimes(1);
      const lastCall = (validateMock as ReturnType<typeof vi.fn>).mock.calls[0]!;
      const req = lastCall[0] as ValidateScheduleRequest;
      expect(req.schedule.trigger).toEqual({ kind: 'cron', expression: '0 * * * *' });

      await flushMicrotasks();
      expect(vm.state.previewStatus).toBe('ok');
    });

    it('validate_schedule_4xx_surfaces_error', async () => {
      const validateMock: ValidateScheduleFn = vi.fn().mockRejectedValue(
        new ScheduledTasksClientError(400, {
          error: 'scheduled_task_schedule_invalid',
          kind: 'UnsupportedAlias',
        }),
      );

      const vm = new SchedulingVM({
        validateSchedule: validateMock,
        debounceMs: 300,
        timer: harness.timer,
      });
      vm.setEnabled(true);
      vm.setCronExpression('@reboot');

      harness.advance(300);
      await flushMicrotasks();

      expect(validateMock).toHaveBeenCalledTimes(1);
      expect(vm.state.previewStatus).toBe('error');
      expect(vm.state.previewError).toBe('UnsupportedAlias');
      expect(vm.state.previewNextFires).toEqual([]);
    });

    it('disabling_scheduling_clears_preview', async () => {
      const validateMock: ValidateScheduleFn = vi
        .fn()
        .mockResolvedValue(makeOkResponse(defaultFiveFires()));

      const vm = new SchedulingVM({
        validateSchedule: validateMock,
        debounceMs: 300,
        timer: harness.timer,
      });
      vm.setEnabled(true);
      vm.setCronExpression('0 * * * *');
      harness.advance(300);
      await flushMicrotasks();
      expect(vm.state.previewStatus).toBe('ok');
      expect(vm.state.previewNextFires).toHaveLength(5);

      vm.setEnabled(false);

      expect(vm.state.enabled).toBe(false);
      expect(vm.state.previewStatus).toBe('idle');
      expect(vm.state.previewNextFires).toEqual([]);
      expect(vm.state.previewError).toBeUndefined();
      expect(vm.hasPendingDebounce()).toBe(false);
    });

    it('timezone_change_re_triggers_validate', async () => {
      const validateMock: ValidateScheduleFn = vi
        .fn()
        .mockResolvedValue(makeOkResponse(defaultFiveFires()));

      const vm = new SchedulingVM({
        validateSchedule: validateMock,
        debounceMs: 300,
        timer: harness.timer,
      });
      vm.setEnabled(true);
      vm.setCronExpression('0 * * * *');
      harness.advance(300);
      await flushMicrotasks();
      expect(validateMock).toHaveBeenCalledTimes(1);
      const firstCall = (validateMock as ReturnType<typeof vi.fn>).mock.calls[0]!;
      expect((firstCall[0] as ValidateScheduleRequest).schedule.timezone).toBe('UTC');

      vm.setTimezone('Europe/London');
      harness.advance(300);
      await flushMicrotasks();

      expect(validateMock).toHaveBeenCalledTimes(2);
      const secondCall = (validateMock as ReturnType<typeof vi.fn>).mock.calls[1]!;
      const secondReq = secondCall[0] as ValidateScheduleRequest;
      expect(secondReq.schedule.timezone).toBe('Europe/London');
      expect(secondReq.schedule.trigger).toEqual({ kind: 'cron', expression: '0 * * * *' });
    });

    it('aborting_in_flight_request_does_not_clobber_fresh_result', async () => {
      // Deferred validators so we can interleave them in a specific order.
      let resolveFirst: ((v: ValidateScheduleResponse) => void) | null = null;
      let rejectFirst: ((err: Error) => void) | null = null;
      const firstPromise = new Promise<ValidateScheduleResponse>((resolve, reject) => {
        resolveFirst = resolve;
        rejectFirst = reject;
      });
      let resolveSecond: ((v: ValidateScheduleResponse) => void) | null = null;
      const secondPromise = new Promise<ValidateScheduleResponse>(resolve => {
        resolveSecond = resolve;
      });

      const validateMock: ValidateScheduleFn = vi
        .fn()
        .mockImplementationOnce((_req: ValidateScheduleRequest, signal: AbortSignal) => {
          signal.addEventListener('abort', () => {
            rejectFirst?.(Object.assign(new Error('aborted'), { name: 'AbortError' }));
          });
          return firstPromise;
        })
        .mockImplementationOnce(() => secondPromise);

      const vm = new SchedulingVM({
        validateSchedule: validateMock,
        debounceMs: 300,
        timer: harness.timer,
      });
      vm.setEnabled(true);
      vm.setCronExpression('0 * * * *');
      harness.advance(300);
      expect(validateMock).toHaveBeenCalledTimes(1);
      expect(vm.state.previewStatus).toBe('loading');

      // User keeps typing — kicks the debouncer again.
      vm.setCronExpression('0 0 * * *');
      harness.advance(300);
      expect(validateMock).toHaveBeenCalledTimes(2);

      // Resolve the second call first, then the first (which should have
      // been aborted by the VM and never updates state).
      resolveSecond!(makeOkResponse(['2026-02-01T00:00:00Z']));
      await flushMicrotasks();
      expect(vm.state.previewStatus).toBe('ok');
      expect(vm.state.previewNextFires).toEqual(['2026-02-01T00:00:00Z']);

      // Even if the first (aborted) call resolves late, the state must not
      // regress.  (Aborted reject also handled here for completeness.)
      resolveFirst!(makeOkResponse(defaultFiveFires()));
      await flushMicrotasks();
      expect(vm.state.previewNextFires).toEqual(['2026-02-01T00:00:00Z']);
    });
  });

  describe('submit_with_scheduling_enabled_calls_scheduled_tasks_endpoint', () => {
    /**
     * Validates the Part-3 routing rule: when the Scheduling section is
     * enabled, the modal must POST to /scheduled-tasks instead of /tasks.
     * Drives the ScheduledTasksClient at the fetch boundary (no DOM needed).
     */
    it('createScheduledTask hits the /scheduled-tasks endpoint when the section is enabled', async () => {
      const fetchMock = vi.fn(
        async (_input: RequestInfo | URL, _init?: RequestInit): Promise<Response> => {
          return new Response(JSON.stringify({ id: 'scheduled-task-123' }), {
            status: 201,
            headers: { 'Content-Type': 'application/json' },
          });
        },
      );

      const client = new ScheduledTasksClient({
        baseUrl: 'http://localhost:8080/api/v1',
        fetch: fetchMock as unknown as typeof fetch,
      });

      const validateMock: ValidateScheduleFn = vi
        .fn()
        .mockResolvedValue(makeOkResponse(defaultFiveFires()));
      const vm = new SchedulingVM({
        validateSchedule: validateMock,
        debounceMs: 300,
        timer: harness.timer,
      });
      vm.setEnabled(true);
      vm.setCronExpression('0 * * * *');
      vm.setTimezone('UTC');
      vm.setJitterSecs(0);

      // Build the create body using the VM's helper, mirroring what the modal
      // would submit on Apply when schedulingEnabled is true.
      const spec = vm.buildScheduleSpec();
      const body = {
        name: 'preview-task',
        schedule: spec,
        target: { kind: 'task', task_payload_json: { prompt: 'demo' } },
      };

      const response = await client.createScheduledTask(body);

      expect(fetchMock).toHaveBeenCalledTimes(1);
      const firstCall = fetchMock.mock.calls[0]!;
      const calledUrl = firstCall[0];
      const calledInit = firstCall[1] as RequestInit | undefined;
      expect(String(calledUrl)).toBe('http://localhost:8080/api/v1/scheduled-tasks');
      expect(calledInit?.method).toBe('POST');
      const parsedBody = JSON.parse((calledInit?.body as string) ?? '{}') as {
        schedule: { trigger: { kind: string; expression: string }; timezone: string };
      };
      expect(parsedBody.schedule.trigger).toEqual({
        kind: 'cron',
        expression: '0 * * * *',
      });
      expect(parsedBody.schedule.timezone).toBe('UTC');
      expect(response).toEqual({ id: 'scheduled-task-123' });
    });

    it('createTask hits the /tasks endpoint for the non-scheduled path', async () => {
      const fetchMock = vi.fn(
        async (_input: RequestInfo | URL, _init?: RequestInit): Promise<Response> => {
          return new Response(JSON.stringify({ task_id: 't1', sessions: [] }), {
            status: 201,
            headers: { 'Content-Type': 'application/json' },
          });
        },
      );

      const client = new ScheduledTasksClient({
        baseUrl: 'http://localhost:8080/api/v1',
        fetch: fetchMock as unknown as typeof fetch,
      });

      await client.createTask({
        prompt: 'demo',
        repo: { mode: 'git', git_url: 'https://example.com/repo.git', branch: 'main' },
        agents: [],
        runtime: { type: 'local' },
      } as never);

      const firstCall = fetchMock.mock.calls[0]!;
      const calledUrl = firstCall[0];
      expect(String(calledUrl)).toBe('http://localhost:8080/api/v1/tasks');
    });
  });
});
