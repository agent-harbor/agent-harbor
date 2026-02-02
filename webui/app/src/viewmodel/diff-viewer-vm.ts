/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Diff Viewer ViewModel
 *
 * Pure presentation ViewModel for displaying file diffs with unified diff format.
 * Manages file expansion state, navigation between files, context line count,
 * scroll position tracking, and diff content parsing.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no async operations.
 * All logic (file expansion, navigation, diff parsing, scroll tracking) is
 * synchronous state management. Can be tested entirely without browser or TestClock.
 *
 * **Usage**:
 * ```typescript
 * const viewer = new DiffViewerVM({
 *   files: [
 *     {
 *       id: 'file1',
 *       path: 'src/main.ts',
 *       linesAdded: 10,
 *       linesRemoved: 5,
 *       status: 'modified',
 *       diffContent: '@@ -1,5 +1,10 @@\n context\n+added\n-removed',
 *     },
 *   ],
 *   contextLines: 3,
 * });
 *
 * viewer.expandFile('file1');       // Expand a file
 * viewer.navigateByDirection('next'); // Navigate to next file
 * viewer.parseDiffLines(diffContent); // Parse diff into structured lines
 * ```
 */

// =============================================================================
// Types
// =============================================================================

/**
 * Semantic line type for diff display.
 * - context: Unchanged lines shown for context
 * - addition: Lines added in the new version
 * - deletion: Lines removed from the old version
 * - hunk: Hunk header lines (e.g., @@ -1,5 +1,10 @@)
 */
export type DiffLineType = 'context' | 'addition' | 'deletion' | 'hunk';

/**
 * A single parsed diff line with semantic type and line number information.
 */
export interface DiffLine {
  /** Semantic type of the line */
  type: DiffLineType;
  /** Line content (without the leading +/-/space character) */
  content: string;
  /** Line number in the old file (null for additions and hunk headers) */
  oldLineNumber: number | null;
  /** Line number in the new file (null for deletions and hunk headers) */
  newLineNumber: number | null;
}

/**
 * File modification status in the diff.
 * - added: File was created
 * - modified: File was changed
 * - deleted: File was removed
 * - renamed: File was moved/renamed
 */
export type DiffFileStatus = 'added' | 'modified' | 'deleted' | 'renamed';

/**
 * A single file's diff information.
 */
export interface DiffFile {
  /** Unique identifier for the file */
  id: string;
  /** Current file path */
  path: string;
  /** Previous file path (for renames) */
  oldPath?: string;
  /** Number of lines added */
  linesAdded: number;
  /** Number of lines removed */
  linesRemoved: number;
  /** Modification status */
  status: DiffFileStatus;
  /** Raw unified diff content for this file */
  diffContent: string;
}

/**
 * Virtual scroll state for rendering large diffs efficiently.
 */
export interface VirtualScrollState {
  /** Index of first visible line */
  startIndex: number;
  /** Index of last visible line */
  endIndex: number;
  /** Total number of lines in the diff */
  totalLines: number;
  /** Number of lines currently visible */
  visibleLines: number;
  /** Scroll offset in pixels */
  scrollOffset: number;
}

/**
 * Navigation direction for file jumping.
 */
export type NavigationDirection = 'prev' | 'next' | 'first' | 'last';

// =============================================================================
// Configuration
// =============================================================================

/**
 * Configuration for the DiffViewerVM.
 */
export interface DiffViewerConfig {
  /** List of files with diffs */
  files: DiffFile[];
  /** Number of context lines around changes (default: 3, min: 0, max: 10) */
  contextLines?: number;
}

// =============================================================================
// Constants
// =============================================================================

/** Default number of context lines shown around changes */
const DEFAULT_CONTEXT_LINES = 3;

/** Minimum allowed context lines */
const MIN_CONTEXT_LINES = 0;

/** Maximum allowed context lines */
const MAX_CONTEXT_LINES = 10;

// =============================================================================
// Regular expressions for diff parsing
// =============================================================================

