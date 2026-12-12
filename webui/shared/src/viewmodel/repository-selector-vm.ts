/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M-MVVM-1: Repository Selector ViewModel
 *
 * Pure presentation ViewModel for selecting a Git repository for task execution.
 * Manages fuzzy search filtering, repository validation, mode switching (enterprise
 * vs local), and recent repository tracking.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no framework dependencies.
 * All logic (fuzzy search, validation state, mode switching) is synchronous state
 * management. The validation workflow itself is expected to be driven externally
 * (e.g., by the Connected wrapper), with results passed back into the ViewModel.
 *
 * **Usage**:
 * ```typescript
 * const selector = new RepositorySelectorVM({
 *   repositories: enterpriseRepos,
 *   mode: 'enterprise',
 *   recentRepositories: [],
 *   onSelectionChange: (repo) => updateDraft(repo),
 *   onValidationRequest: (repo) => checkReachability(repo),
 * });
 *
 * selector.updateFilterQuery('harbor');     // Filter repositories
 * selector.selectRepository(repo);          // Select a repository
 * selector.setValidationState('validating'); // While checking reachability
 * selector.setValidationState('valid');      // After successful check
 * ```
 */

import { format, t } from '../l10n';

// =============================================================================
// Types and Interfaces
// =============================================================================

/**
 * Represents a repository available for selection.
 *
 * This is the ViewModel's internal representation of a repository,
 * distinct from the API's Repository type (which describes how to
 * access a repository during task execution).
 */
export interface SelectorRepository {
  /** Unique identifier for the repository */
  id: string;
  /** Display name (e.g., "my-project") */
  name: string;
  /** Git repository URL (e.g., "https://github.com/org/repo.git") */
  url: string;
  /** Optional default branch */
  defaultBranch?: string;
  /** Optional keywords for enhanced search matching */
  keywords?: string[];
  /** Optional description for display */
  description?: string;
}

/**
 * Operation mode for the repository selector.
 *
 * - enterprise: Curated list from workspace configuration (restricted)
 * - local: Auto-populated from previously used repositories (user's history)
 */
export type RepositorySelectorMode = 'enterprise' | 'local';

/**
 * Validation state for selected repository reachability.
 *
 * - idle: No validation in progress or needed
 * - validating: Reachability check in progress
 * - valid: Repository is reachable and accessible
 * - invalid: Repository is unreachable or inaccessible
 */
export type RepositoryValidationState = 'idle' | 'validating' | 'valid' | 'invalid';

/**
 * Configuration for the repository selector ViewModel.
 */
export interface RepositorySelectorConfig {
  /** List of available repositories (based on current mode) */
  repositories: SelectorRepository[];
  /** Current operation mode */
  mode: RepositorySelectorMode;
  /** Recent repositories for local mode history */
  recentRepositories: SelectorRepository[];
  /** Maximum number of recent repositories to track (default: 10) */
  maxRecentRepositories?: number;
  /** Callback when selection changes */
  onSelectionChange: (repository: SelectorRepository | null) => void;
  /** Callback to request validation (e.g., reachability check) */
  onValidationRequest?: (repository: SelectorRepository) => void;
}

// =============================================================================
// Pure Helper Functions (exported for unit testing)
// =============================================================================

/**
 * Performs case-insensitive fuzzy matching on a repository.
 *
 * Matches against:
 * - Repository name
 * - Repository URL
 * - Keywords (if present)
 * - Description (if present)
 *
 * @param repository - Repository to match against
 * @param query - Search query (case-insensitive)
 * @returns True if repository matches the query
 */
export function matchesSearchQuery(repository: SelectorRepository, query: string): boolean {
  if (query === '') {
    return true;
  }

  const lowerQuery = query.toLowerCase();

  // Check name
  if (repository.name.toLowerCase().includes(lowerQuery)) {
    return true;
  }

  // Check URL
  if (repository.url.toLowerCase().includes(lowerQuery)) {
    return true;
  }

  // Check keywords
  if (repository.keywords?.some(keyword => keyword.toLowerCase().includes(lowerQuery))) {
    return true;
  }

  // Check description
  if (repository.description?.toLowerCase().includes(lowerQuery)) {
    return true;
  }

  return false;
}

/**
 * Validates a repository URL format.
 *
 * Supports:
 * - HTTPS URLs: https://github.com/org/repo.git
 * - SSH URLs: git@github.com:org/repo.git
 * - Git protocol: git://github.com/org/repo.git
 *
 * @param url - URL to validate
 * @returns True if URL has valid repository format
 */
