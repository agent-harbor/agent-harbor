/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * EditedCard -- Card for EDITED (file edit) events with diff summary.
 *
 * This component renders file edit events with:
 * - File path display
 * - +N -M diff summary (green for additions, red for deletions)
 * - Optional inline diff preview (collapsed by default)
 * - Multiple files support
 *
 * **M0.6 Implementation**: Specialized card for file edit events.
 *
 * **Design Guidelines**:
 * - Brand Cyan: #00fff7 (primary accent)
 * - Background Primary: #030712 (bg-gray-950)
 * - Background Tertiary: #111827 (bg-gray-900)
 * - Surface: #1f2937 (bg-gray-850)
 * - Success: #10b981 (green-500) for additions
 * - Error: #ef4444 (red-500) for deletions
 * - Typography: Manrope for UI, JetBrains Mono for code/paths
 */

import { createSignal, For, Show, type JSX } from 'solid-js';

import { ActivityCard } from '../ActivityCard';

// =============================================================================
// Types
// =============================================================================

/**
 * Edited file entry with diff statistics.
 */
export interface EditedFileEntry {
  /** The file path that was edited */
  path: string;
  /** Number of lines added */
  linesAdded: number;
  /** Number of lines removed */
  linesRemoved: number;
  /** Optional diff preview content */
  diffPreview?: string;
}

/**
 * Props for the EditedCard component.
 */
