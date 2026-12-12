/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Present } from '../common/Present';
import { For, Show } from 'solid-js';
import { SIDEBAR_INPUT_FRAME } from './HistorySearch.js';
import { format, t } from '../../l10n';

import {
  LINES_ADDED_CLASS,
  LINES_REMOVED_CLASS,
  getStatusBadge,
  type ModifiedFile,
} from './file-types.js';

/**
 * A file's `+A −D` (RSB-29/31): the one formatter of the changed-files list,
 * the files popup and the diff header. A zero side is left out (`+45`, `−14`;
 * `+0` when nothing changed), the minus is U+2212; `binary` for a binary file.
 */
export function LineCounts(props: {
  file: Pick<ModifiedFile, 'linesAdded' | 'linesRemoved' | 'binary'>;
  class?: string;
}) {
  const added = () => props.file.linesAdded;
  const removed = () => props.file.linesRemoved;
  return (
    <span class={`whitespace-nowrap font-mono text-[11px] text-secondary ${props.class ?? ''}`}>
      <Show when={!props.file.binary} fallback={format(t({ ctx: 'file kind' })`binary`)}>
        <Show when={added() > 0 || removed() === 0}>
          <span class={LINES_ADDED_CLASS}>+{added()}</span>
        </Show>
        <Show when={added() > 0 && removed() > 0}> </Show>
        <Show when={removed() > 0}>
          <span class={LINES_REMOVED_CLASS}>−{removed()}</span>
        </Show>
      </Show>
    </span>
  );
}

type ModifiedFilesProps = {
  files: ModifiedFile[];
  searchQuery: string;
  onSearchChange: (value: string) => void;
  statusFilter: string;
  onStatusFilterChange: (value: string) => void;
  onFileSelect: (file: ModifiedFile) => void;
  emptyMessage?: string;
  emptyTone?: 'muted' | 'warning';
  comparisonNote?: string | undefined;
  /** Replaces the panel's size and border (default: at most 40% of the column, a bottom border). */
  class?: string;
  /** Replaces the "Modified Files" heading; `''` hides it. */
  heading?: string;
};

/** The status filters; each label is a getter, so it follows the current locale. */
const filters = [
  {
    get label() {
      return format(t({ ctx: 'file status filter' })`All`);
    },
    value: 'all',
  },
  {
    get label() {
      return format(t({ ctx: 'file status filter' })`Modified`);
    },
    value: 'modified',
  },
  {
    get label() {
      return format(t({ ctx: 'file status filter' })`Added`);
    },
    value: 'added',
  },
  {
    get label() {
      return format(t({ ctx: 'file status filter' })`Deleted`);
    },
    value: 'deleted',
  },
];

export const ModifiedFiles = (props: ModifiedFilesProps) => (
  <div
    class={`flex min-h-0 flex-col overflow-hidden p-4 ${
      props.class ?? 'h-auto max-h-[40%] border-b border-bdr'
    }`}
    data-testid="modified-files-panel"
  >
    <Show when={props.heading !== ''}>
      <h3 class="mb-2 flex-shrink-0 text-[11px] font-semibold uppercase tracking-wide text-secondary">
        {props.heading ?? format(t`Modified Files`)}
      </h3>
    </Show>
    <Present when={props.comparisonNote}>
      {note => (
        <p class="mb-3 rounded border border-bdr bg-surface-hover/40 px-2 py-1.5 text-xs leading-5 text-muted">
          {note()}
        </p>
      )}
    </Present>
    <div class="mb-3 flex-shrink-0 space-y-2">
      <input
        type="text"
        placeholder={format(t`Filter files…`)}
        aria-label={format(t`Filter files`)}
        class={`w-full px-2.5 py-1.5 text-xs leading-5 text-primary placeholder:text-text-muted focus:outline-none ${SIDEBAR_INPUT_FRAME}`}
        value={props.searchQuery}
        onInput={event => props.onSearchChange(event.currentTarget.value)}
      />
      <div class="flex space-x-1">
        <For each={filters}>
          {filter => {
            const isActive = props.statusFilter === filter.value;
            const buttonClasses = isActive
              ? 'border border-brand/30 bg-brand/10 text-brand'
              : 'bg-surface-hover text-secondary hover:bg-surface-hover transition-colors duration-fast';

            return (
              <button
                class={`
                  rounded-lg px-2 py-1 text-xs transition-colors
                  ${buttonClasses}
                `}
                onClick={() => props.onStatusFilterChange(filter.value)}
              >
                {filter.label}
              </button>
            );
          }}
        </For>
      </div>
    </div>
    <div class="min-h-0 flex-1 overflow-y-auto">
      <For each={props.files}>
        {file => {
          const badge = getStatusBadge(file.status);
          return (
            <div
              class="flex min-h-7 cursor-pointer items-center justify-between gap-2 rounded px-2 transition-colors duration-fast hover:bg-surface-hover"
              onClick={() => props.onFileSelect(file)}
            >
              <div class="flex min-w-0 flex-1 items-center gap-2">
                <span
                  class={`chip ${badge.chip} w-[1.125rem] justify-center px-0`}
                  title={badge.label}
                >
                  {badge.letter}
                </span>
                <span class="truncate font-mono text-xs text-primary" title={file.path} dir="ltr">
                  {file.path}
                </span>
              </div>
              <LineCounts file={file} class="flex-shrink-0" />
            </div>
          );
        }}
      </For>
      <Show when={props.files.length === 0}>
        <div
          class={`py-4 text-center text-sm ${
            props.emptyTone === 'warning' ? 'text-status-warning' : 'text-muted'
          }`}
          data-testid="modified-files-empty-state"
        >
          {props.emptyMessage ?? format(t`No files match the current filters`)}
        </div>
      </Show>
    </div>
  </div>
);
