/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * MemoryBrowser component.
 *
 * Sidebar panel that displays agent memory files grouped by type.
 * Clicking a file shows its content in a markdown/text viewer.
 * Includes search input and type filter badges.
 */

import { Present } from '../common/Present';
import { createSignal, For, Show } from 'solid-js';
import type { MemoryFile, MemoryFileContent, MemoryType } from '@agent-harbor/rest-client';

import {
  getMemoryTypeLabel,
  getMemoryTypeColor,
  formatFileSize,
  groupByType,
  filterMemoryFiles,
} from '../../viewmodel/memory-vm.js';

// =============================================================================
// Props
// =============================================================================

export interface MemoryBrowserProps {
  /** All memory files in the workspace */
  files: MemoryFile[];
  /** Currently selected file with content (if any) */
  selectedFile?: MemoryFileContent;
  /** Called when the user selects a file */
  onSelectFile?: (file: MemoryFile) => void;
}

// =============================================================================
// Constants
// =============================================================================

const ALL_TYPES: MemoryType[] = ['preference', 'decision', 'procedure', 'episode', 'context'];

const TYPE_COLOR_CLASSES: Record<string, { badge: string; active: string }> = {
  cyan: {
    badge: 'bg-[var(--lane-1)]/10 text-[var(--lane-1)] border-[var(--lane-1)]/20',
    active: 'bg-[var(--lane-1)]/20 text-[var(--lane-1)] border-[var(--lane-1)]/40',
  },
  amber: {
    badge: 'bg-[var(--lane-3)]/10 text-[var(--lane-3)] border-[var(--lane-3)]/20',
    active: 'bg-[var(--lane-3)]/20 text-[var(--lane-3)] border-[var(--lane-3)]/40',
  },
  green: {
    badge: 'bg-[var(--lane-4)]/10 text-[var(--lane-4)] border-[var(--lane-4)]/20',
    active: 'bg-[var(--lane-4)]/20 text-[var(--lane-4)] border-[var(--lane-4)]/40',
  },
  purple: {
    badge: 'bg-[var(--lane-7)]/10 text-[var(--lane-7)] border-[var(--lane-7)]/20',
    active: 'bg-[var(--lane-7)]/20 text-[var(--lane-7)] border-[var(--lane-7)]/40',
  },
  blue: {
    badge: 'bg-[var(--lane-5)]/10 text-[var(--lane-5)] border-[var(--lane-5)]/20',
    active: 'bg-[var(--lane-5)]/20 text-[var(--lane-5)] border-[var(--lane-5)]/40',
  },
};

// =============================================================================
// Component
// =============================================================================

