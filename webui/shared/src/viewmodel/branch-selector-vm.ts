/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M-MVVM-2: Branch Selector ViewModel
 *
 * Pure presentation ViewModel for selecting a Git branch within a repository.
 * Manages branch list fetching, fuzzy search filtering, branch existence validation,
 * per-repository caching, and default branch detection (main/master).
 *
 * **Architecture Pattern**: This is a pure ViewModel with no framework dependencies.
 * All logic (fuzzy search, validation state, cache management) is synchronous state
 * management. The actual branch fetching and validation workflows are expected to be
 * driven externally (e.g., by a Connected wrapper), with results passed back into
 * the ViewModel.
 *
 * **Usage**:
 * ```typescript
 * const selector = new BranchSelectorVM({
 *   repositoryUrl: 'https://github.com/org/repo.git',
 *   onSelectionChange: (branch) => updateDraft(branch),
 *   onBranchesRequest: (repoUrl) => fetchBranches(repoUrl),
 *   onValidationRequest: (branch, repoUrl) => checkBranchExists(branch, repoUrl),
 * });
 *
 * selector.setBranches(['main', 'develop', 'feature/auth']); // After fetch completes
 * selector.updateFilterQuery('feat');                         // Filter branches
 * selector.selectBranch('feature/auth');                      // Select a branch
 * selector.setValidationState('validating');                  // While checking existence
 * selector.setValidationState('valid');                       // After successful check
 * ```
 */

import { format, t } from '../l10n';

/** The message shown when the branch list could not be fetched (two call sites). */
const failedToLoadBranches = () => format(t`Failed to load branches`);

// =============================================================================
// Types and Interfaces
// =============================================================================

/**
 * Loading state for branch list fetching.
 *
 * - idle: No fetch in progress, branches may or may not be loaded
 * - loading: Fetching branches from repository
 * - loaded: Branches successfully fetched and available
 * - error: Fetch failed with an error
 */
export type BranchLoadingState = 'idle' | 'loading' | 'loaded' | 'error';

/**
 * Validation state for branch existence check.
 *
 * - idle: No validation in progress or needed
 * - validating: Checking if branch exists in repository
 * - valid: Branch exists and is accessible
 * - invalid: Branch does not exist or is inaccessible
 */
export type BranchValidationState = 'idle' | 'validating' | 'valid' | 'invalid';

/**
 * Configuration for the branch selector ViewModel.
 */
export interface BranchSelectorConfig {
  /** Repository URL to fetch branches from (can be null initially) */
  repositoryUrl: string | null;
  /** Initial branches list (optional, e.g., from cache) */
  initialBranches?: string[];
  /** Callback when selection changes */
  onSelectionChange: (branch: string | null) => void;
  /** Callback to request branch list fetch from repository */
  onBranchesRequest?: (repositoryUrl: string) => void;
  /** Callback to request branch existence validation */
  onValidationRequest?: (branch: string, repositoryUrl: string) => void;
}

// =============================================================================
// Pure Helper Functions (exported for unit testing)
// =============================================================================

/**
 * Performs case-insensitive fuzzy matching on a branch name.
 *
 * Matches if the query is a substring of the branch name (case-insensitive).
 * This provides a simple but effective fuzzy search for branch filtering.
 *
 * @param branchName - Branch name to match against
 * @param query - Search query (case-insensitive)
 * @returns True if branch name matches the query
 */
export function matchesBranchQuery(branchName: string, query: string): boolean {
  if (query === '') {
    return true;
  }

  const lowerQuery = query.toLowerCase();
  const lowerBranch = branchName.toLowerCase();

  return lowerBranch.includes(lowerQuery);
}

/**
 * Detects the default branch from a list of branches.
 *
 * Looks for common default branch names in order of preference:
 * 1. 'main' - Modern Git default
 * 2. 'master' - Legacy Git default
 * 3. 'develop' - Common development branch
 * 4. First branch in the list (fallback)
 *
 * @param branches - List of branch names
 * @returns Detected default branch name, or null if list is empty
 */
