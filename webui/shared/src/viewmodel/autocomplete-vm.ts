/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M-ENH-3: Autocomplete ViewModel
 *
 * Manages file/workflow autocomplete state for the task description text area.
 * This ViewModel provides context-aware suggestions triggered by special characters
 * (@ for files, / for workflows) and supports ghost text inline completion previews.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no framework dependencies.
 * All logic (trigger detection, fuzzy search, ghost text calculation, navigation)
 * is synchronous state management. External services (file system indexing, API calls)
 * are expected to be driven externally with results passed back into the ViewModel.
 *
 * **Architecture Principle**: ViewModels expose semantic state as enums, not
 * presentation values (colors, CSS classes). Display mapping belongs in the View
 * layer for i18n support and proper separation of concerns.
 *
 * **Autocomplete Behavior** (from PRD WebUI-Enhancements.md Section 1.3):
 * - Trigger: `@` for files, `/` for workflows
 * - Ghost text shows: shared continuation (dimmed) + shortest completion (brighter)
 * - Tab behavior: First press accepts shared continuation, second accepts shortest completion
 * - Navigation: Arrow keys move through suggestions
 *
 * **Usage**:
 * ```typescript
 * const autocomplete = new AutocompleteVM({
 *   onActivate: (type) => loadSuggestionsFor(type),
 *   onAccept: (suggestion) => insertSuggestion(suggestion),
 * });
 *
 * autocomplete.activate('file', { line: 1, column: 5 });   // User typed @
 * autocomplete.setQuery('src/');                           // User continues typing
 * autocomplete.setSuggestions(fileSuggestions);            // Backend provides results
 * autocomplete.selectNext();                               // User presses down arrow
 * autocomplete.acceptSuggestion();                         // User presses Enter
 * ```
 */

// =============================================================================
// Types and Interfaces
// =============================================================================

/**
 * Type of autocomplete trigger.
 *
 * - file: Triggered by @ character, searches repository files
 * - workflow: Triggered by / character, searches available workflows
 * - workspace: Automatic suggestions from repository tokens
 */
export type TriggerType = 'file' | 'workflow' | 'workspace';

/**
 * Cursor position where autocomplete was triggered.
 */
export interface TriggerPosition {
  /** Line number (0-indexed) */
  line: number;
  /** Column position (0-indexed) */
  column: number;
}

/**
 * A suggestion item in the autocomplete popup.
 */
export interface Suggestion {
  /** Unique identifier for this suggestion */
  id: string;
  /** Display label for the suggestion */
  label: string;
  /** Optional detail text (e.g., file path, description) */
  detail?: string;
  /** Type of suggestion */
  type: TriggerType;
  /** Text to insert when accepting this suggestion */
  insertText: string;
  /** Score used for ranking (higher = better match) */
  sortScore: number;
}

/**
 * Tab acceptance state for ghost text behavior.
 *
 * The autocomplete supports progressive acceptance via Tab:
 * 1. First Tab accepts the shared continuation (common prefix among all suggestions)
 * 2. Second Tab accepts the shortest completion
 * 3. Third Tab (or if only one suggestion) accepts the full selected suggestion
 */
export type TabAcceptanceState = 'none' | 'shared' | 'shortest' | 'full';

/**
 * Ghost text representation with semantic parts.
 *
 * Ghost text shows inline what would be inserted:
 * - sharedContinuation: The common prefix among all matching suggestions (dimmed)
 * - shortestCompletion: The remainder to complete the shortest match (slightly brighter)
 *
 * Example: If query is "src/" and suggestions are ["src/auth/", "src/api/", "src/utils/"]
 * - sharedContinuation might be empty (no common continuation after "src/")
 * - shortestCompletion would be "api/" (shortest remaining path)
 */
export interface GhostText {
  /** Common prefix continuation shared by all suggestions */
  sharedContinuation: string;
  /** Remainder to complete the shortest match */
  shortestCompletion: string;
  /** Full text that would be shown (shared + shortest) */
  fullText: string;
}

/**
 * Configuration for the autocomplete ViewModel.
 */
