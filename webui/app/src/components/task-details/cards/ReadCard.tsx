/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ReadCard -- Card for READ (file read) events showing file list with line ranges.
 *
 * This component renders file read events with:
 * - File icon and path display
 * - Line range display (e.g., "lines 40-50")
 * - Multiple files list support
 * - Syntax highlighting for file paths
 *
 * **M0.6 Implementation**: Specialized card for file read events.
 *
 * **Design Guidelines**:
 * - Brand Cyan: #00fff7 (primary accent)
 * - Background Primary: #030712 (bg-gray-950)
 * - Background Tertiary: #111827 (bg-gray-900)
 * - Surface: #1f2937 (bg-gray-850)
 * - Text Primary: #ffffff
 * - Text Secondary: #d1d5db (gray-300)
 * - Typography: Manrope for UI, JetBrains Mono for code/paths
 */

import { For, Show, type JSX } from 'solid-js';

import { ActivityCard } from '../ActivityCard';

// =============================================================================
// Types
// =============================================================================

/**
 * File entry with optional line range information.
 */
export interface ReadFileEntry {
  /** The file path that was read */
  path: string;
  /** Starting line number (1-based) */
  startLine?: number;
  /** Ending line number (1-based) */
  endLine?: number;
}

/**
 * Props for the ReadCard component.
 */
export interface ReadCardProps {
  /** List of files that were read */
  files: ReadFileEntry[];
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
 * Formats the line range for display.
 *
 * @param startLine - The starting line number
 * @param endLine - The ending line number
 * @returns Formatted line range string (e.g., "lines 40-50", "line 42", "all lines")
 */
function formatLineRange(startLine?: number, endLine?: number): string {
  if (startLine === undefined && endLine === undefined) {
    return 'all lines';
  }

  if (startLine !== undefined && endLine !== undefined) {
    if (startLine === endLine) {
      return `line ${startLine}`;
    }
    return `lines ${startLine}-${endLine}`;
  }

  if (startLine !== undefined) {
    return `from line ${startLine}`;
  }

  return `to line ${endLine}`;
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
    // Default
  };

  return colorMap[ext ?? ''] ?? 'text-gray-300';
}

// =============================================================================
// Sub-components
// =============================================================================

/**
 * Single file entry display with path and line range.
 */
function FileEntry(props: { file: ReadFileEntry; index: number }): JSX.Element {
  const directory = () => getDirectory(props.file.path);
  const filename = () => getFilename(props.file.path);
  const lineRange = () => formatLineRange(props.file.startLine, props.file.endLine);
  const fileColor = () => getFileTypeColor(props.file.path);

  return (
    <div
      class={`
        flex items-start gap-2
        px-3 py-2 rounded-md
        bg-gray-950/50 border border-gray-800
        hover:border-gray-700 hover:bg-gray-950
        transition-colors duration-200
      `}
      data-testid={`read-file-entry-${props.index}`}
    >
      {/* File icon */}
      <span
        class="flex-shrink-0 text-blue-400 mt-0.5"
        aria-hidden="true"
      >
        <svg class="w-4 h-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
          <path
            stroke-linecap="round"
            stroke-linejoin="round"
            stroke-width="2"
            d="M9 12h6m-6 4h6m2 5H7a2 2 0 01-2-2V5a2 2 0 012-2h5.586a1 1 0 01.707.293l5.414 5.414a1 1 0 01.293.707V19a2 2 0 01-2 2z"
          />
        </svg>
      </span>

      {/* File path and line range */}
      <div class="flex-1 min-w-0">
        {/* File path */}
        <div class="font-mono text-sm truncate" data-testid={`read-file-path-${props.index}`}>
          {/* Directory part (muted) */}
          <Show when={directory()}>
            <span class="text-gray-500">{directory()}</span>
          </Show>
          {/* Filename (highlighted by type) */}
          <span class={fileColor()}>{filename()}</span>
        </div>

        {/* Line range */}
        <div
          class="text-xs text-gray-500 mt-0.5"
          data-testid={`read-file-lines-${props.index}`}
        >
          {lineRange()}
        </div>
      </div>
    </div>
  );
}

// =============================================================================
// Main Component
// =============================================================================

/**
 * ReadCard component for rendering file read events.
 *
 * Features:
 * - File icon and path display with syntax highlighting
 * - Line range display (e.g., "lines 40-50")
 * - Multiple files list support
 * - Directory/filename separation for readability
 */
export function ReadCard(props: ReadCardProps): JSX.Element {
  // Generate title based on number of files
  const title = () => {
    const count = props.files.length;
    if (count === 0) {
      return 'Read files';
    }
    if (count === 1) {
      const file = props.files[0];
      return file ? getFilename(file.path) : 'Read file';
    }
    return `Read ${count} files`;
  };

  // Handle copy - copy all file paths with line ranges
  const handleCopy = () => {
    const lines = props.files.map((file) => {
      const range = formatLineRange(file.startLine, file.endLine);
      return `${file.path} (${range})`;
    });
    void navigator.clipboard.writeText(lines.join('\n'));
  };

  return (
    <ActivityCard
      type="read"
      title={title()}
      timestamp={props.timestamp}
      isDimmed={props.isDimmed ?? false}
      onCopy={handleCopy}
    >
      <div data-testid="read-card-content">
        {/* File list */}
        <div class="space-y-2" data-testid="read-file-list">
          <For each={props.files}>
            {(file, index) => <FileEntry file={file} index={index()} />}
          </For>
        </div>

        {/* Empty state */}
        <Show when={props.files.length === 0}>
          <p
            class="text-sm text-gray-500 italic py-2"
            data-testid="read-empty-state"
          >
            No files read
          </p>
        </Show>

        {/* Summary for multiple files */}
        <Show when={props.files.length > 1}>
          <div
            class="mt-2 pt-2 border-t border-gray-800 text-xs text-gray-500"
            data-testid="read-summary"
          >
            {props.files.length} files
          </div>
        </Show>
      </div>
    </ActivityCard>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default ReadCard;
