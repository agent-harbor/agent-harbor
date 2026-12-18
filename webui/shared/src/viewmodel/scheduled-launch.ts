/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Advanced Launch dialog's **Schedule** path (POP-29; specs/WebUI-PRD.md
 * § Scheduling sub-section): the task the dialog would launch becomes the
 * `target` of a scheduled task, `POST /api/v1/scheduled-tasks`, carrying the
 * Scheduling section's spec and policies. The body follows the server's
 * `CreateScheduledTaskRequest` (crates/ah-rest-server/src/handlers/
 * scheduled_tasks.rs) and its serde shapes in
 * crates/ah-domain-types/src/scheduled_task.rs: `ScheduledTaskSpec` and
 * `MisfirePolicy` are internally tagged with snake_case `kind`s
 * (`task`, `run_once`, `run_all`), `ConcurrencyPolicy` is the bare variant name.
 */

import { format, t } from '../l10n';
import type { ScheduleSpec } from '../services/scheduled-tasks-client.js';
import type { ConcurrencyPolicy, MisfirePolicy, SchedulingState } from './scheduling-vm.js';

/** The misfire policy as the server deserializes it. */
export type MisfirePolicyWire =
  | { kind: 'run_once' }
  | { kind: 'run_all'; catch_up_window_secs: number };

/** `POST /api/v1/scheduled-tasks` body, as far as the launch dialog fills it. */
export interface CreateScheduledTaskBody {
  name: string;
  description?: string;
  schedule: ScheduleSpec;
  target: { kind: 'task'; task_payload_json: unknown };
  concurrency_policy: ConcurrencyPolicy;
  misfire_policy: MisfirePolicyWire;
}

export function misfirePolicyToWire(policy: MisfirePolicy): MisfirePolicyWire {
  return policy.kind === 'RunAll'
    ? { kind: 'run_all', catch_up_window_secs: policy.catch_up_window_secs }
    : { kind: 'run_once' };
}

/**
 * The PRD's default name: "a slug derived from the prompt's first sentence"
 * (lowercase words joined by `-`, at most 48 characters), `scheduled-task`
 * when the prompt has no word in it.
 */
export function scheduledTaskName(prompt: string): string {
  const first = prompt.trim().split(/(?<=[.!?])\s|\n/)[0] ?? '';
  const slug = first
    .toLowerCase()
    .normalize('NFKD')
    .replace(/[^\p{L}\p{N}]+/gu, '-')
    .replace(/^-+|-+$/g, '')
    .slice(0, 48)
    .replace(/-+$/g, '');
  return slug || 'scheduled-task';
}

/**
 * The scheduled task for `task` (the `CreateTaskRequest` the dialog would
 * have launched) on the Scheduling section's `state`. Throws when the
 * section has no schedule to keep (an empty cron expression).
 */
export function buildScheduledTaskBody(input: {
  prompt: string;
  task: unknown;
  state: SchedulingState;
  name?: string;
}): CreateScheduledTaskBody {
  const expression = input.state.cronExpression.trim();
  if (!expression) {
    // Shown to the person by the launch dialog's submit path.
    throw new Error(format(t`Enter a schedule (a cron expression) to schedule the task.`));
  }
  const first = input.prompt.trim().split('\n')[0]?.trim() ?? '';
  return {
    name: input.name?.trim() || scheduledTaskName(input.prompt),
    ...(first ? { description: first.slice(0, 200) } : {}),
    schedule: {
      trigger: { kind: 'cron', expression },
      timezone: input.state.timezone.trim() || 'UTC',
      jitter_secs: Math.max(0, Math.floor(input.state.jitterSecs)),
    },
    target: { kind: 'task', task_payload_json: input.task },
    concurrency_policy: input.state.concurrencyPolicy,
    misfire_policy: misfirePolicyToWire(input.state.misfirePolicy),
  };
}

/** The id of a created scheduled task in the server's answer; undefined when it named none. */
export function scheduledTaskIdOf(created: Record<string, unknown>): string | undefined {
  const id = created['id'];
  return typeof id === 'string' && id ? id : undefined;
}
