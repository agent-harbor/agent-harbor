/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Modified Files Panel ViewModel
 *
 * Pure presentation ViewModel for displaying and managing modified files in a task.
 * Manages filtering by name/path, filtering by status, sorting, and file selection
 * with keyboard navigation support.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no async operations.
 * All logic (filtering, sorting, selection, navigation) is synchronous state
 * management. Can be tested entirely without browser or TestClock.
 *
 * **Usage**:
 * ```typescript
 * const vm = new ModifiedFilesVM({
 *   files: [
 *     { id: 'f1', path: 'src/main.ts', status: 'modified', linesAdded: 10, linesRemoved: 5 },
 *     { id: 'f2', path: 'src/utils.ts', status: 'added', linesAdded: 50, linesRemoved: 0 },
 *   ],
 *   initialFilter: '',
 *   initialStatusFilter: 'all',
 *   initialSortOrder: 'alphabetical',
 * });
 *
 * vm.setFilterQuery('main');          // Filter by path
 * vm.setStatusFilter('modified');     // Show only modified files
 * vm.setSortOrder('lines-changed');   // Sort by lines changed
 * vm.selectFile('f1');                // Select a file
 * vm.selectNextFile();                // Keyboard navigation
 * ```
 */

// =============================================================================
// Types
// =============================================================================

/**
 * File modification status.
 * - added: File was created
 * - modified: File was changed
 * - deleted: File was removed
 * - renamed: File was moved/renamed
 */
export type FileStatus = 'added' | 'modified' | 'deleted' | 'renamed';

/**
 * Status filter options.
 * - all: Show all files regardless of status
 * - added/modified/deleted/renamed: Show only files with that specific status
 */
export type StatusFilter = 'all' | FileStatus;

/**
 * Sort order options for the file list.
 * - alphabetical: Sort by file path (A-Z)
 * - status: Sort by status (added, modified, deleted, renamed)
 * - lines-changed: Sort by total lines changed (descending)
 */
export type SortOrder = 'alphabetical' | 'status' | 'lines-changed';

/**
 * A modified file entry with status and line change information.
 */
export interface ModifiedFileEntry {
  /** Unique identifier for the file */
  id: string;
  /** Current file path */
  path: string;
  /** Modification status */
  status: FileStatus;
  /** Number of lines added */
  linesAdded: number;
  /** Number of lines removed */
  linesRemoved: number;
  /** Previous file path (for renames) */
  oldPath?: string;
}

/**
 * Configuration for the ModifiedFilesVM.
 */
export interface ModifiedFilesConfig {
  /** List of modified files */
  files: ModifiedFileEntry[];
  /** Initial search query (default: '') */
  initialFilter?: string;
  /** Initial status filter (default: 'all') */
  initialStatusFilter?: StatusFilter;
  /** Initial sort order (default: 'alphabetical') */
  initialSortOrder?: SortOrder;
}

// =============================================================================
// Constants
// =============================================================================

/**
 * Status sort order for sorting by status.
 * Files are sorted in this order: added -> modified -> deleted -> renamed
 */
const STATUS_SORT_ORDER: Record<FileStatus, number> = {
  added: 0,
  modified: 1,
  deleted: 2,
  renamed: 3,
};

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for the Modified Files Panel component.
 *
 * Manages state for displaying and interacting with modified files:
 * - Text search filtering (case-insensitive, matches path)
 * - Status filtering (all, added, modified, deleted, renamed)
 * - Sorting (alphabetical, by status, by lines changed)
 * - File selection with keyboard navigation
 * - Computed statistics (counts, totals)
 *
 * This class is framework-agnostic and can be tested as a plain TypeScript
 * class without any DOM, SolidJS, or browser APIs.
 */
export class ModifiedFilesVM {
  private _files: ModifiedFileEntry[];
  private _filterQuery: string;
  private _statusFilter: StatusFilter;
  private _sortOrder: SortOrder;
  private _selectedFileId: string | null = null;

