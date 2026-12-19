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

import { Show, createEffect, createSignal } from 'solid-js';

import { format, t, tn } from '../../l10n';
import { LINES_ADDED_CLASS, LINES_REMOVED_CLASS } from './file-types.js';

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
  const [fetchedData, setFetchedData] = createSignal<SessionDiffResponse | null>(null);
  let fetchRequestSeq = 0;

  createEffect(() => {
    const requestSeq = ++fetchRequestSeq;
    setFetchedData(null);
    if (!hasSessionId()) return;

    const sessionId = (props as { sessionId: string }).sessionId;
    const fetchSessionDiff = 'fetchSessionDiff' in props ? props.fetchSessionDiff : undefined;
    if (!fetchSessionDiff) return;

    void fetchSessionDiff(sessionId)
      .then(data => {
        if (requestSeq === fetchRequestSeq) {
          setFetchedData(data);
        }
      })
      .catch(() => {
        if (requestSeq === fetchRequestSeq) {
          setFetchedData(null);
        }
      });
  });

  const diffData = (): DiffSummaryStats | null => {
    if ('data' in props) return props.data;
    return fetchedData();
  };

  const vm = () => new TaskDiffSummaryVM(diffData());
  const untrackedLabel = () => {
    const count = vm().untrackedCount;
    return format(tn('{$count} untracked file', '{$count} untracked files', { count }));
  };
  const filesChangedLabel = () => {
    const count = vm().filesChanged;
    return format(tn('{$count} file changed', '{$count} files changed', { count }));
  };

  return (
    <Show
      when={vm().hasChanges}
      fallback={
        <Show when={vm().hasData}>
          <div
            class="flex items-center gap-3 border-b border-bdr-subtle bg-surface-inset px-4 py-2 text-xs text-muted"
            data-testid="task-diff-summary-empty"
          >
            {format(t`No changes`)}
            <Show when={vm().untrackedCount > 0}>
              <span>· {untrackedLabel()}</span>
            </Show>
          </div>
        </Show>
      }
    >
      <div
        class="flex items-center gap-3 border-b border-bdr-subtle bg-surface-inset px-4 py-2"
        data-testid="task-diff-summary"
      >
        <span class="text-xs text-secondary">{filesChangedLabel()}</span>
        <span class={`font-mono text-xs ${LINES_ADDED_CLASS}`}>
          {formatLineCount(vm().linesAdded, 'added')}
        </span>
        <span class={`font-mono text-xs ${LINES_REMOVED_CLASS}`}>
          {formatLineCount(vm().linesRemoved, 'removed').replace('-', '\u2212')}
        </span>
      </div>
    </Show>
  );
};
