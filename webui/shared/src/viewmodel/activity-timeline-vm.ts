/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M-ENH-4: Activity Timeline ViewModel
 *
 * Container ViewModel for the activity timeline, managing scroll behavior,
 * auto-follow, card list state, hero card docking, forking, and search.
 *
 * ## M0 Foundation: Canonical Terminology
 *
 * This timeline renders `ActivityCard` entries that can be classified using
 * the canonical terminology from specs/Glossary.md:
 *
 * - **ToolInvocation**: LLM-initiated tool call (thought, edited, read, deleted cards)
 * - **ShellExecution**: Shell command via terminal/create (ran cards for bash/shell)
 * - **ProcessExecution**: Command-trace shim process (augments parent ShellExecution)
 *
 * Individual cards are managed by `ActivityCardVM` (M-ENH-5), which includes
 * an `executionKind` field for canonical classification.
 *
 * ## Related State Models
 *
 * - `state/activity-rows.ts`: Compact ActivityRow for task card 3-line summary
 * - `viewmodel/activity-card-vm.ts`: Full ActivityCardVM for timeline cards
 *
 * Both use compatible canonical terminology (ToolKind / ExecutionKind).
 *
 * ## Architecture Pattern
 *
 * This is a pure ViewModel with no framework dependencies.
 * All logic (auto-follow, forking, dimming, search) is synchronous state management.
 * The View layer handles actual scrolling, rendering, and visual effects.
 *
 * ## Key Behaviors
 *
 * - Auto-follow disables when user scrolls up, re-enables when scrolled to bottom
 * - Fork position determines which cards are dimmed (cards after fork point)
 * - Hero card docking happens when the active card scrolls out of view
 * - Search navigates through matching cards
 *
 * ## Usage
 *
 * ```typescript
 * const timeline = new ActivityTimelineVM({
 *   onCardSelect: (id) => handleCardSelect(id),
 *   onScrollRequest: (id) => scrollToCard(id),
 * });
 *
 * timeline.addCard({ id: '1', type: 'thought', timestamp: new Date(), content: {} });
 * timeline.selectCard('1');
 * timeline.toggleAutoFollow();
 * timeline.setForkPosition(0);
 * timeline.startSearch('test');
 * ```
 *
 * @see specs/Glossary.md for canonical terminology
 * @see state/activity-rows.ts for ActivityRow (compact summary)
 * @see viewmodel/activity-card-vm.ts for ActivityCardVM (full card)
 */

import { format, t, tn } from '../l10n';

// =============================================================================
// Types and Interfaces
// =============================================================================

/**
 * Types of activity cards in the timeline.
 *
 * Semantic enum - View layer maps to icons and styling.
 *
 * - thought: Agent thinking/reasoning
 * - ran: Tool/command execution
 * - edited: File modifications
 * - read: File reading
 * - deleted: File deletion
 * - completed: Task completion
 * - user: User instructions/messages
 */
export type ActivityCardType =
  | 'thought'
  | 'ran'
  | 'edited'
  | 'read'
  | 'deleted'
  | 'completed'
  | 'user'
  | 'plan'
  | 'sub-agent'
  | 'delegation'
  | 'orchestration'
  | 'llm-request'
  | 'agent-question'
  | 'anti-halting';

/**
 * Represents a single activity card in the timeline.
 *
 * This is the basic structure - detailed type-specific content
 * will be handled by the ActivityCardVM (M-ENH-5).
 */
export interface ActivityCard {
  /** Unique identifier for the card */
  id: string;
  /** Type of activity this card represents */
  type: ActivityCardType;
  /** When the activity occurred */
  timestamp: Date;
  /** Type-specific content (structure depends on type) */
  content: unknown;
  /**
   * The model that produced the event, when the event names one (its
   * `model`): the row's sender instead of the session's model.
   */
  model?: string;
}

/**
 * State for timeline search functionality.
 *
 * Tracks the current search query, matching card IDs,
 * and the currently highlighted match.
 */
export interface TimelineSearchState {
  /** Current search query string */
  query: string;
  /** Card IDs that match the search query */
  matches: string[];
  /** Index of currently highlighted match (0-based) */
  currentMatchIndex: number;
}

/**
 * Configuration for the activity timeline ViewModel.
 */