export interface AutocompleteConfig {
  /** Callback when autocomplete is activated */
  onActivate?: (type: TriggerType, position: TriggerPosition) => void;
  /** Callback when autocomplete is deactivated */
  onDeactivate?: () => void;
  /** Callback when query changes (for debounced search) */
  onQueryChange?: (query: string, type: TriggerType) => void;
  /** Callback when a suggestion is accepted */
  onAccept?: (suggestion: Suggestion) => void;
  /** Callback when ghost text is accepted (Tab key) */
  onAcceptGhostText?: (text: string, state: TabAcceptanceState) => void;
  /** Maximum number of suggestions to display (default: 10) */
  maxSuggestions?: number;
  /** Minimum query length before showing suggestions (default: 0) */
  minQueryLength?: number;
}

// =============================================================================
// Pure Helper Functions (exported for unit testing)
// =============================================================================

/**
 * Detects trigger type from a character.
 *
 * @param char - Character to check
 * @returns Trigger type if character is a trigger, null otherwise
 */
export function detectTrigger(char: string): TriggerType | null {
  if (char === '@') {
    return 'file';
  }
  if (char === '/') {
    return 'workflow';
  }
  return null;
}

/**
 * Gets the trigger character for a given type.
 *
 * @param type - Trigger type
 * @returns Trigger character
 */
export function getTriggerChar(type: TriggerType): string {
  switch (type) {
    case 'file':
      return '@';
    case 'workflow':
      return '/';
    case 'workspace':
      return '';
  }
}

/**
 * Performs fuzzy matching of a query against a label.
 *
 * Simple fuzzy matching: checks if all characters in the query
 * appear in the label in order (case-insensitive).
 *
 * @param query - Search query
 * @param label - Label to match against
 * @returns True if query fuzzy matches label
 */
export function fuzzyMatch(query: string, label: string): boolean {
  if (query.length === 0) {
    return true;
  }

  const queryLower = query.toLowerCase();
  const labelLower = label.toLowerCase();

  let queryIndex = 0;
  for (let i = 0; i < labelLower.length && queryIndex < queryLower.length; i++) {
    if (labelLower[i] === queryLower[queryIndex]) {
      queryIndex++;
    }
  }

  return queryIndex === queryLower.length;
}

/**
 * Calculates a fuzzy match score.
 *
 * Higher scores indicate better matches:
 * - Exact prefix match gets highest score
 * - Consecutive character matches boost score
 * - Earlier matches are preferred
 *
 * @param query - Search query
 * @param label - Label to score
 * @returns Score (higher is better), -1 if no match
 */
export function calculateFuzzyScore(query: string, label: string): number {
  if (query.length === 0) {
    return 0;
  }

  const queryLower = query.toLowerCase();
  const labelLower = label.toLowerCase();

  // Check for exact prefix match (highest priority)
  if (labelLower.startsWith(queryLower)) {
    return 1000 + (1000 - label.length); // Prefer shorter matches
  }

  let score = 0;
  let queryIndex = 0;
  let consecutiveMatches = 0;
  let lastMatchIndex = -1;

  for (let i = 0; i < labelLower.length && queryIndex < queryLower.length; i++) {
    if (labelLower[i] === queryLower[queryIndex]) {
      // Earlier matches score higher
      score += 100 - i;

      // Consecutive matches get bonus
      if (lastMatchIndex === i - 1) {
        consecutiveMatches++;
        score += consecutiveMatches * 50;
      } else {
        consecutiveMatches = 0;
      }

      // Match at word boundary (after / or _) gets bonus
      if (
        i === 0 ||
        labelLower[i - 1] === '/' ||
        labelLower[i - 1] === '_' ||
        labelLower[i - 1] === '-'
      ) {
        score += 25;
      }

      lastMatchIndex = i;
      queryIndex++;
    }
  }

  // No match if not all query characters found
  if (queryIndex < queryLower.length) {
    return -1;
  }

  // Prefer shorter labels
  score += Math.max(0, 100 - label.length);

  return score;
}

/**
 * Filters and ranks suggestions based on query.
 *
 * @param suggestions - All available suggestions
 * @param query - Current search query
 * @param maxResults - Maximum results to return
 * @returns Filtered and ranked suggestions
 */
