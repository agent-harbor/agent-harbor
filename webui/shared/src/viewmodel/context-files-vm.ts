/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Context Files Panel ViewModel
 *
 * Pure presentation ViewModel for tracking and displaying context files
 * that are loaded into the agent's working context. Processes incremental
 * events (added/removed/snapshot) to maintain the current file set.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no framework
 * dependencies. All logic is synchronous state management.
 */

import { format, t, tn } from '../l10n';

// =============================================================================
// Types
// =============================================================================

/**
 * Reason why a file is in the agent's context.
 */
export type ContextFileReason = 'requested' | 'agents_md' | 'referenced_guide';

/**
 * A single file in the agent's context.
 */
export interface ContextFileInfo {
  /** Workspace-relative file path */
  path: string;
  /** Content hash for change detection */
  contentHash: string;
  /** Why this file is in the context */
  reason: ContextFileReason;
}

/**
 * Files grouped by their reason for inclusion.
 */
export type ContextFilesGrouped = {
  agentsMd: ContextFileInfo[];
  referencedGuides: ContextFileInfo[];
  requested: ContextFileInfo[];
};

// =============================================================================
// Helper Functions
// =============================================================================

/**
 * Groups a list of context files by their reason.
 */
export function groupByReason(files: ContextFileInfo[]): ContextFilesGrouped {
  const result: ContextFilesGrouped = {
    agentsMd: [],
    referencedGuides: [],
    requested: [],
  };

  for (const file of files) {
    switch (file.reason) {
      case 'agents_md':
        result.agentsMd.push(file);
        break;
      case 'referenced_guide':
        result.referencedGuides.push(file);
        break;
      case 'requested':
        result.requested.push(file);
        break;
    }
  }

  return result;
}

/** `No files`: the empty state of a file list (also the context breakdown's). */
export function noFilesLabel(): string {
  return format(t`No files`);
}

/**
 * Formats a file count for display.
 */
export function formatFileCount(count: number): string {
  if (count === 0) return noFilesLabel();
  return format(tn('{$count} file', '{$count} files', { count }));
}

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for the Context Files Panel component.
 *
 * Maintains an incremental map of context files, updated via SSE events.
 * Supports three event kinds:
 * - 'added': merges new files into the map
 * - 'removed': removes files from the map by path
 * - 'snapshot': replaces the entire map
 */
export class ContextFilesVM {
  private files: Map<string, ContextFileInfo> = new Map();

  /**
   * Apply an incremental event to update the file set.
   *
   * @param kind - Event kind: 'added', 'removed', or 'snapshot'
   * @param eventFiles - Files from the event payload
   */
  applyEvent(kind: string, eventFiles: ContextFileInfo[]): void {
    switch (kind) {
      case 'snapshot':
        this.files.clear();
        for (const file of eventFiles) {
          this.files.set(file.path, file);
        }
        break;
      case 'added':
        for (const file of eventFiles) {
          this.files.set(file.path, file);
        }
        break;
      case 'removed':
        for (const file of eventFiles) {
          this.files.delete(file.path);
        }
        break;
    }
  }

  /**
   * Get all files as an array, sorted by path.
   */
  get allFiles(): ContextFileInfo[] {
    return Array.from(this.files.values()).sort((a, b) => a.path.localeCompare(b.path));
  }

  /**
   * Get all files grouped by reason.
   */
  get grouped(): ContextFilesGrouped {
    return groupByReason(this.allFiles);
  }

  /**
   * Get total count of files in context.
   */
  get totalCount(): number {
    return this.files.size;
  }

  /**
   * Get formatted count string for display.
   */
  get countText(): string {
    return formatFileCount(this.files.size);
  }
}
