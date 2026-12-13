/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Workspace ViewModel
 *
 * Pure helper functions for workspace display logic in the WebUI.
 * These functions transform API-level Workspace data into
 * view-ready state without framework dependencies.
 *
 * **Key Principle**: ViewModels expose semantic state as enums, not presentation
 * values (colors, CSS classes, icons). Display mapping belongs in the View layer.
 *
 * **Usage**:
 * ```typescript
 * import { formatRepoCount, getWorkspaceInitials, sortWorkspaces } from './workspace-vm.js';
 *
 * const label = formatRepoCount(workspace.repoCount);
 * const initials = getWorkspaceInitials(workspace.name);
 * const sorted = sortWorkspaces(workspaces);
 * ```
 */

import type { Workspace } from '@agent-harbor/rest-client';

import { format, t, tn } from '../l10n';

// =============================================================================
// Display Formatting
// =============================================================================

/**
 * Formats a repository count as a human-readable label.
 *
 * Uses correct singular/plural form.
 *
 * @param count - Number of repositories
 * @returns Formatted string (e.g., "3 repositories", "1 repository", "0 repositories")
 */
export function formatRepoCount(count: number): string {
  return format(
    tn(
      '{$count} repository',
      '{$count} repositories',
      { count },
      {
        comment: 'count: the number of repositories in a workspace',
      },
    ),
  );
}

/**
 * Extracts up to two uppercase initials from a workspace name.
 *
 * Takes the first letter of the first two words. If the name is a single word,
 * takes the first two characters. Always returns uppercase.
 *
 * @param name - Workspace name
 * @returns One or two uppercase characters (e.g., "MY" from "My Workspace", "AH" from "Agent Harbor")
 */
export function getWorkspaceInitials(name: string): string {
  const trimmed = name.trim();
  if (trimmed.length === 0) {
    return '';
  }

  const words = trimmed.split(/\s+/);
  if (words.length >= 2) {
    return (words[0]![0]! + words[1]![0]!).toUpperCase();
  }

  // Single word: take first two characters
  return trimmed.slice(0, 2).toUpperCase();
}

// =============================================================================
// Sorting
// =============================================================================

/**
 * Sorts workspaces with the default workspace first, then alphabetically by name.
 *
 * Creates a new array; does not mutate the input.
 *
 * @param workspaces - Array of workspaces to sort
 * @returns New sorted array
 */
export function sortWorkspaces(workspaces: Workspace[]): Workspace[] {
  return [...workspaces].sort((a, b) => {
    // Default workspace comes first
    if (a.isDefault && !b.isDefault) return -1;
    if (!a.isDefault && b.isDefault) return 1;

    // Then alphabetical by name (case-insensitive)
    return a.name.localeCompare(b.name, undefined, { sensitivity: 'base' });
  });
}

// =============================================================================
// Validation
// =============================================================================

/**
 * Validates a workspace name and returns an error message or null if valid.
 *
 * Rules:
 * - Must be between 2 and 50 characters (after trimming)
 * - Must not be empty or whitespace-only
 *
 * @param name - Workspace name to validate
 * @returns Error message string, or null if the name is valid
 */
export function validateWorkspaceName(name: string): string | null {
  const trimmed = name.trim();

  if (trimmed.length === 0) {
    return format(t`Workspace name is required`);
  }

  if (trimmed.length < 2) {
    return format(t`Workspace name must be at least 2 characters`);
  }

  if (trimmed.length > 50) {
    return format(t`Workspace name must be at most 50 characters`);
  }

  return null;
}
