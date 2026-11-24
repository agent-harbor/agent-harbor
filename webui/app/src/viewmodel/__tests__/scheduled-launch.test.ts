/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Advanced Launch dialog's Schedule body (POP-29): the server's
 * `CreateScheduledTaskRequest` with the serde shapes of
 * crates/ah-domain-types/src/scheduled_task.rs (snake_case `kind`s).
 */

import { describe, expect, it } from 'vitest';
import {
  buildScheduledTaskBody,
  misfirePolicyToWire,
  scheduledTaskIdOf,
  scheduledTaskName,
} from '@agent-harbor/webui-shared/viewmodel/scheduled-launch';
import type { SchedulingState } from '@agent-harbor/webui-shared/viewmodel/scheduling-vm';

const STATE: SchedulingState = {
  enabled: true,
  cronExpression: ' 0 9 * * 1-5 ',
  timezone: 'Europe/Sofia',
  jitterSecs: 30.7,
  concurrencyPolicy: 'Forbid',
  misfirePolicy: { kind: 'RunAll', catch_up_window_secs: 600 },
  previewStatus: 'ok',
  previewNextFires: [],
  previewError: undefined,
};

describe('the scheduled launch body', () => {
  it('wraps the task as the target and carries the schedule and policies in the server shape', () => {
    const task = { prompt: 'Nightly triage. Then report.', agents: [{ type: 'claude' }] };
    expect(buildScheduledTaskBody({ prompt: task.prompt, task, state: STATE })).toEqual({
      name: 'nightly-triage',
      description: 'Nightly triage. Then report.',
      schedule: {
        trigger: { kind: 'cron', expression: '0 9 * * 1-5' },
        timezone: 'Europe/Sofia',
        jitter_secs: 30,
      },
      target: { kind: 'task', task_payload_json: task },
      concurrency_policy: 'Forbid',
      misfire_policy: { kind: 'run_all', catch_up_window_secs: 600 },
    });
  });

  it('refuses a schedule with no expression', () => {
    expect(() =>
      buildScheduledTaskBody({ prompt: 'x', task: {}, state: { ...STATE, cronExpression: '  ' } }),
    ).toThrow(/cron expression/);
  });

  it('maps RunOnce to run_once', () => {
    expect(misfirePolicyToWire({ kind: 'RunOnce' })).toEqual({ kind: 'run_once' });
  });

  it("names the task after the prompt's first sentence", () => {
    expect(scheduledTaskName('Check the release gate! Then more.')).toBe('check-the-release-gate');
    expect(scheduledTaskName('   ')).toBe('scheduled-task');
    expect(scheduledTaskName('a'.repeat(80)).length).toBeLessThanOrEqual(48);
  });

  it("reads the created task's id", () => {
    expect(scheduledTaskIdOf({ id: 'st_1' })).toBe('st_1');
    expect(scheduledTaskIdOf({})).toBeUndefined();
  });
});
