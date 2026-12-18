/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Phase S.8 / Wave D: WebUI Scheduled Tasks list component.
 *
 * Renders a list of scheduled tasks with per-row pause / resume /
 * trigger / delete controls.  Drives the actions through the
 * injected =ScheduledTasksListVM=; the component itself is purely
 * presentational.
 *
 * Test ids:
 *   - =scheduled-tasks-list= — list root.
 *   - =scheduled-task-row-{id}= — per-row container.
 *   - =pause-button-{id}=, =resume-button-{id}=,
 *     =trigger-button-{id}=, =delete-button-{id}= — per-row actions.
 *   - =managed-badge-{id}= — "Managed by practice <title>" on a practice-owned row.
 *   - =scheduled-tasks-error= — error banner (when present), which also relays
 *     the server's refusal of an action (deleting a practice-owned task).
 *   - =scheduled-tasks-empty= — empty-state banner.
 */

import { For, Show, createSignal, onCleanup, onMount } from 'solid-js';
import type { ScheduledTasksListVM } from '../../viewmodel/scheduled-tasks-list-vm.js';
import {
  type ScheduledTaskDto,
  type ScheduledTaskStatus,
} from '../../services/scheduled-tasks-client.js';
import { format, t } from '../../l10n';

// Labels shared by the list and the detail view (ScheduledTaskDetail).
export const pauseLabel = () => format(t({ ctx: 'verb' })`Pause`);
export const resumeLabel = () => format(t({ ctx: 'verb' })`Resume`);
export const deleteLabel = () => format(t({ ctx: 'verb' })`Delete`);
export const scheduleLabel = () => format(t({ ctx: 'noun' })`Schedule`);
export const statusLabel = () => format(t`Status`);
export const nextFireLabel = () => format(t`Next fire`);
export const lastFireLabel = () => format(t`Last fire`);
export const actionsLabel = () => format(t({ ctx: 'column header' })`Actions`);

/** A status shown to a person; the status itself stays the server's key. */
export function scheduledTaskStatusLabel(status: ScheduledTaskStatus): string {
  switch (status) {
    case 'Enabled':
      return format(t({ ctx: 'scheduled task status' })`Enabled`);
    case 'Paused':
      return format(t({ ctx: 'scheduled task status' })`Paused`);
    case 'Disabled':
      return format(t({ ctx: 'scheduled task status' })`Disabled`);
    default:
      return status;
  }
}

/**
 * "Managed by practice <title>" for a practice-owned task (the Extension's
 * title, else its name, as `managedByLabel` names it), one whole message.
 */
export function managedByText(task: Pick<ScheduledTaskDto, 'owner'>): string | undefined {
  const owner = task.owner;
  if (!owner) return undefined;
  const practice = owner.extension_title ?? owner.extension;
  return format(
    t({
      comment: 'practice: the title (or name) of the Extension that manages the task',
    })`Managed by practice ${practice}`,
  );
}

export interface ScheduledTasksListProps {
  vm: ScheduledTasksListVM;
  /** Click handler for the row's name (e.g. routes to the detail view). */
  onOpenDetail?: (id: string) => void;
}

export function ScheduledTasksList(props: ScheduledTasksListProps) {
  const [state, setState] = createSignal(props.vm.getState());

  onMount(() => {
    const unsub = props.vm.subscribe(setState);
    void props.vm.refresh();
    onCleanup(unsub);
  });

  return (
    <div data-testid="scheduled-tasks-list" class="space-y-3">
      <Show when={state().error}>
        <div
          data-testid="scheduled-tasks-error"
          class="rounded-lg border border-status-error/30 bg-status-error-bg p-3 text-sm text-status-error-text"
          role="alert"
        >
          {state().error}
        </div>
      </Show>
      <Show when={state().loading && state().items.length === 0}>
        <div data-testid="scheduled-tasks-loading" class="text-sm text-secondary">
          {format(t`Loading scheduled tasks…`)}
        </div>
      </Show>
      <Show when={!state().loading && state().items.length === 0}>
        <div data-testid="scheduled-tasks-empty" class="text-sm text-secondary">
          {format(t`No scheduled tasks configured.`)}
        </div>
      </Show>
      <Show when={state().items.length > 0}>
        <table class="w-full table-auto border-collapse text-sm">
          <thead>
            <tr class="text-start text-xs uppercase tracking-wider text-secondary">
              <th class="px-3 py-2">{format(t({ ctx: 'column header' })`Name`)}</th>
              <th class="px-3 py-2">{scheduleLabel()}</th>
              <th class="px-3 py-2">{statusLabel()}</th>
              <th class="px-3 py-2">{nextFireLabel()}</th>
              <th class="px-3 py-2">{lastFireLabel()}</th>
              <th class="px-3 py-2">{format(t`Last run`)}</th>
              <th class="px-3 py-2 text-end">{actionsLabel()}</th>
            </tr>
          </thead>
          <tbody>
            <For each={state().items}>
              {row => (
                <Row
                  row={row}
                  pending={state().pendingActions.has(row.id)}
                  vm={props.vm}
                  onOpenDetail={props.onOpenDetail}
                />
              )}
            </For>
          </tbody>
        </table>
      </Show>
    </div>
  );
}