export function filterAndRankSuggestions(
  suggestions: Suggestion[],
  query: string,
  maxResults: number,
): Suggestion[] {
  // Score all suggestions
  const scored = suggestions
    .map(suggestion => ({
      suggestion,
      score: calculateFuzzyScore(query, suggestion.label),
    }))
    .filter(({ score }) => score >= 0);

  // Sort by score (descending), then by original sortScore
  scored.sort((a, b) => {
    if (b.score !== a.score) {
      return b.score - a.score;
    }
    return b.suggestion.sortScore - a.suggestion.sortScore;
  });

  // Return top results with updated scores
  return scored.slice(0, maxResults).map(({ suggestion, score }) => ({
    ...suggestion,
    sortScore: score,
  }));
}

/**
 * Calculates the shared continuation among all suggestions.
 *
 * This is the longest common prefix of all suggestion insertTexts
 * after the current query.
 *
 * @param suggestions - Suggestions to analyze
 * @param query - Current query (to exclude from comparison)
 * @returns Shared continuation string (may be empty)
 */
export function calculateSharedContinuation(suggestions: Suggestion[], query: string): string {
  if (suggestions.length === 0) {
    return '';
  }

  // Get remaining text after query for each suggestion
  const remainingTexts = suggestions.map(s => {
    const insertLower = s.insertText.toLowerCase();
    const queryLower = query.toLowerCase();

    if (insertLower.startsWith(queryLower)) {
      return s.insertText.slice(query.length);
    }
    return s.insertText;
  });

  if (remainingTexts.length === 0 || remainingTexts[0]!.length === 0) {
    return '';
  }

  // Find longest common prefix
  let commonPrefix = remainingTexts[0]!;

  for (let i = 1; i < remainingTexts.length; i++) {
    const text = remainingTexts[i]!;
    let j = 0;
    while (
      j < commonPrefix.length &&
      j < text.length &&
      commonPrefix[j]!.toLowerCase() === text[j]!.toLowerCase()
    ) {
      j++;
    }
    commonPrefix = commonPrefix.slice(0, j);
    if (commonPrefix.length === 0) {
      break;
    }
  }

  return commonPrefix;
}

/**
 * Calculates the shortest completion among all suggestions.
 *
 * Returns the insertText of the shortest suggestion, minus the query.
 *
 * @param suggestions - Suggestions to analyze
 * @param query - Current query
 * @returns Shortest completion string
 */
export function calculateShortestCompletion(suggestions: Suggestion[], query: string): string {
  if (suggestions.length === 0) {
    return '';
  }

  // Find suggestion with shortest insertText
  let shortest = suggestions[0]!;
  for (const suggestion of suggestions) {
    if (suggestion.insertText.length < shortest.insertText.length) {
      shortest = suggestion;
    }
  }

  // Return remaining text after query
  const insertLower = shortest.insertText.toLowerCase();
  const queryLower = query.toLowerCase();

  if (insertLower.startsWith(queryLower)) {
    return shortest.insertText.slice(query.length);
  }

  return shortest.insertText;
}

/**
 * Calculates complete ghost text structure.
 *
 * @param suggestions - Ranked suggestions
 * @param query - Current query
 * @returns Ghost text structure with shared continuation and shortest completion
 */
export function calculateGhostText(suggestions: Suggestion[], query: string): GhostText | null {
  if (suggestions.length === 0) {
    return null;
  }

  const sharedContinuation = calculateSharedContinuation(suggestions, query);
  const shortestFull = calculateShortestCompletion(suggestions, query);

  // The shortest completion is the part after the shared continuation
  let shortestCompletion = '';
  if (shortestFull.length > sharedContinuation.length) {
    shortestCompletion = shortestFull.slice(sharedContinuation.length);
  }

  const fullText = sharedContinuation + shortestCompletion;

  // Don't show empty ghost text
  if (fullText.length === 0) {
    return null;
  }

  return {
    sharedContinuation,
    shortestCompletion,
    fullText,
  };
}

/**
 * Determines if a character should deactivate autocomplete.
 *
 * @param char - Character to check
 * @param query - Current query
 * @returns True if autocomplete should deactivate
 */
export function shouldDeactivateOnChar(char: string, query: string): boolean {
  // Escape always deactivates (handled separately in ViewModel)
  // Space deactivates if query is empty
  if (char === ' ' && query.length === 0) {
    return true;
  }

  // Tab and Enter are handled separately for acceptance
  return false;
}

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for Autocomplete.
 *
 * Manages state for file/workflow autocomplete in task description:
 * - Activation/deactivation based on trigger characters
 * - Query management and fuzzy filtering
 * - Suggestion ranking and selection
 * - Ghost text calculation for inline completion
 * - Keyboard navigation (up/down/tab/enter/escape)
 * - Loading state for background searches
 * - Trigger position tracking for popup placement
 *
 * This ViewModel exposes semantic state (enums, booleans) rather than
 * presentation values. The View layer handles mapping to colors, CSS classes,
 * and icons.
 */