export interface ActivityTimelineConfig {
  /** Callback when a card is selected */
  onCardSelect?: (cardId: string | null) => void;
  /** Callback when scroll to card is requested */
  onScrollRequest?: (cardId: string) => void;
  /** Callback when auto-follow state changes */
  onAutoFollowChange?: (isFollowing: boolean) => void;
  /** Callback when fork position changes */
  onForkChange?: (position: number | null) => void;
  /** Callback when search state changes */
  onSearchChange?: (state: TimelineSearchState | null) => void;
  /** Callback when sub-agent navigation changes */
  onSubAgentNavigate?: (subAgentId: string | null) => void;
  /** Threshold for considering scroll at bottom (default: 50 pixels) */
  scrollBottomThreshold?: number;
}

// =============================================================================
// Pure Helper Functions (exported for unit testing)
// =============================================================================

/**
 * Calculates which card IDs should be dimmed based on fork position.
 *
 * Cards at indices greater than the fork position are dimmed.
 *
 * @param cards - Array of cards
 * @param forkPosition - Index where fork is positioned (null = no fork)
 * @returns Set of card IDs that should be dimmed
 */
export function calculateDimmedCardIds(
  cards: readonly ActivityCard[],
  forkPosition: number | null,
): Set<string> {
  const dimmed = new Set<string>();

  if (forkPosition === null) {
    return dimmed;
  }

  // Dim all cards after the fork position
  for (let i = forkPosition + 1; i < cards.length; i++) {
    const card = cards[i];
    if (card) {
      dimmed.add(card.id);
    }
  }

  return dimmed;
}

/**
 * Finds card IDs that match a search query.
 *
 * Searches card content for the query string (case-insensitive).
 * For simplicity, converts content to string for searching.
 *
 * @param cards - Array of cards to search
 * @param query - Search query string
 * @returns Array of matching card IDs
 */
export function findMatchingCards(cards: readonly ActivityCard[], query: string): string[] {
  if (!query.trim()) {
    return [];
  }

  const lowerQuery = query.toLowerCase();
  const matches: string[] = [];

  for (const card of cards) {
    // Search in content (convert to string for searching)
    const contentStr = JSON.stringify(card.content).toLowerCase();
    if (contentStr.includes(lowerQuery)) {
      matches.push(card.id);
    }
  }

  return matches;
}

/**
 * Finds the index of a card by ID.
 *
 * @param cards - Array of cards
 * @param cardId - ID to find
 * @returns Index of the card, or -1 if not found
 */
export function findCardIndex(cards: readonly ActivityCard[], cardId: string): number {
  return cards.findIndex(card => card.id === cardId);
}

/**
 * Determines if scroll position is at the bottom.
 *
 * @param scrollPosition - Current scroll offset
 * @param maxScrollPosition - Maximum possible scroll position
 * @param threshold - Threshold in pixels for "close to bottom"
 * @returns True if considered at bottom
 */
export function isScrollAtBottom(
  scrollPosition: number,
  maxScrollPosition: number,
  threshold: number,
): boolean {
  // At bottom if scroll position is within threshold of max
  return scrollPosition >= maxScrollPosition - threshold;
}

// =============================================================================
// ViewModel Class
// =============================================================================

/**
 * ViewModel for the Activity Timeline container.
 *
 * Manages state for the activity timeline:
 * - Card list and ordering
 * - Card selection and navigation
 * - Auto-follow behavior (scroll with new events)
 * - Hero card docking (sticky when scrolled out of view)
 * - Fork position for branching sessions
 * - Dimmed cards (after fork point)
 * - Timeline search
 * - Scroll position tracking
 *
 * This ViewModel exposes semantic state (enums, booleans, indices) rather than
 * presentation values. The View layer handles scroll logic, animations, and
 * visual effects.
 */
export class ActivityTimelineVM {
  private config: ActivityTimelineConfig;
  private _cards: ActivityCard[] = [];
  private _selectedCardId: string | null = null;
  private _isAutoFollowing: boolean = true;
  private _scrollPosition: number = 0;
  private _maxScrollPosition: number = 0;
  private _heroCardDocked: boolean = false;
  private _forkPosition: number | null = null;
  private _searchState: TimelineSearchState | null = null;
  private readonly _scrollBottomThreshold: number;

