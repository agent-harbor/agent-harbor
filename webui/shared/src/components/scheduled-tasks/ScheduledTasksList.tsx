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
import { managedByLabel, type ScheduledTaskDto } from '../../services/scheduled-tasks-client.js';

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
          Loading scheduled tasks…
        </div>
      </Show>
      <Show when={!state().loading && state().items.length === 0}>
        <div data-testid="scheduled-tasks-empty" class="text-sm text-secondary">
          No scheduled tasks configured.
        </div>
      </Show>
      <Show when={state().items.length > 0}>
        <table class="w-full table-auto border-collapse text-sm">
          <thead>
            <tr class="text-left text-xs uppercase tracking-wider text-secondary">
              <th class="px-3 py-2">Name</th>
              <th class="px-3 py-2">Schedule</th>
              <th class="px-3 py-2">Status</th>
              <th class="px-3 py-2">Next fire</th>
              <th class="px-3 py-2">Last fire</th>
              <th class="px-3 py-2">Last run</th>
              <th class="px-3 py-2 text-right">Actions</th>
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
          class="text-left underline-offset-2 hover:underline"
          onClick={() => props.onOpenDetail?.(props.row.id)}
          data-testid={`open-detail-${props.row.id}`}
        >
          {props.row.name}
        </button>
        <Show when={managedByLabel(props.row)}>
          {label => (
            <span
              data-testid={`managed-badge-${props.row.id}`}
              class="ml-2 inline-flex rounded-full bg-status-active-bg px-2 py-0.5 text-xs text-status-active-text"
              title="Its schedule, target and concurrency come from the practice's options"
            >
              Managed by {label()}
            </span>
          )}
        </Show>
      </td>
      <td class="px-3 py-2 text-secondary">{summary()}</td>
      <td class="px-3 py-2">
        <StatusBadge status={props.row.status} />
      </td>
      <td class="px-3 py-2 text-secondary">{props.row.next_fire_at ?? '—'}</td>
      <td class="px-3 py-2 text-secondary">{props.row.last_fire_at ?? '—'}</td>
      <td class="px-3 py-2 text-secondary">{props.row.last_run_state ?? '—'}</td>
      <td class="px-3 py-2 text-right">
        <div class="inline-flex gap-2">
          <Show when={props.row.status !== 'Paused'}>
            <button
              type="button"
              data-testid={`pause-button-${props.row.id}`}
              class="rounded bg-surface-overlay px-2 py-1 text-xs hover:bg-surface-hover"
              disabled={props.pending}
              onClick={() => void props.vm.pause(props.row.id)}
            >
              Pause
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
              Resume
            </button>
          </Show>
          <button
            type="button"
            data-testid={`trigger-button-${props.row.id}`}
            class="rounded bg-surface-overlay px-2 py-1 text-xs hover:bg-surface-hover"
            disabled={props.pending}
            onClick={() => void props.vm.trigger(props.row.id)}
          >
            Trigger
          </button>
          <button
            type="button"
            data-testid={`delete-button-${props.row.id}`}
            class="rounded bg-surface-overlay px-2 py-1 text-xs text-status-error-text hover:bg-surface-hover"
            disabled={props.pending}
            onClick={() => void props.vm.delete(props.row.id)}
          >
            Delete
          </button>
        </div>
      </td>
    </tr>
  );
}

function StatusBadge(props: { status: 'Enabled' | 'Paused' | 'Disabled' }) {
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
      {props.status}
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
    case 'cron':
      return `cron ${trigger['expression'] as string} (${spec.timezone})`;
    case 'interval': {
      const secs = Number(trigger['every_secs'] ?? 0);
      return `every ${secs}s`;
    }
    case 'r_rule':
    case 'rrule':
      return `RRULE ${(trigger['rule'] as string) ?? ''} (${spec.timezone})`;
    default:
      return JSON.stringify(spec.trigger);
  }
}
