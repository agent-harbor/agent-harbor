/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TaskDiffSummary — Compact diff statistics header bar.
 *
 * Displays a compact summary of diff statistics: files changed count,
 * lines added (green), and lines removed (red). Can accept pre-loaded
 * data directly or fetch it via taskId + apiClient.
 */

import { Show, createResource } from 'solid-js';

import { apiClient } from '../../lib/api.js';
import type { TaskDiffResponse } from '../../lib/api';
import { TaskDiffSummaryVM, formatLineCount } from '../../viewmodel/task-diff-summary-vm';

type TaskDiffSummaryProps = { data: TaskDiffResponse } | { taskId: string; baseUrl?: string };

/**
 * Compact diff stat bar showing files changed, lines added, and lines removed.
 */
export const TaskDiffSummary = (props: TaskDiffSummaryProps) => {
  // If taskId is provided, fetch the diff data; otherwise use the provided data
  const hasTaskId = () => 'taskId' in props;

  const [fetchedData] = createResource(
    () => (hasTaskId() ? (props as { taskId: string }).taskId : null),
    async (id: string) => {
      try {
        return await apiClient.getTaskDiff(id);
      } catch {
        return null;
      }
    },
  );

  const diffData = (): TaskDiffResponse | null => {
    if ('data' in props) return props.data;
    return fetchedData() ?? null;
  };

  const vm = () => new TaskDiffSummaryVM(diffData());

  return (
    <Show when={vm().hasChanges}>
      <div
        class="flex items-center gap-3 px-4 py-2 border-b border-gray-800 bg-[#0d1117]"
        data-testid="task-diff-summary"
      >
        <span class="text-xs text-gray-400">
          {vm().filesChanged} {vm().filesChanged === 1 ? 'file' : 'files'} changed
        </span>
        <span class="text-xs text-green-400 font-mono">
          {formatLineCount(vm().linesAdded, 'added')}
        </span>
        <span class="text-xs text-red-400 font-mono">
          {formatLineCount(vm().linesRemoved, 'removed')}
        </span>
      </div>
    </Show>
  );
};