export class AutocompleteVM {
  private config: AutocompleteConfig;
  private _isActive: boolean = false;
  private _triggerType: TriggerType | null = null;
  private _query: string = '';
  private _allSuggestions: Suggestion[] = [];
  private _filteredSuggestions: Suggestion[] = [];
  private _selectedIndex: number = 0;
  private _isLoading: boolean = false;
  private _triggerPosition: TriggerPosition | null = null;
  private _tabAcceptanceState: TabAcceptanceState = 'none';
  private readonly _maxSuggestions: number;
  private readonly _minQueryLength: number;

  /**
   * Creates a new AutocompleteVM instance.
   *
   * @param config - Configuration with callbacks and limits
   */
  constructor(config: AutocompleteConfig = {}) {
    this.config = config;
    this._maxSuggestions = config.maxSuggestions ?? 10;
    this._minQueryLength = config.minQueryLength ?? 0;
  }

  // ---------------------------------------------------------------------------
  // Activation State
  // ---------------------------------------------------------------------------

  /**
   * Gets whether autocomplete is currently active.
   */
  get isActive(): boolean {
    return this._isActive;
  }

  /**
   * Gets the current trigger type.
   *
   * Returns null if autocomplete is not active.
   */
  get triggerType(): TriggerType | null {
    return this._triggerType;
  }

  /**
   * Activates autocomplete with a specific trigger type.
   *
   * @param type - Type of autocomplete to activate
   * @param position - Cursor position where triggered
   */
  activate(type: TriggerType, position: TriggerPosition): void {
    if (this._isActive && this._triggerType === type) {
      return; // Already active with same type
    }

    this._isActive = true;
    this._triggerType = type;
    this._triggerPosition = { ...position };
    this._query = '';
    this._selectedIndex = 0;
    this._tabAcceptanceState = 'none';
    this._filteredSuggestions = this.filterCurrentSuggestions();

    if (this.config.onActivate) {
      this.config.onActivate(type, position);
    }
  }

  /**
   * Deactivates autocomplete and resets state.
   */
  deactivate(): void {
    if (!this._isActive) {
      return;
    }

    this._isActive = false;
    this._triggerType = null;
    this._query = '';
    this._selectedIndex = 0;
    this._isLoading = false;
    this._triggerPosition = null;
    this._tabAcceptanceState = 'none';
    this._filteredSuggestions = [];

    if (this.config.onDeactivate) {
      this.config.onDeactivate();
    }
  }

  // ---------------------------------------------------------------------------
  // Query Management
  // ---------------------------------------------------------------------------

  /**
   * Gets the current search query (after trigger character).
   */
  get query(): string {
    return this._query;
  }

  /**
   * Sets the current search query.
   *
   * Updates filtered suggestions and resets selection to first item.
   *
   * @param query - New query string
   */
  setQuery(query: string): void {
    if (this._query === query) {
      return;
    }

    this._query = query;
    this._selectedIndex = 0;
    this._tabAcceptanceState = 'none';
    this._filteredSuggestions = this.filterCurrentSuggestions();

    if (this.config.onQueryChange && this._triggerType) {
      this.config.onQueryChange(query, this._triggerType);
    }
  }

  /**
   * Appends a character to the current query.
   *
   * @param char - Character to append
   */
  appendToQuery(char: string): void {
    this.setQuery(this._query + char);
  }

  /**
   * Removes the last character from the query.
   *
   * If query becomes empty, may deactivate depending on context.
   */
  backspace(): void {
    if (this._query.length > 0) {
      this.setQuery(this._query.slice(0, -1));
    }
  }

  // ---------------------------------------------------------------------------
  // Suggestions Management
  // ---------------------------------------------------------------------------

  /**
   * Gets the current filtered and ranked suggestions.
   */
  get suggestions(): Suggestion[] {
    return this._filteredSuggestions;
  }

  /**
   * Gets the currently selected suggestion index.
   */
  get selectedIndex(): number {
    return this._selectedIndex;
  }

