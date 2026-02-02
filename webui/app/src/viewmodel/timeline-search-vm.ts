/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M-ENH-8: Timeline Search ViewModel
 *
 * Manages incremental search state within the activity timeline.
 * Handles search activation, query updates, match navigation,
 * result highlighting, and scroll position restoration on cancel.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no framework dependencies.
 * All logic is synchronous state management. The View layer handles actual
 * rendering, scrolling, and visual effects.
 *
 * **Key Principle**: ViewModels expose semantic state as enums, not presentation
 * values (colors, CSS classes, icons). Display mapping belongs in the View layer
 * for i18n support and proper separation of concerns.
 *
 * **Key Behaviors** (from PRD Section 2.7):
 * - Trigger: Ctrl+F or `/` shortcut
 * - UI: Search input replaces footer temporarily
 * - Navigation: Ctrl+G next, Ctrl+Shift+G previous (wrap-around)
 * - Highlighting: Matching cards/text highlighted
 * - Cancel: Escape restores original scroll position
 *
 * **Usage**:
 * ```typescript
 * const search = new TimelineSearchVM({
 *   onActivate: () => showSearchInput(),
 *   onDeactivate: () => hideSearchInput(),
 *   onMatchChange: (match) => scrollToMatch(match),
 *   getCardContent: (id) => getCardContentById(id),
 * });
 *
 * search.activate(100); // Save scroll position 100
 * search.setQuery('auth'); // Search for "auth"
 * search.setCardIds(['card-1', 'card-2', 'card-3']); // Provide searchable cards
 * search.nextMatch(); // Navigate to next match
 * search.cancel(); // Restore scroll position and deactivate
 * ```
 */

// =============================================================================
// Types and Interfaces
// =============================================================================

/**
 * Represents a single search match within a card.
 *
 * Contains information about where the match was found and
 * context for display purposes.
 */
export interface SearchMatch {
  /** ID of the card containing the match */
  cardId: string;
  /** Character position within the card's searchable content */
  position: number;
  /** Length of the matched text */
  matchLength: number;
  /** Surrounding text for context (preview snippet) */
  preview: string;
}

/**
 * Options for search behavior.
 */
export interface SearchOptions {
  /** Whether search is case sensitive (default: false) */
  caseSensitive: boolean;
  /** Whether to use whole word matching (default: false) */
  wholeWord: boolean;
  /** Whether to use regex matching (default: false) */
  useRegex: boolean;
}

/**
 * Result of a content search operation.
 */
export interface ContentSearchResult {
  /** All matches found in the content */
  matches: Array<{
    position: number;
    length: number;
  }>;
}

/**
 * Configuration for the timeline search ViewModel.
 */
export interface TimelineSearchConfig {
  /** Callback when search mode is activated */
  onActivate?: () => void;
  /** Callback when search mode is deactivated */
  onDeactivate?: () => void;
  /** Callback when the current match changes */
  onMatchChange?: (match: SearchMatch | null) => void;
  /** Callback when query changes (for UI updates) */
  onQueryChange?: (query: string) => void;
  /** Callback when matches are updated */
  onMatchesChange?: (matches: SearchMatch[]) => void;
  /** Function to get searchable content for a card by ID */
  getCardContent?: (cardId: string) => string;
  /** Number of characters to include in preview on each side of match */
  previewContextLength?: number;
  /** Maximum number of matches to find per card (default: unlimited) */
  maxMatchesPerCard?: number;
}

// =============================================================================
// Pure Helper Functions (exported for unit testing)
// =============================================================================

/**
 * Default search options.
 */
export const DEFAULT_SEARCH_OPTIONS: SearchOptions = {
  caseSensitive: false,
  wholeWord: false,
  useRegex: false,
};

/**
 * Escapes special regex characters in a string.
 *
 * @param str - String to escape
 * @returns Escaped string safe for use in regex
 */
