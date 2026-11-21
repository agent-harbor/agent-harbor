/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * DeletedCard -- Card for DELETED events showing deleted file list.
 *
 * This component renders file deletion events with:
 * - File list with trash icon
 * - File paths with directory/filename separation
 * - Visual emphasis indicating files were removed
 * - Multiple files support
 *
 * **M0.6 Implementation**: Specialized card for file deletion events.
 *
 * **Design Guidelines**:
 * - Brand Cyan: #00fff7 (primary accent)
 * - Background Primary: #030712 (bg-surface-page)
 * - Background Tertiary: #111827 (bg-surface-overlay)
 * - Surface: #1f2937 (bg-gray-850)
 * - Error/Deletion: #ef4444 (red-500)
 * - Typography: Manrope for UI, JetBrains Mono for code/paths
 */

import { For, Show, type JSX } from 'solid-js';

import { ActivityCard } from '../ActivityCard.js';
import { FileIcon } from '../../common/FileIcon/index.js';

// =============================================================================
// Types
// =============================================================================

/**
 * Props for the DeletedCard component.
 */
export interface DeletedCardProps {
  /** The row's index in the feed: every other row gets a faint tint (ActivityCard). */
  index?: number | undefined;
  /** Who acted (the agent's name), the chat-style header's sender. */
  senderName?: string | undefined;
  /** The sender's tooltip: the full model id behind a model's name. */
  senderTitle?: string | undefined;
  /** List of file paths that were deleted */
  files: string[];
  /** Timestamp string for display */
  timestamp: string;
  /** Whether the card is dimmed (after fork point) */
  isDimmed?: boolean;
}

// =============================================================================
// Helper Functions
// =============================================================================

/**
 * Extracts the filename from a full path.
 *
 * @param path - The full file path
 * @returns The filename portion of the path
 */
function getFilename(path: string): string {
  const parts = path.split('/');
  return parts[parts.length - 1] ?? path;
}

/**
 * Extracts the directory portion from a full path.
 *
 * @param path - The full file path
 * @returns The directory portion, or empty string if no directory
 */
function getDirectory(path: string): string {
  const lastSlash = path.lastIndexOf('/');
  if (lastSlash === -1) {
    return '';
  }
  return path.slice(0, lastSlash + 1);
}

// =============================================================================
// Sub-components
// =============================================================================

/**
 * Single deleted file entry display.
 * Uses FileIcon component for file type icons (M14).
 */
function FileEntry(props: { path: string; index: number }): JSX.Element {
  const directory = () => getDirectory(props.path);
  const filename = () => getFilename(props.path);

  return (
    <div
      class={`
        flex items-start gap-2
        px-3 py-2 rounded-md
        bg-red-950/20 border border-red-900/30
        hover:bg-red-950/30 hover:border-red-900/50
        transition-colors duration-200
      `}
      data-testid={`deleted-file-entry-${props.index}`}
    >
      {/* File icon with delete overlay - using FileIcon component (M14) */}
      <span
        class="flex-shrink-0 mt-0.5 relative opacity-60"
        aria-hidden="true"
        data-testid={`deleted-file-icon-${props.index}`}
      >
        <FileIcon path={props.path} size="sm" />
        {/* Delete overlay indicator */}
        <span class="absolute -top-0.5 -right-0.5 w-2 h-2 bg-red-500 rounded-full" />
      </span>

      {/* File path */}
      <div class="flex-1 min-w-0">
        <div class="font-mono text-sm truncate" data-testid={`deleted-file-path-${props.index}`}>
          {/* Directory part (muted) */}
          <Show when={directory()}>
            <span class="text-muted line-through opacity-75">{directory()}</span>
          </Show>
          {/* Filename (red, struck through) */}
          <span class="text-red-400 line-through">{filename()}</span>
        </div>

        {/* Confirmation indicator */}
        <div class="text-xs text-red-500/70 mt-0.5">Deleted</div>
      </div>
    </div>
  );
}

// =============================================================================
// Main Component
// =============================================================================

/**
 * DeletedCard component for rendering file deletion events.
 *
 * Features:
 * - File list with trash icon
 * - File paths with strikethrough styling
 * - Red color scheme indicating deletion
 * - Multiple files support with count summary
 */
export function DeletedCard(props: DeletedCardProps): JSX.Element {
  // Generate title based on number of files
  const title = () => {
    const count = props.files.length;
    if (count === 0) {
      return 'Deleted files';
    }
    if (count === 1) {
      const file = props.files[0];
      return file ? getFilename(file) : 'Deleted file';
    }
    return `Deleted ${count} files`;
  };

  // Handle copy - copy all deleted file paths
  const handleCopy = () => {
    void navigator.clipboard.writeText(props.files.join('\n'));
  };

  return (
    <ActivityCard
      index={props.index}
      senderName={props.senderName}
      senderTitle={props.senderTitle}
      actionLabel={`deleted ${props.files.length} file${props.files.length !== 1 ? 's' : ''}`}
      type="deleted"
      title={title()}
      timestamp={props.timestamp}
      isDimmed={props.isDimmed ?? false}
      onCopy={handleCopy}
    >
      <div data-testid="deleted-card-content">
        {/* Warning banner */}
        <Show when={props.files.length > 0}>
          <div
            class={`
              mb-3 px-3 py-2 rounded-md
              bg-red-950/30 border border-red-900/40
              flex items-center gap-2
            `}
            data-testid="deleted-warning-banner"
          >
            <span class="text-red-400" aria-hidden="true">
              <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M12 9v2m0 4h.01m-6.938 4h13.856c1.54 0 2.502-1.667 1.732-3L13.732 4c-.77-1.333-2.694-1.333-3.464 0L3.34 16c-.77 1.333.192 3 1.732 3z"
                />
              </svg>
            </span>
            <span class="text-sm text-red-300">
              {props.files.length === 1
                ? 'This file has been deleted'
                : `${props.files.length} files have been deleted`}
            </span>
          </div>
        </Show>

        {/* File list */}
        <div class="space-y-2" data-testid="deleted-file-list">
          <For each={props.files}>{(file, index) => <FileEntry path={file} index={index()} />}</For>
        </div>

        {/* Empty state */}
        <Show when={props.files.length === 0}>
          <p class="text-sm text-muted italic py-2" data-testid="deleted-empty-state">
            No files deleted
          </p>
        </Show>

        {/* Summary for multiple files */}
        <Show when={props.files.length > 1}>
          <div
            class="mt-2 pt-2 border-t border-bdr text-xs text-status-error/70"
            data-testid="deleted-summary"
          >
            {props.files.length} files removed
          </div>
        </Show>
      </div>
    </ActivityCard>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default DeletedCard;
