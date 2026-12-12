/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Task Diff Summary ViewModel
 *
 * Pure presentation ViewModel for the TaskDiffSummary component. Encapsulates
 * all formatting logic for diff statistics: file count, lines added/removed,
 * and stat text.
 *
 * This class is framework-agnostic and can be tested entirely without a
 * browser or DOM.
 */

import { format, t, tn } from '../l10n';

export type DiffSummaryStats = {
  filesChanged: number;
  linesAdded: number;
  linesRemoved: number;
  stat: string;
  /** Files git does not track yet (shown when nothing tracked changed). */
  untrackedFiles?: readonly string[];
};

// =============================================================================
// Pure helper functions
// =============================================================================

/**
 * Formats a diff summary string from individual counts.
 *
 * @param filesChanged - Number of files changed
 * @param linesAdded - Total lines added
 * @param linesRemoved - Total lines removed
 * @returns Formatted summary, e.g. "4 files changed, +120 -45"
 */
export function formatDiffSummary(
  filesChanged: number,
  linesAdded: number,
  linesRemoved: number,
): string {
  if (filesChanged === 0 && linesAdded === 0 && linesRemoved === 0) {
    return format(t`No changes`);
  }

  // The line counts are passed as text so they render without digit grouping
  // (+5000, as before); the file count is the plural selector.
  const count = filesChanged;
  const added = String(linesAdded);
  const removed = String(linesRemoved);
  return format(
    tn(
      '{$count} file changed, +{$added} -{$removed}',
      '{$count} files changed, +{$added} -{$removed}',
      { count, added, removed },
      { comment: 'count: files changed; added: lines added; removed: lines removed' },
    ),
  );
}

/**
 * Formats a line count with a type prefix for display.
 *
 * @param count - Number of lines
 * @param type - Whether lines were 'added' or 'removed'
 * @returns Formatted string, e.g. "+120" or "-45"
 */
export function formatLineCount(count: number, type: 'added' | 'removed'): string {
  return type === 'added' ? `+${count}` : `-${count}`;
}

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for the TaskDiffSummary component.
 *
 * Encapsulates all display logic for diff statistics. Takes diff summary stats
 * (or null) and exposes computed getters for summary text, individual counts,
 * and the raw stat text.
 */
export class TaskDiffSummaryVM {
  private data: DiffSummaryStats | null;

  constructor(data: DiffSummaryStats | null) {
    this.data = data;
  }

  /** Whether any changes exist in the diff. */
  get hasChanges(): boolean {
    if (!this.data) return false;
    return this.data.filesChanged > 0 || this.data.linesAdded > 0 || this.data.linesRemoved > 0;
  }

  /** Untracked files (new files not yet added). */
  get untrackedCount(): number {
    return this.data?.untrackedFiles?.length ?? 0;
  }

  /** Whether stats were supplied at all (an empty diff is still a state to show). */
  get hasData(): boolean {
    return this.data !== null;
  }

  /** Number of files changed. */
  get filesChanged(): number {
    return this.data?.filesChanged ?? 0;
  }

  /** Total lines added. */
  get linesAdded(): number {
    return this.data?.linesAdded ?? 0;
  }

  /** Total lines removed. */
  get linesRemoved(): number {
    return this.data?.linesRemoved ?? 0;
  }

  /**
   * Formatted summary text, e.g. "4 files changed, +120 -45".
   * Returns "No changes" when there are none, or "No diff data" when data is null.
   */
  get summaryText(): string {
    if (!this.data) return format(t`No diff data`);
    return formatDiffSummary(this.filesChanged, this.linesAdded, this.linesRemoved);
  }

  /** Raw stat text from the API response. */
  get statText(): string {
    return this.data?.stat ?? '';
  }
}
