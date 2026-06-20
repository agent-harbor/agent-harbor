/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Search ViewModel
 *
 * Pure helper functions for semantic search display logic in the WebUI.
 * These functions transform API-level SearchResult data into
 * view-ready state without framework dependencies.
 *
 * **Key Principle**: ViewModels expose semantic state as enums, not presentation
 * values (colors, CSS classes, icons). Display mapping belongs in the View layer.
 *
 * **Usage**:
 * ```typescript
 * import { getResultTypeIcon, highlightMatch, groupByType } from './search-vm.js';
 *
 * const icon = getResultTypeIcon('spec');
 * const html = highlightMatch(text, query);
 * const grouped = groupByType(results);
 * ```
 */

import type { SearchResult, SearchResultType } from '@agent-harbor/rest-client';

// =============================================================================
// Type Display Helpers
// =============================================================================

/**
 * Returns an icon identifier for a search result type.
 *
 * @param type - Search result type
 * @returns Icon name suitable for the design system
 */
export function getResultTypeIcon(type: SearchResultType): string {
  switch (type) {
    case 'spec':
      return 'file-text';
    case 'milestone':
      return 'flag';
    case 'code_doc':
      return 'code';
    case 'memory':
      return 'brain';
    case 'task':
      return 'check-circle';
    case 'session':
      return 'terminal';
  }
}

/**
 * Returns a human-readable label for a search result type.
 *
 * @param type - Search result type
 * @returns Display label (e.g., "Spec", "Milestone")
 */
export function getResultTypeLabel(type: SearchResultType): string {
  switch (type) {
    case 'spec':
      return 'Spec';
    case 'milestone':
      return 'Milestone';
    case 'code_doc':
      return 'Code Doc';
    case 'memory':
      return 'Memory';
    case 'task':
      return 'Task';
    case 'session':
      return 'Session';
  }
}

/**
 * Returns a semantic color token for a search result type.
 *
 * @param type - Search result type
 * @returns Semantic color token name
 */
export function getResultTypeColor(type: SearchResultType): string {
  switch (type) {
    case 'spec':
      return 'blue';
    case 'milestone':
      return 'green';
    case 'code_doc':
      return 'amber';
    case 'memory':
      return 'purple';
    case 'task':
      return 'cyan';
    case 'session':
      return 'orange';
  }
}

// =============================================================================
// Text Helpers
// =============================================================================

/**
 * Wraps matching substrings in `<mark>` tags for highlighting.
 *
 * Performs case-insensitive matching. Special regex characters in the query
 * are escaped. The returned string is safe to use with `innerHTML`: all input
 * text is HTML-escaped, and the only markup emitted by this helper is the
 * highlight `<mark>` wrapper.
 *
 * @param text - Text to search within
 * @param query - Query string to highlight
 * @returns HTML-escaped text with `<mark>` tags around matching substrings
 */
export function highlightMatch(text: string, query: string): string {
  if (!query.trim()) {
    return escapeHtml(text);
  }

  // Escape special regex characters
  const escaped = query.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const regex = new RegExp(`(${escaped})`, 'gi');
  let html = '';
  let lastIndex = 0;
  let match: RegExpExecArray | null;

  while ((match = regex.exec(text)) !== null) {
    html += escapeHtml(text.slice(lastIndex, match.index));
    html += `<mark style="background-color: var(--brand-light); color: inherit;">${escapeHtml(
      match[0],
    )}</mark>`;
    lastIndex = match.index + match[0].length;
  }

  html += escapeHtml(text.slice(lastIndex));
  return html;
}

const HTML_ESCAPE_MAP: Record<string, string> = {
  '&': '&amp;',
  '<': '&lt;',
  '>': '&gt;',
  '"': '&quot;',
  "'": '&#39;',
};

function escapeHtml(text: string): string {
  return text.replace(/[&<>"']/g, char => HTML_ESCAPE_MAP[char]!);
}

/**
 * Formats a relevance score as a percentage string.
 *
 * @param score - Score value between 0 and 1
 * @returns Formatted percentage string (e.g., "95%", "87%")
 */
export function formatScore(score: number): string {
  return `${Math.round(score * 100)}%`;
}

// =============================================================================
// Grouping
// =============================================================================

/**
 * Groups search results by their type.
 *
 * Only includes types that have at least one result.
 *
 * @param results - Array of search results
 * @returns Record mapping result type strings to their results
 */
export function groupByType(results: SearchResult[]): Record<string, SearchResult[]> {
  const groups: Record<string, SearchResult[]> = {};

  for (const result of results) {
    const key = result.type;
    if (!groups[key]) {
      groups[key] = [];
    }
    groups[key]!.push(result);
  }

  return groups;
}