  /**
   * Creates a new ActivityTimelineVM instance.
   *
   * @param config - Configuration with callbacks
   */
  constructor(config: ActivityTimelineConfig = {}) {
    this.config = config;
    this._scrollBottomThreshold = config.scrollBottomThreshold ?? 50;
  }

  // ---------------------------------------------------------------------------
  // Card Management
  // ---------------------------------------------------------------------------

  /**
   * Gets all activity cards in the timeline.
   *
   * Returns a copy to prevent external mutation.
   */
  get cards(): ActivityCard[] {
    return [...this._cards];
  }

  /**
   * Gets the number of cards in the timeline.
   */
  get cardCount(): number {
    return this._cards.length;
  }

  /**
   * Whether the timeline has any cards.
   */
  get hasCards(): boolean {
    return this._cards.length > 0;
  }

  /**
   * Gets a card by ID.
   *
   * @param cardId - ID of the card to get
   * @returns The card, or undefined if not found
   */
  getCard(cardId: string): ActivityCard | undefined {
    return this._cards.find(card => card.id === cardId);
  }

  /**
   * Gets a card by index.
   *
   * @param index - Index of the card to get
   * @returns The card, or undefined if index is out of bounds
   */
  getCardAt(index: number): ActivityCard | undefined {
    if (index < 0 || index >= this._cards.length) {
      return undefined;
    }
    return this._cards[index];
  }

  /**
   * Gets the index of a card by ID.
   *
   * @param cardId - ID of the card
   * @returns Index of the card, or -1 if not found
   */
  getCardIndex(cardId: string): number {
    return findCardIndex(this._cards, cardId);
  }

  /**
   * Adds a card to the timeline.
   *
   * Cards are added at the end (most recent at bottom).
   * If auto-following is enabled, the selected card updates to the new card.
   *
   * @param card - Card to add
   */
  addCard(card: ActivityCard): void {
    // Check for duplicate ID
    if (this.getCard(card.id)) {
      return; // Ignore duplicate
    }

    this._cards.push(card);

    // If auto-following, select the new card
    if (this._isAutoFollowing) {
      this._selectedCardId = card.id;
      if (this.config.onCardSelect) {
        this.config.onCardSelect(card.id);
      }
    }
  }

  /**
   * Updates an existing card in-place (same ID, new content).
   *
   * Used by sub-agent cards where each SSE event updates the same card
   * rather than creating a new one.
   *
   * @param card - Card with an existing ID but updated content
   * @returns True if the card was found and updated
   */
  updateCard(card: ActivityCard): boolean {
    const index = this.getCardIndex(card.id);
    if (index === -1) {
      return false;
    }
    this._cards[index] = card;
    return true;
  }

  /**
   * Adds multiple cards to the timeline.
   *
   * @param cards - Cards to add
   */
  addCards(cards: ActivityCard[]): void {
    for (const card of cards) {
      this.addCard(card);
    }
  }

  /**
   * Removes a card from the timeline.
   *
   * If the removed card was selected, clears selection.
   * If the removed card was at/before fork, adjusts fork position.
   *
   * @param cardId - ID of the card to remove
   * @returns True if the card was found and removed
   */
  removeCard(cardId: string): boolean {
    const index = this.getCardIndex(cardId);
    if (index === -1) {
      return false;
    }

    this._cards.splice(index, 1);

    // Clear selection if removed card was selected
    if (this._selectedCardId === cardId) {
      this._selectedCardId = null;
      if (this.config.onCardSelect) {
        this.config.onCardSelect(null);
      }
    }

    // Adjust fork position if necessary
    if (this._forkPosition !== null) {
      if (index <= this._forkPosition) {
        // Card removed at or before fork, decrement fork position
        this._forkPosition = Math.max(0, this._forkPosition - 1);
        // If no more cards, clear fork
        if (this._cards.length === 0) {
          this._forkPosition = null;
        }
        if (this.config.onForkChange) {
          this.config.onForkChange(this._forkPosition);
        }
      }
    }

    // Update search matches if searching
    if (this._searchState) {
      this.updateSearchMatches();
    }

    return true;
  }

