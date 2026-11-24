/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SpecSuggestionsPanel — Pure presentational component for spec suggestions.
 *
 * Displays ranked spec file suggestions from semantic search with three-state
 * selection cycling, collapse/expand, score badges, and manual override reset.
 * Designed to sit between the prompt textarea and execution controls in the
 * draft card.
 */

import { Show, For } from 'solid-js';

import type { SpecSuggestionItem } from '../../../viewmodel/spec-suggestions-vm.js';

// =============================================================================
// Props Interface
// =============================================================================

export interface SpecSuggestionsPanelProps {
  items: SpecSuggestionItem[];
  status: 'idle' | 'searching' | 'results' | 'error';
  error: string;
  hasManualOverrides: boolean;
  isPanelVisible: boolean;
  isCollapsed: boolean;
  selectedCount: number;
  totalCount: number;
  onToggleCollapse: () => void;
  onCycleFileState: (filePath: string) => void;
  onClearOverrides: () => void;
}

// =============================================================================
// Component
// =============================================================================

export const SpecSuggestionsPanel = (props: SpecSuggestionsPanelProps) => {
  return (
    <Show when={props.isPanelVisible}>
      <div data-testid="spec-suggestions-panel" class="border-t border-bdr mt-2 pt-1.5">
        {/* Header row — always visible when panel is visible */}
        <div data-testid="spec-suggestions-header" class="flex items-center gap-1.5">
          <button
            type="button"
            onClick={e => {
              e.stopPropagation();
              props.onToggleCollapse();
            }}
            class="flex items-center gap-1 cursor-pointer bg-transparent border-0 p-0"
            aria-label={props.isCollapsed ? 'Expand spec suggestions' : 'Collapse spec suggestions'}
          >
            <Show
              when={props.isCollapsed}
              fallback={
                <span
                  class="text-[10px] text-secondary cursor-pointer"
                  classList={{ 'animate-pulse': props.status === 'searching' }}
                >
                  &#x25BE; Relevant Specs
                </span>
              }
            >
              <span
                class="text-[10px] text-muted cursor-pointer hover:text-secondary"
                classList={{ 'animate-pulse': props.status === 'searching' }}
              >
                &#x25B8; {props.totalCount} specs ({props.selectedCount} selected)
              </span>
            </Show>
          </button>

          <Show when={props.hasManualOverrides}>
            <button
              type="button"
              onClick={e => {
                e.stopPropagation();
                props.onClearOverrides();
              }}
              data-testid="spec-suggestions-reset"
              class="text-[9px] text-brand hover:text-brand-hover cursor-pointer bg-transparent border-0 p-0 ml-2"
            >
              (reset)
            </button>
          </Show>
        </div>

        {/* Error state */}
        <Show when={props.status === 'error' && props.error}>
          <div class="text-status-error-text text-[10px] py-1">{props.error}</div>
        </Show>

        {/* Items list — when expanded and has results */}
        <Show when={!props.isCollapsed && props.items.length > 0}>
          <div class="max-h-[120px] overflow-y-auto space-y-0.5 mt-1">
            <For each={props.items}>
              {item => (
                <div
                  data-testid="spec-suggestion-item"
                  role="button"
                  tabIndex={0}
                  onClick={e => {
                    e.stopPropagation();
                    props.onCycleFileState(item.spec.path);
                  }}
                  onKeyDown={e => {
                    if (e.key === 'Enter' || e.key === ' ') {
                      e.preventDefault();
                      e.stopPropagation();
                      props.onCycleFileState(item.spec.path);
                    }
                  }}
                  class="flex items-center gap-1.5 py-0.5 px-1 text-[10px] rounded cursor-pointer hover:bg-surface-hover transition-colors"
                  classList={{
                    'opacity-50': !item.isAboveThreshold && item.selectionState === 'auto',
                  }}
                >
                  {/* Selection indicator */}
                  <span class="w-3 flex-shrink-0 text-center">
                    <Show when={item.selectionState === 'auto' && item.isAboveThreshold}>
                      <span class="text-brand">{'\u25CF'}</span>
                    </Show>
                    <Show when={item.selectionState === 'auto' && !item.isAboveThreshold}>
                      <span class="text-muted">{'\u25CB'}</span>
                    </Show>
                    <Show when={item.selectionState === 'force-selected'}>
                      <span class="text-brand">{'\u2295'}</span>
                    </Show>
                    <Show when={item.selectionState === 'force-excluded'}>
                      <span class="text-status-error">{'\u2715'}</span>
                    </Show>
                  </span>

                  {/* File info */}
                  <div class="flex-1 min-w-0">
                    <div
                      classList={{
                        'text-primary': item.selectionState !== 'force-excluded',
                        'text-muted line-through': item.selectionState === 'force-excluded',
                      }}
                    >
                      {item.spec.title}
                    </div>
                    <div class="text-muted font-mono text-[9px] truncate">{item.spec.path}</div>
                  </div>

                  {/* Score badge */}
                  <span
                    class="flex-shrink-0 font-mono text-[9px]"
                    classList={{
                      'text-status-success-text': item.spec.score >= 0.7,
                      'text-status-waiting-text': item.spec.score >= 0.4 && item.spec.score < 0.7,
                      'text-muted': item.spec.score < 0.4,
                    }}
                  >
                    .{item.spec.score.toFixed(2).slice(2)}
                  </span>
                </div>
              )}
            </For>
          </div>
        </Show>
      </div>
    </Show>
  );
};
