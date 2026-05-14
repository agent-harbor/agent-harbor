/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Memory ViewModel
 *
 * Pure helper functions for agent memory display logic in the WebUI.
 * These functions transform API-level MemoryFile data into
 * view-ready state without framework dependencies.
 *
 * **Key Principle**: ViewModels expose semantic state as enums, not presentation
 * values (colors, CSS classes, icons). Display mapping belongs in the View layer.
 *
 * **Usage**:
 * ```typescript
 * import { getMemoryTypeIcon, groupByType, formatFileSize } from './memory-vm.js';
 *
 * const icon = getMemoryTypeIcon('preference');
 * const grouped = groupByType(files);
 * const size = formatFileSize(1234);
 * ```
 */

import type { MemoryFile, MemoryType } from '@agent-harbor/rest-client';

// =============================================================================
// Type Display Helpers
// =============================================================================

/**
 * Returns an icon identifier for a memory type.
 *
 * @param type - Memory type category
 * @returns Icon name suitable for the design system
 */
export function getMemoryTypeIcon(type: MemoryType): string {
  switch (type) {
    case 'preference':
      return 'sliders';
    case 'decision':
      return 'scale';
    case 'procedure':
      return 'list-checks';
    case 'episode':
      return 'clock';
    case 'context':
      return 'info';
  }
}

/**
 * Returns a human-readable label for a memory type.
 *
 * @param type - Memory type category
 * @returns Display label (e.g., "Preference", "Decision")
 */
export function getMemoryTypeLabel(type: MemoryType): string {
  switch (type) {
    case 'preference':
      return 'Preference';
    case 'decision':
      return 'Decision';
    case 'procedure':
      return 'Procedure';
    case 'episode':
      return 'Episode';
    case 'context':
      return 'Context';
  }
}

/**
 * Returns a semantic color token for a memory type.
 *
 * These map to design system color tokens used for badges and accents.
 *
 * @param type - Memory type category
 * @returns Semantic color token name
 */
export function getMemoryTypeColor(type: MemoryType): string {
  switch (type) {
    case 'preference':
      return 'cyan';
    case 'decision':
      return 'amber';
    case 'procedure':
      return 'green';
    case 'episode':
      return 'purple';
    case 'context':
      return 'blue';
  }
}

// =============================================================================
// Formatting
// =============================================================================

/**
 * Formats a byte count as a human-readable file size.
 *
 * Uses binary units (KB = 1024 bytes). Sizes under 1 KB show as bytes.
 *
 * @param bytes - File size in bytes
 * @returns Formatted string (e.g., "1.2 KB", "340 B", "2.5 MB")
 */
export function formatFileSize(bytes: number): string {
  if (bytes < 1024) {
    return `${bytes} B`;
  }

  if (bytes < 1024 * 1024) {
    const kb = bytes / 1024;
    return `${kb % 1 === 0 ? kb.toFixed(0) : kb.toFixed(1)} KB`;
  }

  const mb = bytes / (1024 * 1024);
  return `${mb % 1 === 0 ? mb.toFixed(0) : mb.toFixed(1)} MB`;
}

// =============================================================================
// Grouping & Filtering
// =============================================================================

/**
 * Groups memory files by their type.
 *
 * Returns a record with all memory types as keys, even if some have
 * no matching files (those get empty arrays).
 *
 * @param files - Array of memory files
 * @returns Record mapping each MemoryType to its files
 */
export function groupByType(files: MemoryFile[]): Record<MemoryType, MemoryFile[]> {
  const groups: Record<MemoryType, MemoryFile[]> = {
    preference: [],
    decision: [],
    procedure: [],
    episode: [],
    context: [],
  };

  for (const file of files) {
    groups[file.type].push(file);
  }

  return groups;
}

/**
 * Filters memory files by search query and/or type.
 *
 * The search query matches against the file name (case-insensitive).
 * If typeFilter is provided, only files of that type are included.
 *
 * @param files - Array of memory files to filter
 * @param query - Search query (empty string matches all)
 * @param typeFilter - Optional type filter
 * @returns Filtered array of memory files
 */
export function filterMemoryFiles(
  files: MemoryFile[],
  query: string,
  typeFilter?: MemoryType,
): MemoryFile[] {
  const lowerQuery = query.toLowerCase().trim();

  return files.filter(file => {
    if (typeFilter && file.type !== typeFilter) {
      return false;
    }

    if (lowerQuery && !file.name.toLowerCase().includes(lowerQuery)) {
      return false;
    }

    return true;
  });
}
