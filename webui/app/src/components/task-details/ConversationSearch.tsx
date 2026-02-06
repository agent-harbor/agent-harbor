/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ConversationSearch -- Full-text search overlay for chat history.
 *
 * This component provides search functionality across the entire chat history:
 * - Triggered by Ctrl+Shift+F keyboard shortcut
 * - Search input with results list
 * - Navigate results with arrow keys
 * - Jump to result on Enter
 * - Thread navigation support
 *
 * **M19 Implementation**: Full-text search across chat history (WebUI-PRD lines 363-366).
 *
 * **Design Guidelines**:
 * - Brand Cyan: #00fff7 (primary accent)
 * - Background Primary: #030712 (bg-gray-950)
 * - Background Tertiary: #111827 (bg-gray-900)
 * - Surface: #1f2937 (bg-gray-850)
 * - Typography: Manrope for UI, JetBrains Mono for code
 * - Animations: 0.2s for interactions
 */

import { createSignal, createEffect, Show, For, onMount, onCleanup, type JSX } from 'solid-js';

// =============================================================================
// Types
// =============================================================================

/**
 * Search result representing a match in the conversation.
 */
export interface SearchResult {
  /** Unique ID of the message containing the match */
  messageId: string;
  /** Index of the message in the conversation */
  messageIndex: number;
  /** Role of the message (user, assistant, etc.) */
  role: string;
  /** Preview text around the match */
  preview: string;
  /** Character position of the match in the message */
  position: number;
  /** Length of the matched text */
  matchLength: number;
  /** Timestamp of the message */
  timestamp?: string | undefined;
}

/**
 * Message structure for searching.
 */
export interface SearchableMessage {
  /** Unique message ID */
  id: string;
  /** Message role */
  role: string;
  /** Message content */
  content: string;
  /** Message timestamp */
  timestamp?: string;
}

/**
 * Props for the ConversationSearch component.
 */
export interface ConversationSearchProps {
  /** Whether the search overlay is open */
  isOpen: boolean;
  /** Callback when the overlay should close */
  onClose: () => void;
  /** Callback when a result is selected */
  onResultSelect: (result: SearchResult) => void;
  /** Callback when the user wants to jump to a thread */
  onThreadJump?: (messageId: string) => void;
  /** Messages to search through */
  messages: SearchableMessage[];
  /** Currently highlighted result index */
  highlightedIndex?: number;
}

// =============================================================================
// Helper Functions
// =============================================================================

/**
 * Extracts a preview snippet around a match position.
 *
 * @param content - Full content string
 * @param position - Position of the match
 * @param matchLength - Length of the matched text
 * @param contextLength - Number of characters to include before/after
 * @returns Preview string with match highlighted position info
 */
function extractPreview(
  content: string,
  position: number,
  matchLength: number,
  contextLength: number = 40,
): string {
  const start = Math.max(0, position - contextLength);
  const end = Math.min(content.length, position + matchLength + contextLength);

  let preview = content.slice(start, end);

  // Add ellipsis if truncated
  if (start > 0) {
    preview = '...' + preview;
  }
  if (end < content.length) {
    preview = preview + '...';
  }

  // Replace newlines with spaces for cleaner preview
  preview = preview.replace(/\n/g, ' ').replace(/\s+/g, ' ');

  return preview;
}

/**
 * Searches messages for a query string.
 *
 * @param messages - Messages to search
 * @param query - Search query
 * @param caseSensitive - Whether search is case sensitive
 * @returns Array of search results
 */
function searchMessages(
  messages: SearchableMessage[],
  query: string,
  caseSensitive: boolean = false,
): SearchResult[] {
  if (!query.trim()) {
    return [];
  }

  const results: SearchResult[] = [];
  const searchQuery = caseSensitive ? query : query.toLowerCase();

  messages.forEach((message, index) => {
    const content = caseSensitive ? message.content : message.content.toLowerCase();

    let position = 0;
    while ((position = content.indexOf(searchQuery, position)) !== -1) {
      results.push({
        messageId: message.id,
        messageIndex: index,
        role: message.role,
        preview: extractPreview(message.content, position, query.length),
        position,
        matchLength: query.length,
        timestamp: message.timestamp,
      });

      position += query.length;
    }
  });

  return results;
}

/**
 * Gets a display label for a message role.
 */
function getRoleLabel(role: string): string {
  const labels: Record<string, string> = {
    user: 'You',
    assistant: 'Assistant',
    system: 'System',
    thought: 'Thinking',
    tool: 'Tool',
  };
  return labels[role] || role;
}

/**
 * Gets the color class for a role.
 */
function getRoleColorClass(role: string): string {
  const colors: Record<string, string> = {
    user: 'text-orange-400',
    assistant: 'text-cyan-400',
    system: 'text-gray-400',
    thought: 'text-purple-400',
    tool: 'text-green-400',
  };
  return colors[role] || 'text-gray-400';
}