function Row(props: {
  row: ScheduledTaskDto;
  pending: boolean;
  vm: ScheduledTasksListVM;
  onOpenDetail?: ((id: string) => void) | undefined;
}) {
  const summary = () => describeScheduleSpec(props.row.schedule);
  return (
    <tr
      data-testid={`scheduled-task-row-${props.row.id}`}
      class="border-t border-bdr hover:bg-surface-hover"
    >
      <td class="px-3 py-2 font-medium text-heading">
        <button
          type="button"
          class="text-start underline-offset-2 hover:underline"
          dir="auto"
          onClick={() => props.onOpenDetail?.(props.row.id)}
          data-testid={`open-detail-${props.row.id}`}
        >
          {props.row.name}
        </button>
        <Show when={managedByText(props.row)}>
          {text => (
            <span
              data-testid={`managed-badge-${props.row.id}`}
              class="ms-2 inline-flex rounded-full bg-status-active-bg px-2 py-0.5 text-xs text-status-active-text"
              title={format(
                t`Its schedule, target and concurrency come from the practice's options`,
              )}
            >
              {text()}
            </span>
          )}
        </Show>
      </td>
      <td class="px-3 py-2 text-secondary" dir="auto">
        {summary()}
      </td>
      <td class="px-3 py-2">
        <StatusBadge status={props.row.status} />
      </td>
      <td class="px-3 py-2 text-secondary">{props.row.next_fire_at ?? '—'}</td>
      <td class="px-3 py-2 text-secondary">{props.row.last_fire_at ?? '—'}</td>
      <td class="px-3 py-2 text-secondary">{props.row.last_run_state ?? '—'}</td>
      <td class="px-3 py-2 text-end">
        <div class="inline-flex gap-2">
          <Show when={props.row.status !== 'Paused'}>
            <button
              type="button"
              data-testid={`pause-button-${props.row.id}`}
              class="rounded bg-surface-overlay px-2 py-1 text-xs hover:bg-surface-hover"
              disabled={props.pending}
              onClick={() => void props.vm.pause(props.row.id)}
            >
              {pauseLabel()}
            </button>
          </Show>
          <Show when={props.row.status === 'Paused'}>
            <button
              type="button"
              data-testid={`resume-button-${props.row.id}`}
              class="rounded bg-surface-overlay px-2 py-1 text-xs hover:bg-surface-hover"
              disabled={props.pending}
              onClick={() => void props.vm.resume(props.row.id)}
            >
              {resumeLabel()}
            </button>
          </Show>
          <button
            type="button"
            data-testid={`trigger-button-${props.row.id}`}
            class="rounded bg-surface-overlay px-2 py-1 text-xs hover:bg-surface-hover"
            disabled={props.pending}
            onClick={() => void props.vm.trigger(props.row.id)}
          >
            {format(t({ ctx: 'verb' })`Trigger`)}
          </button>
          <button
            type="button"
            data-testid={`delete-button-${props.row.id}`}
            class="rounded bg-surface-overlay px-2 py-1 text-xs text-status-error-text hover:bg-surface-hover"
            disabled={props.pending}
            onClick={() => void props.vm.delete(props.row.id)}
          >
            {deleteLabel()}
          </button>
        </div>
      </td>
    </tr>
  );
}

function StatusBadge(props: { status: ScheduledTaskStatus }) {
  const tone = () => {
    switch (props.status) {
      case 'Enabled':
        return 'bg-status-success-bg text-status-success-text';
      case 'Paused':
        return 'bg-status-paused-bg text-status-paused-text';
      case 'Disabled':
        return 'bg-surface-hover text-secondary';
    }
  };
  return (
    <span class={`inline-flex rounded-full px-2 py-0.5 text-xs font-semibold ${tone()}`}>
      {scheduledTaskStatusLabel(props.status)}
    </span>
  );
}

/**
 * Human-friendly summary of a [`ScheduleSpec`] for the list row.
 * Mirrors the helper used by =SchedulingVM= but kept local so the
 * list view doesn't depend on the scheduling VM module.
 */
export function describeScheduleSpec(spec: { trigger: unknown; timezone: string }): string {
  const trigger = spec.trigger as Record<string, unknown>;
  const kind = trigger['kind'];
  switch (kind) {
    case 'cron': {
      const expression = trigger['expression'] as string;
      const timezone = spec.timezone;
      return format(
        t({
          comment: 'expression: a cron expression; timezone: an IANA time zone name',
        })`cron ${expression} (${timezone})`,
      );
    }
    case 'interval': {
      // A string, not a number: MessageFormat 2 would group its digits.
      const secs = String(Number(trigger['every_secs'] ?? 0));
      return format(t({ comment: 'secs: a number of seconds' })`every ${secs}s`);
    }
    case 'r_rule':
    case 'rrule': {
      const rule = (trigger['rule'] as string) ?? '';
      const timezone = spec.timezone;
      return format(
        t({
          comment: 'rule: an iCalendar RRULE; timezone: an IANA time zone name',
        })`RRULE ${rule} (${timezone})`,
      );
    }
    default:
      // An unknown trigger shape: its raw JSON.
      return JSON.stringify(spec.trigger);
  }
}
