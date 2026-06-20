/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * GlobalSearchPanel component.
 *
 * Full-screen overlay search panel (Cmd+K / Ctrl+K pattern).
 * Shows a search input with real-time results grouped by type.
 * Supports keyboard navigation (arrow keys, Enter, Escape).
 */

import { createSignal, For, Show, onMount, onCleanup } from 'solid-js';
import type { SearchResult } from '@agent-harbor/rest-client';

import {
  getResultTypeLabel,
  getResultTypeColor,
  highlightMatch,
  formatScore,
  groupByType,
} from '../../viewmodel/search-vm';

// =============================================================================
// Props
// =============================================================================

export interface GlobalSearchPanelProps {
  /** Whether the search panel is open */
  isOpen: boolean;
  /** Search results to display */
  results: SearchResult[];
  /** Whether a search is currently in progress */
  isLoading?: boolean;
  /** The current search query (controlled) */
  query?: string;
  /** Whether semantic search is enabled (affects specs and task titles) */
  semanticEnabled?: boolean;
  /** Called when semantic search toggle changes */
  onSemanticToggle?: (enabled: boolean) => void;
  /** Whether indexing is available for session content search */
  indexingAvailable?: boolean;
  /** Called when the user types in the search input */
  onQueryChange?: (query: string) => void;
  /** Called when the user selects a result */
  onSelectResult?: (result: SearchResult) => void;
  /** Called when the panel should close */
  onClose?: () => void;
}

// =============================================================================
// Constants
// =============================================================================

const _TYPE_ICON_CLASSES: Record<string, string> = {
  blue: 'text-blue-400',
  green: 'text-green-400',
  amber: 'text-amber-400',
  purple: 'text-purple-400',
};

const TYPE_BADGE_CLASSES: Record<string, string> = {
  blue: 'bg-blue-500/10 text-blue-400',
  green: 'bg-green-500/10 text-green-400',
  amber: 'bg-amber-500/10 text-amber-400',
  purple: 'bg-purple-500/10 text-purple-400',
};

// =============================================================================
// Component
// =============================================================================