export function detectDefaultBranch(branches: string[]): string | null {
  if (branches.length === 0) {
    return null;
  }

  // Common default branch names in order of preference
  const defaultBranchCandidates = ['main', 'master', 'develop'];

  for (const candidate of defaultBranchCandidates) {
    // Case-insensitive match for flexibility
    const match = branches.find(b => b.toLowerCase() === candidate.toLowerCase());
    if (match) {
      return match;
    }
  }

  // Fallback to first branch
  return branches[0] ?? null;
}

/**
 * Sorts branches with the default branch first, then alphabetically.
 *
 * This provides a user-friendly ordering where the most commonly used
 * branch (main/master) appears at the top.
 *
 * @param branches - List of branch names
 * @param defaultBranch - Default branch to prioritize (if present)
 * @returns Sorted branch list
 */
export function sortBranchesWithDefaultFirst(
  branches: string[],
  defaultBranch: string | null,
): string[] {
  if (branches.length === 0) {
    return [];
  }

  // Create a copy to avoid mutating the input
  const sorted = [...branches].sort((a, b) => a.localeCompare(b));

  if (defaultBranch) {
    const defaultIndex = sorted.findIndex(b => b.toLowerCase() === defaultBranch.toLowerCase());
    if (defaultIndex > 0) {
      // Move default branch to the front
      const [removed] = sorted.splice(defaultIndex, 1);
      if (removed) {
        sorted.unshift(removed);
      }
    }
  }

  return sorted;
}

/**
 * Validates that a branch name follows Git naming conventions.
 *
 * Git branch names have specific rules:
 * - Cannot start or end with a slash
 * - Cannot contain consecutive slashes
 * - Cannot contain certain special characters
 * - Cannot be empty
 *
 * @see https://git-scm.com/docs/git-check-ref-format
 *
 * @param branchName - Branch name to validate
 * @returns True if the branch name is valid according to Git conventions
 */