  /**
   * Creates a new ModifiedFilesVM instance.
   *
   * @param config - Configuration with files and optional initial state
   */
  constructor(config: ModifiedFilesConfig) {
    this._files = config.files;
    this._filterQuery = config.initialFilter ?? '';
    this._statusFilter = config.initialStatusFilter ?? 'all';
    this._sortOrder = config.initialSortOrder ?? 'alphabetical';
  }

  // ---------------------------------------------------------------------------
  // File list accessors
  // ---------------------------------------------------------------------------

  /**
   * Gets all files in the list (unfiltered).
   */
  get files(): ModifiedFileEntry[] {
    return this._files;
  }

  /**
   * Gets whether there are any files.
   */
  get hasFiles(): boolean {
    return this._files.length > 0;
  }

  /**
   * Gets the total number of files (unfiltered).
   */
  get fileCount(): number {
    return this._files.length;
  }

  // ---------------------------------------------------------------------------
  // Filter state
  // ---------------------------------------------------------------------------

  /**
   * Gets the current search query.
   */
  get filterQuery(): string {
    return this._filterQuery;
  }

  /**
   * Gets the current status filter.
   */
  get statusFilter(): StatusFilter {
    return this._statusFilter;
  }

  /**
   * Gets the current sort order.
   */
  get sortOrder(): SortOrder {
    return this._sortOrder;
  }

  /**
   * Sets the search query for filtering files by path.
   *
   * @param query - Search query (case-insensitive, partial matching)
   */
  setFilterQuery(query: string): void {
    this._filterQuery = query;
  }

  /**
   * Sets the status filter.
   *
   * @param filter - Status filter value
   */
  setStatusFilter(filter: StatusFilter): void {
    this._statusFilter = filter;
  }

  /**
   * Sets the sort order.
   *
   * @param order - Sort order value
   */
  setSortOrder(order: SortOrder): void {
    this._sortOrder = order;
  }

  /**
   * Clears the search query (sets to empty string).
   */
  clearFilter(): void {
    this._filterQuery = '';
  }

  /**
   * Resets all filters to their default values.
   * - filterQuery: ''
   * - statusFilter: 'all'
   * - sortOrder: 'alphabetical'
   */
  resetFilters(): void {
    this._filterQuery = '';
    this._statusFilter = 'all';
    this._sortOrder = 'alphabetical';
  }

  // ---------------------------------------------------------------------------
  // Filtered and sorted files
  // ---------------------------------------------------------------------------

  /**
   * Gets the filtered and sorted list of files.
   *
   * Applies:
   * 1. Text filter (case-insensitive path matching)
   * 2. Status filter
   * 3. Sort order
   */
  get filteredFiles(): ModifiedFileEntry[] {
    let result = this._files;

    // Apply text filter
    if (this._filterQuery !== '') {
      const lowerQuery = this._filterQuery.toLowerCase();
      result = result.filter(file => file.path.toLowerCase().includes(lowerQuery));
    }

    // Apply status filter
    if (this._statusFilter !== 'all') {
      result = result.filter(file => file.status === this._statusFilter);
    }

    // Apply sort order
    result = [...result].sort((a, b) => {
      switch (this._sortOrder) {
        case 'alphabetical':
          return a.path.localeCompare(b.path);
        case 'status':
          return STATUS_SORT_ORDER[a.status] - STATUS_SORT_ORDER[b.status];
        case 'lines-changed': {
          const aTotal = a.linesAdded + a.linesRemoved;
          const bTotal = b.linesAdded + b.linesRemoved;
          // Descending order (most changes first)
          return bTotal - aTotal;
        }
        default:
          return 0;
      }
    });

    return result;
  }

  /**
   * Gets the count of filtered files.
   */
  get filteredCount(): number {
    return this.filteredFiles.length;
  }

  // ---------------------------------------------------------------------------
  // Selection
  // ---------------------------------------------------------------------------

  /**
   * Gets the currently selected file ID.
   */
  get selectedFileId(): string | null {
    return this._selectedFileId;
  }

  /**
   * Gets the currently selected file object.
   * Returns null if no file is selected or if the selected file is not found.
   */
  get selectedFile(): ModifiedFileEntry | null {
    if (this._selectedFileId === null) {
      return null;
    }
    return this._files.find(f => f.id === this._selectedFileId) ?? null;
  }

