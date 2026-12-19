/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Shared types and utilities for modified file display.
 *
 * This module provides the canonical `ModifiedFile` type and related
 * utilities used by components in the task details view. It decouples
 * component types from mock data, enabling both mock and SSE-driven
 * data sources to feed the same components.
 *
 * The `ModifiedFile` type is intentionally a superset that includes
 * the `id` field from `ModifiedFileEntry` (from the ViewModel layer)
 * while remaining compatible with legacy mock data that may omit `id`.
 */

import { format, t } from '../../l10n';

// =============================================================================
// Types
// =============================================================================

/**
 * A modified file with status and line change information.
 *
 * This type is used by view components (ModifiedFiles, FileDiff) for
 * display purposes. It is compatible with both:
 * - `ModifiedFileEntry` from `modified-files-vm.ts` (SSE-driven)
 * - Legacy mock data (which may omit `id`)
 */
export type ModifiedFile = {
  /** Unique identifier for the file (optional for backwards compatibility) */
  id?: string;
  /** File path */
  path: string;
  /** Modification status (e.g., 'added', 'modified', 'deleted', 'renamed') */
  status: string;
  /** Previous file path for renames */
  oldPath?: string;
  /** Number of lines added */
  linesAdded: number;
  /** Number of lines removed */
  linesRemoved: number;
  /** Whether the diff is for a binary file */
  binary?: boolean;
};

// =============================================================================
// Utilities
// =============================================================================

/**
 * Status badge configuration for displaying file modification status: the
 * shared `.chip` with a tone, the word, and a one-letter form for dense rows
 * (RSB-29/31: never a coloured dot alone).
 */
export interface StatusBadge {
  /** The `.chip` tone class (`chip-success`, ...). */
  chip: string;
  /** One letter for dense rows: A, M, D, R. */
  letter: string;
  label: string;
}

/** Added / removed line counts: the status tones mixed toward the primary text (>= 4.5:1 in both themes). */
export const LINES_ADDED_CLASS =
  'text-[color-mix(in_oklab,var(--status-success)_62%,var(--text-primary))]';
export const LINES_REMOVED_CLASS =
  'text-[color-mix(in_oklab,var(--status-error)_62%,var(--text-primary))]';

/**
 * Returns the badge configuration for a given file status.
 *
 * @param status - The file modification status string
 * @returns The chip tone, letter and label
 */
export function getStatusBadge(status: string): StatusBadge {
  switch (status) {
    case 'added':
      return { chip: 'chip-success', letter: 'A', label: format(t({ ctx: 'file status' })`Added`) };
    case 'modified':
      return {
        chip: 'chip-brand',
        letter: 'M',
        label: format(t({ ctx: 'file status' })`Modified`),
      };
    case 'deleted':
      return { chip: 'chip-error', letter: 'D', label: format(t({ ctx: 'file status' })`Deleted`) };
    case 'renamed':
      return {
        chip: 'chip-warning',
        letter: 'R',
        label: format(t({ ctx: 'file status' })`Renamed`),
      };
    default:
      return {
        chip: 'chip-neutral',
        letter: '?',
        label: format(t({ ctx: 'file status' })`Unknown`),
      };
  }
}
