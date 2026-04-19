/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TimelineSearchOverlay -- Search overlay for the activity timeline.
 *
 * This component provides search functionality within the activity timeline:
 * - Search input field
 * - Match count display (e.g., "3 of 12 matches")
 * - Navigation buttons (previous/next)
 * - Search options (case sensitive, whole word, regex)
 * - Keyboard shortcuts (Enter/Shift+Enter to navigate, Escape to close)
 *
 * **M0.6 Implementation**: Search overlay for timeline search.
 *
 * **Design Guidelines**:
 * - Brand Cyan: #00fff7 (primary accent)
 * - Background Primary: #030712 (bg-surface-page)
 * - Background Tertiary: #111827 (bg-surface-overlay)
 * - Surface: #1f2937 (bg-gray-850)
 * - Typography: Manrope for UI, JetBrains Mono for code
 * - Animations: 0.2s for interactions
 */

import { createSignal, Show, createEffect, type JSX } from 'solid-js';

// =============================================================================
// Types
// =============================================================================

/**
 * Search options configuration.
 */
export interface SearchOptions {
  /** Whether search is case sensitive */
  caseSensitive: boolean;
  /** Whether to match whole words only */
  wholeWord: boolean;
  /** Whether to use regex matching */
  regex: boolean;
}

/**
 * Props for the TimelineSearchOverlay component.
 */
export interface TimelineSearchOverlayProps {
  /** Whether the search overlay is open */
  isOpen: boolean;
  /** Callback when the overlay should close */
  onClose: () => void;
  /** Callback when search query or options change */
  onSearch: (query: string, options: SearchOptions) => void;
  /** Callback to navigate to next match */
  onNext: () => void;
  /** Callback to navigate to previous match */
  onPrevious: () => void;
  /** Total number of matches */
  matchCount: number;
  /** Current match index (1-based) */
  currentMatch: number;
  /** Initial search query */
  initialQuery?: string;
  /** Initial search options */
  initialOptions?: Partial<SearchOptions>;
  /** Whether search is in progress */
  isSearching?: boolean;
  /** Error message from search */
  error?: string | null;
}

// =============================================================================
// Default Values
// =============================================================================

const DEFAULT_OPTIONS: SearchOptions = {
  caseSensitive: false,
  wholeWord: false,
  regex: false,
};

// =============================================================================
// Component
// =============================================================================

/**
 * TimelineSearchOverlay component for searching the activity timeline.
 *
 * Features:
 * - Search input with auto-focus
 * - Match count and navigation
 * - Search options toggles
 * - Keyboard navigation support
 * - Close on Escape
 */
