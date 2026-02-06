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
  /** Total line count for line range calculations, or undefined if not known */
  lineCount: number | undefined;
  /** File content for preview (loaded on demand), or undefined if not loaded */
  content: string | undefined;
}

/**
 * Represents a markdown section extracted from a file.
 * Used for markdown section selection mode.
 */
export interface MarkdownSection {
  /** Section heading text (e.g., "## Installation") */
  heading: string;
  /** Heading level (1-6) */
  level: number;
  /** Start line number (1-indexed) */
  startLine: number;
  /** End line number (1-indexed, inclusive) */
  endLine: number;
  /** Estimated token count for this section */
  tokenCount: number;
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
  /** Maximum token budget for context (for showing warnings) */
  maxTokenBudget?: number;
  /** Callback for loading file content (for preview) */
  onLoadFileContent?: (filePath: string) => Promise<string>;
  /** Callback for parsing markdown sections from content */
  onParseMarkdownSections?: (content: string) => MarkdownSection[];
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
 * Token impact information for a potential file addition.
 * Shows the user what adding a file would cost before they add it.
 */
export interface TokenImpact {
  /** File path */
  filePath: string;
  /** Token count for full file */
  fullFileTokens: number;
  /** Token count if using current selection (sections/range) */
  selectedTokens: number;
  /** Percentage of remaining budget this would use */
  budgetPercentage: number;
  /** Whether adding this would exceed the budget */
  exceedsBudget: boolean;
}

/**
 * File preview state for on-hover preview.
 */
export interface FilePreviewState {
  /** File path being previewed */
  filePath: string;
  /** Preview content (first N lines or error message) */
  content: string | null;
  /** Whether content is still loading */
  loading: boolean;
  /** Error message if loading failed */
  error: string | null;
  /** Parsed markdown sections (for markdown files) */
  markdownSections: MarkdownSection[];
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
 * - Line range selection with picker UI
 * - Markdown section selection mode
 * - Token impact preview before adding files
 */
export class FileContextSelectorVM {
  private config: FileContextConfig;
  private _searchQuery: string = '';
  private _selectedFiles: Map<string, SelectedFileState> = new Map();
  private _expandedPreviews: Set<string> = new Set();
  private readonly tokenEstimationFactor: number;
  private readonly _maxTokenBudget: number | null;

  // Line range selection state (PRD line 316)
  private _lineRangeSelectionEnabled: boolean = false;
  private _activeLineRangePicker: string | null = null;

  // File preview state (PRD line 317)
  private _filePreviewCache: Map<string, FilePreviewState> = new Map();
  private _hoveredFile: string | null = null;

  // Markdown section mode state (PRD line 318)
  private _markdownSectionModeEnabled: boolean = false;
  private _parsedSections: Map<string, MarkdownSection[]> = new Map();

