/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SemanticSearchPanel -- Semantic search overlay for workspace documents.
 *
 * This component provides semantic search across indexed workspace documents:
 * - Search input with debounced API calls (300ms)
 * - Ranked results with relevance badges (high/medium/low)
 * - File path, title, and snippet preview for each result
 * - Index status indicator (document count)
 * - Loading, error, and empty states
 *
 * **M5 Implementation**: Semantic search integration (WebUI-Backend-Integration).
 *
 * **Design Guidelines**:
 * - Brand Cyan: #00fff7 (primary accent)
 * - Background Primary: #030712 (bg-gray-950)
 * - Background Tertiary: #111827 (bg-gray-900)
 * - Surface: #1f2937 (bg-gray-800)
 */

import { createSignal, createEffect, Show, For, onCleanup, type JSX } from 'solid-js';
import { SemanticSearchVM, type FormattedResult } from '../../viewmodel/semantic-search-vm.js';
import type {
  SemanticSearchRequest,
  SemanticSearchResponse,
  SemanticSearchStatusResponse,
} from '../../api.js';

// =============================================================================
// Types
// =============================================================================

/**
 * Props for the SemanticSearchPanel component.
 */
export interface SemanticSearchPanelProps {
  /** Whether the panel is open */
  isOpen: boolean;
  /** Callback when the panel should close */
  onClose: () => void;
  /** Workspace path for API calls */
  workspacePath: string;
  /** Pre-loaded index status (optional, to avoid duplicate fetch) */
  indexStatus?: SemanticSearchStatusResponse | null;
  /** Host-provided index status fetcher. */
  getSemanticSearchStatus?: (workspacePath: string) => Promise<SemanticSearchStatusResponse>;
  /** Host-provided semantic search operation. */
  semanticSearch?: (request: SemanticSearchRequest) => Promise<SemanticSearchResponse>;
}

// =============================================================================
// Relevance badge color mapping
// =============================================================================

const RELEVANCE_BADGE_CLASSES = {
  high: 'bg-green-900/50 text-green-400',
  medium: 'bg-yellow-900/50 text-yellow-400',
  low: 'bg-gray-800 text-gray-500',
} as const;

// =============================================================================
// Component
// =============================================================================

/**
 * SemanticSearchPanel component for semantic search across workspace documents.
 *
 * Features:
 * - Search input with 300ms debounce
 * - Ranked results with relevance badges
 * - File path + title + snippet preview
 * - Loading skeleton, error state, empty state
 * - Index status indicator
 */