  /**
   * Clears all cards from the timeline.
   *
   * Also resets selection, fork position, and search state.
   */
  clearCards(): void {
    this._cards = [];
    this._selectedCardId = null;
    this._forkPosition = null;
    this._searchState = null;

    if (this.config.onCardSelect) {
      this.config.onCardSelect(null);
    }
    if (this.config.onForkChange) {
      this.config.onForkChange(null);
    }
    if (this.config.onSearchChange) {
      this.config.onSearchChange(null);
    }
  }

  /**
   * Gets the first card in the timeline.
   */
  get firstCard(): ActivityCard | undefined {
    return this._cards[0];
  }

  /**
   * Gets the last card in the timeline.
   */
  get lastCard(): ActivityCard | undefined {
    return this._cards[this._cards.length - 1];
  }

  // ---------------------------------------------------------------------------
  // Selection
  // ---------------------------------------------------------------------------

  /**
   * Gets the currently selected card ID.
   */
  get selectedCardId(): string | null {
    return this._selectedCardId;
  }

  /**
   * Gets the currently selected card.
   */
  get selectedCard(): ActivityCard | undefined {
    if (!this._selectedCardId) {
      return undefined;
    }
    return this.getCard(this._selectedCardId);
  }

  /**
   * Gets the index of the currently selected card.
   */
  get selectedCardIndex(): number {
    if (!this._selectedCardId) {
      return -1;
    }
    return this.getCardIndex(this._selectedCardId);
  }

  /**
   * Whether a card is currently selected.
   */
  get hasSelection(): boolean {
    return this._selectedCardId !== null;
  }

  /**
   * Selects a card by ID.
   *
   * If the card doesn't exist, selection is cleared.
   * Selecting a card disables auto-follow.
   *
   * @param cardId - ID of the card to select, or null to clear selection
   */
  selectCard(cardId: string | null): void {
    if (cardId === null) {
      this._selectedCardId = null;
      if (this.config.onCardSelect) {
        this.config.onCardSelect(null);
      }
      return;
    }

    const card = this.getCard(cardId);
    if (!card) {
      // Card not found, clear selection
      this._selectedCardId = null;
      if (this.config.onCardSelect) {
        this.config.onCardSelect(null);
      }
      return;
    }

    this._selectedCardId = cardId;

    // Manually selecting a card disables auto-follow
    this._isAutoFollowing = false;
    if (this.config.onAutoFollowChange) {
      this.config.onAutoFollowChange(false);
    }

    if (this.config.onCardSelect) {
      this.config.onCardSelect(cardId);
    }
  }

  /**
   * Selects the next card in the timeline.
   *
   * Wraps to the first card if at the end.
   *
   * @returns True if selection changed
   */
  selectNextCard(): boolean {
    if (this._cards.length === 0) {
      return false;
    }

    const currentIndex = this.selectedCardIndex;
    let nextIndex: number;

    if (currentIndex === -1) {
      // No selection, select first card
      nextIndex = 0;
    } else if (currentIndex >= this._cards.length - 1) {
      // At end, wrap to first
      nextIndex = 0;
    } else {
      nextIndex = currentIndex + 1;
    }

    const nextCard = this._cards[nextIndex];
    if (nextCard) {
      this.selectCard(nextCard.id);
      return true;
    }

    return false;
  }

  /**
   * Selects the previous card in the timeline.
   *
   * Wraps to the last card if at the beginning.
   *
   * @returns True if selection changed
   */
  selectPreviousCard(): boolean {
    if (this._cards.length === 0) {
      return false;
    }

    const currentIndex = this.selectedCardIndex;
    let prevIndex: number;

    if (currentIndex === -1) {
      // No selection, select last card
      prevIndex = this._cards.length - 1;
    } else if (currentIndex <= 0) {
      // At start, wrap to last
      prevIndex = this._cards.length - 1;
    } else {
      prevIndex = currentIndex - 1;
    }

    const prevCard = this._cards[prevIndex];
    if (prevCard) {
      this.selectCard(prevCard.id);
      return true;
    }

    return false;
  }

  /**
   * Selects the first card in the timeline.
   *
   * @returns True if selection changed
   */
  selectFirstCard(): boolean {
    const firstCard = this.firstCard;
    if (firstCard) {
      this.selectCard(firstCard.id);
      return true;
    }
    return false;
  }