  /**
   * Creates a new FileContextSelectorVM instance.
   *
   * @param config - Configuration with available files and callbacks
   */
  constructor(config: FileContextConfig) {
    this.config = config;
    this.tokenEstimationFactor = config.tokenEstimationFactor ?? 4;
    this._maxTokenBudget = config.maxTokenBudget ?? null;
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

  // =========================================================================
  // Line Range Selection (PRD Line 316)
  // =========================================================================

  /**
   * Gets whether line range selection mode is enabled.
   * When enabled, users can select specific line ranges from files.
   */
  get lineRangeSelectionEnabled(): boolean {
    return this._lineRangeSelectionEnabled;
  }

  /**
   * Enables or disables line range selection mode.
   *
   * @param enabled - Whether to enable line range selection
   */
  setLineRangeSelectionEnabled(enabled: boolean): void {
    this._lineRangeSelectionEnabled = enabled;
    if (!enabled) {
      // Clear active picker when disabling
      this._activeLineRangePicker = null;
    }
  }

  /**
   * Gets the file path that currently has an active line range picker.
   * Returns null if no picker is active.
   */
  get activeLineRangePicker(): string | null {
    return this._activeLineRangePicker;
  }

  /**
   * Opens the line range picker for a specific file.
   *
   * @param filePath - Path of file to open picker for
   */
  openLineRangePicker(filePath: string): void {
    if (!this._lineRangeSelectionEnabled) {
      return;
    }
    this._activeLineRangePicker = filePath;
  }

  /**
   * Closes the currently active line range picker.
   */
  closeLineRangePicker(): void {
    this._activeLineRangePicker = null;
  }

  /**
   * Updates the line range for a selected file.
   * Convenience method that combines setInclusionMode with 'range'.
   *
   * @param filePath - Path of file to update
   * @param startLine - Start line (1-indexed)
   * @param endLine - End line (1-indexed)
   */
  setLineRange(filePath: string, startLine: number, endLine: number): void {
    if (startLine < 1 || endLine < startLine) {
      throw new Error(
        `Invalid line range: start=${startLine}, end=${endLine}. ` +
          `Start must be >= 1 and end must be >= start.`,
      );
    }
    this.setInclusionMode(filePath, 'range', undefined, { start: startLine, end: endLine });
  }

  /**
   * Gets the line count for a file, if available.
   *
   * @param filePath - Path of file
   * @returns Line count, or null if not available
   */
  getFileLineCount(filePath: string): number | null {
    const file = this.config.availableFiles.find(f => f.path === filePath);
    return file?.lineCount ?? null;
  }

  // =========================================================================
  // File Preview (PRD Line 317)
  // =========================================================================

  /**
   * Gets the currently hovered file path for preview.
   */
  get hoveredFile(): string | null {
    return this._hoveredFile;
  }

  /**
   * Sets the file being hovered for preview.
   * Triggers content loading if not already cached.
   *
   * @param filePath - Path of file being hovered, or null to clear
   */
  setHoveredFile(filePath: string | null): void {
    this._hoveredFile = filePath;
    if (filePath && !this._filePreviewCache.has(filePath)) {
      this.loadFilePreview(filePath);
    }
  }

  /**
   * Gets preview state for a specific file.
   *
   * @param filePath - Path of file
   * @returns Preview state, or null if not loaded
   */
  getFilePreview(filePath: string): FilePreviewState | null {
    return this._filePreviewCache.get(filePath) ?? null;
  }

  /**
   * Loads file preview content asynchronously.
   * Uses the onLoadFileContent callback from config.
   *
   * @param filePath - Path of file to load preview for
   */
  async loadFilePreview(filePath: string): Promise<void> {
    // Initialize loading state
    this._filePreviewCache.set(filePath, {
      filePath,
      content: null,
      loading: true,
      error: null,
      markdownSections: [],
    });

    try {
      // Check if file has content already
      const file = this.config.availableFiles.find(f => f.path === filePath);
      let content: string;

      if (file?.content) {
        content = file.content;
      } else if (this.config.onLoadFileContent) {
        content = await this.config.onLoadFileContent(filePath);
      } else {
        // No way to load content - set error
        this._filePreviewCache.set(filePath, {
          filePath,
          content: null,
          loading: false,
          error: 'File content loading not configured',
          markdownSections: [],
        });
        return;
      }

      // Parse markdown sections if applicable
      let markdownSections: MarkdownSection[] = [];
      if (this.isMarkdownFile(filePath) && this.config.onParseMarkdownSections) {
        markdownSections = this.config.onParseMarkdownSections(content);
      }

      // Update cache with loaded content
      this._filePreviewCache.set(filePath, {
        filePath,
        content,
        loading: false,
        error: null,
        markdownSections,
      });

      // Also cache parsed sections for section mode
      if (markdownSections.length > 0) {
        this._parsedSections.set(filePath, markdownSections);
      }
    } catch (error) {
      this._filePreviewCache.set(filePath, {
        filePath,
        content: null,
        loading: false,
        error: error instanceof Error ? error.message : 'Failed to load file',
        markdownSections: [],
      });
    }
  }

  /**
   * Clears the file preview cache.
   */
  clearPreviewCache(): void {
    this._filePreviewCache.clear();
  }

  /**
   * Checks if a file is a markdown file based on extension.
   *
   * @param filePath - Path of file to check
   * @returns True if file is markdown
   */
  private isMarkdownFile(filePath: string): boolean {
    const lower = filePath.toLowerCase();
    return lower.endsWith('.md') || lower.endsWith('.markdown') || lower.endsWith('.mdx');
  }

  // =========================================================================
  // Markdown Section Mode (PRD Line 318)
  // =========================================================================

  /**
   * Gets whether markdown section selection mode is enabled.
   * When enabled, markdown files can be selected by heading sections.
   */
  get markdownSectionModeEnabled(): boolean {
    return this._markdownSectionModeEnabled;
  }

  /**
   * Enables or disables markdown section selection mode.
   *
   * @param enabled - Whether to enable markdown section mode
   */
  setMarkdownSectionModeEnabled(enabled: boolean): void {
    this._markdownSectionModeEnabled = enabled;
  }

  /**
   * Gets parsed markdown sections for a file.
   *
   * @param filePath - Path of markdown file
   * @returns Array of parsed sections, or empty array if not parsed
   */
  getMarkdownSections(filePath: string): MarkdownSection[] {
    return this._parsedSections.get(filePath) ?? [];
  }

  /**
   * Selects specific markdown sections for a file.
   * File must already be selected and be a markdown file.
   *
   * @param filePath - Path of markdown file
   * @param sectionHeadings - Array of section headings to include
   */
  selectMarkdownSections(filePath: string, sectionHeadings: string[]): void {
    if (!this._selectedFiles.has(filePath)) {
      return;
    }
    if (!this.isMarkdownFile(filePath)) {
      return;
    }
    this.setInclusionMode(filePath, 'sections', sectionHeadings);
  }

  /**
   * Toggles a markdown section selection for a file.
   *
   * @param filePath - Path of markdown file
   * @param sectionHeading - Section heading to toggle
   */
  toggleMarkdownSection(filePath: string, sectionHeading: string): void {
    const state = this._selectedFiles.get(filePath);
    if (!state) {
      return;
    }

    const currentSections = state.strategy.sections ?? [];
    const isSelected = currentSections.includes(sectionHeading);

    if (isSelected) {
      // Remove section
      const newSections = currentSections.filter(s => s !== sectionHeading);
      if (newSections.length === 0) {
        // No sections left - switch to full mode
        this.setInclusionMode(filePath, 'full');
      } else {
        this.setInclusionMode(filePath, 'sections', newSections);
      }
    } else {
      // Add section
      const newSections = [...currentSections, sectionHeading];
      this.setInclusionMode(filePath, 'sections', newSections);
    }
  }

  /**
   * Checks if a specific markdown section is selected for a file.
   *
   * @param filePath - Path of file
   * @param sectionHeading - Section heading to check
   * @returns True if section is selected
   */
  isMarkdownSectionSelected(filePath: string, sectionHeading: string): boolean {
    const state = this._selectedFiles.get(filePath);
    if (!state || state.strategy.mode !== 'sections') {
      return false;
    }
    return state.strategy.sections?.includes(sectionHeading) ?? false;
  }

  // =========================================================================
  // Token Impact (PRD Line 319)
  // =========================================================================

  /**
   * Gets the maximum token budget, if set.
   */
  get maxTokenBudget(): number | null {
    return this._maxTokenBudget;
  }

  /**
   * Gets remaining token budget after current selections.
   * Returns null if no budget is set.
   */
  get remainingTokenBudget(): number | null {
    if (this._maxTokenBudget === null) {
      return null;
    }
    return Math.max(0, this._maxTokenBudget - this.totalTokens);
  }

  /**
   * Calculates the token impact of adding a file before actually adding it.
   * This shows users what adding the file would cost.
   *
   * @param filePath - Path of file to check impact for
   * @returns Token impact information
   */
  calculateTokenImpact(filePath: string): TokenImpact {
    const file = this.config.availableFiles.find(f => f.path === filePath);
    if (!file) {
      return {
        filePath,
        fullFileTokens: 0,
        selectedTokens: 0,
        budgetPercentage: 0,
        exceedsBudget: false,
      };
    }

    const fullFileTokens = Math.floor(file.sizeBytes / this.tokenEstimationFactor);

    // Check if file is already selected with a strategy
    const state = this._selectedFiles.get(filePath);
    let selectedTokens = fullFileTokens;

    if (state && state.strategy.mode === 'range' && state.strategy.lineRange) {
      // Estimate tokens for line range
      const lineRange = state.strategy.lineRange;
      const lineCount = file.lineCount ?? 100; // Default assumption
      const rangeRatio = (lineRange.end - lineRange.start + 1) / lineCount;
      selectedTokens = Math.floor(fullFileTokens * rangeRatio);
    } else if (
      state &&
      state.strategy.mode === 'sections' &&
      state.strategy.sections &&
      state.strategy.sections.length > 0
    ) {
      // Sum tokens for selected sections
      const sections = this._parsedSections.get(filePath) ?? [];
      selectedTokens = sections
        .filter(s => state.strategy.sections?.includes(s.heading))
        .reduce((sum, s) => sum + s.tokenCount, 0);
    }

    // Calculate budget percentage
    let budgetPercentage = 0;
    let exceedsBudget = false;
    if (this._maxTokenBudget !== null && this._maxTokenBudget > 0) {
      const remaining = this.remainingTokenBudget ?? 0;
      budgetPercentage = (selectedTokens / this._maxTokenBudget) * 100;
      exceedsBudget = selectedTokens > remaining;
    }

    return {
      filePath,
      fullFileTokens,
      selectedTokens,
      budgetPercentage,
      exceedsBudget,
    };
  }

  /**
   * Calculates token impact for multiple files at once.
   *
   * @param filePaths - Array of file paths to check
   * @returns Map of file paths to their token impacts
   */
  calculateBatchTokenImpact(filePaths: string[]): Map<string, TokenImpact> {
    const impacts = new Map<string, TokenImpact>();
    for (const filePath of filePaths) {
      impacts.set(filePath, this.calculateTokenImpact(filePath));
    }
    return impacts;
  }

  /**
   * Checks if adding a file would exceed the token budget.
   *
   * @param filePath - Path of file to check
   * @returns True if adding would exceed budget, false otherwise
   */
  wouldExceedBudget(filePath: string): boolean {
    return this.calculateTokenImpact(filePath).exceedsBudget;
  }

  // =========================================================================
  // Fuzzy Search Enhancement
  // =========================================================================

  /**
   * Performs fuzzy search across file paths.
   * Matches characters in order but not necessarily consecutive.
   * Returns a score indicating match quality.
   *
   * @param query - Search query
   * @param filePath - File path to match against
   * @returns Score (higher is better match), or -1 if no match
   */
  private fuzzyMatch(query: string, filePath: string): number {
    const lowerQuery = query.toLowerCase();
    const lowerPath = filePath.toLowerCase();

    // Path depth penalty: shorter paths (fewer directories) are preferred
    // This is a small penalty (0-10) to act as a tiebreaker
    const pathDepth = filePath.split('/').length;
    const pathDepthPenalty = Math.min(pathDepth, 10);

    // Simple substring match for basic case
    if (lowerPath.includes(lowerQuery)) {
      // Boost exact matches
      if (lowerPath === lowerQuery) {
        return 1000;
      }
      // Boost filename matches over directory matches
      const filename = lowerPath.split('/').pop() ?? lowerPath;
      if (filename.includes(lowerQuery)) {
        // Penalize longer paths slightly to prefer root-level files
        return 500 + (100 - Math.abs(filename.length - lowerQuery.length)) - pathDepthPenalty;
      }
      return 100 - pathDepthPenalty;
    }

    // Fuzzy matching - characters must appear in order
    let queryIndex = 0;
    let score = 0;
    let consecutiveMatches = 0;

    for (let i = 0; i < lowerPath.length && queryIndex < lowerQuery.length; i++) {
      if (lowerPath[i] === lowerQuery[queryIndex]) {
        queryIndex++;
        consecutiveMatches++;
        score += consecutiveMatches; // Bonus for consecutive matches
      } else {
        consecutiveMatches = 0;
      }
    }

    // All query characters must be matched
    if (queryIndex === lowerQuery.length) {
      return score;
    }

    return -1; // No match
  }

  /**
   * Gets filtered file list with fuzzy matching and scoring.
   * Files are sorted by match score (best matches first).
   *
   * @returns Array of file entries sorted by fuzzy match score
   */
  get fuzzyFilteredFiles(): FileEntry[] {
    if (this._searchQuery === '') {
      return this.config.availableFiles;
    }

    const scoredFiles = this.config.availableFiles
      .map(file => ({
        file,
        score: this.fuzzyMatch(this._searchQuery, file.path),
      }))
      .filter(item => item.score >= 0)
      .sort((a, b) => b.score - a.score);

    return scoredFiles.map(item => item.file);
  }
}