export function escapeRegex(str: string): string {
  return str.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

/**
 * Creates a regex pattern from search query and options.
 *
 * @param query - Search query string
 * @param options - Search options
 * @returns RegExp or null if query is invalid
 */
export function createSearchPattern(
  query: string,
  options: SearchOptions,
): RegExp | null {
  if (!query) {
    return null;
  }

  try {
    let pattern: string;

    if (options.useRegex) {
      pattern = query;
    } else {
      pattern = escapeRegex(query);
    }

    if (options.wholeWord) {
      pattern = `\\b${pattern}\\b`;
    }

    const flags = options.caseSensitive ? 'g' : 'gi';
    return new RegExp(pattern, flags);
  } catch {
    // Invalid regex pattern
    return null;
  }
}

/**
 * Searches content for matches using the given pattern.
 *
 * @param content - Content to search
 * @param pattern - Regex pattern to match
 * @param maxMatches - Maximum number of matches to return (0 = unlimited)
 * @returns Array of match positions and lengths
 */
export function findMatchesInContent(
  content: string,
  pattern: RegExp,
  maxMatches: number = 0,
): ContentSearchResult {
  const matches: Array<{ position: number; length: number }> = [];

  // Reset regex lastIndex to ensure we start from the beginning
  pattern.lastIndex = 0;

  let match: RegExpExecArray | null;
  while ((match = pattern.exec(content)) !== null) {
    matches.push({
      position: match.index,
      length: match[0].length,
    });

    if (maxMatches > 0 && matches.length >= maxMatches) {
      break;
    }

    // Prevent infinite loop for zero-length matches
    if (match[0].length === 0) {
      pattern.lastIndex++;
    }
  }

  return { matches };
}

/**
 * Extracts a preview snippet around a match position.
 *
 * @param content - Full content string
 * @param position - Position of the match
 * @param matchLength - Length of the matched text
 * @param contextLength - Number of characters to include before/after
 * @returns Preview string with ellipsis if truncated
 */
export function extractPreview(
  content: string,
  position: number,
  matchLength: number,
  contextLength: number,
): string {
  const start = Math.max(0, position - contextLength);
  const end = Math.min(content.length, position + matchLength + contextLength);

  let preview = content.slice(start, end);

  // Add ellipsis if truncated
  if (start > 0) {
    preview = '...' + preview;
  }
  if (end < content.length) {
    preview = preview + '...';
  }

  // Replace newlines with spaces for cleaner preview
  preview = preview.replace(/\n/g, ' ').replace(/\s+/g, ' ');

  return preview;
}

/**
 * Calculates the next match index with wrap-around.
 *
 * @param currentIndex - Current match index
 * @param totalMatches - Total number of matches
 * @returns Next index (wraps to 0 at end)
 */
export function calculateNextMatchIndex(
  currentIndex: number,
  totalMatches: number,
): number {
  if (totalMatches === 0) {
    return -1;
  }
  return (currentIndex + 1) % totalMatches;
}

/**
 * Calculates the previous match index with wrap-around.
 *
 * @param currentIndex - Current match index
 * @param totalMatches - Total number of matches
 * @returns Previous index (wraps to last at beginning)
 */
export function calculatePreviousMatchIndex(
  currentIndex: number,
  totalMatches: number,
): number {
  if (totalMatches === 0) {
    return -1;
  }
  return currentIndex <= 0 ? totalMatches - 1 : currentIndex - 1;
}

/**
 * Validates if a query string is suitable for searching.
 *
 * @param query - Query string to validate
 * @returns True if query is valid for searching
 */
export function isValidQuery(query: string): boolean {
  return query.trim().length > 0;
}

/**
 * Gets unique card IDs from a list of matches.
 *
 * @param matches - Array of search matches
 * @returns Set of unique card IDs that have matches
 */
export function getMatchingCardIds(matches: readonly SearchMatch[]): Set<string> {
  const cardIds = new Set<string>();
  for (const match of matches) {
    cardIds.add(match.cardId);
  }
  return cardIds;
}

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for Timeline Search functionality.
 *
 * Manages state for incremental search within the activity timeline:
 * - Search activation/deactivation
 * - Query management
 * - Match finding and navigation
 * - Scroll position restoration on cancel
 * - Search options (case sensitivity, whole word, regex)
 *
 * This ViewModel exposes semantic state (booleans, indices, match objects)
 * rather than presentation values. The View layer handles visual aspects
 * like highlighting styles and animations.
 */
export class TimelineSearchVM {
  private config: TimelineSearchConfig;

  // State
  private _isActive: boolean = false;
  private _query: string = '';
  private _matches: SearchMatch[] = [];
  private _currentMatchIndex: number = -1;
  private _originalScrollPosition: number = 0;
  private _options: SearchOptions = { ...DEFAULT_SEARCH_OPTIONS };
  private _cardIds: string[] = [];
  private _isSearchInProgress: boolean = false;
  private _lastSearchError: string | null = null;

  // Configuration
  private readonly _previewContextLength: number;
  private readonly _maxMatchesPerCard: number;

  /**
   * Creates a new TimelineSearchVM instance.
   *
   * @param config - Configuration with callbacks and settings
   */
  constructor(config: TimelineSearchConfig = {}) {
    this.config = config;
    this._previewContextLength = config.previewContextLength ?? 30;
    this._maxMatchesPerCard = config.maxMatchesPerCard ?? 0; // 0 = unlimited
  }

  // ---------------------------------------------------------------------------
  // Activation State
  // ---------------------------------------------------------------------------

  /**
   * Gets whether search mode is currently active.
   */
  get isActive(): boolean {
    return this._isActive;
  }

  /**
   * Activates search mode.
   *
   * Saves the current scroll position for potential restoration on cancel.
   *
   * @param currentScrollPosition - Current scroll position to save
   */
  activate(currentScrollPosition: number = 0): void {
    if (this._isActive) {
      return; // Already active
    }

    this._isActive = true;
    this._originalScrollPosition = currentScrollPosition;
    this._query = '';
    this._matches = [];
    this._currentMatchIndex = -1;
    this._lastSearchError = null;

    if (this.config.onActivate) {
      this.config.onActivate();
    }
  }

  /**
   * Deactivates search mode.
   *
   * Clears search state but does NOT restore scroll position.
   * Use `cancel()` to restore scroll position.
   */
  deactivate(): void {
    if (!this._isActive) {
      return; // Already inactive
    }

    this._isActive = false;
    this._query = '';
    this._matches = [];
    this._currentMatchIndex = -1;
    this._lastSearchError = null;

    if (this.config.onDeactivate) {
      this.config.onDeactivate();
    }
  }

  // ---------------------------------------------------------------------------
  // Query Management
  // ---------------------------------------------------------------------------

  /**
   * Gets the current search query.
   */
  get query(): string {
    return this._query;
  }

  /**
   * Gets whether the current query is valid for searching.
   */
  get hasValidQuery(): boolean {
    return isValidQuery(this._query);
  }

  /**
   * Sets the search query and triggers re-search.
   *
   * @param query - New search query
   */
  setQuery(query: string): void {
    if (this._query === query) {
      return; // No change
    }

    this._query = query;
    this._lastSearchError = null;

    if (this.config.onQueryChange) {
      this.config.onQueryChange(query);
    }

    // Re-run search with new query
    this.performSearch();
  }

  /**
   * Clears the search query.
   */
  clearQuery(): void {
    this.setQuery('');
  }

  /**
   * Appends a character to the query.
   *
   * @param char - Character to append
   */
  appendToQuery(char: string): void {
    this.setQuery(this._query + char);
  }

  /**
   * Removes the last character from the query.
   */
  backspace(): void {
    if (this._query.length > 0) {
      this.setQuery(this._query.slice(0, -1));
    }
  }

  // ---------------------------------------------------------------------------
  // Search Options
  // ---------------------------------------------------------------------------

  /**
   * Gets the current search options.
   */
  get options(): SearchOptions {
    return { ...this._options };
  }

  /**
   * Gets whether case-sensitive search is enabled.
   */
  get isCaseSensitive(): boolean {
    return this._options.caseSensitive;
  }

  /**
   * Gets whether whole-word matching is enabled.
   */
  get isWholeWord(): boolean {
    return this._options.wholeWord;
  }

  /**
   * Gets whether regex matching is enabled.
   */
  get isUsingRegex(): boolean {
    return this._options.useRegex;
  }

  /**
   * Sets the search options and triggers re-search.
   *
   * @param options - Partial options to update
   */
  setOptions(options: Partial<SearchOptions>): void {
    const newOptions = { ...this._options, ...options };

    // Check if anything actually changed
    if (
      newOptions.caseSensitive === this._options.caseSensitive &&
      newOptions.wholeWord === this._options.wholeWord &&
      newOptions.useRegex === this._options.useRegex
    ) {
      return; // No change
    }

    this._options = newOptions;
    this._lastSearchError = null;

    // Re-run search with new options
    this.performSearch();
  }

  /**
   * Toggles case sensitivity.
   */
  toggleCaseSensitive(): void {
    this.setOptions({ caseSensitive: !this._options.caseSensitive });
  }

  /**
   * Toggles whole word matching.
   */
  toggleWholeWord(): void {
    this.setOptions({ wholeWord: !this._options.wholeWord });
  }

  /**
   * Toggles regex matching.
   */
  toggleRegex(): void {
    this.setOptions({ useRegex: !this._options.useRegex });
  }

  /**
   * Resets search options to defaults.
   */
  resetOptions(): void {
    this.setOptions(DEFAULT_SEARCH_OPTIONS);
  }

  // ---------------------------------------------------------------------------
  // Card Management
  // ---------------------------------------------------------------------------

  /**
   * Gets the list of card IDs being searched.
   */
  get cardIds(): string[] {
    return [...this._cardIds];
  }

  /**
   * Gets the number of cards being searched.
   */
  get cardCount(): number {
    return this._cardIds.length;
  }

  /**
   * Sets the list of card IDs to search.
   *
   * @param cardIds - Array of card IDs
   */
  setCardIds(cardIds: string[]): void {
    this._cardIds = [...cardIds];

    // Re-run search with new cards
    if (this._isActive && this.hasValidQuery) {
      this.performSearch();
    }
  }

  /**
   * Adds a card ID to the search list.
   *
   * @param cardId - Card ID to add
   */
  addCardId(cardId: string): void {
    if (!this._cardIds.includes(cardId)) {
      this._cardIds.push(cardId);

      // Re-run search if active
      if (this._isActive && this.hasValidQuery) {
        this.performSearch();
      }
    }
  }

  /**
   * Removes a card ID from the search list.
   *
   * @param cardId - Card ID to remove
   */
  removeCardId(cardId: string): void {
    const index = this._cardIds.indexOf(cardId);
    if (index !== -1) {
      this._cardIds.splice(index, 1);

      // Remove matches for this card
      const hadMatches = this._matches.some((m) => m.cardId === cardId);
      if (hadMatches) {
        this._matches = this._matches.filter((m) => m.cardId !== cardId);
        this.adjustCurrentMatchIndex();

        if (this.config.onMatchesChange) {
          this.config.onMatchesChange(this._matches);
        }
      }
    }
  }

  /**
   * Clears all card IDs.
   */
  clearCardIds(): void {
    this._cardIds = [];
    this._matches = [];
    this._currentMatchIndex = -1;

    if (this.config.onMatchesChange) {
      this.config.onMatchesChange([]);
    }
    if (this.config.onMatchChange) {
      this.config.onMatchChange(null);
    }
  }

  // ---------------------------------------------------------------------------
  // Matches
  // ---------------------------------------------------------------------------

  /**
   * Gets all current search matches.
   */
  get matches(): SearchMatch[] {
    return [...this._matches];
  }

  /**
   * Gets the number of matches.
   */
  get matchCount(): number {
    return this._matches.length;
  }

  /**
   * Gets whether there are any matches.
   */
  get hasMatches(): boolean {
    return this._matches.length > 0;
  }

  /**
   * Gets whether there are no matches (with a valid query).
   */
  get hasNoMatches(): boolean {
    return this.hasValidQuery && this._matches.length === 0;
  }

  /**
   * Gets the current match index (0-based).
   */
  get currentMatchIndex(): number {
    return this._currentMatchIndex;
  }

  /**
   * Gets the current match number (1-based, for display).
   */
  get currentMatchNumber(): number {
    return this._currentMatchIndex + 1;
  }

  /**
   * Gets the currently highlighted match.
   */
  get currentMatch(): SearchMatch | null {
    if (this._currentMatchIndex < 0 || this._currentMatchIndex >= this._matches.length) {
      return null;
    }
    return this._matches[this._currentMatchIndex] ?? null;
  }

  /**
   * Gets the card ID of the current match.
   */
  get currentMatchCardId(): string | null {
    return this.currentMatch?.cardId ?? null;
  }

  /**
   * Gets the set of card IDs that have matches.
   */
  get matchingCardIds(): Set<string> {
    return getMatchingCardIds(this._matches);
  }

  /**
   * Checks if a specific card has any matches.
   *
   * @param cardId - Card ID to check
   * @returns True if the card has matches
   */
  hasMatchesInCard(cardId: string): boolean {
    return this._matches.some((m) => m.cardId === cardId);
  }

  /**
   * Gets all matches in a specific card.
   *
   * @param cardId - Card ID to get matches for
   * @returns Array of matches in that card
   */
  getMatchesInCard(cardId: string): SearchMatch[] {
    return this._matches.filter((m) => m.cardId === cardId);
  }

  /**
   * Gets the count of matches in a specific card.
   *
   * @param cardId - Card ID to count matches for
   * @returns Number of matches in that card
   */
  getMatchCountInCard(cardId: string): number {
    return this._matches.filter((m) => m.cardId === cardId).length;
  }

  // ---------------------------------------------------------------------------
  // Navigation
  // ---------------------------------------------------------------------------

  /**
   * Navigates to the next match.
   *
   * Wraps around to the first match if at the end.
   *
   * @returns True if navigation occurred
   */
  nextMatch(): boolean {
    if (this._matches.length === 0) {
      return false;
    }

    this._currentMatchIndex = calculateNextMatchIndex(
      this._currentMatchIndex,
      this._matches.length,
    );

    if (this.config.onMatchChange) {
      this.config.onMatchChange(this.currentMatch);
    }

    return true;
  }

  /**
   * Navigates to the previous match.
   *
   * Wraps around to the last match if at the beginning.
   *
   * @returns True if navigation occurred
   */
  previousMatch(): boolean {
    if (this._matches.length === 0) {
      return false;
    }

    this._currentMatchIndex = calculatePreviousMatchIndex(
      this._currentMatchIndex,
      this._matches.length,
    );

    if (this.config.onMatchChange) {
      this.config.onMatchChange(this.currentMatch);
    }

    return true;
  }

  /**
   * Navigates to a specific match by index.
   *
   * @param index - Index of the match to navigate to
   * @returns True if navigation occurred
   */
  goToMatch(index: number): boolean {
    if (index < 0 || index >= this._matches.length) {
      return false;
    }

    this._currentMatchIndex = index;

    if (this.config.onMatchChange) {
      this.config.onMatchChange(this.currentMatch);
    }

    return true;
  }

  /**
   * Navigates to the first match in a specific card.
   *
   * @param cardId - Card ID to navigate to
   * @returns True if navigation occurred
   */
  goToCard(cardId: string): boolean {
    const index = this._matches.findIndex((m) => m.cardId === cardId);
    if (index === -1) {
      return false;
    }

    return this.goToMatch(index);
  }

  /**
   * Navigates to the first match.
   *
   * @returns True if navigation occurred
   */
  goToFirstMatch(): boolean {
    return this.goToMatch(0);
  }

  /**
   * Navigates to the last match.
   *
   * @returns True if navigation occurred
   */
  goToLastMatch(): boolean {
    return this.goToMatch(this._matches.length - 1);
  }

  // ---------------------------------------------------------------------------
  // Selection and Cancel
  // ---------------------------------------------------------------------------

  /**
   * Gets the original scroll position (saved when search was activated).
   */
  get originalScrollPosition(): number {
    return this._originalScrollPosition;
  }

  /**
   * Selects the current match and deactivates search.
   *
   * Does NOT restore scroll position (keeps current match visible).
   *
   * @returns The selected match, or null if no match was selected
   */
  selectMatch(): SearchMatch | null {
    const match = this.currentMatch;
    this.deactivate();
    return match;
  }

  /**
   * Cancels the search and restores the original scroll position.
   *
   * @returns The original scroll position to restore to
   */
  cancel(): number {
    const scrollPosition = this._originalScrollPosition;
    this.deactivate();
    return scrollPosition;
  }

  // ---------------------------------------------------------------------------
  // Search Execution
  // ---------------------------------------------------------------------------

  /**
   * Gets whether a search is currently in progress.
   */
  get isSearchInProgress(): boolean {
    return this._isSearchInProgress;
  }

  /**
   * Gets the last search error message.
   */
  get lastSearchError(): string | null {
    return this._lastSearchError;
  }

  /**
   * Gets whether there was a search error.
   */
  get hasSearchError(): boolean {
    return this._lastSearchError !== null;
  }

  /**
   * Performs the search with the current query and options.
   *
   * This is called automatically when query, options, or cards change.
   * Can also be called manually to refresh results.
   */
  performSearch(): void {
    this._lastSearchError = null;

    // Clear matches if query is empty or invalid
    if (!this.hasValidQuery) {
      this._matches = [];
      this._currentMatchIndex = -1;

      if (this.config.onMatchesChange) {
        this.config.onMatchesChange([]);
      }
      if (this.config.onMatchChange) {
        this.config.onMatchChange(null);
      }
      return;
    }

    // Create search pattern
    const pattern = createSearchPattern(this._query, this._options);
    if (!pattern) {
      this._lastSearchError = 'Invalid search pattern';
      this._matches = [];
      this._currentMatchIndex = -1;

      if (this.config.onMatchesChange) {
        this.config.onMatchesChange([]);
      }
      if (this.config.onMatchChange) {
        this.config.onMatchChange(null);
      }
      return;
    }

    this._isSearchInProgress = true;

    try {
      const newMatches: SearchMatch[] = [];

      // Search each card
      for (const cardId of this._cardIds) {
        // Get content for the card
        const content = this.config.getCardContent
          ? this.config.getCardContent(cardId)
          : '';

        if (!content) {
          continue;
        }

        // Reset regex state before searching
        pattern.lastIndex = 0;

        // Find matches in this card
        const contentResult = findMatchesInContent(content, pattern, this._maxMatchesPerCard);

        // Create SearchMatch objects
        for (const matchInfo of contentResult.matches) {
          const preview = extractPreview(
            content,
            matchInfo.position,
            matchInfo.length,
            this._previewContextLength,
          );

          newMatches.push({
            cardId,
            position: matchInfo.position,
            matchLength: matchInfo.length,
            preview,
          });
        }
      }

      // Update matches
      this._matches = newMatches;

      // Adjust current match index
      if (newMatches.length > 0) {
        // Try to keep current match if possible, otherwise go to first
        if (this._currentMatchIndex < 0 || this._currentMatchIndex >= newMatches.length) {
          this._currentMatchIndex = 0;
        }
      } else {
        this._currentMatchIndex = -1;
      }

      if (this.config.onMatchesChange) {
        this.config.onMatchesChange(this._matches);
      }
      if (this.config.onMatchChange) {
        this.config.onMatchChange(this.currentMatch);
      }
    } finally {
      this._isSearchInProgress = false;
    }
  }

  /**
   * Manually triggers a search refresh.
   *
   * Useful when card content may have changed.
   */
  refresh(): void {
    this.performSearch();
  }

  // ---------------------------------------------------------------------------
  // Private Helpers
  // ---------------------------------------------------------------------------

  /**
   * Adjusts the current match index after matches are removed.
   */
  private adjustCurrentMatchIndex(): void {
    if (this._matches.length === 0) {
      this._currentMatchIndex = -1;
    } else if (this._currentMatchIndex >= this._matches.length) {
      this._currentMatchIndex = this._matches.length - 1;
    } else if (this._currentMatchIndex < 0) {
      this._currentMatchIndex = 0;
    }

    if (this.config.onMatchChange) {
      this.config.onMatchChange(this.currentMatch);
    }
  }

  // ---------------------------------------------------------------------------
  // Keyboard Handler Helpers
  // ---------------------------------------------------------------------------

  /**
   * Handles the Ctrl+F or `/` shortcut to activate search.
   *
   * @param currentScrollPosition - Current scroll position to save
   * @returns True if handled
   */
  handleActivateShortcut(currentScrollPosition: number): boolean {
    if (this._isActive) {
      return false; // Already active
    }

    this.activate(currentScrollPosition);
    return true;
  }

  /**
   * Handles Escape key press.
   *
   * @returns The scroll position to restore, or null if not handled
   */
  handleEscape(): number | null {
    if (!this._isActive) {
      return null;
    }

    return this.cancel();
  }

  /**
   * Handles Enter key press (select current match).
   *
   * @returns The selected match, or null if not handled
   */
  handleEnter(): SearchMatch | null {
    if (!this._isActive) {
      return null;
    }

    return this.selectMatch();
  }

  /**
   * Handles Ctrl+G / next match shortcut.
   *
   * @returns True if handled
   */
  handleNextShortcut(): boolean {
    if (!this._isActive) {
      return false;
    }

    return this.nextMatch();
  }

  /**
   * Handles Ctrl+Shift+G / previous match shortcut.
   *
   * @returns True if handled
   */
  handlePreviousShortcut(): boolean {
    if (!this._isActive) {
      return false;
    }

    return this.previousMatch();
  }

  // ---------------------------------------------------------------------------
  // Computed Properties
  // ---------------------------------------------------------------------------

  /**
   * Gets a summary string of the current search state.
   *
   * Format: "X of Y matches" or "No matches" or "Type to search"
   */
  get statusText(): string {
    if (!this._isActive) {
      return '';
    }

    if (!this.hasValidQuery) {
      return 'Type to search';
    }

    if (this._lastSearchError) {
      return `Error: ${this._lastSearchError}`;
    }

    if (this._matches.length === 0) {
      return 'No matches';
    }

    return `${this.currentMatchNumber} of ${this._matches.length} match${this._matches.length === 1 ? '' : 'es'}`;
  }

  /**
   * Gets a detailed state summary (for debugging).
   */
  get stateSummary(): string {
    if (!this._isActive) {
      return 'inactive';
    }

    const parts: string[] = [
      `query: "${this._query}"`,
      `matches: ${this._matches.length}`,
      `current: ${this._currentMatchIndex}`,
    ];

    if (this._options.caseSensitive) parts.push('caseSensitive');
    if (this._options.wholeWord) parts.push('wholeWord');
    if (this._options.useRegex) parts.push('regex');
    if (this._isSearchInProgress) parts.push('searching');
    if (this._lastSearchError) parts.push(`error: ${this._lastSearchError}`);

    return parts.join(' | ');
  }

  /**
   * Gets whether the search is in an "empty" state.
   *
   * True when active but no query has been entered.
   */
  get isEmpty(): boolean {
    return this._isActive && !this.hasValidQuery;
  }

  /**
   * Gets the number of unique cards with matches.
   */
  get matchingCardCount(): number {
    return this.matchingCardIds.size;
  }
}
