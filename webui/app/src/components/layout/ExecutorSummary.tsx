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

import { apiClient } from '~/lib/api';
import type { ExecutorSummaryResponse } from '~/lib/api';
import { usePlatform } from '~/contexts/PlatformContext';
import { ExecutorSummaryVM } from '~/viewmodel/executor-summary-vm';

const EMPTY_EXECUTOR_SUMMARY: ExecutorSummaryResponse = {
  total: 0,
  available: 0,
  byOs: {},
};

async function fetchExecutorSummary(
  activeTeam: string | undefined,
): Promise<ExecutorSummaryResponse> {
  try {
    // setActiveTeam already makes this the default on the singleton client; the
    // source argument is intentionally read so Solid refreshes the fleet badge
    // after a team switch on any route.
    apiClient.setActiveTeam(activeTeam);
    return await apiClient.getExecutorSummary();
  } catch (error) {
    console.error('[ExecutorSummary] Failed to fetch executor summary:', error);
    return EMPTY_EXECUTOR_SUMMARY;
  }
}

export const ExecutorSummary = () => {
  const { activeTeam } = usePlatform();
  const [data] = createResource(
    () => activeTeam() ?? '',
    teamId => fetchExecutorSummary(teamId || undefined),
  );

  const [open, setOpen] = createSignal(false);

  const vm = () => new ExecutorSummaryVM(data() ?? null);

  return (
    <div class="relative">
      <button
        type="button"
        class="flex items-center gap-2 rounded-lg px-2 py-1.5 font-mono text-sm sm:px-3
               transition-all duration-200 hover:bg-gray-800/50
               focus-visible:ring-2 focus-visible:ring-cyan-400
               focus-visible:ring-offset-2 focus-visible:ring-offset-gray-950"
        onClick={() => setOpen(prev => !prev)}
        aria-expanded={open()}
        aria-haspopup="true"
        aria-label={`Executor fleet: ${vm().hasData ? vm().countText : 'loading'}`}
      >
        <span class={`text-base ${vm().statusColor}`} aria-hidden="true">
          {vm().isEmpty ? '\u25CB' : '\u25CF'}
        </span>
        <span class="hidden text-gray-300 sm:inline">
          {vm().hasData ? vm().countText : 'Loading...'}
        </span>
      </button>

      <Show when={open()}>
        <div
          class="absolute right-0 top-full z-50 mt-2 min-w-[200px] rounded-lg
                 border border-white/10 bg-gray-900 p-3 shadow-xl"
        >
          <h3 class="mb-2 font-mono text-xs font-semibold uppercase tracking-wider text-gray-400">
            Executor Fleet
          </h3>

          <Show
            when={vm().hasData && !vm().isEmpty}
            fallback={<p class="py-2 text-center font-mono text-sm text-gray-500">No executors</p>}
          >
            <div class="space-y-1.5">
              <For each={vm().osBadges}>
                {badge => (
                  <div class="flex items-center justify-between rounded px-2 py-1 hover:bg-gray-800/50">
                    <span class="font-mono text-sm text-gray-300">{badge.label}</span>
                    <span class={`font-mono text-sm font-medium ${badge.color}`}>
                      {badge.countText}
                    </span>
                  </div>
                )}
              </For>

              <div class="mt-2 border-t border-white/10 pt-2">
                <div class="flex items-center justify-between px-2">
                  <span class="font-mono text-sm font-semibold text-gray-300">Total</span>
                  <span class={`font-mono text-sm font-bold ${vm().statusColor}`}>
                    {vm().countText}
                  </span>
                </div>
              </div>
            </div>
          </Show>

          <Show when={vm().serverRows.length > 0}>
            <div class="mt-2 space-y-1.5 border-t border-white/10 pt-2">
              <For each={vm().serverRows}>
                {row => (
                  <div
                    class="flex items-center justify-between rounded px-2 py-1"
                    data-testid={`executor-server-${row.server}`}
                    title={row.error ?? undefined}
                  >
                    <span class="font-mono text-sm text-gray-300">{row.server}</span>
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