export function TimelineSearchOverlay(props: TimelineSearchOverlayProps): JSX.Element {
  const [query, setQuery] = createSignal(props.initialQuery ?? '');
  const [options, setOptions] = createSignal<SearchOptions>({
    ...DEFAULT_OPTIONS,
    ...props.initialOptions,
  });

  let inputRef: HTMLInputElement | undefined;

  // Focus input when overlay opens
  createEffect(() => {
    if (props.isOpen && inputRef) {
      inputRef.focus();
      inputRef.select();
    }
  });

  // Trigger search when query or options change
  createEffect(() => {
    if (props.isOpen) {
      props.onSearch(query(), options());
    }
  });

  // Handle keyboard events
  const handleKeyDown = (e: KeyboardEvent) => {
    if (e.key === 'Escape') {
      e.preventDefault();
      props.onClose();
    } else if (e.key === 'Enter') {
      e.preventDefault();
      if (e.shiftKey) {
        props.onPrevious();
      } else {
        props.onNext();
      }
    } else if (e.key === 'g' && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      if (e.shiftKey) {
        props.onPrevious();
      } else {
        props.onNext();
      }
    }
  };

  // Toggle option
  const toggleOption = (option: keyof SearchOptions) => {
    setOptions(prev => ({
      ...prev,
      [option]: !prev[option],
    }));
  };

  // Get match count display text
  const getMatchCountText = () => {
    if (props.isSearching) {
      return 'Searching...';
    }
    if (props.error) {
      return props.error;
    }
    if (!query().trim()) {
      return 'Type to search';
    }
    if (props.matchCount === 0) {
      return 'No matches';
    }
    if (props.matchCount === 1) {
      return '1 match';
    }
    return `${props.currentMatch} of ${props.matchCount} matches`;
  };

  // Get match count style
  const getMatchCountStyle = () => {
    if (props.error) {
      return 'text-status-error';
    }
    if (props.matchCount === 0 && query().trim()) {
      return 'text-status-warning';
    }
    return 'text-secondary';
  };

  // Don't render if not open
  if (!props.isOpen) {
    return <></>;
  }

  return (
    <div
      class={`
        flex items-center gap-2
        px-4 py-2
        bg-surface-overlay border-t border-default
        shadow-lg
      `}
      data-testid="timeline-search-overlay"
      onKeyDown={handleKeyDown}
    >
      {/* Search icon */}
      <div class="flex-shrink-0 text-muted">
        <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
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
        onInput={e => setQuery(e.currentTarget.value)}
        placeholder="Search timeline..."
        class={`
          flex-1 min-w-0
          bg-transparent
          text-heading text-sm
          placeholder-muted
          outline-none
          ${props.error ? 'text-status-error' : ''}
        `}
        data-testid="search-input"
        aria-label="Search timeline"
      />

      {/* Match count */}
      <div
        class={`
          flex-shrink-0
          text-xs font-medium
          ${getMatchCountStyle()}
        `}
        data-testid="match-count"
      >
        {getMatchCountText()}
      </div>

      {/* Navigation buttons */}
      <div class="flex items-center gap-1">
        <button
          onClick={e => {
            e.stopPropagation();
            props.onPrevious();
          }}
          disabled={props.matchCount === 0}
          class={`
            p-1 rounded
            transition-colors duration-200
            ${
              props.matchCount === 0
                ? 'text-muted cursor-not-allowed'
                : 'text-secondary hover:text-heading hover:bg-surface-hover'
            }
          `}
          title="Previous match (Shift+Enter)"
          aria-label="Previous match"
          data-testid="previous-button"
        >
          <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M5 15l7-7 7 7"
            />
          </svg>
        </button>

        <button
          onClick={e => {
            e.stopPropagation();
            props.onNext();
          }}
          disabled={props.matchCount === 0}
          class={`
            p-1 rounded
            transition-colors duration-200
            ${
              props.matchCount === 0
                ? 'text-muted cursor-not-allowed'
                : 'text-secondary hover:text-heading hover:bg-surface-hover'
            }
          `}
          title="Next match (Enter)"
          aria-label="Next match"
          data-testid="next-button"
        >
          <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M19 9l-7 7-7-7"
            />
          </svg>
        </button>
      </div>

      {/* Divider */}
      <div class="w-px h-5 bg-default" aria-hidden="true" />

      {/* Search options */}
      <div class="flex items-center gap-1">
        {/* Case sensitive toggle */}
        <button
          onClick={e => {
            e.stopPropagation();
            toggleOption('caseSensitive');
          }}
          class={`
            px-1.5 py-1 rounded
            text-xs font-mono font-bold
            transition-colors duration-200
            ${
              options().caseSensitive
                ? 'bg-cyan-500/20 text-cyan-400 border border-cyan-500/50'
                : 'text-muted hover:text-primary hover:bg-surface-hover'
            }
          `}
          title="Match case (Aa)"
          aria-label="Toggle case sensitivity"
          aria-pressed={options().caseSensitive}
          data-testid="case-sensitive-toggle"
        >
          Aa
        </button>

        {/* Whole word toggle */}
        <button
          onClick={e => {
            e.stopPropagation();
            toggleOption('wholeWord');
          }}
          class={`
            px-1.5 py-1 rounded
            text-xs font-bold
            transition-colors duration-200
            ${
              options().wholeWord
                ? 'bg-cyan-500/20 text-cyan-400 border border-cyan-500/50'
                : 'text-muted hover:text-primary hover:bg-surface-hover'
            }
          `}
          title="Match whole word"
          aria-label="Toggle whole word matching"
          aria-pressed={options().wholeWord}
          data-testid="whole-word-toggle"
        >
          <span class="underline">ab</span>
        </button>

        {/* Regex toggle */}
        <button
          onClick={e => {
            e.stopPropagation();
            toggleOption('regex');
          }}
          class={`
            px-1.5 py-1 rounded
            text-xs font-mono
            transition-colors duration-200
            ${
              options().regex
                ? 'bg-cyan-500/20 text-cyan-400 border border-cyan-500/50'
                : 'text-muted hover:text-primary hover:bg-surface-hover'
            }
          `}
          title="Use regular expression"
          aria-label="Toggle regular expression"
          aria-pressed={options().regex}
          data-testid="regex-toggle"
        >
          .*
        </button>
      </div>

      {/* Divider */}
      <div class="w-px h-5 bg-default" aria-hidden="true" />

      {/* Close button */}
      <button
        onClick={e => {
          e.stopPropagation();
          props.onClose();
        }}
        class={`
          p-1 rounded
          text-secondary
          hover:text-heading hover:bg-surface-hover
          transition-colors duration-200
        `}
        title="Close search (Escape)"
        aria-label="Close search"
        data-testid="close-button"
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

      {/* Keyboard shortcut hints */}
      <Show when={props.matchCount > 0}>
        <div class="absolute bottom-full right-4 mb-1 text-[10px] text-muted" aria-hidden="true">
          Enter: next | Shift+Enter: prev | Esc: close
        </div>
      </Show>
    </div>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default TimelineSearchOverlay;
