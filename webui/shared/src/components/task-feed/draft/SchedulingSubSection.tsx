/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Phase S.8 Scheduling sub-section, embedded inside the Launch Options modal.
 *
 * Renders the cron / timezone / jitter / concurrency / misfire fields plus the
 * debounced next-fires preview block.  All form state + the debouncer live in
 * SchedulingVM (see ../../viewmodel/scheduling-vm.ts); this component is a
 * thin presentational wrapper.
 */

import { For, Show, createEffect, createSignal, onCleanup } from 'solid-js';

import type { SchedulingVM, SchedulingState } from '../../../viewmodel/scheduling-vm.js';

export interface SchedulingSubSectionProps {
  vm: SchedulingVM;
}

export function SchedulingSubSection(props: SchedulingSubSectionProps) {
  // Mirror the VM state into a SolidJS signal so the view re-renders on every
  // VM mutation.  Subscribe in onMount and tear down on cleanup.
  const [state, setState] = createSignal<SchedulingState>(props.vm.state);
  const [expanded, setExpanded] = createSignal<boolean>(false);

  createEffect(() => {
    const unsubscribe = props.vm.subscribe(next => setState({ ...next }));
    onCleanup(() => unsubscribe());
  });

  return (
    <div data-testid="scheduling-section">
      <div class="flex items-center justify-between">
        <h3 class="text-sm font-bold text-secondary uppercase tracking-wide">Scheduling</h3>
        <ToggleOption
          label="Enable"
          checked={state().enabled}
          onChange={v => props.vm.setEnabled(v)}
        />
      </div>
      <Show when={state().enabled}>
        <div class="mt-3 space-y-3">
          <div class="flex items-center justify-between">
            <span class="text-sm text-primary">Cron Expression</span>
            <input
              type="text"
              data-testid="scheduling-cron-input"
              value={state().cronExpression}
              placeholder="0 * * * *"
              onInput={e => props.vm.setCronExpression(e.currentTarget.value)}
              class="w-44 rounded-lg border border-bdr bg-surface-hover px-3 py-1.5 font-mono text-sm text-primary placeholder-muted focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none"
            />
          </div>
          <div class="flex items-center justify-between">
            <span class="text-sm text-primary">Timezone</span>
            <input
              type="text"
              data-testid="scheduling-timezone-input"
              value={state().timezone}
              placeholder="UTC"
              onInput={e => props.vm.setTimezone(e.currentTarget.value)}
              class="w-44 rounded-lg border border-bdr bg-surface-hover px-3 py-1.5 text-sm text-primary placeholder-muted focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none"
            />
          </div>
          <div class="flex items-center justify-between">
            <span class="text-sm text-primary">Jitter (seconds)</span>
            <input
              type="number"
              min={0}
              data-testid="scheduling-jitter-input"
              value={state().jitterSecs}
              onInput={e => {
                const parsed = parseInt(e.currentTarget.value, 10);
                props.vm.setJitterSecs(Number.isNaN(parsed) ? 0 : parsed);
              }}
              class="w-24 rounded-lg border border-bdr bg-surface-hover px-3 py-1.5 text-right text-sm text-primary focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none"
            />
          </div>
          <div class="flex items-center justify-between">
            <span class="text-sm text-primary">Concurrency</span>
            <select
              data-testid="scheduling-concurrency-select"
              value={state().concurrencyPolicy}
              onChange={e =>
                props.vm.setConcurrencyPolicy(
                  e.currentTarget.value as 'Allow' | 'Forbid' | 'Replace',
                )
              }
              class="appearance-none rounded-lg border border-bdr bg-surface-hover px-3 py-1.5 pr-8 text-sm text-primary focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none cursor-pointer"
            >
              <option value="Allow">Allow overlap</option>
              <option value="Forbid">Forbid overlap</option>
              <option value="Replace">Replace previous</option>
            </select>
          </div>
          <div class="flex items-center justify-between">
            <span class="text-sm text-primary">Misfire</span>
            <select
              data-testid="scheduling-misfire-select"
              value={state().misfirePolicy.kind}
              onChange={e => {
                const kind = e.currentTarget.value;
                if (kind === 'RunOnce') {
                  props.vm.setMisfirePolicy({ kind: 'RunOnce' });
                } else if (kind === 'RunAll') {
                  props.vm.setMisfirePolicy({
                    kind: 'RunAll',
                    catch_up_window_secs: 3600,
                  });
                }
              }}
              class="appearance-none rounded-lg border border-bdr bg-surface-hover px-3 py-1.5 pr-8 text-sm text-primary focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none cursor-pointer"
            >
              <option value="RunOnce">Run once (drop catch-up)</option>
              <option value="RunAll">Run all (catch up)</option>
            </select>
          </div>

          {/* Preview block */}
          <div class="mt-4" data-testid="scheduling-preview">
            <button
              type="button"
              class="text-xs font-bold text-secondary uppercase tracking-wide"
              onClick={() => setExpanded(!expanded())}
            >
              Next fires {expanded() ? '▾' : '▸'}
            </button>
            <Show when={state().previewStatus === 'loading'}>
              <p class="mt-2 text-xs text-muted" data-testid="scheduling-preview-loading">
                Computing next fires…
              </p>
            </Show>
            <Show when={state().previewStatus === 'error'}>
              <p
                class="mt-2 rounded-lg border border-red-500/40 bg-red-500/10 px-3 py-2 text-xs text-red-300"
                data-testid="scheduling-preview-error"
              >
                {state().previewError ?? 'Invalid schedule expression'}
              </p>
            </Show>
            <Show when={state().previewStatus === 'ok' && state().previewNextFires.length > 0}>
              <ol class="mt-2 space-y-1 text-xs text-secondary" data-testid="scheduling-preview-ok">
                <For each={state().previewNextFires}>
                  {fireIso => <li class="font-mono">{formatFire(fireIso, state().timezone)}</li>}
                </For>
              </ol>
            </Show>
          </div>
        </div>
      </Show>
    </div>
  );
}

/**
 * Formats an ISO-8601 UTC timestamp into a wall-clock string in the configured
 * timezone, falling back to the raw ISO if =Intl.DateTimeFormat= rejects the
 * timezone identifier.
 */
function formatFire(iso: string, timezone: string): string {
  try {
    const date = new Date(iso);
    if (Number.isNaN(date.getTime())) {
      return iso;
    }
    const fmt = new Intl.DateTimeFormat(undefined, {
      timeZone: timezone,
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
      hour: '2-digit',
      minute: '2-digit',
      second: '2-digit',
      hour12: false,
      timeZoneName: 'short',
    });
    return fmt.format(date);
  } catch {
    return iso;
  }
}

// Local copy of the Launch modal's ToggleOption (kept in sync with the parent
// modal's helper).
function ToggleOption(props: { label: string; checked: boolean; onChange: (v: boolean) => void }) {
  return (
    <div class="flex items-center gap-2">
      <span class="text-sm text-primary">{props.label}</span>
      <div
        role="switch"
        aria-checked={props.checked}
        data-testid="scheduling-enable-toggle"
        class={`flex h-5 w-9 cursor-pointer items-center rounded-full px-0.5 transition-colors ${props.checked ? 'bg-brand/60' : 'bg-surface-hover'}`}
        onClick={() => props.onChange(!props.checked)}
      >
        <div
          class={`h-4 w-4 rounded-full transition-transform ${props.checked ? 'translate-x-4 bg-brand' : 'translate-x-0 bg-secondary'}`}
        />
      </div>
    </div>
  );
}
