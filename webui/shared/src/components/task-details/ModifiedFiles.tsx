/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Present } from '../common/Present';
import { For, Show } from 'solid-js';

import { getStatusBadge, type ModifiedFile } from './file-types.js';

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

const filters = [
  { label: 'All', value: 'all' },
  { label: 'Modified', value: 'modified' },
  { label: 'Added', value: 'added' },
  { label: 'Deleted', value: 'deleted' },
];

export const ModifiedFiles = (props: ModifiedFilesProps) => (
  <div
    class={`flex min-h-0 flex-col overflow-hidden p-4 ${
      props.class ?? 'h-auto max-h-[40%] border-b border-bdr'
    }`}
    data-testid="modified-files-panel"
  >
    <Show when={props.heading !== ''}>
      <h3 class="mb-3 flex-shrink-0 text-sm font-semibold text-heading">
        {props.heading ?? 'Modified Files'}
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
        placeholder="Search files..."
        class={`
          w-full rounded-md border border-bdr px-3 py-1 text-sm
          focus:ring-1 focus:ring-brand/30 focus:border-brand/50
          focus:outline-none
        `}
        value={props.searchQuery}
        onInput={event => props.onSearchChange(event.currentTarget.value)}
      />
      <div class="flex space-x-1">
        <For each={filters}>
          {filter => {
            const isActive = props.statusFilter === filter.value;
            const buttonClasses = isActive
              ? 'border border-brand/30 bg-brand/10 text-brand'
              : 'bg-surface-hover text-secondary hover:bg-surface-hover transition-colors duration-150';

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
    <div class="min-h-0 flex-1 space-y-2 overflow-y-auto">
      <For each={props.files}>
        {file => {
          const badge = getStatusBadge(file.status);
          return (
            <div
              class={`
                flex cursor-pointer items-center justify-between rounded p-2
                hover:bg-surface-hover/50 transition-colors duration-150
              `}
              onClick={() => props.onFileSelect(file)}
            >
              <div class="flex min-w-0 flex-1 items-center space-x-2">
                <span
                  class={`
                    inline-flex items-center rounded-full border px-1.5 py-1
                    text-xs font-medium
                  `}
                  classList={{
                    [badge.bg]: true,
                    [badge.text]: true,
                    [badge.border]: true,
                  }}
                >
                  {badge.icon}
                </span>
                <span class="truncate text-sm text-heading" title={file.path}>
                  {file.path}
                </span>
              </div>
              <div class="flex-shrink-0 text-xs text-muted">
                {file.binary ? 'binary' : `+${file.linesAdded} -${file.linesRemoved}`}
              </div>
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
          {props.emptyMessage ?? 'No files match the current filters'}
        </div>
      </Show>
    </div>
  </div>
);
