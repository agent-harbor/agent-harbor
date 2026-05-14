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

import type { SessionDiffResponse } from '../../api.js';
import {
  TaskDiffSummaryVM,
  formatLineCount,
  type DiffSummaryStats,
} from '../../viewmodel/task-diff-summary-vm.js';

export type TaskDiffSummaryProps =
  | { data: DiffSummaryStats }
  | {
      sessionId: string;
      baseUrl?: string;
      fetchSessionDiff?: (sessionId: string) => Promise<SessionDiffResponse | null>;
    };

/**
 * Compact diff stat bar showing files changed, lines added, and lines removed.
 */
export const TaskDiffSummary = (props: TaskDiffSummaryProps) => {
  // If sessionId is provided, fetch the diff data; otherwise use the provided data
  const hasSessionId = () => 'sessionId' in props;

  const [fetchedData] = createResource(
    () => (hasSessionId() ? (props as { sessionId: string }).sessionId : null),
    async (id: string): Promise<SessionDiffResponse | null> => {
      const fetchSessionDiff = 'fetchSessionDiff' in props ? props.fetchSessionDiff : undefined;
      if (!fetchSessionDiff) return null;
      try {
        return await fetchSessionDiff(id);
      } catch {
        return null;
      }
    },
  );

  const diffData = (): DiffSummaryStats | null => {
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