/**
 * Regex to parse unified diff hunk headers.
 * Format: @@ -<old_start>,<old_count> +<new_start>,<new_count> @@
 * Example: @@ -1,5 +1,10 @@ function name
 *
 * Captures:
 * - Group 1: old_start (line number in old file)
 * - Group 2: old_count (optional, number of lines from old file)
 * - Group 3: new_start (line number in new file)
 * - Group 4: new_count (optional, number of lines in new file)
 *
 * Reference: https://www.gnu.org/software/diffutils/manual/html_node/Detailed-Unified.html
 */
const HUNK_HEADER_REGEX = /^@@\s+-(\d+)(?:,(\d+))?\s+\+(\d+)(?:,(\d+))?\s+@@/;

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for the DiffViewer component.
 *
 * Manages state for displaying file diffs:
 * - File expansion (collapsed/expanded)
 * - Navigation between files
 * - Context lines configuration
 * - Per-file scroll position tracking
 * - Diff content parsing
 * - Virtual scroll state for large diffs
 *
 * This class is framework-agnostic and can be tested as a plain TypeScript
 * class without any DOM, SolidJS, or browser APIs.
 */
export class DiffViewerVM {
  private _files: DiffFile[];
  private _expandedFiles: Set<string> = new Set();
  private _contextLines: number;
  private _currentFileIndex: number = 0;
  private _scrollPositions: Map<string, number> = new Map();
  private _virtualScrollState: VirtualScrollState;

  /**
   * Creates a new DiffViewerVM instance.
   *
   * @param config - Configuration with files and optional context lines setting
   */
  constructor(config: DiffViewerConfig) {
    this._files = config.files;
    this._contextLines = this.clampContextLines(config.contextLines ?? DEFAULT_CONTEXT_LINES);
    this._virtualScrollState = {
      startIndex: 0,
      endIndex: 0,
      totalLines: 0,
      visibleLines: 0,
      scrollOffset: 0,
    };
  }

  // ---------------------------------------------------------------------------
  // File list accessors
  // ---------------------------------------------------------------------------

  /**
   * Gets all files in the diff.
   */
  get files(): DiffFile[] {
    return this._files;
  }

  /**
   * Gets whether there are any files in the diff.
   */
  get hasFiles(): boolean {
    return this._files.length > 0;
  }

  /**
   * Gets the total number of files.
   */
  get fileCount(): number {
    return this._files.length;
  }

  /**
   * Gets the total lines added across all files.
   */
  get totalLinesAdded(): number {
    return this._files.reduce((sum, file) => sum + file.linesAdded, 0);
  }

  /**
   * Gets the total lines removed across all files.
   */
  get totalLinesRemoved(): number {
    return this._files.reduce((sum, file) => sum + file.linesRemoved, 0);
  }

  // ---------------------------------------------------------------------------
  // File expansion
  // ---------------------------------------------------------------------------

  /**
   * Gets the set of expanded file IDs.
   */
  get expandedFiles(): Set<string> {
    return this._expandedFiles;
  }

  /**
   * Checks if a file is expanded.
   *
   * @param fileId - ID of the file to check
   * @returns True if the file is expanded, false otherwise
   */
  isFileExpanded(fileId: string): boolean {
    return this._expandedFiles.has(fileId);
  }

  /**
   * Expands a file to show its diff content.
   *
   * Safe to call with non-existent file IDs (no-op).
   *
   * @param fileId - ID of the file to expand
   */
  expandFile(fileId: string): void {
    this._expandedFiles.add(fileId);
  }

  /**
   * Collapses a file to hide its diff content.
   *
   * @param fileId - ID of the file to collapse
   */
  collapseFile(fileId: string): void {
    this._expandedFiles.delete(fileId);
  }

  /**
   * Toggles the expansion state of a file.
   *
   * @param fileId - ID of the file to toggle
   */
  toggleFileExpanded(fileId: string): void {
    if (this._expandedFiles.has(fileId)) {
      this._expandedFiles.delete(fileId);
    } else {
      this._expandedFiles.add(fileId);
    }
  }