  /**
   * Selects the last card in the timeline.
   *
   * @returns True if selection changed
   */
  selectLastCard(): boolean {
    const lastCard = this.lastCard;
    if (lastCard) {
      this.selectCard(lastCard.id);
      return true;
    }
    return false;
  }

  // ---------------------------------------------------------------------------
  // Auto-Follow
  // ---------------------------------------------------------------------------

  /**
   * Gets whether auto-follow is enabled.
   *
   * When enabled, the timeline automatically scrolls to show new events
   * and the selection follows the most recent card.
   */
  get isAutoFollowing(): boolean {
    return this._isAutoFollowing;
  }

  /**
   * Toggles auto-follow on/off.
   */
  toggleAutoFollow(): void {
    this._isAutoFollowing = !this._isAutoFollowing;

    if (this._isAutoFollowing && this.lastCard) {
      // When re-enabling, select the last card
      this._selectedCardId = this.lastCard.id;
      if (this.config.onCardSelect) {
        this.config.onCardSelect(this.lastCard.id);
      }
    }

    if (this.config.onAutoFollowChange) {
      this.config.onAutoFollowChange(this._isAutoFollowing);
    }
  }

  /**
   * Enables auto-follow.
   *
   * When enabled, selects the last card if available.
   */
  enableAutoFollow(): void {
    if (this._isAutoFollowing) {
      return; // Already enabled
    }

    this._isAutoFollowing = true;

    if (this.lastCard) {
      this._selectedCardId = this.lastCard.id;
      if (this.config.onCardSelect) {
        this.config.onCardSelect(this.lastCard.id);
      }
    }

    if (this.config.onAutoFollowChange) {
      this.config.onAutoFollowChange(true);
    }
  }

  /**
   * Disables auto-follow.
   */
  disableAutoFollow(): void {
    if (!this._isAutoFollowing) {
      return; // Already disabled
    }

    this._isAutoFollowing = false;
    if (this.config.onAutoFollowChange) {
      this.config.onAutoFollowChange(false);
    }
  }

  // ---------------------------------------------------------------------------
  // Scroll Position
  // ---------------------------------------------------------------------------

  /**
   * Gets the current scroll position (offset from top).
   */
  get scrollPosition(): number {
    return this._scrollPosition;
  }

  /**
   * Gets the maximum scroll position.
   */
  get maxScrollPosition(): number {
    return this._maxScrollPosition;
  }

  /**
   * Whether the scroll is at or near the bottom.
   */
  get isAtBottom(): boolean {
    return isScrollAtBottom(
      this._scrollPosition,
      this._maxScrollPosition,
      this._scrollBottomThreshold,
    );
  }

  /**
   * Updates the scroll position.
   *
   * Called by the View layer when scroll events occur.
   * If scrolled away from bottom, disables auto-follow.
   * If scrolled back to bottom, enables auto-follow.
   *
   * @param position - Current scroll offset from top
   * @param maxPosition - Maximum possible scroll position
   */
  updateScrollPosition(position: number, maxPosition: number): void {
    this._scrollPosition = position;
    this._maxScrollPosition = maxPosition;

    const atBottom = isScrollAtBottom(position, maxPosition, this._scrollBottomThreshold);

    if (atBottom && !this._isAutoFollowing) {
      // Scrolled back to bottom, re-enable auto-follow
      this.enableAutoFollow();
    } else if (!atBottom && this._isAutoFollowing) {
      // Scrolled away from bottom, disable auto-follow
      this.disableAutoFollow();
    }
  }

  /**
   * Records the scroll position without touching auto-follow: the View's
   * follow-the-bottom decides that from the user's intent (a scroll position
   * alone cannot tell the user's scroll from content growth).
   */
  recordScrollPosition(position: number, maxPosition: number): void {
    this._scrollPosition = position;
    this._maxScrollPosition = maxPosition;
  }

  /**
   * Requests the View to scroll to a specific card.
   *
   * @param cardId - ID of the card to scroll to
   */
  scrollToCard(cardId: string): void {
    const card = this.getCard(cardId);
    if (!card) {
      return;
    }

    if (this.config.onScrollRequest) {
      this.config.onScrollRequest(cardId);
    }
  }

  /**
   * Requests scroll to the first card.
   */
  scrollToFirst(): void {
    if (this.firstCard) {
      this.scrollToCard(this.firstCard.id);
    }
  }