  /**
   * Gets the currently selected suggestion, if any.
   */
  get selectedSuggestion(): Suggestion | null {
    if (this._selectedIndex >= 0 && this._selectedIndex < this._filteredSuggestions.length) {
      return this._filteredSuggestions[this._selectedIndex]!;
    }
    return null;
  }

  /**
   * Sets all available suggestions (typically from external source).
   *
   * Re-filters based on current query.
   *
   * @param suggestions - New suggestion list
   */
  setSuggestions(suggestions: Suggestion[]): void {
    this._allSuggestions = [...suggestions];
    this._filteredSuggestions = this.filterCurrentSuggestions();

    // Reset selection if out of bounds
    if (this._selectedIndex >= this._filteredSuggestions.length) {
      this._selectedIndex = Math.max(0, this._filteredSuggestions.length - 1);
    }

    this._isLoading = false;
  }

  /**
   * Clears all suggestions.
   */
  clearSuggestions(): void {
    this._allSuggestions = [];
    this._filteredSuggestions = [];
    this._selectedIndex = 0;
  }

  /**
   * Whether there are any suggestions to display.
   */
  get hasSuggestions(): boolean {
    return this._filteredSuggestions.length > 0;
  }

  /**
   * Number of filtered suggestions.
   */
  get suggestionCount(): number {
    return this._filteredSuggestions.length;
  }

  /**
   * Whether there is exactly one suggestion.
   *
   * Used for immediate full completion behavior.
   */
  get hasSingleSuggestion(): boolean {
    return this._filteredSuggestions.length === 1;
  }

  // ---------------------------------------------------------------------------
  // Navigation
  // ---------------------------------------------------------------------------

  /**
   * Selects the next suggestion in the list.
   *
   * Wraps around to the first suggestion when at the end.
   */
  selectNext(): void {
    if (this._filteredSuggestions.length === 0) {
      return;
    }

    this._selectedIndex = (this._selectedIndex + 1) % this._filteredSuggestions.length;
    this._tabAcceptanceState = 'none';
  }

  /**
   * Selects the previous suggestion in the list.
   *
   * Wraps around to the last suggestion when at the beginning.
   */
  selectPrevious(): void {
    if (this._filteredSuggestions.length === 0) {
      return;
    }

    this._selectedIndex =
      (this._selectedIndex - 1 + this._filteredSuggestions.length) %
      this._filteredSuggestions.length;
    this._tabAcceptanceState = 'none';
  }

  /**
   * Selects a suggestion at a specific index.
   *
   * @param index - Index to select
   * @returns True if selection was valid
   */
  selectAt(index: number): boolean {
    if (index < 0 || index >= this._filteredSuggestions.length) {
      return false;
    }

    this._selectedIndex = index;
    this._tabAcceptanceState = 'none';
    return true;
  }

  // ---------------------------------------------------------------------------
  // Ghost Text
  // ---------------------------------------------------------------------------

  /**
   * Gets the current ghost text for inline completion preview.
   *
   * Returns null if no ghost text should be shown.
   */
  get ghostText(): GhostText | null {
    if (!this._isActive || this._filteredSuggestions.length === 0) {
      return null;
    }

    return calculateGhostText(this._filteredSuggestions, this._query);
  }

  /**
   * Gets the ghost text as a simple string for display.
   *
   * Returns null if no ghost text available.
   */
  get ghostTextString(): string | null {
    const gt = this.ghostText;
    return gt ? gt.fullText : null;
  }

  // ---------------------------------------------------------------------------
  // Tab Acceptance State
  // ---------------------------------------------------------------------------

  /**
   * Gets the current tab acceptance state.
   *
   * Tracks progression through shared -> shortest -> full acceptance.
   */
  get tabAcceptanceState(): TabAcceptanceState {
    return this._tabAcceptanceState;
  }