  /**
   * Selects a file by ID.
   *
   * @param fileId - ID of the file to select, or null to clear selection
   */
  selectFile(fileId: string | null): void {
    this._selectedFileId = fileId;
  }

  /**
   * Selects a file by path.
   *
   * If no file with the given path exists, selection is unchanged.
   *
   * @param path - Path of the file to select
   */
  selectFileByPath(path: string): void {
    const file = this._files.find(f => f.path === path);
    if (file) {
      this._selectedFileId = file.id;
    }
  }

  /**
   * Selects the next file in the filtered list.
   *
   * If no file is selected, selects the first file.
   * Wraps around to the first file when at the end.
   */
  selectNextFile(): void {
    const filtered = this.filteredFiles;
    if (filtered.length === 0) {
      return;
    }

    if (this._selectedFileId === null) {
      // No selection, select first
      this._selectedFileId = filtered[0]!.id;
      return;
    }

    const currentIndex = filtered.findIndex(f => f.id === this._selectedFileId);
    if (currentIndex === -1) {
      // Selected file not in filtered list, select first
      this._selectedFileId = filtered[0]!.id;
      return;
    }

    // Move to next, wrapping to first
    const nextIndex = (currentIndex + 1) % filtered.length;
    this._selectedFileId = filtered[nextIndex]!.id;
  }

  /**
   * Selects the previous file in the filtered list.
   *
   * If no file is selected, selects the last file.
   * Wraps around to the last file when at the start.
   */
  selectPrevFile(): void {
    const filtered = this.filteredFiles;
    if (filtered.length === 0) {
      return;
    }

    if (this._selectedFileId === null) {
      // No selection, select last
      this._selectedFileId = filtered[filtered.length - 1]!.id;
      return;
    }

    const currentIndex = filtered.findIndex(f => f.id === this._selectedFileId);
    if (currentIndex === -1) {
      // Selected file not in filtered list, select last
      this._selectedFileId = filtered[filtered.length - 1]!.id;
      return;
    }

    // Move to previous, wrapping to last
    const prevIndex = (currentIndex - 1 + filtered.length) % filtered.length;
    this._selectedFileId = filtered[prevIndex]!.id;
  }

  // ---------------------------------------------------------------------------
  // Statistics
  // ---------------------------------------------------------------------------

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

  /**
   * Gets the count of files with 'added' status.
   */
  get addedCount(): number {
    return this._files.filter(f => f.status === 'added').length;
  }

  /**
   * Gets the count of files with 'modified' status.
   */
  get modifiedCount(): number {
    return this._files.filter(f => f.status === 'modified').length;
  }

  /**
   * Gets the count of files with 'deleted' status.
   */
  get deletedCount(): number {
    return this._files.filter(f => f.status === 'deleted').length;
  }

  /**
   * Gets the count of files with 'renamed' status.
   */
  get renamedCount(): number {
    return this._files.filter(f => f.status === 'renamed').length;
  }

  // ---------------------------------------------------------------------------
  // Helper methods
  // ---------------------------------------------------------------------------

  /**
   * Finds a file by ID.
   *
   * @param id - ID of the file to find
   * @returns The file entry, or undefined if not found
   */
  getFileById(id: string): ModifiedFileEntry | undefined {
    return this._files.find(f => f.id === id);
  }

  /**
   * Finds a file by path.
   *
   * @param path - Path of the file to find
   * @returns The file entry, or undefined if not found
   */
  getFileByPath(path: string): ModifiedFileEntry | undefined {
    return this._files.find(f => f.path === path);
  }

  // ---------------------------------------------------------------------------
  // File updates
  // ---------------------------------------------------------------------------

  /**
   * Updates the file list.
   *
   * If the currently selected file no longer exists in the new list,
   * the selection is cleared.
   *
   * @param files - New list of modified files
   */
  updateFiles(files: ModifiedFileEntry[]): void {
    this._files = files;

    // Clear selection if selected file no longer exists
    if (this._selectedFileId !== null) {
      const stillExists = files.some(f => f.id === this._selectedFileId);
      if (!stillExists) {
        this._selectedFileId = null;
      }
    }
  }
}