export function SemanticSearchPanel(props: SemanticSearchPanelProps): JSX.Element {
  const vm = new SemanticSearchVM();

  const [query, setQuery] = createSignal('');
  const [status, setStatus] = createSignal<'idle' | 'searching' | 'results' | 'error'>('idle');
  const [formattedResults, setFormattedResults] = createSignal<FormattedResult[]>([]);
  const [statusText, setStatusText] = createSignal('Type to search');
  const [indexStatusText, setIndexStatusText] = createSignal('');
  const [errorMsg, setErrorMsg] = createSignal('');

  let inputRef: HTMLInputElement | undefined;
  let debounceTimer: ReturnType<typeof setTimeout> | undefined;

  // Sync index status from props
  createEffect(() => {
    if (props.indexStatus !== undefined) {
      vm.setIndexStatus(props.indexStatus);
      setIndexStatusText(vm.indexStatusText);
    }
  });

  // Fetch index status if not provided via props
  createEffect(() => {
    if (
      props.isOpen &&
      props.workspacePath &&
      props.indexStatus === undefined &&
      props.getSemanticSearchStatus
    ) {
      props
        .getSemanticSearchStatus(props.workspacePath)
        .then(s => {
          vm.setIndexStatus(s);
          setIndexStatusText(vm.indexStatusText);
        })
        .catch(() => {
          // Silently ignore -- index status is non-critical
        });
    }
  });

  // Focus input when panel opens
  createEffect(() => {
    if (props.isOpen && inputRef) {
      setTimeout(() => inputRef?.focus(), 50);
    }
  });

  // Debounced search
  createEffect(() => {
    const q = query();
    vm.setQuery(q);

    if (debounceTimer) clearTimeout(debounceTimer);

    if (!q.trim()) {
      setStatus('idle');
      setFormattedResults([]);
      setStatusText(vm.statusText);
      return;
    }

    setStatus('searching');
    vm.setSearching();
    setStatusText(vm.statusText);

    debounceTimer = setTimeout(async () => {
      if (!props.semanticSearch) {
        vm.setError('Search is not available in this surface.');
        setStatus('error');
        setFormattedResults([]);
        setStatusText(vm.statusText);
        setErrorMsg('Search is not available in this surface.');
        return;
      }

      try {
        const response = await props.semanticSearch({
          workspacePath: props.workspacePath,
          query: q,
        });
        // Only apply results if the query hasn't changed during the request
        if (query() === q) {
          vm.setResults(response.results);
          setStatus(vm.status);
          setFormattedResults(vm.formattedResults);
          setStatusText(vm.statusText);
          setErrorMsg('');
        }
      } catch (err) {
        if (query() === q) {
          const msg = err instanceof Error ? err.message : 'Search failed';
          vm.setError(msg);
          setStatus('error');
          setFormattedResults([]);
          setStatusText(vm.statusText);
          setErrorMsg(msg);
        }
      }
    }, 300);
  });

  onCleanup(() => {
    if (debounceTimer) clearTimeout(debounceTimer);
  });

  const handleClear = () => {
    setQuery('');
    vm.clear();
    setStatus('idle');
    setFormattedResults([]);
    setStatusText(vm.statusText);
    setErrorMsg('');
    inputRef?.focus();
  };

  const handleKeyDown = (e: KeyboardEvent) => {
    if (e.key === 'Escape') {
      e.preventDefault();
      props.onClose();
    }
  };

  return (
    <Show when={props.isOpen}>
      <div
        class="fixed inset-0 z-50 flex items-start justify-center pt-16 bg-black/50 backdrop-blur-sm"
        onClick={() => props.onClose()}
        data-testid="semantic-search-overlay"
      >
        <div
          class="w-full max-w-2xl bg-gray-900 border border-gray-800 rounded-lg shadow-2xl overflow-hidden"
          onClick={e => e.stopPropagation()}
          onKeyDown={handleKeyDown}
          data-testid="semantic-search-panel"
        >
          {/* Search input */}
          <div class="flex items-center gap-3 px-4 py-3 border-b border-gray-800">
            {/* Magnifying glass icon */}
            <div class="flex-shrink-0 text-gray-500">
              <svg class="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M21 21l-6-6m2-5a7 7 0 11-14 0 7 7 0 0114 0z"
                />
              </svg>
            </div>

            <input
              ref={inputRef}
              type="text"
              value={query()}
              onInput={e => setQuery(e.currentTarget.value)}
              placeholder="Semantic search..."
              class="flex-1 min-w-0 bg-transparent text-gray-200 text-sm placeholder:text-gray-500 outline-none"
              data-testid="semantic-search-input"
              aria-label="Semantic search"
            />

            {/* Clear button */}
            <Show when={query().length > 0}>
              <button
                onClick={handleClear}
                class="p-1 rounded text-gray-400 hover:text-white hover:bg-gray-800 transition-colors duration-200"
                title="Clear search"
                aria-label="Clear search"
                data-testid="semantic-search-clear"
              >
                <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    stroke-width="2"
                    d="M6 18L18 6M6 6l12 12"
                  />
                </svg>
              </button>
            </Show>

            {/* Status text */}
            <div
              class={`flex-shrink-0 text-xs ${
                status() === 'error' ? 'text-red-400' : 'text-gray-500'
              }`}
              data-testid="semantic-search-status"
            >
              {statusText()}
            </div>

            {/* Close button */}
            <button
              onClick={() => props.onClose()}
              class="p-1 rounded text-gray-400 hover:text-white hover:bg-gray-800 transition-colors duration-200"
              title="Close (Escape)"
              aria-label="Close search"
              data-testid="semantic-search-close"
            >
              <svg class="w-5 h-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M6 18L18 6M6 6l12 12"
                />
              </svg>
            </button>
          </div>

          {/* Loading skeleton */}
          <Show when={status() === 'searching'}>
            <div class="px-4 py-3 space-y-3" data-testid="semantic-search-loading">
              <For each={[1, 2, 3]}>
                {() => (
                  <div class="bg-gray-900 border border-gray-800 rounded-lg p-3 animate-pulse">
                    <div class="h-3 bg-gray-800 rounded w-1/3 mb-2" />
                    <div class="h-3 bg-gray-800 rounded w-2/3 mb-2" />
                    <div class="h-3 bg-gray-800 rounded w-1/2" />
                  </div>
                )}
              </For>
            </div>
          </Show>

          {/* Results list */}
          <Show when={status() === 'results' && formattedResults().length > 0}>
            <div
              class="max-h-96 overflow-y-auto"
              role="listbox"
              aria-label="Search results"
              data-testid="semantic-search-results"
            >
              <For each={formattedResults()}>
                {(result, index) => (
                  <div
                    class="px-4 py-3 border-b border-gray-800/50 hover:bg-gray-800/50 transition-colors duration-200 cursor-pointer"
                    role="option"
                    data-testid={`semantic-result-${index()}`}
                  >
                    {/* File path and relevance badge */}
                    <div class="flex items-center justify-between mb-1">
                      <span
                        class="text-cyan-400 text-xs font-mono truncate"
                        data-testid="result-path"
                      >
                        {result.path}
                      </span>
                      <span
                        class={`px-2 py-0.5 rounded-full text-[10px] font-medium uppercase tracking-wider ml-2 flex-shrink-0 ${
                          RELEVANCE_BADGE_CLASSES[result.relevance]
                        }`}
                        data-testid="result-relevance"
                      >
                        {result.relevance}
                      </span>
                    </div>

                    {/* Title */}
                    <Show when={result.title}>
                      <div
                        class="text-gray-200 text-sm font-medium mb-1"
                        data-testid="result-title"
                      >
                        {result.title}
                      </div>
                    </Show>

                    {/* Snippet preview */}
                    <p class="text-gray-300 text-sm leading-relaxed" data-testid="result-snippet">
                      {result.snippetPreview}
                    </p>

                    {/* Match type and doc type */}
                    <div class="flex items-center gap-3 mt-1.5">
                      <span class="text-gray-500 text-[10px] uppercase tracking-wider">
                        {result.matchType}
                      </span>
                      <span class="text-gray-600 text-[10px]">{result.docType}</span>
                    </div>
                  </div>
                )}
              </For>
            </div>
          </Show>

          {/* Empty state */}
          <Show when={status() === 'results' && formattedResults().length === 0}>
            <div class="px-4 py-8 text-center text-gray-500" data-testid="semantic-search-empty">
              <svg
                class="w-12 h-12 mx-auto mb-3 text-gray-600"
                fill="none"
                stroke="currentColor"
                viewBox="0 0 24 24"
              >
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="1.5"
                  d="M21 21l-6-6m2-5a7 7 0 11-14 0 7 7 0 0114 0z"
                />
              </svg>
              <p>No results found for "{query()}"</p>
              <p class="text-sm mt-1">Try different keywords or broader search terms</p>
            </div>
          </Show>

          {/* Error state */}
          <Show when={status() === 'error'}>
            <div class="px-4 py-6 text-center" data-testid="semantic-search-error">
              <svg
                class="w-10 h-10 mx-auto mb-2 text-red-500/60"
                fill="none"
                stroke="currentColor"
                viewBox="0 0 24 24"
              >
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="1.5"
                  d="M12 9v2m0 4h.01m-6.938 4h13.856c1.54 0 2.502-1.667 1.732-2.5L13.732 4c-.77-.833-1.964-.833-2.732 0L4.082 16.5c-.77.833.192 2.5 1.732 2.5z"
                />
              </svg>
              <p class="text-red-400 text-sm">{errorMsg()}</p>
              <p class="text-gray-500 text-xs mt-1">Check your connection and try again</p>
            </div>
          </Show>

          {/* Index status footer */}
          <div
            class="flex items-center justify-between px-4 py-2 border-t border-gray-800 text-gray-500 text-xs"
            data-testid="semantic-search-footer"
          >
            <span>{indexStatusText() || 'Checking index...'}</span>
            <span>
              <kbd class="px-1 py-0.5 bg-gray-800 rounded text-gray-500">Esc</kbd> Close
            </span>
          </div>
        </div>
      </div>
    </Show>
  );
}

export default SemanticSearchPanel;
