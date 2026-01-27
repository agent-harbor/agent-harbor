/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M17: File Context Selector ViewModel
 *
 * Pure presentation ViewModel for selecting files to include in chat context.
 * Manages fuzzy search filtering, token counting, batch directory selection,
 * and inclusion mode switching (full file, sections, line ranges).
 *
 * **Architecture Pattern**: This is a pure ViewModel with no async operations.
 * All logic (fuzzy search, token counting, batch operations, inclusion mode) is
 * synchronous state management. Can be tested entirely without browser or TestClock.
 *
 * **Usage**:
 * ```typescript
 * const selector = new FileContextSelectorVM({
 *   availableFiles: [
 *     { path: 'src/main.ts', sizeBytes: 1000 },
 *     { path: 'README.md', sizeBytes: 2000 },
 *   ],
 *   onSelectionChange: (selectedPaths) => updateContext(selectedPaths),
 *   tokenEstimationFactor: 4, // 1 token ≈ 4 bytes
 * });
 *
 * selector.updateSearchQuery('main'); // Filter files
 * selector.toggleFile('src/main.ts'); // Select file
 * selector.setInclusionMode('src/main.ts', 'range', undefined, { start: 10, end: 50 });
 * selector.totalTokens; // Get estimated token count
 * ```
 */

/**
 * Represents a file available for selection.
 */
export interface FileEntry {
  /** Full file path (relative to workspace root) */
  path: string;
  /** File size in bytes (for token estimation) */
  sizeBytes: number;
}

/**
 * Configuration for the file context selector.
 */
export interface FileContextConfig {
  /** List of available files in the workspace */
  availableFiles: FileEntry[];
  /** Callback when selection changes */
  onSelectionChange: (selectedPaths: string[]) => void;
  /** Estimation factor for tokens (bytes per token, default: 4) */
  tokenEstimationFactor?: number;
}

/**
 * Inclusion mode for how file content should be included.
 * - full: Include entire file
 * - sections: Include specific markdown sections (headings and nested content)
 * - range: Include specific line range
 */
export type InclusionMode = 'full' | 'sections' | 'range';

/**
 * Line range specification.
 */
export interface LineRange {
  /** Start line number (1-indexed, inclusive) */
  start: number;
  /** End line number (1-indexed, inclusive) */
  end: number;
}

/**
 * Strategy for including file content in context.
 */
export interface InclusionStrategy {
  /** Inclusion mode */
  mode: InclusionMode;
  /** Selected sections (for 'sections' mode) */
  sections?: string[];
  /** Line range (for 'range' mode) */
  lineRange?: LineRange;
}

/**
 * Internal state for a selected file.
 */
interface SelectedFileState {
  /** File entry */
  file: FileEntry;
  /** Inclusion strategy */
  strategy: InclusionStrategy;
}

/**
 * ViewModel for File Context Selector.
 *
 * Manages state for selecting files to include in chat context:
 * - Fuzzy search filtering (case-insensitive)
 * - Token count calculation for selected files
 * - Batch directory selection
 * - Inclusion mode switching (full/sections/range)
 * - File preview state expansion
 */
export class FileContextSelectorVM {
  private config: FileContextConfig;
  private _searchQuery: string = '';
  private _selectedFiles: Map<string, SelectedFileState> = new Map();
  private _expandedPreviews: Set<string> = new Set();
  private readonly tokenEstimationFactor: number;

  /**
   * Creates a new FileContextSelectorVM instance.
   *
   * @param config - Configuration with available files and callbacks
   */
  constructor(config: FileContextConfig) {
    this.config = config;
    this.tokenEstimationFactor = config.tokenEstimationFactor ?? 4;
  }

  /**
   * Updates search query and filters available files.
   *
   * @param query - Search query (case-insensitive, partial matching)
   */
  updateSearchQuery(query: string): void {
    this._searchQuery = query.trim();
  }

  /**
   * Gets current search query.
   */
  get searchQuery(): string {
    return this._searchQuery;
  }

  /**
   * Gets filtered file list based on current search query.
   *
   * Performs case-insensitive substring matching across file paths.
   * Empty query returns all files.
   */
  get filteredFiles(): FileEntry[] {
    if (this._searchQuery === '') {
      return this.config.availableFiles;
    }

    const lowerQuery = this._searchQuery.toLowerCase();
    return this.config.availableFiles.filter(file => file.path.toLowerCase().includes(lowerQuery));
  }

  /**
   * Toggles file selection (select if not selected, deselect if selected).
   *
   * Default inclusion mode is 'full' for newly selected files.
   *
   * @param filePath - Path of file to toggle
   */
  toggleFile(filePath: string): void {
    const file = this.config.availableFiles.find(f => f.path === filePath);
    if (!file) {
      // File not found in available files - no-op
      return;
    }

    if (this._selectedFiles.has(filePath)) {
      // Deselect file
      this._selectedFiles.delete(filePath);
    } else {
      // Select file with default 'full' inclusion mode
      this._selectedFiles.set(filePath, {
        file,
        strategy: { mode: 'full' },
      });
    }

    this.notifySelectionChange();
  }

  /**
   * Checks if a file is currently selected.
   *
   * @param filePath - Path of file to check
   * @returns True if file is selected, false otherwise
   */
  isFileSelected(filePath: string): boolean {
    return this._selectedFiles.has(filePath);
  }

