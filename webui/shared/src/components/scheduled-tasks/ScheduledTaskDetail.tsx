/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Phase S.8 / Wave D: WebUI Scheduled Task detail component.
 *
 * Renders the full configuration of a single scheduled task plus a
 * run-history panel below.  Drives actions through the injected
 * =ScheduledTaskDetailVM=.
 *
 * Test ids:
 *   - =scheduled-task-detail= — root container.
 *   - =run-history-panel= — runs panel below the task body.
 *   - =scheduled-task-cancel-run-{run_id}= — per-run cancel button.
 *   - =scheduled-task-pause-action= / =-resume-action= / =-trigger-action= /
 *     =-delete-action= — page-level action buttons.
 *   - =scheduled-task-managed= — the "Managed by practice <title>" panel of a
 *     practice-owned task, with =scheduled-task-control-{field}= per field an
 *     option controls and =scheduled-task-owner-error= for the part's latest
 *     reconciliation failure.
 *   - =scheduled-task-detail-error= — also relays the server's refusal of an
 *     action (deleting a practice-owned task).
 */

import { For, Show, createSignal, onCleanup, onMount } from 'solid-js';
import type { ScheduledTaskDetailVM } from '../../viewmodel/scheduled-task-detail-vm.js';
import { managedByLabel, type ScheduledTaskRunDto } from '../../services/scheduled-tasks-client.js';
import { describeScheduleSpec } from './ScheduledTasksList.jsx';

export interface ScheduledTaskDetailProps {
  vm: ScheduledTaskDetailVM;
}

export function ScheduledTaskDetail(props: ScheduledTaskDetailProps) {
  const [state, setState] = createSignal(props.vm.getState());

  onMount(() => {
    const unsub = props.vm.subscribe(setState);
    void props.vm.refresh();
    onCleanup(unsub);
  });

  return (
    <div data-testid="scheduled-task-detail" class="space-y-6">
      <Show when={state().error}>
        <div
          data-testid="scheduled-task-detail-error"
          class="rounded-lg border border-status-error/30 bg-status-error-bg p-3 text-sm text-status-error-text"
          role="alert"
        >
          {state().error}
        </div>
      </Show>
      <Show when={state().loading && !state().task}>
        <div data-testid="scheduled-task-detail-loading" class="text-sm text-secondary">
          Loading task…
        </div>
      </Show>
      <Show when={state().task}>
        {task => (
          <>
            <header class="flex items-baseline justify-between gap-4">
              <div>
                <h1 class="text-xl font-semibold text-heading">{task().name}</h1>
                <p class="text-sm text-secondary">
                  {describeScheduleSpec(task().schedule)} · {task().status}
                </p>
              </div>
              <div class="flex gap-2">
                <Show when={task().status !== 'Paused'}>
                  <button
                    type="button"
                    data-testid="scheduled-task-pause-action"
                    class="rounded bg-surface-overlay px-3 py-1.5 text-sm hover:bg-surface-hover"
                    onClick={() => void props.vm.pause()}
                  >
                    Pause
                  </button>
                </Show>
                <Show when={task().status === 'Paused'}>
                  <button
                    type="button"
                    data-testid="scheduled-task-resume-action"
                    class="rounded bg-surface-overlay px-3 py-1.5 text-sm hover:bg-surface-hover"
                    onClick={() => void props.vm.resume()}
                  >
                    Resume
                  </button>
                </Show>
                <button
                  type="button"
                  data-testid="scheduled-task-trigger-action"
                  class="rounded bg-surface-overlay px-3 py-1.5 text-sm hover:bg-surface-hover"
                  onClick={() => void props.vm.trigger()}
                >
                  Trigger now
                </button>
                <button
                  type="button"
                  data-testid="scheduled-task-delete-action"
                  class="rounded bg-surface-overlay px-3 py-1.5 text-sm text-status-error-text hover:bg-surface-hover"
                  onClick={() => void props.vm.delete()}
                >
                  Delete
                </button>
              </div>
            </header>

            <Show when={task().owner}>
              {owner => (
                <section
                  data-testid="scheduled-task-managed"
                  class="space-y-1 rounded-lg border border-status-active/30 bg-status-active-bg p-4 text-sm"
                >
                  <p class="font-medium text-heading">Managed by {managedByLabel(task())}</p>
                  <p class="text-secondary">
                    Extension {owner().extension}, part {owner().part_id}. Change its schedule,
                    target or concurrency through the practice's options; pause and resume stay
                    available here.
                  </p>
                  <For each={Object.entries(owner().controls ?? {})}>
                    {([field, option]) => (
                      <p data-testid={`scheduled-task-control-${field}`} class="text-secondary">
                        {field.replace('_', ' ')}: option {option}
                      </p>
                    )}
                  </For>
                  <Show when={owner().error}>
                    {error => (
                      <p
                        data-testid="scheduled-task-owner-error"
                        class="text-status-error-text"
                        role="alert"
                      >
                        {error()}
                      </p>
                    )}
                  </Show>
                </section>
              )}
            </Show>

            <dl class="grid grid-cols-1 gap-4 rounded-lg border border-bdr bg-surface-overlay p-4 sm:grid-cols-2">
              <FieldRow label="Schedule" value={describeScheduleSpec(task().schedule)} />
              <FieldRow label="Timezone" value={task().schedule.timezone} />
              <FieldRow label="Status" value={task().status} />
              <FieldRow label="Next fire" value={task().next_fire_at ?? '—'} />
              <FieldRow label="Last fire" value={task().last_fire_at ?? '—'} />
              <FieldRow label="Last run state" value={task().last_run_state ?? '—'} />
              <FieldRow label="Concurrency" value={task().concurrency_policy} />
              <FieldRow label="Notify on failure" value={task().notify_on_failure ? 'Yes' : 'No'} />
            </dl>

            <RunHistoryPanel
              runs={state().runs}
              loading={state().runsLoading}
              pendingRunActions={state().pendingRunActions}
              onCancelRun={runId => void props.vm.cancelRun(runId)}
            />
          </>
        )}
      </Show>
    </div>
  );
}