export function isValidBranchName(branchName: string): boolean {
  if (!branchName || branchName.trim() === '') {
    return false;
  }

  // Cannot start or end with slash, dot, or contain consecutive slashes/dots
  if (/^[./]|[./]$|\/\/|\.\./.test(branchName)) {
    return false;
  }

  // Cannot contain certain special characters (space, tilde, caret, colon, etc.)
  if (/[\s~^:?*[\]\\@{]/.test(branchName)) {
    return false;
  }

  // Cannot contain control characters (ASCII 0-31 and 127)
  // Using character code check to avoid lint warning about control characters in regex
  for (const char of branchName) {
    const code = char.charCodeAt(0);
    if (code <= 0x1f || code === 0x7f) {
      return false;
    }
  }

  // Cannot end with .lock
  if (/\.lock$/i.test(branchName)) {
    return false;
  }

  return true;
}

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for Branch Selector.
 *
 * Manages state for selecting a Git branch within a repository:
 * - Branch list fetching with loading states
 * - Fuzzy search filtering (case-insensitive)
 * - Branch selection with validation workflow
 * - Per-repository branch caching
 * - Default branch detection (main/master/develop)
 * - Validation state management
 *
 * This ViewModel exposes semantic state (enums, booleans) rather than
 * presentation values. The View layer handles mapping to colors, CSS classes,
 * and icons.
 */
export class BranchSelectorVM {
  private config: BranchSelectorConfig;
  private _branches: string[] = [];
  private _filterQuery: string = '';
  private _selectedBranch: string | null = null;
  private _loadingState: BranchLoadingState = 'idle';
  private _loadingError: string | null = null;
  private _validationState: BranchValidationState = 'idle';
  private _validationError: string | null = null;
  private _defaultBranch: string | null = null;

  /**
   * Per-repository branch cache.
   *
   * Maps repository URL to cached branch list. This avoids redundant
   * fetches when switching between repositories that have been
   * previously loaded.
   */
  private _cachedBranches: Map<string, string[]> = new Map();

  /**
   * Creates a new BranchSelectorVM instance.
   *
   * @param config - Configuration with repository URL and callbacks
   */
  constructor(config: BranchSelectorConfig) {
    this.config = config;

    // Initialize from initial branches if provided
    if (config.initialBranches && config.initialBranches.length > 0) {
      this._branches = [...config.initialBranches];
      this._defaultBranch = detectDefaultBranch(this._branches);
      this._loadingState = 'loaded';
    }
  }

  // ---------------------------------------------------------------------------
  // Repository URL Management
  // ---------------------------------------------------------------------------

  /**
   * Gets the currently linked repository URL.
   */
  get repositoryUrl(): string | null {
    return this.config.repositoryUrl;
  }

  /**
   * Updates the linked repository URL.
   *
   * Changing the repository URL:
   * - Clears the current branch selection
   * - Resets loading and validation states
   * - Loads cached branches if available
   * - Triggers a branches request if no cache exists and callback is provided
   *
   * @param url - New repository URL, or null to clear
   */
  setRepositoryUrl(url: string | null): void {
    // Skip if URL hasn't changed
    if (this.config.repositoryUrl === url) {
      return;
    }

    this.config = { ...this.config, repositoryUrl: url };

    // Clear current selection and reset states
    this._selectedBranch = null;
    this._validationState = 'idle';
    this._validationError = null;
    this._filterQuery = '';

    if (url === null) {
      // Clear everything when no repository
      this._branches = [];
      this._defaultBranch = null;
      this._loadingState = 'idle';
      this._loadingError = null;
    } else {
      // Check cache first
      const cached = this._cachedBranches.get(url);
      if (cached) {
        this._branches = cached;
        this._defaultBranch = detectDefaultBranch(cached);
        this._loadingState = 'loaded';
        this._loadingError = null;
      } else {
        // Reset to idle and request branches
        this._branches = [];
        this._defaultBranch = null;
        this._loadingState = 'idle';
        this._loadingError = null;

        // Request branches fetch if callback provided
        if (this.config.onBranchesRequest) {
          this.config.onBranchesRequest(url);
        }
      }
    }

    // Notify selection change (now null)
    this.config.onSelectionChange(null);
  }

  // ---------------------------------------------------------------------------
  // Branch List Management
  // ---------------------------------------------------------------------------

  /**
   * Gets the full list of available branches.
   *
   * Branches are sorted with the default branch first, then alphabetically.
   */
  get branches(): string[] {
    return sortBranchesWithDefaultFirst(this._branches, this._defaultBranch);
  }

  /**
   * Gets the raw (unsorted) branch list.
   *
   * Useful for cache operations where original order should be preserved.
   */
  get rawBranches(): string[] {
    return this._branches;
  }

  /**
   * Sets the available branches for the current repository.
   *
   * Also:
   * - Detects and sets the default branch
   * - Updates the loading state to 'loaded'
   * - Caches the branches for the current repository
   *
   * @param branches - List of branch names
   */
  setBranches(branches: string[]): void {
    this._branches = [...branches];
    this._defaultBranch = detectDefaultBranch(branches);
    this._loadingState = 'loaded';
    this._loadingError = null;

    // Cache branches for current repository
    if (this.config.repositoryUrl) {
      this._cachedBranches.set(this.config.repositoryUrl, [...branches]);
    }
  }

  /**
   * Gets the detected default branch (main/master/develop).
   */
  get defaultBranch(): string | null {
    return this._defaultBranch;
  }

  // ---------------------------------------------------------------------------
  // Loading State Management
  // ---------------------------------------------------------------------------

  /**
   * Gets current loading state.
   */
  get loadingState(): BranchLoadingState {
    return this._loadingState;
  }

  /**
   * Gets loading error message.
   *
   * Only meaningful when loadingState is 'error'.
   */
  get loadingError(): string | null {
    return this._loadingError;
  }

  /**
   * Sets the loading state.
   *
   * @param state - New loading state
   * @param error - Error message (for 'error' state)
   */
  setLoadingState(state: BranchLoadingState, error?: string): void {
    this._loadingState = state;
    this._loadingError = state === 'error' ? (error ?? failedToLoadBranches()) : null;
  }

  /**
   * Whether branches are currently being fetched.
   */
  get isLoading(): boolean {
    return this._loadingState === 'loading';
  }

  /**
   * Whether branch fetch encountered an error.
   */
  get hasLoadingError(): boolean {
    return this._loadingState === 'error';
  }

  // ---------------------------------------------------------------------------
  // Search / Filtering
  // ---------------------------------------------------------------------------

  /**
   * Gets current filter query.
   */
  get filterQuery(): string {
    return this._filterQuery;
  }

  /**
   * Updates the search filter query.
   *
   * @param query - Search query (trimmed automatically)
   */
  updateFilterQuery(query: string): void {
    this._filterQuery = query.trim();
  }

  /**
   * Gets branches filtered by current search query.
   *
   * Performs case-insensitive fuzzy matching. Empty query returns all branches.
   * Results are sorted with the default branch first, then alphabetically.
   */
  get filteredBranches(): string[] {
    const sorted = this.branches;

    if (this._filterQuery === '') {
      return sorted;
    }

    return sorted.filter(branch => matchesBranchQuery(branch, this._filterQuery));
  }

  // ---------------------------------------------------------------------------
  // Selection
  // ---------------------------------------------------------------------------

  /**
   * Gets currently selected branch.
   */
  get selectedBranch(): string | null {
    return this._selectedBranch;
  }

  /**
   * Selects a branch.
   *
   * Also triggers validation request if callback is provided.
   *
   * @param branch - Branch name to select, or null to clear selection
   */
  selectBranch(branch: string | null): void {
    this._selectedBranch = branch;

    if (branch) {
      // Reset validation state for new selection
      this._validationState = 'idle';
      this._validationError = null;

      // Request validation if callback and repository URL provided
      if (this.config.onValidationRequest && this.config.repositoryUrl) {
        this.config.onValidationRequest(branch, this.config.repositoryUrl);
      }
    } else {
      // Clear validation state when deselecting
      this._validationState = 'idle';
      this._validationError = null;
    }

    this.config.onSelectionChange(branch);
  }

  /**
   * Selects the default branch.
   *
   * Convenience method to select the detected default branch (main/master/develop).
   * Does nothing if no default branch is detected.
   */
  selectDefaultBranch(): void {
    if (this._defaultBranch) {
      this.selectBranch(this._defaultBranch);
    }
  }

  /**
   * Selects a branch by entering a custom name (not from the list).
   *
   * Validates the branch name format before selection.
   *
   * @param branchName - Custom branch name to select
   * @returns True if selection was successful, false if name is invalid
   */
  selectCustomBranch(branchName: string): boolean {
    const trimmed = branchName.trim();

    if (!isValidBranchName(trimmed)) {
      return false;
    }

    this.selectBranch(trimmed);
    return true;
  }

  // ---------------------------------------------------------------------------
  // Validation
  // ---------------------------------------------------------------------------

  /**
   * Gets current validation state.
   */
  get validationState(): BranchValidationState {
    return this._validationState;
  }

  /**
   * Gets validation error message.
   *
   * Only meaningful when validationState is 'invalid'.
   */
  get validationError(): string | null {
    return this._validationError;
  }

  /**
   * Updates validation state.
   *
   * Called by the Connected wrapper after performing branch existence check.
   *
   * @param state - New validation state
   * @param error - Error message (for 'invalid' state)
   */
  setValidationState(state: BranchValidationState, error?: string): void {
    this._validationState = state;
    this._validationError =
      state === 'invalid' ? (error ?? format(t`Branch does not exist`)) : null;
  }

  /**
   * Whether the selected branch is valid and ready for use.
   *
   * Returns true if:
   * - A branch is selected AND
   * - Validation state is either 'idle' (not validated yet) or 'valid'
   *
   * Returns false if:
   * - No branch is selected OR
   * - Validation is in progress ('validating') OR
   * - Validation failed ('invalid')
   */
  get isSelectionValid(): boolean {
    if (!this._selectedBranch) {
      return false;
    }

    // Allow 'idle' to pass through - validation may not be required
    return this._validationState === 'idle' || this._validationState === 'valid';
  }

  /**
   * Whether validation is currently in progress.
   */
  get isValidating(): boolean {
    return this._validationState === 'validating';
  }

  // ---------------------------------------------------------------------------
  // Cache Management
  // ---------------------------------------------------------------------------

  /**
   * Gets the per-repository branch cache.
   *
   * Maps repository URL to cached branch list.
   */
  get cachedBranches(): Map<string, string[]> {
    return new Map(this._cachedBranches);
  }

  /**
   * Checks if branches are cached for a repository.
   *
   * @param repositoryUrl - Repository URL to check
   * @returns True if branches are cached
   */
  hasCachedBranches(repositoryUrl: string): boolean {
    return this._cachedBranches.has(repositoryUrl);
  }

  /**
   * Gets cached branches for a repository without loading them.
   *
   * @param repositoryUrl - Repository URL to get cached branches for
   * @returns Cached branch list, or undefined if not cached
   */
  getCachedBranches(repositoryUrl: string): string[] | undefined {
    const cached = this._cachedBranches.get(repositoryUrl);
    return cached ? [...cached] : undefined;
  }

  /**
   * Pre-populates the cache with branches for a repository.
   *
   * Useful for batch-loading branches for multiple repositories.
   *
   * @param repositoryUrl - Repository URL
   * @param branches - Branch list to cache
   */
  setCachedBranches(repositoryUrl: string, branches: string[]): void {
    this._cachedBranches.set(repositoryUrl, [...branches]);
  }

  /**
   * Clears cached branches for a specific repository.
   *
   * @param repositoryUrl - Repository URL to clear cache for
   */
  clearCacheForRepository(repositoryUrl: string): void {
    this._cachedBranches.delete(repositoryUrl);

    // If this is the current repository, reset state
    if (this.config.repositoryUrl === repositoryUrl) {
      this._loadingState = 'idle';
      this._loadingError = null;
    }
  }

  /**
   * Clears the entire branch cache.
   */
  clearAllCache(): void {
    this._cachedBranches.clear();

    // Reset loading state for current repository
    if (this.config.repositoryUrl) {
      this._loadingState = 'idle';
      this._loadingError = null;
    }
  }

  /**
   * Forces a refresh of branches for the current repository.
   *
   * Clears the cache for the current repository and triggers a new fetch.
   */
  refreshBranches(): void {
    if (!this.config.repositoryUrl) {
      return;
    }

    // Clear cache for current repository
    this.clearCacheForRepository(this.config.repositoryUrl);

    // Clear current branches
    this._branches = [];
    this._defaultBranch = null;

    // Request fresh branches
    if (this.config.onBranchesRequest) {
      this.config.onBranchesRequest(this.config.repositoryUrl);
    }
  }

  // ---------------------------------------------------------------------------
  // Computed Display Properties
  // ---------------------------------------------------------------------------

  /**
   * Whether any branches are available (after filtering).
   */
  get hasBranches(): boolean {
    return this.filteredBranches.length > 0;
  }

  /**
   * Whether the branch list is empty (before filtering).
   */
  get isBranchListEmpty(): boolean {
    return this._branches.length === 0;
  }

  /**
   * Whether current filter returns no results.
   */
  get isFilterResultEmpty(): boolean {
    return this._filterQuery !== '' && this.filteredBranches.length === 0;
  }

  /**
   * Whether a repository is currently linked.
   */
  get hasRepository(): boolean {
    return this.config.repositoryUrl !== null;
  }

  /**
   * Display text for empty state.
   *
   * Returns appropriate message based on current state:
   * - No repository linked
   * - Loading in progress
   * - Loading error
   * - No branches found
   * - No filter results
   */
  get emptyStateMessage(): string {
    if (!this.hasRepository) {
      return format(t`Select a repository first`);
    }

    if (this.isLoading) {
      return format(t`Loading branches...`);
    }

    if (this.hasLoadingError) {
      return this._loadingError ?? failedToLoadBranches();
    }

    if (this.isFilterResultEmpty) {
      const query = this._filterQuery;
      return format(
        t({ comment: 'query: the filter text the user typed' })`No branches matching "${query}"`,
      );
    }

    if (this.isBranchListEmpty) {
      return format(t`No branches found in repository`);
    }

    return '';
  }

  /**
   * Total number of branches (before filtering).
   */
  get totalBranchCount(): number {
    return this._branches.length;
  }

  /**
   * Number of branches matching current filter.
   */
  get filteredBranchCount(): number {
    return this.filteredBranches.length;
  }
}