  /**
   * Gets array of currently selected files.
   */
  get selectedFiles(): FileEntry[] {
    return Array.from(this._selectedFiles.values()).map(state => state.file);
  }

  /**
   * Selects all files in a directory (batch operation).
   *
   * Matches files whose path starts with the directory prefix.
   *
   * @param directoryPath - Directory path (e.g., "src/components")
   */
  selectDirectory(directoryPath: string): void {
    const normalizedDir = directoryPath.endsWith('/') ? directoryPath : directoryPath + '/';

    const filesInDir = this.config.availableFiles.filter(file =>
      file.path.startsWith(normalizedDir),
    );

    filesInDir.forEach(file => {
      if (!this._selectedFiles.has(file.path)) {
        this._selectedFiles.set(file.path, {
          file,
          strategy: { mode: 'full' },
        });
      }
    });

    if (filesInDir.length > 0) {
      this.notifySelectionChange();
    }
  }

  /**
   * Deselects all files in a directory (batch operation).
   *
   * @param directoryPath - Directory path
   */
  deselectDirectory(directoryPath: string): void {
    const normalizedDir = directoryPath.endsWith('/') ? directoryPath : directoryPath + '/';

    const filesInDir = Array.from(this._selectedFiles.keys()).filter(path =>
      path.startsWith(normalizedDir),
    );

    filesInDir.forEach(path => {
      this._selectedFiles.delete(path);
    });

    if (filesInDir.length > 0) {
      this.notifySelectionChange();
    }
  }

  /**
   * Clears all file selections.
   */
  clearSelection(): void {
    this._selectedFiles.clear();
    this.notifySelectionChange();
  }

  /**
   * Sets inclusion mode for a selected file.
   *
   * No-op if file is not selected. Throws error for invalid mode.
   *
   * @param filePath - Path of file to update
   * @param mode - Inclusion mode
   * @param sections - Selected sections (for 'sections' mode)
   * @param lineRange - Line range (for 'range' mode)
   */
  setInclusionMode(
    filePath: string,
    mode: InclusionMode,
    sections?: string[],
    lineRange?: LineRange,
  ): void {
    const validModes: InclusionMode[] = ['full', 'sections', 'range'];
    if (!validModes.includes(mode)) {
      throw new Error(`Invalid inclusion mode: ${mode}`);
    }

    const state = this._selectedFiles.get(filePath);
    if (!state) {
      // File not selected - no-op
      return;
    }

    // Update inclusion strategy
    const strategy: InclusionStrategy = { mode };

    if (mode === 'sections' && sections) {
      strategy.sections = sections;
    }

    if (mode === 'range' && lineRange) {
      strategy.lineRange = lineRange;
    }

    state.strategy = strategy;
    this._selectedFiles.set(filePath, state);
  }

  /**
   * Gets inclusion mode for a selected file.
   *
   * @param filePath - Path of file
   * @returns Inclusion mode, or undefined if file not selected
   */
  getInclusionMode(filePath: string): InclusionMode | undefined {
    return this._selectedFiles.get(filePath)?.strategy.mode;
  }

  /**
   * Gets full inclusion strategy for a selected file.
   *
   * @param filePath - Path of file
   * @returns Inclusion strategy, or undefined if file not selected
   */
  getInclusionStrategy(filePath: string): InclusionStrategy | undefined {
    return this._selectedFiles.get(filePath)?.strategy;
  }

  /**
   * Toggles preview expansion for a file.
   *
   * Preview expansion shows file content before selection.
   *
   * @param filePath - Path of file to toggle preview
   */
  togglePreview(filePath: string): void {
    if (this._expandedPreviews.has(filePath)) {
      this._expandedPreviews.delete(filePath);
    } else {
      this._expandedPreviews.add(filePath);
    }
  }

  /**
   * Checks if preview is expanded for a file.
   *
   * @param filePath - Path of file
   * @returns True if preview expanded, false otherwise
   */
  isPreviewExpanded(filePath: string): boolean {
    return this._expandedPreviews.has(filePath);
  }

  /**
   * Gets array of files with expanded previews.
   */
  get expandedPreviews(): string[] {
    return Array.from(this._expandedPreviews);
  }

  /**
   * Collapses all file previews.
   */
  collapseAllPreviews(): void {
    this._expandedPreviews.clear();
  }

  /**
   * Calculates estimated token count for a single file.
   *
   * Uses simple byte-to-token estimation (default: 1 token ≈ 4 bytes).
   * More accurate token counting would require actual tokenization.
   *
   * @param filePath - Path of file
   * @returns Estimated token count, or 0 if file not found
   */
  getFileTokens(filePath: string): number {
    const state = this._selectedFiles.get(filePath);
    if (!state) {
      return 0;
    }

    return Math.floor(state.file.sizeBytes / this.tokenEstimationFactor);
  }

  /**
   * Calculates total estimated token count for all selected files.
   *
   * Sum of individual file token counts.
   */
  get totalTokens(): number {
    let total = 0;
    for (const state of this._selectedFiles.values()) {
      total += Math.floor(state.file.sizeBytes / this.tokenEstimationFactor);
    }
    return total;
  }

  /**
   * Notifies callback of selection change.
   */
  private notifySelectionChange(): void {
    const selectedPaths = Array.from(this._selectedFiles.keys());
    this.config.onSelectionChange(selectedPaths);
  }
}