  /**
   * Expands all files.
   */
  expandAll(): void {
    for (const file of this._files) {
      this._expandedFiles.add(file.id);
    }
  }

  /**
   * Collapses all files.
   */
  collapseAll(): void {
    this._expandedFiles.clear();
  }

  // ---------------------------------------------------------------------------
  // Navigation
  // ---------------------------------------------------------------------------

  /**
   * Gets the current file index for navigation.
   */
  get currentFileIndex(): number {
    return this._currentFileIndex;
  }

  /**
   * Gets the currently focused file, or null if no files exist.
   */
  get currentFile(): DiffFile | null {
    if (this._files.length === 0) {
      return null;
    }
    return this._files[this._currentFileIndex] ?? null;
  }

  /**
   * Gets whether navigation to the previous file is possible.
   */
  get canNavigatePrev(): boolean {
    return this._currentFileIndex > 0;
  }

  /**
   * Gets whether navigation to the next file is possible.
   */
  get canNavigateNext(): boolean {
    return this._currentFileIndex < this._files.length - 1;
  }

  /**
   * Navigates to a specific file by index.
   *
   * Index is clamped to valid bounds.
   *
   * @param index - File index to navigate to
   */
  navigateToFile(index: number): void {
    if (this._files.length === 0) {
      this._currentFileIndex = 0;
      return;
    }

    // Clamp index to valid range
    if (index < 0) {
      this._currentFileIndex = 0;
    } else if (index >= this._files.length) {
      this._currentFileIndex = this._files.length - 1;
    } else {
      this._currentFileIndex = index;
    }
  }

  /**
   * Navigates by direction (prev/next/first/last).
   *
   * Navigation respects bounds and does not wrap around.
   *
   * @param direction - Navigation direction
   */
  navigateByDirection(direction: NavigationDirection): void {
    switch (direction) {
      case 'first':
        this._currentFileIndex = 0;
        break;
      case 'last':
        if (this._files.length > 0) {
          this._currentFileIndex = this._files.length - 1;
        }
        break;
      case 'prev':
        if (this._currentFileIndex > 0) {
          this._currentFileIndex--;
        }
        break;
      case 'next':
        if (this._currentFileIndex < this._files.length - 1) {
          this._currentFileIndex++;
        }
        break;
    }
  }

  // ---------------------------------------------------------------------------
  // Context lines
  // ---------------------------------------------------------------------------

  /**
   * Gets the current number of context lines.
   */
  get contextLines(): number {
    return this._contextLines;
  }

  /**
   * Sets the number of context lines.
   *
   * Value is clamped to the valid range [0, 10].
   *
   * @param count - Number of context lines
   */
  setContextLines(count: number): void {
    this._contextLines = this.clampContextLines(count);
  }

  /**
   * Clamps a context lines value to the valid range.
   */
  private clampContextLines(value: number): number {
    if (value < MIN_CONTEXT_LINES) {
      return MIN_CONTEXT_LINES;
    }
    if (value > MAX_CONTEXT_LINES) {
      return MAX_CONTEXT_LINES;
    }
    return Math.floor(value);
  }

  // ---------------------------------------------------------------------------
  // Scroll position tracking
  // ---------------------------------------------------------------------------

  /**
   * Gets the scroll positions map.
   */
  get scrollPositions(): Map<string, number> {
    return this._scrollPositions;
  }

  /**
   * Gets the scroll position for a specific file.
   *
   * @param fileId - ID of the file
   * @returns Scroll position (line number), or 0 if not set
   */
  getScrollPosition(fileId: string): number {
    return this._scrollPositions.get(fileId) ?? 0;
  }

  /**
   * Sets the scroll position for a specific file.
   *
   * @param fileId - ID of the file
   * @param lineNumber - Line number to scroll to
   */
  setScrollPosition(fileId: string, lineNumber: number): void {
    this._scrollPositions.set(fileId, lineNumber);
  }

