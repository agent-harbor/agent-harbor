/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ExecutorSummary component
 *
 * Compact navbar indicator showing executor fleet status. Displays a badge
 * with total/available counts and per-OS mini badges. On click, shows a
 * dropdown with per-OS breakdown.
 */

import { createResource, createSignal, For, Show } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import type { ExecutorSummaryResponse } from '~/lib/api';
import { usePlatform } from '~/contexts/PlatformContext';
import { ExecutorSummaryVM } from '@agent-harbor/webui-shared/viewmodel/executor-summary-vm';
import type { ExecutorSummaryService } from '~/services/executor-summary';

const EMPTY_EXECUTOR_SUMMARY: ExecutorSummaryResponse = {
  total: 0,
  available: 0,
  byOs: {},
};

async function fetchExecutorSummary(
  read: ExecutorSummaryService,
  activeTeam: string | undefined,
): Promise<ExecutorSummaryResponse> {
  try {
    // The shell's executor-summary service: the fleet pulse strip's executor
    // count reads the same one.
    return await read(activeTeam);
  } catch (error) {
    console.error('[ExecutorSummary] Failed to fetch executor summary:', error);
    return EMPTY_EXECUTOR_SUMMARY;
  }
}

export const ExecutorSummary = (props: { read: ExecutorSummaryService }) => {
  const { activeTeam } = usePlatform();
  const [data] = createResource(
    () => activeTeam() ?? '',
    teamId => fetchExecutorSummary(props.read, teamId || undefined),
  );

  const [open, setOpen] = createSignal(false);

  const vm = () => new ExecutorSummaryVM(data() ?? null);

  return (
    <div class="relative">
      <button
        type="button"
        // A top-bar text button: the bar's bordered 28 px button, as Settle
        // on the conversation page (TOP-35, WUI-HF-8).
        class="btn btn-secondary h-7 px-2 text-xs"
        onClick={() => setOpen(prev => !prev)}
        aria-expanded={open()}
        aria-haspopup="true"
        aria-label={(() => {
          if (!vm().hasData) return format(t`Executor fleet: loading`);
          const counts = vm().countText;
          return format(
            t({
              comment: 'counts: the executors available and in total, e.g. 3/5 executors',
            })`Executor fleet: ${counts}`,
          );
        })()}
      >
        <span class={`text-[11px] ${vm().statusColor}`} aria-hidden="true">
          {vm().isEmpty ? '\u25CB' : '\u25CF'}
        </span>
        <span class="hidden sm:inline">
          {vm().hasData ? vm().countText : format(t`Loading...`)}
        </span>
      </button>

      <Show when={open()}>
        <div class="absolute end-0 top-full z-50 mt-2 min-w-[200px] popup-surface p-3">
          <h3 class="mb-2 font-mono text-xs font-semibold uppercase tracking-wider text-secondary">
            {format(t`Executor Fleet`)}
          </h3>

          <Show
            when={vm().hasData && !vm().isEmpty}
            fallback={
              <p class="py-2 text-center font-mono text-sm text-muted">{format(t`No executors`)}</p>
            }
          >
            <div class="space-y-1.5">
              <For each={vm().osBadges}>
                {badge => (
                  <div class="flex items-center justify-between rounded px-2 py-1 hover:bg-surface-hover">
                    <span class="font-mono text-sm text-primary">{badge.label}</span>
                    <span class={`font-mono text-sm font-medium ${badge.color}`}>
                      {badge.countText}
                    </span>
                  </div>
                )}
              </For>

              <div class="mt-2 border-t border-bdr pt-2">
                <div class="flex items-center justify-between px-2">
                  <span class="font-mono text-sm font-semibold text-primary">
                    {format(t`Total`)}
                  </span>
                  <span class={`font-mono text-sm font-bold ${vm().statusColor}`}>
                    {vm().countText}
                  </span>
                </div>
              </div>
            </div>
          </Show>

          <Show when={vm().serverRows.length > 0}>
            <div class="mt-2 space-y-1.5 border-t border-bdr pt-2">
              <For each={vm().serverRows}>
                {row => (
                  <div
                    class="flex items-center justify-between rounded px-2 py-1"
                    data-testid={`executor-server-${row.server}`}
                    title={row.error ?? undefined}
                  >
                    <span class="font-mono text-sm text-primary">{row.server}</span>
                    <span class={`font-mono text-sm font-medium ${row.color}`}>
                      {row.countText}
                    </span>
                  </div>
                )}
              </For>
            </div>
          </Show>
        </div>
      </Show>
    </div>
  );
};