// =============================================================================
// Component
// =============================================================================

/**
 * ConversationSearch component for full-text search across chat history.
 *
 * Features:
 * - Search input with auto-focus
 * - Results list with keyboard navigation
 * - Match preview with context
 * - Role and timestamp display
 * - Thread jump support
 * - Keyboard shortcuts (Arrow keys, Enter, Escape)
 */
export function ConversationSearch(props: ConversationSearchProps): JSX.Element {
  const [query, setQuery] = createSignal('');
  const [results, setResults] = createSignal<SearchResult[]>([]);
  const [selectedIndex, setSelectedIndex] = createSignal(0);
  const [caseSensitive, setCaseSensitive] = createSignal(false);

  let inputRef: HTMLInputElement | undefined;
  let resultsContainerRef: HTMLDivElement | undefined;

  // Focus input when overlay opens
  createEffect(() => {
    if (props.isOpen && inputRef) {
      inputRef.focus();
      inputRef.select();
    }
  });

  // Search when query or case sensitivity changes
  createEffect(() => {
    const searchQuery = query();
    const isCaseSensitive = caseSensitive();

    if (props.isOpen && searchQuery.trim()) {
      const searchResults = searchMessages(props.messages, searchQuery, isCaseSensitive);
      setResults(searchResults);
      setSelectedIndex(0);
    } else {
      setResults([]);
      setSelectedIndex(0);
    }
  });

  // Scroll selected result into view
  createEffect(() => {
    const index = selectedIndex();
    if (resultsContainerRef && results().length > 0) {
      const resultElement = resultsContainerRef.querySelector(`[data-result-index="${index}"]`);
      resultElement?.scrollIntoView({ block: 'nearest', behavior: 'smooth' });
    }
  });

  // Handle keyboard events
  const handleKeyDown = (e: KeyboardEvent) => {
    switch (e.key) {
      case 'Escape':
        e.preventDefault();
        props.onClose();
        break;

      case 'ArrowDown':
        e.preventDefault();
        if (results().length > 0) {
          setSelectedIndex((prev) => (prev + 1) % results().length);
        }
        break;

      case 'ArrowUp':
        e.preventDefault();
        if (results().length > 0) {
          setSelectedIndex((prev) => (prev - 1 + results().length) % results().length);
        }
        break;

      case 'Enter':
        e.preventDefault();
        if (results().length > 0) {
          const result = results()[selectedIndex()];
          if (result) {
            props.onResultSelect(result);
          }
        }
        break;
    }
  };

  // Handle result click
  const handleResultClick = (result: SearchResult, index: number) => {
    setSelectedIndex(index);
    props.onResultSelect(result);
  };

  // Handle thread jump
  const handleThreadJump = (e: MouseEvent, messageId: string) => {
    e.stopPropagation();
    if (props.onThreadJump) {
      props.onThreadJump(messageId);
    }
  };

  // Global keyboard listener for Ctrl+Shift+F
  onMount(() => {
    const handleGlobalKeyDown = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.shiftKey && e.key === 'F') {
        e.preventDefault();
        // This would be handled by parent component to open the search
      }
    };

    document.addEventListener('keydown', handleGlobalKeyDown);
    onCleanup(() => document.removeEventListener('keydown', handleGlobalKeyDown));
  });

  // Don't render if not open
  if (!props.isOpen) {
    return <></>;
  }

  return (
    <div
      class={`
        fixed inset-0 z-50
        flex items-start justify-center
        pt-20
        bg-black/50 backdrop-blur-sm
      `}
      onClick={() => props.onClose()}
      data-testid="conversation-search-overlay"
    >
      {/* Search panel */}
      <div
        class={`
          w-full max-w-2xl
          bg-gray-900 border border-gray-800
          rounded-lg shadow-2xl
          overflow-hidden
        `}
        onClick={(e) => e.stopPropagation()}
        onKeyDown={handleKeyDown}
        data-testid="conversation-search-panel"
      >
        {/* Search header */}
        <div
          class={`
            flex items-center gap-3
            px-4 py-3
            border-b border-gray-800
          `}
        >
          {/* Search icon */}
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

          {/* Search input */}
          <input
            ref={inputRef}
            type="text"
            value={query()}
            onInput={(e) => setQuery(e.currentTarget.value)}
            placeholder="Search conversation... (Ctrl+Shift+F)"
            class={`
              flex-1 min-w-0
              bg-transparent
              text-white text-base
              placeholder-gray-500
              outline-none
            `}
            data-testid="conversation-search-input"
            aria-label="Search conversation"
          />

          {/* Case sensitive toggle */}
          <button
            onClick={() => setCaseSensitive(!caseSensitive())}
            class={`
              px-2 py-1 rounded
              text-xs font-mono font-bold
              transition-colors duration-200
              ${
                caseSensitive()
                  ? 'bg-cyan-500/20 text-cyan-400 border border-cyan-500/50'
                  : 'text-gray-500 hover:text-gray-300 hover:bg-gray-800'
              }
            `}
            title="Match case"
            aria-label="Toggle case sensitivity"
            aria-pressed={caseSensitive()}
            data-testid="case-sensitive-toggle"
          >
            Aa
          </button>

          {/* Result count */}
          <div
            class={`
              flex-shrink-0
              text-sm
              ${results().length > 0 ? 'text-gray-400' : 'text-gray-600'}
            `}
            data-testid="result-count"
          >
            {query().trim()
              ? results().length === 0
                ? 'No results'
                : `${results().length} result${results().length === 1 ? '' : 's'}`
              : 'Type to search'}
          </div>

          {/* Close button */}
          <button
            onClick={() => props.onClose()}
            class={`
              p-1 rounded
              text-gray-400
              hover:text-white hover:bg-gray-800
              transition-colors duration-200
            `}
            title="Close (Escape)"
            aria-label="Close search"
            data-testid="close-button"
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

        {/* Results list */}
        <Show when={results().length > 0}>
          <div
            ref={resultsContainerRef}
            class="max-h-96 overflow-y-auto"
            role="listbox"
            aria-label="Search results"
            data-testid="results-list"
          >
            <For each={results()}>
              {(result, index) => (
                <div
                  class={`
                    flex items-start gap-3
                    px-4 py-3
                    cursor-pointer
                    transition-colors duration-200
                    ${
                      index() === selectedIndex()
                        ? 'bg-cyan-500/10 border-l-2 border-cyan-400'
                        : 'hover:bg-gray-800/50 border-l-2 border-transparent'
                    }
                  `}
                  onClick={() => handleResultClick(result, index())}
                  role="option"
                  aria-selected={index() === selectedIndex()}
                  data-result-index={index()}
                  data-testid={`search-result-${index()}`}
                >
                  {/* Role indicator */}
                  <div class="flex-shrink-0 mt-0.5">
                    <span
                      class={`text-xs font-medium ${getRoleColorClass(result.role)}`}
                      data-testid="result-role"
                    >
                      {getRoleLabel(result.role)}
                    </span>
                  </div>

                  {/* Result content */}
                  <div class="flex-1 min-w-0">
                    {/* Preview text */}
                    <p
                      class="text-sm text-gray-300 truncate"
                      data-testid="result-preview"
                    >
                      {result.preview}
                    </p>

                    {/* Metadata row */}
                    <div class="flex items-center gap-3 mt-1">
                      {/* Timestamp */}
                      <Show when={result.timestamp}>
                        <span class="text-xs text-gray-500 font-mono">
                          {result.timestamp}
                        </span>
                      </Show>

                      {/* Thread jump button */}
                      <Show when={props.onThreadJump}>
                        <button
                          onClick={(e) => handleThreadJump(e, result.messageId)}
                          class={`
                            text-xs text-gray-500
                            hover:text-cyan-400
                            transition-colors duration-200
                          `}
                          title="Jump to thread"
                          aria-label="Jump to thread"
                          data-testid="thread-jump-button"
                        >
                          Jump to thread
                        </button>
                      </Show>
                    </div>
                  </div>

                  {/* Selection indicator */}
                  <Show when={index() === selectedIndex()}>
                    <div class="flex-shrink-0 text-cyan-400">
                      <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                        <path
                          stroke-linecap="round"
                          stroke-linejoin="round"
                          stroke-width="2"
                          d="M9 5l7 7-7 7"
                        />
                      </svg>
                    </div>
                  </Show>
                </div>
              )}
            </For>
          </div>
        </Show>

        {/* Empty state */}
        <Show when={query().trim() && results().length === 0}>
          <div
            class={`
              px-4 py-8
              text-center text-gray-500
            `}
            data-testid="empty-state"
          >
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
            <p class="text-sm mt-1">Try different keywords or check your spelling</p>
          </div>
        </Show>

        {/* Keyboard hints */}
        <div
          class={`
            flex items-center justify-center gap-4
            px-4 py-2
            border-t border-gray-800
            text-[10px] text-gray-600
          `}
          aria-hidden="true"
        >
          <span>
            <kbd class="px-1 py-0.5 bg-gray-800 rounded text-gray-500">↑↓</kbd> Navigate
          </span>
          <span>
            <kbd class="px-1 py-0.5 bg-gray-800 rounded text-gray-500">Enter</kbd> Select
          </span>
          <span>
            <kbd class="px-1 py-0.5 bg-gray-800 rounded text-gray-500">Esc</kbd> Close
          </span>
        </div>
      </div>
    </div>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default ConversationSearch;
