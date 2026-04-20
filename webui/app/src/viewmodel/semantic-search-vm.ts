/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Semantic Search ViewModel
 *
 * Pure presentation ViewModel for the SemanticSearchPanel component. Encapsulates
 * all state logic: query management, result formatting, relevance scoring, and
 * index status display.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no SolidJS or
 * framework dependencies. All calculations are synchronous and derive state
 * from search data. Can be tested entirely without a browser or DOM.
 */

import type { RankedResult, SemanticSearchStatusResponse } from '~/lib/api';

// =============================================================================
// Types
// =============================================================================

/** Search status lifecycle. */
export type SearchStatus = 'idle' | 'searching' | 'results' | 'error';

/** Relevance tier for display badges. */
export type RelevanceTier = 'high' | 'medium' | 'low';

/** Formatted result for rendering. */
export interface FormattedResult {
  /** File path from the document metadata */
  path: string;
  /** Human-readable title (if present) */
  title: string | undefined;
  /** Truncated snippet preview */
  snippetPreview: string;
  /** Relevance tier for badge coloring */
  relevance: RelevanceTier;
  /** Original score (0.0-1.0) */
  score: number;
  /** How the result was matched */
  matchType: string;
  /** Document type */
  docType: string;
}

// =============================================================================
// Pure helper functions
// =============================================================================

/**
 * Maps a numeric relevance score (0.0-1.0) to a display tier.
 *
 * @param score - Relevance score from the API
 * @returns RelevanceTier: 'high' for >= 0.7, 'medium' for >= 0.4, 'low' otherwise
 */
export const formatRelevanceScore = (score: number): RelevanceTier => {
  if (score >= 0.7) return 'high';
  if (score >= 0.4) return 'medium';
  return 'low';
};

/**
 * Truncates a snippet to a maximum length, adding ellipsis if needed.
 *
 * @param snippet - The full snippet text
 * @param maxLen - Maximum character length (default 150)
 * @returns Truncated snippet with ellipsis if needed
 */
export const truncateSnippet = (snippet: string, maxLen: number = 150): string => {
  if (!snippet) return '';
  // Normalize whitespace
  const normalized = snippet.replace(/\s+/g, ' ').trim();
  if (normalized.length <= maxLen) return normalized;
  return normalized.slice(0, maxLen).trimEnd() + '...';
};

/**
 * Returns a human-readable label for a match type.
 *
 * @param matchType - The MatchType value from the API
 * @returns Display string (e.g. "Semantic", "Keyword", "Hybrid")
 */
export const formatMatchType = (matchType: string): string => {
  const labels: Record<string, string> = {
    keyword: 'Keyword',
    semantic: 'Semantic',
    hybrid: 'Hybrid',
  };
  return labels[matchType] ?? matchType.charAt(0).toUpperCase() + matchType.slice(1);
};

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for the SemanticSearchPanel component.
 *
 * Manages search state lifecycle (idle -> searching -> results/error),
 * formats results for display, and tracks index status.
 *
 * This class is framework-agnostic and can be tested as a plain TypeScript
 * class without any DOM, SolidJS, or browser APIs.
 */
export class SemanticSearchVM {
  private _query: string = '';
  private _status: SearchStatus = 'idle';
  private _results: RankedResult[] = [];
  private _error: string = '';
  private _indexStatus: SemanticSearchStatusResponse | null = null;

  // ---------------------------------------------------------------------------
  // Mutators
  // ---------------------------------------------------------------------------

  /** Sets the current search query. */
  setQuery(q: string): void {
    this._query = q;
    if (!q.trim()) {
      this._status = 'idle';
      this._results = [];
      this._error = '';
    }
  }

  /** Sets the search results and transitions to 'results' status. */
  setResults(results: RankedResult[]): void {
    this._results = results;
    this._status = 'results';
    this._error = '';
  }

  /** Sets an error message and transitions to 'error' status. */
  setError(err: string): void {
    this._error = err;
    this._status = 'error';
    this._results = [];
  }

  /** Sets the index status (from getSemanticSearchStatus). */
  setIndexStatus(status: SemanticSearchStatusResponse | null): void {
    this._indexStatus = status;
  }

  /** Marks the VM as actively searching. */
  setSearching(): void {
    this._status = 'searching';
    this._error = '';
  }

  /** Resets all state to initial values. */
  clear(): void {
    this._query = '';
    this._status = 'idle';
    this._results = [];
    this._error = '';
  }

  // ---------------------------------------------------------------------------
  // Getters
  // ---------------------------------------------------------------------------

  /** The current search query. */
  get query(): string {
    return this._query;
  }

  /** Current search status. */
  get status(): SearchStatus {
    return this._status;
  }

  /** Raw results from the API. */
  get results(): RankedResult[] {
    return this._results;
  }

  /** Current error message. */
  get error(): string {
    return this._error;
  }

  /** Whether there are any results to display. */
  get hasResults(): boolean {
    return this._results.length > 0;
  }

  /** Number of results. */
  get resultCount(): number {
    return this._results.length;
  }

  /** Index status data. */
  get indexStatus(): SemanticSearchStatusResponse | null {
    return this._indexStatus;
  }

  /**
   * Formatted results array for rendering.
   *
   * Each result includes a truncated snippet, relevance badge tier,
   * and extracted file path and title.
   */
  get formattedResults(): FormattedResult[] {
    return this._results.map(r => ({
      path: r.document.sourcePath,
      title: r.document.title || undefined,
      snippetPreview: truncateSnippet(r.snippet),
      relevance: formatRelevanceScore(r.score),
      score: r.score,
      matchType: formatMatchType(r.matchType),
      docType: r.document.docType,
    }));
  }

  /**
   * Human-readable status text for the search state.
   */
  get statusText(): string {
    switch (this._status) {
      case 'idle':
        return 'Type to search';
      case 'searching':
        return 'Searching...';
      case 'results':
        if (this._results.length === 0) return 'No results found';
        return `${this._results.length} result${this._results.length === 1 ? '' : 's'}`;
      case 'error':
        return `Error: ${this._error}`;
    }
  }

  /**
   * Human-readable index status text.
   *
   * @returns e.g. "42 documents indexed", "No index", or empty string if unknown
   */
  get indexStatusText(): string {
    if (!this._indexStatus) return '';
    if (!this._indexStatus.exists) return 'No index';
    const count = this._indexStatus.documentCount ?? 0;
    return `${count} document${count === 1 ? '' : 's'} indexed`;
  }
}