export const MemoryBrowser = (props: MemoryBrowserProps) => {
  const [searchQuery, setSearchQuery] = createSignal('');
  const [typeFilter, setTypeFilter] = createSignal<MemoryType | undefined>(undefined);

  const filteredFiles = () => filterMemoryFiles(props.files, searchQuery(), typeFilter());
  const grouped = () => groupByType(filteredFiles());

  const handleTypeToggle = (type: MemoryType) => {
    setTypeFilter(current => (current === type ? undefined : type));
  };

  const typeCount = (type: MemoryType) => {
    return props.files.filter(f => f.type === type).length;
  };

  return (
    <div class="flex h-full min-h-0">
      {/* Sidebar */}
      <div class="flex w-72 shrink-0 flex-col border-r border-bdr-subtle bg-surface-section">
        {/* Search input */}
        <div class="border-b border-bdr-subtle p-3">
          <div class="relative">
            <svg
              class="absolute left-2.5 top-1/2 h-4 w-4 -translate-y-1/2 text-muted"
              fill="none"
              viewBox="0 0 24 24"
              stroke="currentColor"
              stroke-width="2"
              aria-hidden="true"
            >
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                d="M21 21l-6-6m2-5a7 7 0 11-14 0 7 7 0 0114 0z"
              />
            </svg>
            <input
              type="text"
              placeholder="Search memory files..."
              class="w-full rounded-lg border border-bdr-interactive bg-surface-input py-1.5 pl-8 pr-3 text-sm text-heading placeholder:text-muted focus:border-brand-primary focus:outline-none focus:ring-1 focus:ring-brand-primary"
              value={searchQuery()}
              onInput={e => setSearchQuery(e.currentTarget.value)}
            />
          </div>
        </div>

        {/* Type filter badges */}
        <div class="flex flex-wrap gap-1.5 border-b border-bdr-subtle p-3">
          <For each={ALL_TYPES}>
            {type => {
              const color = getMemoryTypeColor(type);
              const count = () => typeCount(type);
              const isActive = () => typeFilter() === type;
              const colorClasses = () =>
                isActive() ? TYPE_COLOR_CLASSES[color]!.active : TYPE_COLOR_CLASSES[color]!.badge;

              return (
                <button
                  type="button"
                  class={`inline-flex items-center gap-1 rounded-full border px-2 py-0.5 text-xs font-medium transition-colors duration-150 ${colorClasses()}`}
                  onClick={() => handleTypeToggle(type)}
                  aria-pressed={isActive()}
                >
                  {getMemoryTypeLabel(type)}
                  <span class="opacity-60">{count()}</span>
                </button>
              );
            }}
          </For>
        </div>

        {/* File list */}
        <div class="flex-1 overflow-y-auto">
          <Show
            when={filteredFiles().length > 0}
            fallback={
              <div class="px-4 py-8 text-center text-sm text-muted">
                {props.files.length === 0 ? 'No memory files yet' : 'No files match your search'}
              </div>
            }
          >
            <For each={ALL_TYPES}>
              {type => {
                const files = () => grouped()[type];
                return (
                  <Show when={files().length > 0}>
                    <div class="px-3 pt-3">
                      <div class="mb-1.5 flex items-center gap-1.5 text-xs font-medium uppercase tracking-wider text-muted">
                        <span>{getMemoryTypeLabel(type)}</span>
                        <span class="opacity-50">({files().length})</span>
                      </div>
                      <For each={files()}>
                        {file => {
                          const isSelected = () => props.selectedFile?.path === file.path;
                          return (
                            <button
                              type="button"
                              aria-current={isSelected() ? 'true' : undefined}
                              // Selected: a brand tint and the 2 px leading
                              // brand bar of the other lists (POP-9).
                              class={`flex w-full items-start gap-2 rounded-lg px-2.5 py-2 text-left transition-colors duration-150 ${
                                isSelected()
                                  ? 'bg-brand/10 text-heading shadow-[inset_2px_0_0_var(--brand-primary)]'
                                  : 'text-secondary hover:bg-surface-hover/50 hover:text-heading'
                              }`}
                              onClick={() => props.onSelectFile?.(file)}
                            >
                              <div class="min-w-0 flex-1">
                                <div class="truncate font-mono text-sm">{file.name}</div>
                                <div class="mt-0.5 text-xs text-muted">
                                  {formatFileSize(file.size)}
                                </div>
                              </div>
                            </button>
                          );
                        }}
                      </For>
                    </div>
                  </Show>
                );
              }}
            </For>
          </Show>
        </div>
      </div>

      {/* Content viewer */}
      <div class="flex flex-1 flex-col bg-surface-card">
        <Present
          when={props.selectedFile}
          fallback={
            <div class="flex flex-1 items-center justify-center text-muted">
              <div class="text-center">
                <svg
                  class="mx-auto mb-3 h-12 w-12 opacity-30"
                  fill="none"
                  viewBox="0 0 24 24"
                  stroke="currentColor"
                  stroke-width="1.5"
                  aria-hidden="true"
                >
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    d="M19.5 14.25v-2.625a3.375 3.375 0 00-3.375-3.375h-1.5A1.125 1.125 0 0113.5 7.125v-1.5a3.375 3.375 0 00-3.375-3.375H8.25m0 12.75h7.5m-7.5 3H12M10.5 2.25H5.625c-.621 0-1.125.504-1.125 1.125v17.25c0 .621.504 1.125 1.125 1.125h12.75c.621 0 1.125-.504 1.125-1.125V11.25a9 9 0 00-9-9z"
                  />
                </svg>
                <p class="text-sm">Select a memory file to view its content</p>
              </div>
            </div>
          }
        >
          {selectedFile => {
            const file = selectedFile();
            const color = getMemoryTypeColor(file.type);
            const colorClasses = TYPE_COLOR_CLASSES[color]!.badge;

            return (
              <>
                {/* File header */}
                <div class="flex items-center gap-3 border-b border-bdr-subtle px-4 py-3">
                  <span
                    class={`inline-flex items-center rounded-full border px-2 py-0.5 text-xs font-medium ${colorClasses}`}
                  >
                    {getMemoryTypeLabel(file.type)}
                  </span>
                  <h3 class="font-mono text-sm font-medium text-heading">{file.name}</h3>
                  <span class="ml-auto text-xs text-muted">{formatFileSize(file.size)}</span>
                </div>

                {/* File content */}
                <div class="flex-1 overflow-y-auto p-4">
                  <pre class="whitespace-pre-wrap font-mono text-sm leading-relaxed text-secondary">
                    {file.content}
                  </pre>
                </div>
              </>
            );
          }}
        </Present>
      </div>
    </div>
  );
};
