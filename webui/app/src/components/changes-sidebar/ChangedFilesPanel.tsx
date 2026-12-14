/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A set of changed files as the task page shows them: a header with the title
 * and a state marker, a clickable "N files changed +X −Y ▾" summary
 * (TaskDiffSummary) that opens a list of the files with a "Pin file list"
 * toggle, and one continuous unified diff of every file (FileDiff, Shiki
 * highlighting). The pinned list is the task page's ModifiedFiles, with its
 * search and status filter.
 *
 * It reflows by its own width (a CSS container): narrow, the pinned list sits
 * above the diffs; wide, beside them; very wide, the diffs go two abreast.
 * Selecting lines of a diff offers a comment for the Manager (`onComment`).
 *
 * Used for each group of the changes sidebar's file tabs and as the task
 * page's Files view (`scroll`: the panel owns the scroll and its header sticks).
 */

import { For, Show, createMemo, createSignal, type JSX } from 'solid-js';
import {
  STATUS_TEXT_CLASS,
  statusTone,
} from '@agent-harbor/webui-shared/components/common/status-tone';
import type { CommentDestination } from '@agent-harbor/webui-shared/components/common/CommentComposer';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { FileDiff } from '@agent-harbor/webui-shared/components/task-details/FileDiff';
import {
  LineCounts,
  ModifiedFiles,
} from '@agent-harbor/webui-shared/components/task-details/ModifiedFiles';
import { TaskDiffSummary } from '../task-details/TaskDiffSummary';
import type { FilePreviewState } from '@agent-harbor/webui-shared/components/task-details/FileDiff';
import {
  getStatusBadge,
  type ModifiedFile,
} from '@agent-harbor/webui-shared/components/task-details/file-types';
import { SelectionComment, diffLineOf, type SelectedRange } from './SelectionComment';
import { scrollIntoView } from '@agent-harbor/webui-shared/lib/motion';
import { changedFilesHeading } from './changes-vm';

export interface DiffRange {
  path: string;
  lines?: { from: number; to: number };
}

export interface ChangedFilesPanelProps {
  files: readonly ModifiedFile[];
  /** The unified diff of a file; `''` when it is not loaded (or not known). */
  diffFor: (path: string) => string;
  diffStateFor?: (path: string) => { loading?: boolean; error?: string } | undefined;
  /** Lazy loading, as on the task page; without it a file with no diff says so. */
  onLoadDiff?: (file: ModifiedFile) => void;
  onLoadFullFile?: (file: ModifiedFile) => void;
  /** The fetched full file ("Load Full File"), shown under its diff. */
  previewFor?: (path: string) => FilePreviewState | undefined;
  title?: JSX.Element;
  /** Under the title, e.g. the repository and session. */
  subtitle?: string;
  /** The state marker beside the title ("running", "waiting for review"): its tone's key. */
  status?: string;
  /** The state marker's text in the current locale; absent: `status` as it is. */
  statusLabel?: string;
  /** The panel scrolls itself and its header sticks (the Files view). */
  scroll?: boolean;
  /** Sends a diff range comment to the Manager; without it none is offered. */
  onComment?: (selection: SelectedRange<DiffRange>, comment: string) => Promise<void>;
  /** Where a comment goes, for the popover. */
  commentDestination?: CommentDestination;
  /** Shown above the diffs (e.g. the wide-blast-radius files). */
  notice?: JSX.Element;
  initialListOpen?: boolean;
  initialPinned?: boolean;
  initialComment?: SelectedRange<DiffRange> & { comment?: string };
  class?: string;
  testId?: string;
}

/** A file's status as the shared chip's letter (A / M / D / R), not a dot alone (RSB-29). */
function StatusLetter(props: { status: string }): JSX.Element {
  const badge = () => getStatusBadge(props.status);
  return (
    <span class={`chip ${badge().chip} w-[1.125rem] justify-center px-0`} title={badge().label}>
      {badge().letter}
    </span>
  );
}