  /**
   * Requests scroll to the last card.
   */
  scrollToLast(): void {
    if (this.lastCard) {
      this.scrollToCard(this.lastCard.id);
    }
  }

  // ---------------------------------------------------------------------------
  // Hero Card Docking
  // ---------------------------------------------------------------------------

  /**
   * Gets whether the hero card is docked.
   *
   * The hero card (active/running card) docks to the bottom of the view
   * when it scrolls out of the visible area.
   */
  get heroCardDocked(): boolean {
    return this._heroCardDocked;
  }

  /**
   * Sets the hero card docked state.
   *
   * Called by the View layer based on intersection observer or
   * scroll position calculations.
   *
   * @param docked - Whether the hero card should be docked
   */
  setHeroCardDocked(docked: boolean): void {
    this._heroCardDocked = docked;
  }

  // ---------------------------------------------------------------------------
  // Fork Position
  // ---------------------------------------------------------------------------

  /**
   * Gets the current fork position.
   *
   * The fork position is the index where the instructions card is positioned.
   * Cards after this position are dimmed (represent discarded timeline).
   * Returns null if no fork is set.
   */
  get forkPosition(): number | null {
    return this._forkPosition;
  }

  /**
   * Whether a fork is currently set.
   */
  get hasFork(): boolean {
    return this._forkPosition !== null;
  }

  /**
   * Gets the set of card IDs that should be dimmed.
   *
   * Cards after the fork position are dimmed.
   */
  get dimmedCardIds(): Set<string> {
    return calculateDimmedCardIds(this._cards, this._forkPosition);
  }

  /**
   * Checks if a specific card is dimmed.
   *
   * @param cardId - ID of the card to check
   * @returns True if the card is dimmed
   */
  isCardDimmed(cardId: string): boolean {
    return this.dimmedCardIds.has(cardId);
  }

  /**
   * Sets the fork position.
   *
   * @param position - Index where to set the fork, or null to clear
   */
  setForkPosition(position: number | null): void {
    if (position !== null) {
      // Validate position is within bounds
      if (position < 0 || position >= this._cards.length) {
        return; // Invalid position, ignore
      }
    }

    this._forkPosition = position;

    if (this.config.onForkChange) {
      this.config.onForkChange(position);
    }
  }

  /**
   * Clears the fork position.
   */
  clearFork(): void {
    this.setForkPosition(null);
  }

  /**
   * Moves the fork position up (earlier in timeline).
   *
   * @returns True if fork was moved
   */
  moveForkUp(): boolean {
    if (this._forkPosition === null || this._forkPosition <= 0) {
      return false;
    }

    this.setForkPosition(this._forkPosition - 1);
    return true;
  }

  /**
   * Moves the fork position down (later in timeline).
   *
   * @returns True if fork was moved
   */
  moveForkDown(): boolean {
    if (this._forkPosition === null) {
      return false;
    }

    if (this._forkPosition >= this._cards.length - 1) {
      return false;
    }

    this.setForkPosition(this._forkPosition + 1);
    return true;
  }

  /**
   * Sets the fork position by card ID.
   *
   * @param cardId - ID of the card to fork after
   * @returns True if fork was set
   */
  setForkAfterCard(cardId: string): boolean {
    const index = this.getCardIndex(cardId);
    if (index === -1) {
      return false;
    }

    this.setForkPosition(index);
    return true;
  }

  // ---------------------------------------------------------------------------
  // Search
  // ---------------------------------------------------------------------------

  /**
   * Gets the current search state.
   *
   * Returns null if no search is active.
   */
  get searchState(): TimelineSearchState | null {
    return this._searchState;
  }

  /**
   * Whether a search is currently active.
   */
  get isSearching(): boolean {
    return this._searchState !== null;
  }

  /**
   * Gets the current search query.
   */
  get searchQuery(): string {
    return this._searchState?.query ?? '';
  }

  /**
   * Gets the number of search matches.
   */
  get searchMatchCount(): number {
    return this._searchState?.matches.length ?? 0;
  }

  /**
   * Gets the current match index (1-based for display).
   */
  get currentMatchNumber(): number {
    if (!this._searchState || this._searchState.matches.length === 0) {
      return 0;
    }
    return this._searchState.currentMatchIndex + 1;
  }

