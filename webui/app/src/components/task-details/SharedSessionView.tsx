/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Read-Only Viewer shell (Session-Sharing M4, `Session-Sharing.md`
 * §"Read-Only Viewer").
 *
 * A non-interactive projection of the session event stream that **reuses the
 * owner's own timeline and diff components** in a shell that hides every
 * interactive affordance:
 *
 *   - no `InstructionsCard` (no prompt/continue/fork composer),
 *   - no fork/branch controls (the timeline is mounted `readOnly`, so no
 *     `BranchInsertionPoint`s and no hero "stop" button render),
 *   - no Manager popup / live-agents row (the breadcrumbs' Manager surface is
 *     simply never mounted here).
 *
 * It shows a "viewing a shared session" banner naming the owner and the share
 * scope. Live sessions stream over the SSE manager (replay-from-cursor then
 * tail); completed sessions replay from the same reused components. Content the
 * viewer may see is scrubbed server-side by the redaction filter, so this shell
 * carries no client-side trust boundary.
 */

import { For, Show, createSignal } from 'solid-js';

import { ActivityTimeline, type ActivityTimelineProps } from './ActivityTimeline';
import { ModifiedFiles } from './ModifiedFiles';
import { FileDiff } from './FileDiff';
import type { ModifiedFile } from '@agent-harbor/webui-shared/components/task-details/file-types';

export interface SharedSessionViewProps {
  /** The shared session being viewed. */
  sessionId: string;
  /** Display name of the session owner, shown in the banner. */
  ownerName?: string;
  /** The share scope (e.g. "Anyone with the link"), shown in the banner. */
  shareScope?: string;
  /** Durable history to hydrate before/while the live stream tails. */
  initialEvents?: ActivityTimelineProps['initialEvents'];
  /**
   * SSE subscription seam. Defaults to the shared session SSE manager
   * (replay-from-cursor then live tail); overridden in tests.
   */
  subscribeToSessionEvents?: ActivityTimelineProps['subscribeToSessionEvents'];
  /** Files changed in the session, rendered with the owner's diff components. */
  modifiedFiles?: ModifiedFile[];
  /** Resolve the unified diff text for a file path. */
  diffFor?: (path: string) => string;
}

export function SharedSessionView(props: SharedSessionViewProps) {
  const [searchQuery, setSearchQuery] = createSignal('');
  const [statusFilter, setStatusFilter] = createSignal('all');

  const files = () => props.modifiedFiles ?? [];
  const visibleFiles = () => {
    const query = searchQuery().trim().toLowerCase();
    return files().filter(file => {
      const matchesStatus = statusFilter() === 'all' || file.status === statusFilter();
      const matchesQuery = query === '' || file.path.toLowerCase().includes(query);
      return matchesStatus && matchesQuery;
    });
  };

  return (
    <div class="flex h-full min-h-0 flex-col" data-testid="shared-session-view">
      {/* "Viewing a shared session" banner (owner + scope). */}
      <div
        class="flex flex-wrap items-center gap-x-2 gap-y-1 border-b border-bdr bg-surface-muted px-4 py-2 text-xs text-muted"
        data-testid="shared-session-banner"
        role="status"
      >
        <span class="font-semibold text-heading">Viewing a shared session</span>
        <Show when={props.ownerName}>
          <span data-testid="shared-session-owner">shared by {props.ownerName}</span>
        </Show>
        <Show when={props.shareScope}>
          <span aria-hidden="true">·</span>
          <span data-testid="shared-session-scope">{props.shareScope}</span>
        </Show>
        <span aria-hidden="true">·</span>
        <span>read-only</span>
      </div>

      <div class="flex min-h-0 flex-1 flex-row">
        {/* Reused owner timeline, mounted read-only (no branch / stop / answer). */}
        <div class="flex min-h-0 flex-1 flex-col">
          <ActivityTimeline
            sessionId={props.sessionId}
            readOnly
            class="min-h-0 flex-1"
            {...(props.initialEvents !== undefined ? { initialEvents: props.initialEvents } : {})}
            {...(props.subscribeToSessionEvents !== undefined
              ? { subscribeToSessionEvents: props.subscribeToSessionEvents }
              : {})}
          />
        </div>

        {/* Reused owner diff components, read-only. */}
        <div
          class="hidden min-h-0 w-96 flex-col border-l border-bdr md:flex"
          data-testid="shared-session-files"
        >
          <ModifiedFiles
            files={visibleFiles()}
            searchQuery={searchQuery()}
            onSearchChange={setSearchQuery}
            statusFilter={statusFilter()}
            onStatusFilterChange={setStatusFilter}
            onFileSelect={() => undefined}
            emptyMessage="No file changes in this shared session."
          />
          <div class="min-h-0 flex-1 overflow-y-auto">
            <For each={visibleFiles()}>
              {(file, index) => (
                <FileDiff
                  file={file}
                  index={index()}
                  totalFiles={visibleFiles().length}
                  onNavigate={() => undefined}
                  diffContent={props.diffFor?.(file.path) ?? ''}
                />
              )}
            </For>
          </div>
        </div>
      </div>
    </div>
  );
}

export default SharedSessionView;