export function isValidRepositoryUrl(url: string): boolean {
  if (!url || url.trim() === '') {
    return false;
  }

  // HTTPS URL pattern
  const httpsPattern = /^https?:\/\/[^\s/$.?#].[^\s]*$/i;
  if (httpsPattern.test(url)) {
    return true;
  }

  // SSH URL pattern (git@host:path)
  const sshPattern = /^git@[^\s:]+:[^\s]+$/;
  if (sshPattern.test(url)) {
    return true;
  }

  // Git protocol pattern
  const gitPattern = /^git:\/\/[^\s/$.?#].[^\s]*$/i;
  if (gitPattern.test(url)) {
    return true;
  }

  return false;
}

/**
 * Extracts repository name from a Git URL.
 *
 * Handles various URL formats and strips .git suffix.
 *
 * @param url - Repository URL
 * @returns Extracted repository name, or 'unknown' if extraction fails
 */
export function extractRepositoryName(url: string): string {
  try {
    let name: string | undefined;

    // Handle SSH format (git@github.com:org/repo.git)
    if (url.includes('@') && url.includes(':')) {
      const parts = url.split(':');
      const path = parts[parts.length - 1];
      name = path?.split('/').pop();
    } else {
      // Handle HTTP/HTTPS/Git protocol
      const urlObj = new URL(url);
      name = urlObj.pathname.split('/').pop();
    }

    // Strip .git suffix if present
    if (name?.endsWith('.git')) {
      name = name.slice(0, -4);
    }

    return name || 'unknown';
  } catch {
    return 'unknown';
  }
}

/**
 * Adds a repository to the recent list, moving it to the front if already present.
 *
 * Maintains chronological order (most recent first) and respects maximum limit.
 *
 * @param recent - Current recent repositories list
 * @param repository - Repository to add
 * @param maxCount - Maximum number of recent repositories to keep
 * @returns Updated recent repositories list
 */
export function addToRecentRepositories(
  recent: SelectorRepository[],
  repository: SelectorRepository,
  maxCount: number,
): SelectorRepository[] {
  // Remove if already exists (will be re-added at front)
  const filtered = recent.filter(r => r.id !== repository.id);

  // Add to front
  const updated = [repository, ...filtered];

  // Trim to max count
  return updated.slice(0, maxCount);
}

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for Repository Selector.
 *
 * Manages state for selecting a Git repository:
 * - Mode switching (enterprise vs local)
 * - Fuzzy search filtering (case-insensitive)
 * - Repository selection with validation workflow
 * - Recent repository tracking (for local mode)
 * - Validation state management
 *
 * This ViewModel exposes semantic state (enums, booleans) rather than
 * presentation values. The View layer handles mapping to colors, CSS classes,
 * and icons.
 */
export class RepositorySelectorVM {
  private config: RepositorySelectorConfig;
  private _filterQuery: string = '';
  private _selectedRepository: SelectorRepository | null = null;
  private _validationState: RepositoryValidationState = 'idle';
  private _validationError: string | null = null;
  private _recentRepositories: SelectorRepository[];
  private readonly maxRecentRepositories: number;

  /**
   * Creates a new RepositorySelectorVM instance.
   *
   * @param config - Configuration with repositories and callbacks
   */
  constructor(config: RepositorySelectorConfig) {
    this.config = config;
    this._recentRepositories = [...config.recentRepositories];
    this.maxRecentRepositories = config.maxRecentRepositories ?? 10;
  }

  // ---------------------------------------------------------------------------
  // Mode Management
  // ---------------------------------------------------------------------------

  /**
   * Gets current operation mode.
   */
  get mode(): RepositorySelectorMode {
    return this.config.mode;
  }

  /**
   * Updates the operation mode.
   *
   * Switching modes may change the available repositories:
   * - Enterprise mode: Curated list from workspace configuration
   * - Local mode: Previously used repositories from history
   *
   * @param mode - New operation mode
   */
  setMode(mode: RepositorySelectorMode): void {
    this.config = { ...this.config, mode };
    // Clear selection when switching modes
    this._selectedRepository = null;
    this._validationState = 'idle';
    this._validationError = null;
  }

  // ---------------------------------------------------------------------------
  // Repository List
  // ---------------------------------------------------------------------------

  /**
   * Gets the full list of available repositories.
   *
   * In enterprise mode, returns the curated list.
   * In local mode, returns the recent repositories list.
   */
  get repositories(): SelectorRepository[] {
    if (this.config.mode === 'local') {
      // For local mode, use recent repositories if main list is empty
      return this.config.repositories.length > 0
        ? this.config.repositories
        : this._recentRepositories;
    }
    return this.config.repositories;
  }

  /**
   * Updates the available repositories list.
   *
   * Used when repositories are loaded asynchronously or refreshed.
   *
   * @param repositories - New list of available repositories
   */
  setRepositories(repositories: SelectorRepository[]): void {
    this.config = { ...this.config, repositories };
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
   * Gets repositories filtered by current search query.
   *
   * Performs case-insensitive fuzzy matching against name, URL,
   * keywords, and description. Empty query returns all repositories.
   */
  get filteredRepositories(): SelectorRepository[] {
    const baseList = this.repositories;

    if (this._filterQuery === '') {
      return baseList;
    }

    return baseList.filter(repo => matchesSearchQuery(repo, this._filterQuery));
  }

  // ---------------------------------------------------------------------------
  // Selection
  // ---------------------------------------------------------------------------

  /**
   * Gets currently selected repository.
   */
  get selectedRepository(): SelectorRepository | null {
    return this._selectedRepository;
  }

  /**
   * Selects a repository.
   *
   * Also triggers validation request if callback is provided,
   * adds to recent repositories (for local mode), and notifies
   * selection change callback.
   *
   * @param repository - Repository to select, or null to clear selection
   */
  selectRepository(repository: SelectorRepository | null): void {
    this._selectedRepository = repository;

    if (repository) {
      // Reset validation state for new selection
      this._validationState = 'idle';
      this._validationError = null;

      // Add to recent repositories (used in local mode)
      this._recentRepositories = addToRecentRepositories(
        this._recentRepositories,
        repository,
        this.maxRecentRepositories,
      );

      // Request validation if callback provided
      if (this.config.onValidationRequest) {
        this.config.onValidationRequest(repository);
      }
    } else {
      // Clear validation state when deselecting
      this._validationState = 'idle';
      this._validationError = null;
    }

    this.config.onSelectionChange(repository);
  }

  /**
   * Selects a repository by URL.
   *
   * Creates a new repository entry if URL is valid but not in the list.
   * Useful for allowing users to enter custom repository URLs.
   *
   * @param url - Repository URL to select
   * @returns True if selection was successful, false if URL is invalid
   */
  selectByUrl(url: string): boolean {
    if (!isValidRepositoryUrl(url)) {
      return false;
    }

    // Check if URL matches an existing repository
    const existing = this.repositories.find(r => r.url === url);

    if (existing) {
      this.selectRepository(existing);
      return true;
    }

    // Create new repository entry for custom URL
    const newRepo: SelectorRepository = {
      id: url, // Use URL as ID for custom entries
      name: extractRepositoryName(url),
      url,
    };

    this.selectRepository(newRepo);
    return true;
  }

  // ---------------------------------------------------------------------------
  // Validation
  // ---------------------------------------------------------------------------

  /**
   * Gets current validation state.
   */
  get validationState(): RepositoryValidationState {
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
   * Called by the Connected wrapper after performing reachability check.
   *
   * @param state - New validation state
   * @param error - Error message (for 'invalid' state)
   */
  setValidationState(state: RepositoryValidationState, error?: string): void {
    this._validationState = state;
    this._validationError =
      state === 'invalid' ? (error ?? format(t`Repository is not reachable`)) : null;
  }

  /**
   * Whether the selected repository is valid and ready for use.
   *
   * Returns true if:
   * - A repository is selected AND
   * - Validation state is either 'idle' (not validated yet) or 'valid'
   *
   * Returns false if:
   * - No repository is selected OR
   * - Validation is in progress ('validating') OR
   * - Validation failed ('invalid')
   */
  get isSelectionValid(): boolean {
    if (!this._selectedRepository) {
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
  // Recent Repositories
  // ---------------------------------------------------------------------------

  /**
   * Gets recent repositories list.
   *
   * Ordered by most recently used first. Useful for local mode
   * to populate suggestions from user's history.
   */
  get recentRepositories(): SelectorRepository[] {
    return this._recentRepositories;
  }

  /**
   * Clears recent repositories history.
   */
  clearRecentRepositories(): void {
    this._recentRepositories = [];
  }

  /**
   * Removes a specific repository from recent history.
   *
   * @param repositoryId - ID of repository to remove
   */
  removeFromRecent(repositoryId: string): void {
    this._recentRepositories = this._recentRepositories.filter(r => r.id !== repositoryId);
  }

  // ---------------------------------------------------------------------------
  // Computed Display Properties
  // ---------------------------------------------------------------------------

  /**
   * Whether any repositories are available (after filtering).
   */
  get hasRepositories(): boolean {
    return this.filteredRepositories.length > 0;
  }

  /**
   * Whether the repository list is empty (before filtering).
   */
  get isRepositoryListEmpty(): boolean {
    return this.repositories.length === 0;
  }

  /**
   * Whether current filter returns no results.
   */
  get isFilterResultEmpty(): boolean {
    return this._filterQuery !== '' && this.filteredRepositories.length === 0;
  }

  /**
   * Display text for empty state.
   *
   * Returns appropriate message based on current state:
   * - Empty list in enterprise mode
   * - Empty list in local mode
   * - No filter results
   */
  get emptyStateMessage(): string {
    if (this.isFilterResultEmpty) {
      const query = this._filterQuery;
      return format(
        t({
          comment: 'query: the filter text the user typed',
        })`No repositories matching "${query}"`,
      );
    }

    if (this.isRepositoryListEmpty) {
      if (this.config.mode === 'enterprise') {
        return format(t`No repositories configured. Contact your administrator.`);
      }
      return format(t`No recent repositories. Enter a repository URL to get started.`);
    }

    return '';
  }
}