  /**
   * Gets the ID of the currently highlighted match.
   */
  get currentMatchCardId(): string | null {
    if (!this._searchState || this._searchState.matches.length === 0) {
      return null;
    }
    return this._searchState.matches[this._searchState.currentMatchIndex] ?? null;
  }

  /**
   * Starts a search with the given query.
   *
   * If already searching, updates the query and re-searches.
   *
   * @param query - Search query string
   */
  startSearch(query: string): void {
    const matches = findMatchingCards(this._cards, query);

    this._searchState = {
      query,
      matches,
      currentMatchIndex: 0,
    };

    // Select the first match if any
    if (matches.length > 0) {
      const firstMatchId = matches[0];
      if (firstMatchId) {
        this._selectedCardId = firstMatchId;
        this.scrollToCard(firstMatchId);
        if (this.config.onCardSelect) {
          this.config.onCardSelect(firstMatchId);
        }
      }
    }

    if (this.config.onSearchChange) {
      this.config.onSearchChange(this._searchState);
    }
  }

  /**
   * Updates the search query while searching.
   *
   * @param query - New search query
   */
  updateSearch(query: string): void {
    if (!this._searchState) {
      this.startSearch(query);
      return;
    }

    const matches = findMatchingCards(this._cards, query);

    this._searchState = {
      query,
      matches,
      currentMatchIndex: 0,
    };

    // Select the first match if any
    if (matches.length > 0) {
      const firstMatchId = matches[0];
      if (firstMatchId) {
        this._selectedCardId = firstMatchId;
        this.scrollToCard(firstMatchId);
        if (this.config.onCardSelect) {
          this.config.onCardSelect(firstMatchId);
        }
      }
    }

    if (this.config.onSearchChange) {
      this.config.onSearchChange(this._searchState);
    }
  }

  /**
   * Ends the current search.
   */
  endSearch(): void {
    this._searchState = null;

    if (this.config.onSearchChange) {
      this.config.onSearchChange(null);
    }
  }

  /**
   * Navigates to the next search match.
   *
   * Wraps to the first match if at the end.
   *
   * @returns True if navigation occurred
   */
  nextSearchMatch(): boolean {
    if (!this._searchState || this._searchState.matches.length === 0) {
      return false;
    }

    let nextIndex = this._searchState.currentMatchIndex + 1;
    if (nextIndex >= this._searchState.matches.length) {
      nextIndex = 0; // Wrap to first
    }

    this._searchState = {
      ...this._searchState,
      currentMatchIndex: nextIndex,
    };

    const matchId = this._searchState.matches[nextIndex];
    if (matchId) {
      this._selectedCardId = matchId;
      this.scrollToCard(matchId);
      if (this.config.onCardSelect) {
        this.config.onCardSelect(matchId);
      }
    }

    if (this.config.onSearchChange) {
      this.config.onSearchChange(this._searchState);
    }

    return true;
  }

  /**
   * Navigates to the previous search match.
   *
   * Wraps to the last match if at the beginning.
   *
   * @returns True if navigation occurred
   */
  previousSearchMatch(): boolean {
    if (!this._searchState || this._searchState.matches.length === 0) {
      return false;
    }

    let prevIndex = this._searchState.currentMatchIndex - 1;
    if (prevIndex < 0) {
      prevIndex = this._searchState.matches.length - 1; // Wrap to last
    }

    this._searchState = {
      ...this._searchState,
      currentMatchIndex: prevIndex,
    };

    const matchId = this._searchState.matches[prevIndex];
    if (matchId) {
      this._selectedCardId = matchId;
      this.scrollToCard(matchId);
      if (this.config.onCardSelect) {
        this.config.onCardSelect(matchId);
      }
    }

    if (this.config.onSearchChange) {
      this.config.onSearchChange(this._searchState);
    }

    return true;
  }

  /**
   * Checks if a card matches the current search.
   *
   * @param cardId - ID of the card to check
   * @returns True if the card is in the matches
   */
  isCardMatching(cardId: string): boolean {
    if (!this._searchState) {
      return false;
    }
    return this._searchState.matches.includes(cardId);
  }

