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

import { Switch } from '../../common/Switch.js';
import { FieldRow, SECTION_LABEL, SELECT, TEXT_INPUT } from './FieldRow.js';
import { For, Show, createEffect, createSignal, onCleanup } from 'solid-js';

import { format, t } from '../../../l10n';

import type { SchedulingVM, SchedulingState } from '../../../viewmodel/scheduling-vm.js';

/** The cron field's placeholder: an example expression (every hour), cron syntax, never translated. */
const CRON_EXAMPLE = '0 * * * *';
/** The timezone field's placeholder: an IANA zone name, never translated. */
const TIMEZONE_EXAMPLE = 'UTC';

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
      <h3 class={`${SECTION_LABEL} mb-3`}>{format(t`Scheduling`)}</h3>
      <FieldRow label={format(t({ ctx: 'noun' })`Schedule`)}>
        <Switch
          checked={state().enabled}
          label={format(t`Enable scheduling`)}
          onChange={v => props.vm.setEnabled(v)}
          testId="scheduling-enable-toggle"
        />
      </FieldRow>
      <Show when={state().enabled}>
        <div class="mt-3 space-y-3">
          <FieldRow label={format(t`Cron Expression`)}>
            <input
              type="text"
              data-testid="scheduling-cron-input"
              value={state().cronExpression}
              placeholder={CRON_EXAMPLE}
              onInput={e => props.vm.setCronExpression(e.currentTarget.value)}
              class={`${TEXT_INPUT} font-mono`}
            />
          </FieldRow>
          <FieldRow label={format(t`Timezone`)}>
            <input
              type="text"
              data-testid="scheduling-timezone-input"
              value={state().timezone}
              placeholder={TIMEZONE_EXAMPLE}
              onInput={e => props.vm.setTimezone(e.currentTarget.value)}
              class={TEXT_INPUT}
            />
          </FieldRow>
          <FieldRow label={format(t`Jitter (seconds)`)}>
            <input
              type="number"
              min={0}
              data-testid="scheduling-jitter-input"
              value={state().jitterSecs}
              onInput={e => {
                const parsed = parseInt(e.currentTarget.value, 10);
                props.vm.setJitterSecs(Number.isNaN(parsed) ? 0 : parsed);
              }}
              class={`${TEXT_INPUT} text-end`}
            />
          </FieldRow>
          <FieldRow label={format(t`Concurrency`)}>
            <select
              data-testid="scheduling-concurrency-select"
              value={state().concurrencyPolicy}
              onChange={e =>
                props.vm.setConcurrencyPolicy(
                  e.currentTarget.value as 'Allow' | 'Forbid' | 'Replace',
                )
              }
              class={SELECT}
            >
              <option value="Allow">{format(t`Allow overlap`)}</option>
              <option value="Forbid">{format(t`Forbid overlap`)}</option>
              <option value="Replace">{format(t`Replace previous`)}</option>
            </select>
          </FieldRow>
          <FieldRow label={format(t({ comment: 'a scheduled run that was missed' })`Misfire`)}>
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
              class={SELECT}
            >
              <option value="RunOnce">{format(t`Run once (drop catch-up)`)}</option>
              <option value="RunAll">{format(t`Run all (catch up)`)}</option>
            </select>
          </FieldRow>

          {/* Preview block */}
          <div class="mt-4" data-testid="scheduling-preview">
            <button
              type="button"
              class="text-xs font-bold text-secondary uppercase tracking-wide"
              onClick={() => setExpanded(!expanded())}
            >
              {format(t`Next fires`)}{' '}
              <span class="inline-block rtl:-scale-x-100">{expanded() ? '▾' : '▸'}</span>
            </button>
            <Show when={state().previewStatus === 'loading'}>
              <p class="mt-2 text-xs text-muted" data-testid="scheduling-preview-loading">
                {format(t`Computing next fires…`)}
              </p>
            </Show>
            <Show when={state().previewStatus === 'error'}>
              <p
                class="mt-2 rounded-lg border border-status-error/40 bg-status-error-bg px-3 py-2 text-xs text-status-error-text"
                data-testid="scheduling-preview-error"
              >
                {state().previewError ?? format(t`Invalid schedule expression`)}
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