export function ChangedFilesPanel(props: ChangedFilesPanelProps): JSX.Element {
  const [listOpen, setListOpen] = createSignal(props.initialListOpen ?? false);
  const [pinned, setPinned] = createSignal(props.initialPinned ?? false);
  const [query, setQuery] = createSignal('');
  const [statusFilter, setStatusFilter] = createSignal('all');
  const refs: Record<string, HTMLElement | undefined> = {};

  const shown = createMemo(() => {
    const q = query().trim().toLowerCase();
    return props.files.filter(
      f =>
        (statusFilter() === 'all' || f.status === statusFilter()) &&
        (q === '' || f.path.toLowerCase().includes(q)),
    );
  });
  const stats = createMemo(() => {
    const added = props.files.reduce((n, f) => n + f.linesAdded, 0);
    const removed = props.files.reduce((n, f) => n + f.linesRemoved, 0);
    return {
      filesChanged: props.files.length,
      linesAdded: added,
      linesRemoved: removed,
      // The git-style one-line stat, which TaskDiffSummary parses: not shown as text.
      stat: `${props.files.length} files changed, +${added} -${removed}`,
    };
  });

  function scrollTo(path: string): void {
    scrollIntoView(refs[path], { block: 'start' });
  }

  const describe = (range: Range): DiffRange | null => {
    const el =
      range.startContainer instanceof Element
        ? range.startContainer
        : range.startContainer.parentElement;
    const path = el?.closest('[data-file-path]')?.getAttribute('data-file-path');
    if (!path) return null;
    const from = diffLineOf(range.startContainer);
    const to = diffLineOf(range.endContainer);
    if (from === undefined && to === undefined) return { path };
    const a = from ?? to!;
    const b = to ?? from!;
    return { path, lines: { from: Math.min(a, b), to: Math.max(a, b) } };
  };

  const pinButton = () => (
    <button
      type="button"
      onClick={() => setPinned(v => !v)}
      class={`cursor-pointer rounded p-1 transition-colors ${
        pinned() ? 'text-brand' : 'text-muted hover:text-primary'
      }`}
      title={pinned() ? format(t`Unpin file list`) : format(t`Pin file list`)}
      aria-pressed={pinned()}
      data-testid="changed-files-pin"
    >
      <svg
        class="h-3.5 w-3.5"
        fill={pinned() ? 'currentColor' : 'none'}
        stroke="currentColor"
        viewBox="0 0 24 24"
      >
        <path
          stroke-linecap="round"
          stroke-linejoin="round"
          stroke-width="2"
          d="M5 5a2 2 0 012-2h10a2 2 0 012 2v16l-7-3.5L5 21V5z"
        />
      </svg>
    </button>
  );

  const pinnedList = () => (
    // Narrow, the list sits above the diffs at its own height (max-h-72, it
    // scrolls inside): never shrunk by the scrolling column to a clipped sliver.
    <div class="flex flex-none flex-col border-b border-bdr @4xl:min-h-0 @4xl:w-72 @4xl:border-b-0 @4xl:border-e">
      <div class="flex items-center justify-between px-3 pt-2">
        <span class="text-[11px] font-semibold uppercase tracking-wide text-muted">
          {changedFilesHeading()}
        </span>
        {pinButton()}
      </div>
      <ModifiedFiles
        class="max-h-72 @4xl:max-h-none @4xl:flex-1"
        heading=""
        files={shown()}
        searchQuery={query()}
        onSearchChange={setQuery}
        statusFilter={statusFilter()}
        onStatusFilterChange={setStatusFilter}
        onFileSelect={f => scrollTo(f.path)}
      />
    </div>
  );

  const diffs = () => (
    // pt-2: the first file's header keeps a gap from the summary above it.
    <div
      class="grid min-w-0 grid-cols-1 pt-2"
      classList={{
        '@6xl:grid-cols-2': !pinned() && shown().length > 1,
        '@7xl:grid-cols-2': pinned() && shown().length > 1,
        '@4xl:h-full @4xl:overflow-y-auto': !!props.scroll,
      }}
      data-testid="changed-files-diffs"
    >
      <For each={shown()}>
        {(file, index) => (
          <div
            class="min-w-0 border-bdr-subtle"
            data-file-path={file.path}
            ref={el => {
              refs[file.path] = el;
            }}
          >
            <Show
              when={props.diffFor(file.path) || props.onLoadDiff}
              fallback={
                <div class="flex items-center gap-2 border-b border-bdr px-4 py-2 text-xs">
                  <StatusLetter status={file.status} />
                  <span class="min-w-0 truncate font-mono text-secondary" dir="ltr">
                    {file.path}
                  </span>
                  <span class="ms-auto flex-none text-muted">
                    {format(t`no diff in the record`)}
                  </span>
                </div>
              }
            >
              <FileDiff
                file={file}
                index={index()}
                totalFiles={shown().length}
                onNavigate={(direction, current) => {
                  const target =
                    shown()[direction === 'next' ? current + 1 : current - 1] ?? shown()[current];
                  if (target) scrollTo(target.path);
                }}
                diffContent={props.diffFor(file.path)}
                diffState={props.diffStateFor?.(file.path)}
                {...(props.onLoadDiff ? { onLoadDiff: props.onLoadDiff } : {})}
                {...(props.onLoadFullFile ? { onLoadFullFile: props.onLoadFullFile } : {})}
                {...(props.previewFor?.(file.path) !== undefined
                  ? { preview: props.previewFor(file.path)! }
                  : {})}
              />
            </Show>
          </div>
        )}
      </For>
      <Show when={shown().length === 0 && props.files.length > 0}>
        <p class="p-4 text-xs text-muted">{format(t`No files match the current filters.`)}</p>
      </Show>
    </div>
  );

  return (
    <section
      class={`@container flex min-h-0 flex-col ${props.class ?? ''}`}
      data-testid={props.testId ?? 'changed-files-panel'}
    >
      <div
        class="border-b border-bdr-subtle bg-surface-section px-3 py-2"
        classList={{ 'sticky top-0 z-20': !!props.scroll }}
      >
        <Show when={props.title || props.status}>
          <div class="flex items-center justify-between gap-2">
            <h2 class="min-w-0 truncate text-sm font-medium text-heading" dir="auto">
              {props.title}
            </h2>
            <Show when={props.status}>
              {status => (
                <span
                  class={`flex-none text-xs ${STATUS_TEXT_CLASS[statusTone(status())]}`}
                  data-testid="changed-files-status"
                >
                  ● {props.statusLabel ?? status()}
                </span>
              )}
            </Show>
          </div>
        </Show>
        <Show when={props.subtitle}>
          <div class="truncate font-mono text-[11px] text-muted" dir="ltr">
            {props.subtitle}
          </div>
        </Show>
        {/* No files: no "No changes" selector over nothing; the notice says it. */}
        <Show when={props.files.length > 0}>
          <div class="relative mt-1.5">
            <button
              type="button"
              class="flex w-full items-center overflow-hidden rounded-md border border-bdr-interactive bg-surface-inset text-start transition-colors hover:border-brand/60"
              onClick={() => setListOpen(v => !v)}
              title={format(t`Show the changed files`)}
              aria-expanded={listOpen() || pinned()}
              data-testid="changed-files-summary"
            >
              <span class="min-w-0 flex-1 [&>div]:border-b-0 [&>div]:px-2 [&>div]:py-1">
                <TaskDiffSummary data={stats()} />
              </span>
              <svg
                class={`mx-2 h-3 w-3 flex-none text-secondary transition-transform duration-fast ${
                  listOpen() || pinned() ? 'rotate-180' : ''
                }`}
                fill="none"
                stroke="currentColor"
                viewBox="0 0 24 24"
              >
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M19 9l-7 7-7-7"
                />
              </svg>
            </button>
            <Show when={listOpen() && !pinned()}>
              <div
                class="popup-surface absolute inset-x-0 z-30 mt-1"
                data-testid="changed-files-popup"
              >
                <div class="flex items-center justify-between border-b border-bdr px-3 py-1.5">
                  <span class="text-[11px] font-semibold uppercase tracking-wide text-muted">
                    {changedFilesHeading()}
                  </span>
                  {pinButton()}
                </div>
                <div class="max-h-80 overflow-y-auto py-1">
                  <For each={props.files}>
                    {file => (
                      <button
                        type="button"
                        class="flex min-h-7 w-full cursor-pointer items-center justify-between px-3 font-mono text-xs text-secondary transition-colors hover:bg-surface-hover hover:text-primary"
                        onClick={() => {
                          scrollTo(file.path);
                          setListOpen(false);
                        }}
                      >
                        <span class="flex min-w-0 items-center gap-2">
                          <StatusLetter status={file.status} />
                          <span class="truncate" dir="ltr">
                            {file.path}
                          </span>
                        </span>
                        <LineCounts file={file} class="ms-2 flex-shrink-0" />
                      </button>
                    )}
                  </For>
                </div>
              </div>
            </Show>
          </div>
        </Show>
      </div>

      {props.notice}

      <div
        class="flex min-h-0 flex-1 flex-col @4xl:flex-row"
        classList={{ 'overflow-y-auto @4xl:overflow-hidden': !!props.scroll }}
      >
        <Show when={pinned()}>{pinnedList()}</Show>
        <Show
          when={props.onComment}
          fallback={<div class="min-w-0 flex-1 @4xl:min-h-0">{diffs()}</div>}
        >
          {onComment => (
            <SelectionComment<DiffRange>
              class="min-w-0 flex-1 @4xl:min-h-0"
              describe={describe}
              {...(props.commentDestination ? { destination: props.commentDestination } : {})}
              onSend={(selection, comment) => onComment()(selection, comment)}
              {...(props.initialComment ? { initial: props.initialComment } : {})}
            >
              {diffs()}
            </SelectionComment>
          )}
        </Show>
      </div>
    </section>
  );
}
