/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { For } from 'solid-js';

import { useSession } from '../../contexts/SessionContext';

export const TaskFeedHeader = () => {
  const { statusFilter, setStatusFilter, statusOptions } = useSession();

  return (
    <div class="border-b border-gray-800/60 bg-[#0d1117] px-5 py-3">
      <div
        class={`
          flex flex-col gap-3
          md:flex-row md:items-center md:justify-between
        `}
      >
        <h2 class="text-base font-bold tracking-tight text-white">Task Feed</h2>

        <div class="flex items-center gap-3" role="group" aria-label="Task filters">
          <label for="status-filter" class="text-xs font-medium text-gray-400">
            Status
          </label>
          <select
            id="status-filter"
            data-testid="status-filter"
            class={`
              cursor-pointer rounded-md border border-gray-800 bg-[#0d1117] px-3 py-1 text-sm
              text-gray-300 shadow-sm transition
              focus:border-cyan-400/50 focus:ring-1 focus:ring-cyan-400
              focus:outline-none
            `}
            aria-label="Filter sessions by status"
            value={statusFilter()}
            onInput={event => {
              setStatusFilter(event.currentTarget.value);
            }}
          >
            <For each={statusOptions}>
              {option => <option value={option.value}>{option.label}</option>}
            </For>
          </select>
        </div>
      </div>
    </div>
  );
};
