// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * Spec Suggestions ViewModel
 *
 * Pure presentation ViewModel for the live spec suggestions panel. Manages
 * ranked search results with a three-state file selection model (auto,
 * force-selected, force-excluded) and relevance threshold filtering.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no SolidJS or
 * framework dependencies. All calculations are synchronous and derive state
 * from search data. Can be tested entirely without a browser or DOM.
 */

import type { RankedResult } from '../api.js';

// =============================================================================
// Types
// =============================================================================

/** Three-state selection for each suggested spec file. */
export type FileSelectionState = 'auto' | 'force-selected' | 'force-excluded';

/** A spec file suggested by semantic search. */
export interface SuggestedSpec {
  /** File path (DocumentMeta.sourcePath) */
  path: string;
  /** Document title */
  title: string;
  /** Relevance score (0.0-1.0) */
  score: number;
  /** Match snippet */
  snippet: string;
  /** How the result was matched */
  matchType: string;
  /** Document type */
  docType: string;
}

/** A suggestion item with computed selection state. */
export interface SpecSuggestionItem {
  /** The suggested spec file */
  spec: SuggestedSpec;
  /** Current selection state */
  selectionState: FileSelectionState;
  /** Whether this file is effectively selected (will be sent with task) */
  isSelected: boolean;
  /** Whether the score is at or above the threshold */
  isAboveThreshold: boolean;
  /** Whether the user has manually overridden the auto state */
  isManualOverride: boolean;
}

// =============================================================================
// Pure helper functions (exported for testing)
// =============================================================================

/**
 * Determines the next selection state when the user cycles a file's state.
 *
 * Transitions:
 * - auto + above threshold (selected) -> force-excluded
 * - auto + below threshold (unselected) -> force-selected
 * - force-selected -> force-excluded
 * - force-excluded -> auto
 */
export function nextSelectionState(
  current: FileSelectionState,
  isAboveThreshold: boolean,
): FileSelectionState {
  switch (current) {
    case 'auto':
      return isAboveThreshold ? 'force-excluded' : 'force-selected';
    case 'force-selected':
      return 'force-excluded';
    case 'force-excluded':
      return 'auto';
  }
}

/**
 * Determines whether a file is effectively selected given its state and
 * threshold position.
 *
 * - auto: selected iff above threshold
 * - force-selected: always selected
 * - force-excluded: never selected
 */
export function isEffectivelySelected(
  state: FileSelectionState,
  isAboveThreshold: boolean,
): boolean {
  switch (state) {
    case 'auto':
      return isAboveThreshold;
    case 'force-selected':
      return true;
    case 'force-excluded':
      return false;
  }
}

/**
 * Maps a numeric relevance score to a human-readable label.
 *
 * @param score - Relevance score (0.0-1.0)
 * @returns 'high' for >= 0.7, 'medium' for >= 0.4, 'low' otherwise
 */
export function formatRelevanceLabel(score: number): 'high' | 'medium' | 'low' {
  if (score >= 0.7) return 'high';
  if (score >= 0.4) return 'medium';
  return 'low';
}

// =============================================================================
// ViewModel Class
// =============================================================================

/** Status lifecycle for the suggestions panel. */
export type SuggestionsStatus = 'idle' | 'searching' | 'results' | 'error';

/**
 * ViewModel for the spec suggestions panel.
 *
 * Manages search result display, three-state file selection, and relevance
 * threshold filtering. Overrides persist across result updates.
 */
export class SpecSuggestionsVM {
  private _status: SuggestionsStatus = 'idle';
  private _results: RankedResult[] = [];
  private _error: string = '';
  private _threshold: number;
  private _overrides: Map<string, 'force-selected' | 'force-excluded'> = new Map();

  constructor(config?: { threshold?: number }) {
    this._threshold = config?.threshold ?? 0.3;
  }

  // ---------------------------------------------------------------------------
  // Mutators
  // ---------------------------------------------------------------------------

  /** Sets search results and transitions to 'results' status. Preserves overrides. */
  setResults(results: RankedResult[]): void {
    this._results = results;
    this._status = 'results';
    this._error = '';
  }

  /** Marks the VM as actively searching. */
  setSearching(): void {
    this._status = 'searching';
    this._error = '';
  }

  /** Sets an error message and transitions to 'error' status. */
  setError(error: string): void {
    this._error = error;
    this._status = 'error';
  }

  /** Transitions to idle status. */
  setIdle(): void {
    this._status = 'idle';
  }

  /** Resets all state: results, overrides, error, and status. */
  clear(): void {
    this._status = 'idle';
    this._results = [];
    this._error = '';
    this._overrides.clear();
  }

  /**
   * Cycles the selection state of a file by path.
   *
   * Looks up the current item to determine the transition. No-op if path
   * is not in current results.
   */
  cycleFileState(path: string): void {
    const item = this.items.find(i => i.spec.path === path);
    if (!item) return;

    const next = nextSelectionState(item.selectionState, item.isAboveThreshold);
    this.setFileState(path, next);
  }

  /**
   * Sets the selection state of a file by path.
   *
   * Setting 'auto' removes the override entry from the map.
   */
  setFileState(path: string, state: FileSelectionState): void {
    if (state === 'auto') {
      this._overrides.delete(path);
    } else {
      this._overrides.set(path, state);
    }
  }

  /** Removes all manual overrides. */
  clearOverrides(): void {
    this._overrides.clear();
  }

  /** Updates the relevance threshold. */
  setThreshold(threshold: number): void {
    this._threshold = threshold;
  }

  // ---------------------------------------------------------------------------
  // Getters
  // ---------------------------------------------------------------------------

  /** Current panel status. */
  get status(): SuggestionsStatus {
    return this._status;
  }

  /** Current error message. */
  get error(): string {
    return this._error;
  }

  /** Current relevance threshold. */
  get threshold(): number {
    return this._threshold;
  }

  /** Whether there are any results to display. */
  get hasResults(): boolean {
    return this._results.length > 0;
  }

  /** Number of results. */
  get resultCount(): number {
    return this._results.length;
  }

  /**
   * Suggestion items built from current results, sorted by score descending.
   *
   * Each item merges the result data with computed selection state based on
   * the threshold and any manual overrides.
   */
  get items(): SpecSuggestionItem[] {
    const sorted = [...this._results].sort((a, b) => b.score - a.score);

    return sorted.map(r => {
      const path = r.document.sourcePath;
      const override = this._overrides.get(path);
      const selectionState: FileSelectionState = override ?? 'auto';
      const isManualOverride = override !== undefined;
      const isAboveThreshold = r.score >= this._threshold;
      const isSelected = isEffectivelySelected(selectionState, isAboveThreshold);

      return {
        spec: {
          path,
          title: r.document.title,
          score: r.score,
          snippet: r.snippet,
          matchType: r.matchType,
          docType: r.document.docType,
        },
        selectionState,
        isSelected,
        isAboveThreshold,
        isManualOverride,
      };
    });
  }

  /** Paths of files that are effectively selected. */
  get selectedFilePaths(): string[] {
    return this.items.filter(i => i.isSelected).map(i => i.spec.path);
  }

  /** Number of items with manual overrides. */
  get manualOverrideCount(): number {
    return this.items.filter(i => i.isManualOverride).length;
  }

  /** Whether any items have manual overrides. */
  get hasManualOverrides(): boolean {
    return this.items.some(i => i.isManualOverride);
  }

  /** Whether the panel should be visible (searching or has results). */
  get isPanelVisible(): boolean {
    return this._status === 'searching' || this._status === 'results';
  }
}