function FieldRow(props: { label: string; value: string }) {
  return (
    <div>
      <dt class="text-xs uppercase tracking-wider text-secondary">{props.label}</dt>
      <dd class="mt-1 text-sm text-heading">{props.value}</dd>
    </div>
  );
}

function RunHistoryPanel(props: {
  runs: ScheduledTaskRunDto[];
  loading: boolean;
  pendingRunActions: Set<string>;
  onCancelRun: (runId: string) => void;
}) {
  return (
    <section data-testid="run-history-panel" class="space-y-2">
      <h2 class="text-lg font-medium text-heading">Recent runs</h2>
      <Show when={props.loading && props.runs.length === 0}>
        <div class="text-sm text-secondary">Loading runs…</div>
      </Show>
      <Show when={!props.loading && props.runs.length === 0}>
        <div class="text-sm text-secondary">No recent runs.</div>
      </Show>
      <Show when={props.runs.length > 0}>
        <table class="w-full table-auto border-collapse text-sm">
          <thead>
            <tr class="text-left text-xs uppercase tracking-wider text-secondary">
              <th class="px-3 py-2">Fire at</th>
              <th class="px-3 py-2">State</th>
              <th class="px-3 py-2">Started</th>
              <th class="px-3 py-2">Ended</th>
              <th class="px-3 py-2">Detail</th>
              <th class="px-3 py-2 text-right">Actions</th>
            </tr>
          </thead>
          <tbody>
            <For each={props.runs}>
              {r => (
                <tr data-testid={`scheduled-task-run-row-${r.id}`} class="border-t border-bdr">
                  <td class="px-3 py-2 text-secondary">{r.fire_at}</td>
                  <td class="px-3 py-2">{r.state}</td>
                  <td class="px-3 py-2 text-secondary">{r.started_at ?? '—'}</td>
                  <td class="px-3 py-2 text-secondary">{r.ended_at ?? '—'}</td>
                  <td class="px-3 py-2 text-secondary">
                    {r.error ?? r.failure_reason ?? r.target_task_id ?? '—'}
                  </td>
                  <td class="px-3 py-2 text-right">
                    <Show when={r.state === 'Pending' || r.state === 'Running'}>
                      <button
                        type="button"
                        data-testid={`scheduled-task-cancel-run-${r.id}`}
                        class="rounded bg-surface-overlay px-2 py-1 text-xs hover:bg-surface-hover"
                        disabled={props.pendingRunActions.has(r.id)}
                        onClick={() => props.onCancelRun(r.id)}
                      >
                        Cancel
                      </button>
                    </Show>
                  </td>
                </tr>
              )}
            </For>
          </tbody>
        </table>
      </Show>
    </section>
  );
}