  /**
   * Updates search matches after cards change.
   *
   * Called internally when cards are added/removed.
   */
  private updateSearchMatches(): void {
    if (!this._searchState) {
      return;
    }

    const matches = findMatchingCards(this._cards, this._searchState.query);

    // Preserve current match if still valid
    let currentIndex = 0;
    const currentMatchId = this._searchState.matches[this._searchState.currentMatchIndex];
    if (currentMatchId) {
      const newIndex = matches.indexOf(currentMatchId);
      if (newIndex !== -1) {
        currentIndex = newIndex;
      }
    }

    this._searchState = {
      ...this._searchState,
      matches,
      currentMatchIndex: Math.min(currentIndex, Math.max(0, matches.length - 1)),
    };

    if (this.config.onSearchChange) {
      this.config.onSearchChange(this._searchState);
    }
  }

  // ---------------------------------------------------------------------------
  // Sub-agent Navigation
  // ---------------------------------------------------------------------------

  private _subAgentStack: string[] = [];

  /** Get current sub-agent context (empty = top-level agent) */
  get currentSubAgentId(): string | null {
    return this._subAgentStack.length > 0
      ? this._subAgentStack[this._subAgentStack.length - 1]!
      : null;
  }

  /** Get the breadcrumb trail for sub-agent navigation */
  get subAgentBreadcrumbs(): string[] {
    return [format(t`Top-level Agent`), ...this._subAgentStack];
  }

  /** Drill into a sub-agent's activity */
  drillIntoSubAgent(subAgentId: string): void {
    this._subAgentStack.push(subAgentId);
    this.config.onSubAgentNavigate?.(subAgentId);
  }

  /** Navigate back to parent agent */
  navigateBack(): void {
    this._subAgentStack.pop();
    this.config.onSubAgentNavigate?.(this.currentSubAgentId);
  }

  /** Navigate to a specific breadcrumb level */
  navigateToBreadcrumb(index: number): void {
    this._subAgentStack.splice(index);
    this.config.onSubAgentNavigate?.(this.currentSubAgentId);
  }

  // ---------------------------------------------------------------------------
  // Computed Properties
  // ---------------------------------------------------------------------------

  /**
   * Summary of current timeline state.
   *
   * Returns a human-readable status string.
   */
  get timelineSummary(): string {
    const parts: string[] = [];

    const count = this._cards.length;
    // `cards` is the count as a string, so 1,000 cards or more keep their English digits
    // ungrouped; `count` only selects the plural form.
    const cards = String(count);
    parts.push(
      format(
        tn(
          '{$cards} card',
          '{$cards} cards',
          { count, cards },
          {
            comment: 'cards: the number of activity cards in the timeline (count selects the form)',
          },
        ),
      ),
    );

    if (this._isAutoFollowing) {
      parts.push(format(t`auto-following`));
    }

    if (this._forkPosition !== null) {
      const position = String(this._forkPosition);
      parts.push(
        format(
          t({
            comment: 'position: the 0-based index of the card the timeline forks at',
          })`forked at ${position}`,
        ),
      );
    }

    if (this._searchState) {
      const query = this._searchState.query;
      parts.push(
        format(
          t({
            comment: 'query: the text the user searches the timeline for',
          })`searching "${query}"`,
        ),
      );
    }

    return parts.join(' | ');
  }

  /**
   * Whether the timeline is empty.
   */
  get isEmpty(): boolean {
    return this._cards.length === 0;
  }

  /**
   * Gets cards of a specific type.
   *
   * @param type - Type of cards to get
   * @returns Cards matching the type
   */
  getCardsByType(type: ActivityCardType): ActivityCard[] {
    return this._cards.filter(card => card.type === type);
  }

  /**
   * Gets the count of cards by type.
   *
   * @param type - Type of cards to count
   * @returns Count of cards of that type
   */
  getCardCountByType(type: ActivityCardType): number {
    return this._cards.filter(card => card.type === type).length;
  }

  /**
   * Gets the non-dimmed cards (cards before or at fork position).
   */
  get activeCards(): ActivityCard[] {
    if (this._forkPosition === null) {
      return [...this._cards];
    }
    return this._cards.slice(0, this._forkPosition + 1);
  }

  /**
   * Gets the dimmed cards (cards after fork position).
   */
  get discardedCards(): ActivityCard[] {
    if (this._forkPosition === null) {
      return [];
    }
    return this._cards.slice(this._forkPosition + 1);
  }
}