export interface EditedCardProps {
  /** List of files that were edited */
  files: EditedFileEntry[];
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

/**
 * Gets a file extension-based color for syntax highlighting.
 *
 * @param path - The file path
 * @returns Tailwind color class for the file type
 */
function getFileTypeColor(path: string): string {
  const ext = path.split('.').pop()?.toLowerCase();

  const colorMap: Record<string, string> = {
    // JavaScript/TypeScript
    js: 'text-yellow-400',
    jsx: 'text-yellow-400',
    ts: 'text-blue-400',
    tsx: 'text-blue-400',
    // Rust
    rs: 'text-orange-400',
    // Python
    py: 'text-green-400',
    // JSON/Config
    json: 'text-yellow-300',
    yaml: 'text-pink-400',
    yml: 'text-pink-400',
    toml: 'text-orange-300',
    // Markup
    md: 'text-gray-400',
    html: 'text-red-400',
    css: 'text-purple-400',
    // Shell
    sh: 'text-green-300',
    bash: 'text-green-300',
    // Go
    go: 'text-cyan-400',
    // Ruby
    rb: 'text-red-500',
  };

  return colorMap[ext ?? ''] ?? 'text-gray-300';
}

/**
 * Calculates the total lines added across all files.
 *
 * @param files - Array of edited file entries
 * @returns Total lines added
 */
function getTotalAdded(files: EditedFileEntry[]): number {
  return files.reduce((sum, file) => sum + file.linesAdded, 0);
}

/**
 * Calculates the total lines removed across all files.
 *
 * @param files - Array of edited file entries
 * @returns Total lines removed
 */
function getTotalRemoved(files: EditedFileEntry[]): number {
  return files.reduce((sum, file) => sum + file.linesRemoved, 0);
}

// =============================================================================
// Sub-components
// =============================================================================

/**
 * Diff statistics display showing +N -M.
 */
function DiffStats(props: { added: number; removed: number; compact?: boolean }): JSX.Element {
  return (
    <div
      class={`
        inline-flex items-center gap-1.5
        ${props.compact ? 'text-xs' : 'text-sm'}
        font-mono
      `}
      data-testid="diff-stats"
    >
      {/* Lines added */}
      <Show when={props.added > 0}>
        <span class="text-green-400" data-testid="lines-added">
          +{props.added}
        </span>
      </Show>

      {/* Lines removed */}
      <Show when={props.removed > 0}>
        <span class="text-red-400" data-testid="lines-removed">
          -{props.removed}
        </span>
      </Show>

      {/* No changes */}
      <Show when={props.added === 0 && props.removed === 0}>
        <span class="text-gray-500" data-testid="no-changes">
          (no changes)
        </span>
      </Show>
    </div>
  );
}

/**
 * Diff preview component showing inline diff content.
 */
function DiffPreview(props: { content: string }): JSX.Element {
  const lines = () => props.content.split('\n');

  return (
    <div
      class="mt-2 rounded-md overflow-hidden bg-gray-950 border border-gray-800"
      data-testid="diff-preview"
    >
      <pre class="text-xs font-mono overflow-x-auto">
        <For each={lines()}>
          {(line, index) => {
            // Determine line type and styling
            let bgClass = '';
            let textClass = 'text-gray-400';

            if (line.startsWith('+') && !line.startsWith('+++')) {
              bgClass = 'bg-green-950/30';
              textClass = 'text-green-400';
            } else if (line.startsWith('-') && !line.startsWith('---')) {
              bgClass = 'bg-red-950/30';
              textClass = 'text-red-400';
            } else if (line.startsWith('@@')) {
              textClass = 'text-cyan-400';
            }

            return (
              <div
                class={`px-2 py-0.5 ${bgClass}`}
                data-testid={`diff-line-${index()}`}
              >
                <span class={textClass}>{line || '\u00A0'}</span>
              </div>
            );
          }}
        </For>
      </pre>
    </div>
  );
}

/**
 * Single file entry display with path and diff stats.
 */
function FileEntry(props: { file: EditedFileEntry; index: number }): JSX.Element {
  const [isExpanded, setIsExpanded] = createSignal(false);

  const directory = () => getDirectory(props.file.path);
  const filename = () => getFilename(props.file.path);
  const fileColor = () => getFileTypeColor(props.file.path);
  const hasDiff = () => Boolean(props.file.diffPreview);

  return (
    <div
      class="rounded-md bg-gray-950/50 border border-gray-800 overflow-hidden"
      data-testid={`edited-file-entry-${props.index}`}
    >
      {/* File header */}
      <div
        class={`
          flex items-center justify-between gap-2
          px-3 py-2
          ${hasDiff() ? 'cursor-pointer hover:bg-gray-950' : ''}
          transition-colors duration-200
        `}
        onClick={() => hasDiff() && setIsExpanded(!isExpanded())}
      >
        {/* Left side: icon, path, expand indicator */}
        <div class="flex items-center gap-2 min-w-0 flex-1">
          {/* Edit icon */}
          <span class="flex-shrink-0 text-green-400" aria-hidden="true">
            <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2"
                d="M11 5H6a2 2 0 00-2 2v11a2 2 0 002 2h11a2 2 0 002-2v-5m-1.414-9.414a2 2 0 112.828 2.828L11.828 15H9v-2.828l8.586-8.586z"
              />
            </svg>
          </span>

          {/* File path */}
          <div class="font-mono text-sm truncate" data-testid={`edited-file-path-${props.index}`}>
            <Show when={directory()}>
              <span class="text-gray-500">{directory()}</span>
            </Show>
            <span class={fileColor()}>{filename()}</span>
          </div>

          {/* Expand indicator */}
          <Show when={hasDiff()}>
            <span
              class={`
                flex-shrink-0 text-gray-500
                transition-transform duration-200
                ${isExpanded() ? 'rotate-90' : ''}
              `}
            >
              <svg class="w-3 h-3" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                <path stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M9 5l7 7-7 7" />
              </svg>
            </span>
          </Show>
        </div>

        {/* Right side: diff stats */}
        <DiffStats
          added={props.file.linesAdded}
          removed={props.file.linesRemoved}
          compact
        />
      </div>

      {/* Diff preview (collapsible) */}
      <Show when={isExpanded() && props.file.diffPreview}>
        <div class="border-t border-gray-800">
          <DiffPreview content={props.file.diffPreview!} />
        </div>
      </Show>
    </div>
  );
}

// =============================================================================
// Main Component
// =============================================================================

/**
 * EditedCard component for rendering file edit events.
 *
 * Features:
 * - File path display with syntax highlighting
 * - +N -M diff summary (green for additions, red for deletions)
 * - Optional inline diff preview (collapsed by default)
 * - Multiple files support with total summary
 */
export function EditedCard(props: EditedCardProps): JSX.Element {
  // Generate title based on number of files
  const title = () => {
    const count = props.files.length;
    if (count === 0) {
      return 'Edited files';
    }
    if (count === 1) {
      const file = props.files[0];
      return file ? getFilename(file.path) : 'Edited file';
    }
    return `Edited ${count} files`;
  };

  // Calculate totals
  const totalAdded = () => getTotalAdded(props.files);
  const totalRemoved = () => getTotalRemoved(props.files);

  // Handle copy - copy file paths with diff stats
  const handleCopy = () => {
    const lines = props.files.map((file) => {
      return `${file.path} (+${file.linesAdded} -${file.linesRemoved})`;
    });
    void navigator.clipboard.writeText(lines.join('\n'));
  };

  return (
    <ActivityCard
      type="edited"
      title={title()}
      timestamp={props.timestamp}
      isDimmed={props.isDimmed ?? false}
      onCopy={handleCopy}
    >
      <div data-testid="edited-card-content">
        {/* Total diff summary for multiple files */}
        <Show when={props.files.length > 1}>
          <div
            class="mb-3 px-3 py-2 rounded-md bg-gray-800/50 border border-gray-700"
            data-testid="edited-total-summary"
          >
            <div class="flex items-center justify-between">
              <span class="text-xs text-gray-400">Total changes</span>
              <DiffStats added={totalAdded()} removed={totalRemoved()} />
            </div>
          </div>
        </Show>

        {/* File list */}
        <div class="space-y-2" data-testid="edited-file-list">
          <For each={props.files}>
            {(file, index) => <FileEntry file={file} index={index()} />}
          </For>
        </div>

        {/* Empty state */}
        <Show when={props.files.length === 0}>
          <p
            class="text-sm text-gray-500 italic py-2"
            data-testid="edited-empty-state"
          >
            No files edited
          </p>
        </Show>
      </div>
    </ActivityCard>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default EditedCard;