export const GlobalSearchPanel = (props: GlobalSearchPanelProps) => {
  const [selectedIndex, setSelectedIndex] = createSignal(0);
  let inputRef: HTMLInputElement | undefined;

  const grouped = () => groupByType(props.results);
  const flatResults = () => props.results;
  const hasQuery = () => (props.query?.trim().length ?? 0) > 0;

  // Reset selection when results change
  const resetSelection = () => setSelectedIndex(0);

  // Focus input when panel opens
  onMount(() => {
    if (props.isOpen && inputRef) {
      inputRef.focus();
    }
  });

  // Keyboard navigation
  const handleKeyDown = (e: KeyboardEvent) => {
    if (!props.isOpen) return;

    switch (e.key) {
      case 'ArrowDown': {
        e.preventDefault();
        const max = flatResults().length - 1;
        setSelectedIndex(i => Math.min(i + 1, max));
        break;
      }
      case 'ArrowUp': {
        e.preventDefault();
        setSelectedIndex(i => Math.max(i - 1, 0));
        break;
      }
      case 'Enter': {
        e.preventDefault();
        const result = flatResults()[selectedIndex()];
        if (result) {
          props.onSelectResult?.(result);
        }
        break;
      }
      case 'Escape': {
        e.preventDefault();
        props.onClose?.();
        break;
      }
    }
  };

  onMount(() => {
    document.addEventListener('keydown', handleKeyDown);
  });

  onCleanup(() => {
    document.removeEventListener('keydown', handleKeyDown);
  });

  return (
    <Show when={props.isOpen}>
      {/* Backdrop */}
      <div
        class="fixed inset-0 z-50 bg-black/60 backdrop-blur-md"
        onClick={() => props.onClose?.()}
        aria-hidden="true"
      />

      {/* Panel */}
      <div class="fixed inset-x-0 top-[15%] z-50 mx-auto w-full max-w-2xl px-4">
        <div class="overflow-hidden rounded-xl border border-bdr-subtle bg-surface-page shadow-2xl">
          {/* Search input */}
          <div class="flex items-center border-b border-bdr-subtle px-4">
            <svg
              class="mr-3 h-5 w-5 shrink-0 text-muted"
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
              ref={inputRef}
              type="text"
              placeholder="Search specs, tasks, sessions..."
              class="w-full bg-transparent py-4 text-base text-heading placeholder:text-muted focus:outline-none"
              value={props.query ?? ''}
              onInput={e => {
                props.onQueryChange?.(e.currentTarget.value);
                resetSelection();
              }}
              autofocus
            />
            <Show when={props.isLoading}>
              <div class="ml-3 h-5 w-5 animate-spin rounded-full border-2 border-muted border-t-brand-primary" />
            </Show>
            <kbd class="ml-3 shrink-0 rounded border border-bdr-subtle bg-surface-hover px-1.5 py-0.5 text-xs text-muted">
              ESC
            </kbd>
          </div>

          {/* Search controls */}
          <div class="flex items-center gap-3 px-4 py-2 border-b border-bdr-subtle text-[10px]">
            <span class="text-muted">Searches:</span>
            <span class="text-secondary">specs</span>
            <span class="text-muted">·</span>
            <span class="text-secondary">tasks</span>
            <span class="text-muted">·</span>
            <span
              class={`${props.indexingAvailable ? 'text-secondary' : 'text-muted line-through'}`}
            >
              sessions{props.indexingAvailable ? '' : ' (no index)'}
            </span>
            <div class="ml-auto flex items-center gap-1.5">
              <button
                class={`px-2 py-0.5 rounded text-[9px] font-bold uppercase tracking-wide transition-colors cursor-pointer ${
                  props.semanticEnabled
                    ? 'bg-brand/10 text-brand border border-brand/30'
                    : 'text-muted border border-bdr hover:text-secondary'
                }`}
                onClick={() => props.onSemanticToggle?.(!props.semanticEnabled)}
                title="Semantic search uses AI to find conceptually related results (affects specs and task titles)"
              >
                ✧ Semantic
              </button>
            </div>
          </div>

          {/* Results area */}
          <div class="max-h-[400px] overflow-y-auto">
            <Show
              when={hasQuery()}
              fallback={
                <div class="px-4 py-8 text-center text-sm text-muted">
                  Start typing to search across your workspace
                </div>
              }
            >
              <Show
                when={!props.isLoading || props.results.length > 0}
                fallback={<div class="px-4 py-8 text-center text-sm text-muted">Searching...</div>}
              >
                <Show
                  when={props.results.length > 0}
                  fallback={
                    <div class="px-4 py-8 text-center text-sm text-muted">
                      No results found for "{props.query}"
                    </div>
                  }
                >
                  {(() => {
                    const groups = grouped();
                    let globalIndex = 0;

                    return (
                      <div class="py-2">
                        <For each={Object.entries(groups)}>
                          {([type, results]) => {
                            const color = getResultTypeColor(type as any);
                            const badgeClass = TYPE_BADGE_CLASSES[color] ?? '';
                            const startIndex = globalIndex;

                            return (
                              <div>
                                {/* Group header */}
                                <div class="flex items-center gap-2 px-4 pb-1 pt-3 text-xs font-medium uppercase tracking-wider text-muted">
                                  <span class={`rounded px-1.5 py-0.5 ${badgeClass}`}>
                                    {getResultTypeLabel(type as any)}
                                  </span>
                                  <span class="opacity-50">{results.length}</span>
                                </div>

                                {/* Results */}
                                <For each={results}>
                                  {(result, resultIdx) => {
                                    const idx = startIndex + resultIdx();
                                    // Increment globalIndex for the next group
                                    if (resultIdx() === results.length - 1) {
                                      globalIndex = idx + 1;
                                    }
                                    const isSelected = () => selectedIndex() === idx;

                                    return (
                                      <button
                                        type="button"
                                        class={`flex w-full items-start gap-3 px-4 py-2.5 text-left transition-colors duration-100 ${
                                          isSelected()
                                            ? 'bg-surface-hover text-heading'
                                            : 'text-secondary hover:bg-surface-hover/50'
                                        }`}
                                        onClick={() => props.onSelectResult?.(result)}
                                        onMouseEnter={() => setSelectedIndex(idx)}
                                      >
                                        <div class="min-w-0 flex-1">
                                          <div class="truncate text-sm font-medium">
                                            {result.title}
                                          </div>
                                          {/* highlightMatch escapes snippets and emits only <mark> tags. */}
                                          <div
                                            class="mt-0.5 truncate text-xs text-muted"
                                            innerHTML={highlightMatch(
                                              result.snippet,
                                              props.query ?? '',
                                            )}
                                          />
                                        </div>
                                        <span class="shrink-0 text-xs text-muted">
                                          {formatScore(result.score)}
                                        </span>
                                      </button>
                                    );
                                  }}
                                </For>
                              </div>
                            );
                          }}
                        </For>
                      </div>
                    );
                  })()}
                </Show>
              </Show>
            </Show>
          </div>

          {/* Footer with keyboard hints */}
          <Show when={props.results.length > 0}>
            <div class="flex items-center gap-4 border-t border-bdr-subtle px-4 py-2 text-xs text-muted">
              <span class="flex items-center gap-1">
                <kbd class="rounded border border-bdr-subtle bg-surface-hover px-1 py-0.5">↑↓</kbd>
                navigate
              </span>
              <span class="flex items-center gap-1">
                <kbd class="rounded border border-bdr-subtle bg-surface-hover px-1 py-0.5">↵</kbd>
                select
              </span>
              <span class="flex items-center gap-1">
                <kbd class="rounded border border-bdr-subtle bg-surface-hover px-1 py-0.5">esc</kbd>
                close
              </span>
            </div>
          </Show>
        </div>
      </div>
    </Show>
  );
};