  // ---------------------------------------------------------------------------
  // File updates
  // ---------------------------------------------------------------------------

  /**
   * Updates the file list.
   *
   * Resets the current file index to 0 to avoid out-of-bounds access.
   * Clears expansion state for files that no longer exist.
   *
   * @param files - New list of diff files
   */
  updateFiles(files: DiffFile[]): void {
    this._files = files;
    this._currentFileIndex = 0;

    // Clear expansion state for removed files
    const newFileIds = new Set(files.map(f => f.id));
    for (const expandedId of this._expandedFiles) {
      if (!newFileIds.has(expandedId)) {
        this._expandedFiles.delete(expandedId);
      }
    }

    // Clear scroll positions for removed files
    for (const fileId of this._scrollPositions.keys()) {
      if (!newFileIds.has(fileId)) {
        this._scrollPositions.delete(fileId);
      }
    }
  }

  // ---------------------------------------------------------------------------
  // Diff parsing
  // ---------------------------------------------------------------------------

  /**
   * Parses unified diff content into structured DiffLine objects.
   *
   * Handles:
   * - Hunk headers (@@ -old,count +new,count @@)
   * - Context lines (starting with space)
   * - Additions (starting with +)
   * - Deletions (starting with -)
   *
   * Line numbers are tracked based on hunk headers and incremented
   * appropriately for each line type.
   *
   * @param diffContent - Raw unified diff content string
   * @returns Array of parsed diff lines
   */
  parseDiffLines(diffContent: string): DiffLine[] {
    if (!diffContent || diffContent.trim() === '') {
      return [];
    }

    const lines = diffContent.split('\n');
    const result: DiffLine[] = [];
    let oldLineNumber = 0;
    let newLineNumber = 0;

    for (const line of lines) {
      // Parse hunk header to get starting line numbers
      const hunkMatch = line.match(HUNK_HEADER_REGEX);
      if (hunkMatch) {
        // Groups 1 and 3 are always present when regex matches (they're required captures)
        oldLineNumber = parseInt(hunkMatch[1]!, 10);
        newLineNumber = parseInt(hunkMatch[3]!, 10);
        result.push({
          type: 'hunk',
          content: line,
          oldLineNumber: null,
          newLineNumber: null,
        });
        continue;
      }

      // Addition line
      if (line.startsWith('+')) {
        result.push({
          type: 'addition',
          content: line.substring(1),
          oldLineNumber: null,
          newLineNumber: newLineNumber,
        });
        newLineNumber++;
        continue;
      }

      // Deletion line
      if (line.startsWith('-')) {
        result.push({
          type: 'deletion',
          content: line.substring(1),
          oldLineNumber: oldLineNumber,
          newLineNumber: null,
        });
        oldLineNumber++;
        continue;
      }

      // Context line (starts with space)
      if (line.startsWith(' ')) {
        result.push({
          type: 'context',
          content: line.substring(1),
          oldLineNumber: oldLineNumber,
          newLineNumber: newLineNumber,
        });
        oldLineNumber++;
        newLineNumber++;
        continue;
      }

      // Lines that don't match the expected format are treated as context
      // This handles edge cases like file headers or empty lines
      if (line.length > 0) {
        result.push({
          type: 'context',
          content: line,
          oldLineNumber: null,
          newLineNumber: null,
        });
      }
    }

    return result;
  }

  // ---------------------------------------------------------------------------
  // Virtual scroll
  // ---------------------------------------------------------------------------

  /**
   * Gets the current virtual scroll state.
   */
  get virtualScrollState(): VirtualScrollState {
    return this._virtualScrollState;
  }

  /**
   * Updates the virtual scroll state.
   *
   * Accepts partial updates which are merged with the current state.
   *
   * @param state - Partial virtual scroll state to merge
   */
  setVirtualScrollState(state: Partial<VirtualScrollState>): void {
    this._virtualScrollState = {
      ...this._virtualScrollState,
      ...state,
    };
  }
}
