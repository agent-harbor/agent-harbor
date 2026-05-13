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
 * Status badge configuration for displaying file modification status.
 */
export interface StatusBadge {
  bg: string;
  text: string;
  border: string;
  icon: string;
  label: string;
}

/**
 * Returns the badge configuration for a given file status.
 *
 * Provides color, icon, and label information for rendering status
 * indicators in the file list and diff views.
 *
 * @param status - The file modification status string
 * @returns Badge configuration with CSS classes and display text
 */
export function getStatusBadge(status: string): StatusBadge {
  switch (status) {
    case 'added':
      return {
        bg: 'bg-green-900/30',
        text: 'text-green-400',
        border: 'border-green-500/30',
        icon: '\u25CF',
        label: 'Added',
      };
    case 'modified':
      return {
        bg: 'bg-cyan-900/30',
        text: 'text-cyan-400',
        border: 'border-cyan-500/30',
        icon: '\u25CB',
        label: 'Modified',
      };
    case 'deleted':
      return {
        bg: 'bg-red-900/30',
        text: 'text-red-400',
        border: 'border-red-500/30',
        icon: '\u2715',
        label: 'Deleted',
      };
    case 'renamed':
      return {
        bg: 'bg-yellow-900/30',
        text: 'text-yellow-400',
        border: 'border-yellow-500/30',
        icon: '\u2192',
        label: 'Renamed',
      };
    default:
      return {
        bg: 'bg-surface-hover',
        text: 'text-secondary',
        border: 'border-bdr',
        icon: '?',
        label: 'Unknown',
      };
  }
}