  /**
   * Gets the text that would be accepted on the next Tab press.
   *
   * @returns Text to accept, or null if nothing to accept
   */
  getNextTabAcceptText(): string | null {
    if (!this._isActive || this._filteredSuggestions.length === 0) {
      return null;
    }

    const ghost = this.ghostText;
    const selected = this.selectedSuggestion;

    // Single suggestion: always accept full
    if (this.hasSingleSuggestion && selected) {
      return selected.insertText.slice(this._query.length);
    }

    switch (this._tabAcceptanceState) {
      case 'none':
        // First Tab: accept shared continuation if available, otherwise shortest
        if (ghost && ghost.sharedContinuation.length > 0) {
          return ghost.sharedContinuation;
        }
        // Fall through to shortest
        if (ghost && ghost.fullText.length > 0) {
          return ghost.fullText;
        }
        return null;

      case 'shared':
        // Second Tab: accept shortest completion
        if (ghost && ghost.shortestCompletion.length > 0) {
          return ghost.shortestCompletion;
        }
        // If no shortest, accept selected
        if (selected) {
          return selected.insertText.slice(this._query.length);
        }
        return null;

      case 'shortest':
      case 'full':
        // Third+ Tab: accept full selected suggestion
        if (selected) {
          const remaining = selected.insertText.slice(this._query.length);
          // Subtract already accepted ghost text
          if (ghost) {
            const accepted = ghost.fullText;
            if (remaining.startsWith(accepted)) {
              return remaining.slice(accepted.length);
            }
          }
          return remaining;
        }
        return null;
    }
  }

  // ---------------------------------------------------------------------------
  // Acceptance Actions
  // ---------------------------------------------------------------------------

  /**
   * Accepts the currently selected suggestion.
   *
   * Deactivates autocomplete after acceptance.
   *
   * @returns The accepted suggestion, or null if none selected
   */
  acceptSuggestion(): Suggestion | null {
    const suggestion = this.selectedSuggestion;
    if (!suggestion) {
      return null;
    }

    if (this.config.onAccept) {
      this.config.onAccept(suggestion);
    }

    this.deactivate();
    return suggestion;
  }

  /**
   * Accepts ghost text based on current Tab acceptance state.
   *
   * Progresses through: shared -> shortest -> full
   *
   * @returns The accepted text, or null if nothing to accept
   */
  acceptGhostText(): string | null {
    const text = this.getNextTabAcceptText();
    if (!text) {
      return null;
    }

    const ghost = this.ghostText;
    let nextState = this._tabAcceptanceState;

    // Determine next state
    if (this.hasSingleSuggestion) {
      // Single suggestion: accept full and deactivate
      nextState = 'full';
    } else {
      switch (this._tabAcceptanceState) {
        case 'none':
          if (ghost && ghost.sharedContinuation.length > 0) {
            nextState = 'shared';
          } else {
            nextState = 'shortest';
          }
          break;
        case 'shared':
          nextState = 'shortest';
          break;
        case 'shortest':
        case 'full':
          nextState = 'full';
          break;
      }
    }

    // Append accepted text to query
    this._query += text;
    this._tabAcceptanceState = nextState;

    if (this.config.onAcceptGhostText) {
      this.config.onAcceptGhostText(text, nextState);
    }

    // Re-filter with new query
    this._filteredSuggestions = this.filterCurrentSuggestions();

    // If full acceptance or no more suggestions, deactivate
    if (nextState === 'full' || this._filteredSuggestions.length === 0) {
      this.deactivate();
    }

    return text;
  }

  // ---------------------------------------------------------------------------
  // Loading State
  // ---------------------------------------------------------------------------

  /**
   * Gets whether a background search is in progress.
   */
  get isLoading(): boolean {
    return this._isLoading;
  }

  /**
   * Sets the loading state.
   *
   * @param loading - Whether loading is in progress
   */
  setLoading(loading: boolean): void {
    this._isLoading = loading;
  }

  /**
   * Starts a loading operation.
   */
  startLoading(): void {
    this._isLoading = true;
  }

  /**
   * Completes a loading operation.
   */
  completeLoading(): void {
    this._isLoading = false;
  }

  // ---------------------------------------------------------------------------
  // Trigger Position
  // ---------------------------------------------------------------------------

  /**
   * Gets the cursor position where autocomplete was triggered.
   *
   * Useful for positioning the popup near the trigger character.
   */
  get triggerPosition(): TriggerPosition | null {
    if (!this._isActive) {
      return null;
    }
    return this._triggerPosition ? { ...this._triggerPosition } : null;
  }

  // ---------------------------------------------------------------------------
  // Keyboard Handling Helpers
  // ---------------------------------------------------------------------------

  /**
   * Handles a character input.
   *
   * If autocomplete is not active, checks for trigger characters.
   * If active, appends to query or deactivates based on character.
   *
   * @param char - Character that was typed
   * @param position - Current cursor position
   * @returns True if the character was handled by autocomplete
   */
  handleChar(char: string, position: TriggerPosition): boolean {
    if (!this._isActive) {
      // Check for trigger
      const trigger = detectTrigger(char);
      if (trigger) {
        this.activate(trigger, position);
        return true;
      }
      return false;
    }

    // Check for deactivation
    if (shouldDeactivateOnChar(char, this._query)) {
      this.deactivate();
      return false;
    }

    // Append to query
    this.appendToQuery(char);
    return true;
  }

  /**
   * Handles the Escape key.
   *
   * Always deactivates if active.
   *
   * @returns True if escape was handled (autocomplete was active)
   */
  handleEscape(): boolean {
    if (this._isActive) {
      this.deactivate();
      return true;
    }
    return false;
  }

  /**
   * Handles the Tab key.
   *
   * Accepts ghost text progressively.
   *
   * @returns True if tab was handled
   */
  handleTab(): boolean {
    if (!this._isActive) {
      return false;
    }

    const result = this.acceptGhostText();
    return result !== null;
  }

  /**
   * Handles the Enter key.
   *
   * Accepts the selected suggestion.
   *
   * @returns True if enter was handled
   */
  handleEnter(): boolean {
    if (!this._isActive || this._filteredSuggestions.length === 0) {
      return false;
    }

    this.acceptSuggestion();
    return true;
  }

  /**
   * Handles the ArrowDown key.
   *
   * Selects next suggestion.
   *
   * @returns True if arrow was handled
   */
  handleArrowDown(): boolean {
    if (!this._isActive) {
      return false;
    }

    this.selectNext();
    return true;
  }

  /**
   * Handles the ArrowUp key.
   *
   * Selects previous suggestion.
   *
   * @returns True if arrow was handled
   */
  handleArrowUp(): boolean {
    if (!this._isActive) {
      return false;
    }

    this.selectPrevious();
    return true;
  }

  /**
   * Handles the Backspace key.
   *
   * Removes last character from query, or deactivates if query is empty.
   *
   * @returns True if backspace was handled
   */
  handleBackspace(): boolean {
    if (!this._isActive) {
      return false;
    }

    if (this._query.length === 0) {
      this.deactivate();
      return true;
    }

    this.backspace();
    return true;
  }

  // ---------------------------------------------------------------------------
  // Configuration
  // ---------------------------------------------------------------------------

  /**
   * Gets the maximum number of suggestions to display.
   */
  get maxSuggestions(): number {
    return this._maxSuggestions;
  }

  /**
   * Gets the minimum query length before filtering.
   */
  get minQueryLength(): number {
    return this._minQueryLength;
  }

  // ---------------------------------------------------------------------------
  // Computed Properties
  // ---------------------------------------------------------------------------

  /**
   * Whether the popup should be shown.
   *
   * True when active and either loading or has suggestions.
   */
  get shouldShowPopup(): boolean {
    return this._isActive && (this._isLoading || this._filteredSuggestions.length > 0);
  }

  /**
   * Whether ghost text should be shown.
   *
   * True when active and ghost text is available.
   */
  get shouldShowGhostText(): boolean {
    return this._isActive && this.ghostText !== null;
  }

  /**
   * Summary of current autocomplete state for debugging/display.
   */
  get stateSummary(): string {
    if (!this._isActive) {
      return 'inactive';
    }

    const parts = [this._triggerType ?? 'unknown'];

    if (this._query) {
      parts.push(`query: "${this._query}"`);
    }

    parts.push(`${this._filteredSuggestions.length} suggestions`);

    if (this._isLoading) {
      parts.push('loading');
    }

    return parts.join(' / ');
  }

  // ---------------------------------------------------------------------------
  // Private Methods
  // ---------------------------------------------------------------------------

  /**
   * Filters and ranks suggestions based on current query.
   */
  private filterCurrentSuggestions(): Suggestion[] {
    if (this._query.length < this._minQueryLength) {
      return this._allSuggestions.slice(0, this._maxSuggestions);
    }

    return filterAndRankSuggestions(this._allSuggestions, this._query, this._maxSuggestions);
  }
}
