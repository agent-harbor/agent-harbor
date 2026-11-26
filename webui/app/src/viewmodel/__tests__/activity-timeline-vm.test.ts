/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Activity Timeline ViewModel Tests
 *
 * Comprehensive test suite for the activity timeline container covering:
 * - Card addition and ordering
 * - Card removal and clearing
 * - Card selection and navigation
 * - Auto-follow behavior (on/off when user scrolls)
 * - Scroll position tracking
 * - Hero card docking logic
 * - Fork position management and dimmed card calculation
 * - Search state transitions and navigation
 * - Edge cases (empty timeline, single card, etc.)
 *
 * **Architecture Note**: ViewModels expose state as ENUMS, not display values.
 * Display mapping (colors, CSS classes, icons) is handled by the View layer.
 * These tests only verify semantic state.
 *
 * Pure unit tests -- no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect, vi } from 'vitest';
import {
  ActivityTimelineVM,
  type ActivityTimelineConfig,
  type ActivityCard,
  type ActivityCardType,
  calculateDimmedCardIds,
  findMatchingCards,
  findCardIndex,
  isScrollAtBottom,
} from '@agent-harbor/webui-shared/viewmodel/activity-timeline-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

/**
 * Creates a test activity card with sensible defaults.
 */
function createTestCard(overrides?: Partial<ActivityCard>): ActivityCard {
  return {
    id: `card-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
    type: 'thought',
    timestamp: new Date(),
    content: { text: 'Test content' },
    ...overrides,
  };
}

/**
 * Creates a sequence of test cards.
 */
function createTestCards(count: number, typePattern?: ActivityCardType[]): ActivityCard[] {
  const types: ActivityCardType[] = typePattern ?? ['thought', 'ran', 'edited', 'read'];
  return Array.from({ length: count }, (_, i) =>
    createTestCard({
      id: `card-${i}`,
      type: types[i % types.length]!,
      timestamp: new Date(Date.now() + i * 1000),
      content: { text: `Content ${i}`, index: i },
    }),
  );
}

/**
 * Creates a test config with sensible defaults.
 */
function createTestConfig(overrides?: Partial<ActivityTimelineConfig>): ActivityTimelineConfig {
  return {
    onCardSelect: () => {},
    onScrollRequest: () => {},
    onAutoFollowChange: () => {},
    onForkChange: () => {},
    onSearchChange: () => {},
    ...overrides,
  };
}

// =============================================================================
// Pure Helper Function Tests
// =============================================================================

describe('Activity Timeline ViewModel Tests', () => {
  describe('calculateDimmedCardIds', () => {
    it('test_no_fork: returns empty set when no fork position', () => {
      const cards = createTestCards(5);
      const dimmed = calculateDimmedCardIds(cards, null);
      expect(dimmed.size).toBe(0);
    });

    it('test_fork_at_start: dims all cards after first', () => {
      const cards = createTestCards(5);
      const dimmed = calculateDimmedCardIds(cards, 0);
      expect(dimmed.size).toBe(4);
      expect(dimmed.has('card-0')).toBe(false);
      expect(dimmed.has('card-1')).toBe(true);
      expect(dimmed.has('card-4')).toBe(true);
    });

    it('test_fork_at_middle: dims cards after fork', () => {
      const cards = createTestCards(5);
      const dimmed = calculateDimmedCardIds(cards, 2);
      expect(dimmed.size).toBe(2);
      expect(dimmed.has('card-2')).toBe(false);
      expect(dimmed.has('card-3')).toBe(true);
      expect(dimmed.has('card-4')).toBe(true);
    });

    it('test_fork_at_end: no cards dimmed when fork at last', () => {
      const cards = createTestCards(5);
      const dimmed = calculateDimmedCardIds(cards, 4);
      expect(dimmed.size).toBe(0);
    });

    it('test_empty_cards: handles empty card array', () => {
      const dimmed = calculateDimmedCardIds([], 0);
      expect(dimmed.size).toBe(0);
    });
  });

  describe('findMatchingCards', () => {
    it('test_empty_query: returns empty array for empty query', () => {
      const cards = createTestCards(5);
      expect(findMatchingCards(cards, '')).toEqual([]);
    });

    it('test_whitespace_query: returns empty array for whitespace query', () => {
      const cards = createTestCards(5);
      expect(findMatchingCards(cards, '   ')).toEqual([]);
    });

    it('test_matching_content: finds cards with matching content', () => {
      const cards = [
        createTestCard({ id: 'a', content: { text: 'Hello world' } }),
        createTestCard({ id: 'b', content: { text: 'Goodbye world' } }),
        createTestCard({ id: 'c', content: { text: 'Hello there' } }),
      ];
      const matches = findMatchingCards(cards, 'Hello');
      expect(matches).toEqual(['a', 'c']);
    });

    it('test_case_insensitive: search is case insensitive', () => {
      const cards = [
        createTestCard({ id: 'a', content: { text: 'HELLO WORLD' } }),
        createTestCard({ id: 'b', content: { text: 'hello world' } }),
      ];
      const matches = findMatchingCards(cards, 'hello');
      expect(matches).toEqual(['a', 'b']);
    });

    it('test_no_matches: returns empty when no matches', () => {
      const cards = createTestCards(5);
      const matches = findMatchingCards(cards, 'xyz123notfound');
      expect(matches).toEqual([]);
    });

    it('test_empty_cards: handles empty card array', () => {
      const matches = findMatchingCards([], 'test');
      expect(matches).toEqual([]);
    });
  });

  describe('findCardIndex', () => {
    it('test_finds_card: returns correct index', () => {
      const cards = createTestCards(5);
      expect(findCardIndex(cards, 'card-2')).toBe(2);
    });

    it('test_not_found: returns -1 for missing card', () => {
      const cards = createTestCards(5);
      expect(findCardIndex(cards, 'not-found')).toBe(-1);
    });

    it('test_empty_cards: returns -1 for empty array', () => {
      expect(findCardIndex([], 'any')).toBe(-1);
    });
  });

  describe('isScrollAtBottom', () => {
    it('test_at_bottom: returns true when at max', () => {
      expect(isScrollAtBottom(1000, 1000, 50)).toBe(true);
    });

    it('test_within_threshold: returns true within threshold', () => {
      expect(isScrollAtBottom(960, 1000, 50)).toBe(true);
    });

    it('test_exactly_at_threshold: returns true at threshold boundary', () => {
      expect(isScrollAtBottom(950, 1000, 50)).toBe(true);
    });

    it('test_above_threshold: returns false when above threshold', () => {
      expect(isScrollAtBottom(900, 1000, 50)).toBe(false);
    });

    it('test_zero_scroll: returns true when max is 0', () => {
      expect(isScrollAtBottom(0, 0, 50)).toBe(true);
    });
  });

  // ===========================================================================
  // Card Management Tests
  // ===========================================================================

  describe('Card Management', () => {
    it('test_initial_empty: starts with no cards', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      expect(vm.cards).toEqual([]);
      expect(vm.cardCount).toBe(0);
      expect(vm.hasCards).toBe(false);
      expect(vm.isEmpty).toBe(true);
    });

    it('test_add_card: adds a card to the timeline', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      const card = createTestCard({ id: 'card-1' });

      vm.addCard(card);

      expect(vm.cardCount).toBe(1);
      expect(vm.hasCards).toBe(true);
      expect(vm.getCard('card-1')).toEqual(card);
    });

    it('test_add_multiple_cards: adds multiple cards in order', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      const cards = createTestCards(3);

      vm.addCards(cards);

      expect(vm.cardCount).toBe(3);
      expect(vm.getCardAt(0)?.id).toBe('card-0');
      expect(vm.getCardAt(2)?.id).toBe('card-2');
    });

    it('test_add_duplicate_ignored: ignores duplicate card IDs', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      const card = createTestCard({ id: 'card-1' });

      vm.addCard(card);
      vm.addCard(card);

      expect(vm.cardCount).toBe(1);
    });

    it('test_get_card_not_found: returns undefined for missing card', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      expect(vm.getCard('not-found')).toBeUndefined();
    });

    it('test_get_card_at_invalid: returns undefined for invalid index', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(3));

      expect(vm.getCardAt(-1)).toBeUndefined();
      expect(vm.getCardAt(10)).toBeUndefined();
    });

    it('test_remove_card: removes a card from timeline', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(3));

      const result = vm.removeCard('card-1');

      expect(result).toBe(true);
      expect(vm.cardCount).toBe(2);
      expect(vm.getCard('card-1')).toBeUndefined();
    });

    it('test_remove_card_not_found: returns false for missing card', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(3));

      const result = vm.removeCard('not-found');

      expect(result).toBe(false);
      expect(vm.cardCount).toBe(3);
    });

    it('test_clear_cards: removes all cards', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));

      vm.clearCards();

      expect(vm.cardCount).toBe(0);
      expect(vm.hasCards).toBe(false);
    });

    it('test_first_card: returns first card', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(3));

      expect(vm.firstCard?.id).toBe('card-0');
    });

    it('test_last_card: returns last card', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(3));

      expect(vm.lastCard?.id).toBe('card-2');
    });

    it('test_first_last_card_empty: returns undefined when empty', () => {
      const vm = new ActivityTimelineVM(createTestConfig());

      expect(vm.firstCard).toBeUndefined();
      expect(vm.lastCard).toBeUndefined();
    });

    it('test_cards_returns_copy: returned cards array is a copy', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(3));

      const cards = vm.cards;
      cards.push(createTestCard({ id: 'extra' }));

      expect(vm.cardCount).toBe(3); // Original unchanged
    });

    it('test_get_card_index: returns correct index', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));

      expect(vm.getCardIndex('card-0')).toBe(0);
      expect(vm.getCardIndex('card-3')).toBe(3);
      expect(vm.getCardIndex('not-found')).toBe(-1);
    });
  });

  // ===========================================================================
  // Selection Tests
  // ===========================================================================

  describe('Selection', () => {
    it('test_initial_no_selection: starts with no selection', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      expect(vm.selectedCardId).toBeNull();
      expect(vm.selectedCard).toBeUndefined();
      expect(vm.hasSelection).toBe(false);
      expect(vm.selectedCardIndex).toBe(-1);
    });

    it('test_select_card: selects a card by ID', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(3));

      vm.selectCard('card-1');

      expect(vm.selectedCardId).toBe('card-1');
      expect(vm.selectedCard?.id).toBe('card-1');
      expect(vm.hasSelection).toBe(true);
      expect(vm.selectedCardIndex).toBe(1);
    });

    it('test_select_card_callback: calls onCardSelect callback', () => {
      const onCardSelect = vi.fn();
      const vm = new ActivityTimelineVM(createTestConfig({ onCardSelect }));
      vm.addCards(createTestCards(3));

      vm.selectCard('card-1');

      expect(onCardSelect).toHaveBeenCalledWith('card-1');
    });

    it('test_select_null: clears selection', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(3));
      vm.selectCard('card-1');

      vm.selectCard(null);

      expect(vm.selectedCardId).toBeNull();
      expect(vm.hasSelection).toBe(false);
    });

    it('test_select_invalid: clears selection for invalid card', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(3));
      vm.selectCard('card-1');

      vm.selectCard('not-found');

      expect(vm.selectedCardId).toBeNull();
    });

    it('test_select_disables_autofollow: selecting card disables auto-follow', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(3));
      expect(vm.isAutoFollowing).toBe(true);

      vm.selectCard('card-0');

      expect(vm.isAutoFollowing).toBe(false);
    });

    it('test_select_next_card: navigates to next card', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));
      vm.selectCard('card-1');

      const result = vm.selectNextCard();

      expect(result).toBe(true);
      expect(vm.selectedCardId).toBe('card-2');
    });

    it('test_select_next_wraps: wraps to first card at end', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(3));
      vm.selectCard('card-2');

      vm.selectNextCard();

      expect(vm.selectedCardId).toBe('card-0');
    });

    it('test_select_next_no_selection: selects first when no selection', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(3));
      // Disable auto-follow first so there's no auto-selection
      vm.disableAutoFollow();
      vm.selectCard(null);

      vm.selectNextCard();

      expect(vm.selectedCardId).toBe('card-0');
    });

    it('test_select_next_empty: returns false when no cards', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      const result = vm.selectNextCard();
      expect(result).toBe(false);
    });

    it('test_select_previous_card: navigates to previous card', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));
      vm.selectCard('card-2');

      const result = vm.selectPreviousCard();

      expect(result).toBe(true);
      expect(vm.selectedCardId).toBe('card-1');
    });

    it('test_select_previous_wraps: wraps to last card at start', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(3));
      vm.selectCard('card-0');

      vm.selectPreviousCard();

      expect(vm.selectedCardId).toBe('card-2');
    });

    it('test_select_previous_no_selection: selects last when no selection', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(3));
      vm.disableAutoFollow();
      vm.selectCard(null);

      vm.selectPreviousCard();

      expect(vm.selectedCardId).toBe('card-2');
    });

    it('test_select_first_card: selects first card', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));

      const result = vm.selectFirstCard();

      expect(result).toBe(true);
      expect(vm.selectedCardId).toBe('card-0');
    });

    it('test_select_last_card: selects last card', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));

      const result = vm.selectLastCard();

      expect(result).toBe(true);
      expect(vm.selectedCardId).toBe('card-4');
    });

    it('test_remove_selected_card: clears selection when selected card removed', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(3));
      vm.selectCard('card-1');

      vm.removeCard('card-1');

      expect(vm.selectedCardId).toBeNull();
    });
  });

  // ===========================================================================
  // Auto-Follow Tests
  // ===========================================================================

  describe('Auto-Follow Behavior', () => {
    it('test_initial_autofollow_enabled: auto-follow is enabled by default', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      expect(vm.isAutoFollowing).toBe(true);
    });

    it('test_add_card_selects_when_following: adding card selects it when auto-following', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      expect(vm.isAutoFollowing).toBe(true);

      vm.addCard(createTestCard({ id: 'card-1' }));

      expect(vm.selectedCardId).toBe('card-1');
    });

    it('test_add_card_no_select_when_not_following: adding card does not select when not following', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCard(createTestCard({ id: 'card-1' }));
      vm.disableAutoFollow();
      vm.selectCard(null);

      vm.addCard(createTestCard({ id: 'card-2' }));

      expect(vm.selectedCardId).toBeNull();
    });

    it('test_toggle_autofollow: toggles auto-follow state', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      expect(vm.isAutoFollowing).toBe(true);

      vm.toggleAutoFollow();
      expect(vm.isAutoFollowing).toBe(false);

      vm.toggleAutoFollow();
      expect(vm.isAutoFollowing).toBe(true);
    });

    it('test_toggle_selects_last_when_enabled: toggling on selects last card', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(3));
      vm.disableAutoFollow();
      vm.selectCard(null);

      vm.toggleAutoFollow();

      expect(vm.isAutoFollowing).toBe(true);
      expect(vm.selectedCardId).toBe('card-2');
    });

    it('test_enable_autofollow: enables auto-follow', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.disableAutoFollow();

      vm.enableAutoFollow();

      expect(vm.isAutoFollowing).toBe(true);
    });

    it('test_enable_autofollow_idempotent: enabling when already enabled is noop', () => {
      const onAutoFollowChange = vi.fn();
      const vm = new ActivityTimelineVM(createTestConfig({ onAutoFollowChange }));

      vm.enableAutoFollow(); // Already enabled
      vm.enableAutoFollow();

      // Should not call callback when already enabled
      expect(onAutoFollowChange).not.toHaveBeenCalled();
    });

    it('test_disable_autofollow: disables auto-follow', () => {
      const vm = new ActivityTimelineVM(createTestConfig());

      vm.disableAutoFollow();

      expect(vm.isAutoFollowing).toBe(false);
    });

    it('test_disable_autofollow_idempotent: disabling when already disabled is noop', () => {
      const onAutoFollowChange = vi.fn();
      const vm = new ActivityTimelineVM(createTestConfig({ onAutoFollowChange }));
      vm.disableAutoFollow();
      onAutoFollowChange.mockClear();

      vm.disableAutoFollow(); // Already disabled

      expect(onAutoFollowChange).not.toHaveBeenCalled();
    });

    it('test_autofollow_callback: calls onAutoFollowChange callback', () => {
      const onAutoFollowChange = vi.fn();
      const vm = new ActivityTimelineVM(createTestConfig({ onAutoFollowChange }));

      vm.disableAutoFollow();

      expect(onAutoFollowChange).toHaveBeenCalledWith(false);
    });

    it('test_scroll_disables_autofollow: scrolling away from bottom disables auto-follow', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      expect(vm.isAutoFollowing).toBe(true);

      // Simulate scrolling away from bottom
      vm.updateScrollPosition(500, 1000);

      expect(vm.isAutoFollowing).toBe(false);
    });

    it('test_scroll_to_bottom_enables_autofollow: scrolling to bottom enables auto-follow', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.disableAutoFollow();

      // Simulate scrolling to bottom
      vm.updateScrollPosition(1000, 1000);

      expect(vm.isAutoFollowing).toBe(true);
    });

    it('test_scroll_within_threshold: scroll within threshold is considered at bottom', () => {
      const vm = new ActivityTimelineVM(createTestConfig({ scrollBottomThreshold: 50 }));
      vm.disableAutoFollow();

      vm.updateScrollPosition(960, 1000);

      expect(vm.isAutoFollowing).toBe(true);
    });
  });

  // ===========================================================================
  // Scroll Position Tests
  // ===========================================================================

  describe('Scroll Position', () => {
    it('test_initial_scroll_position: starts at 0', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      expect(vm.scrollPosition).toBe(0);
      expect(vm.maxScrollPosition).toBe(0);
    });

    it('test_update_scroll_position: updates scroll position', () => {
      const vm = new ActivityTimelineVM(createTestConfig());

      vm.updateScrollPosition(500, 1000);

      expect(vm.scrollPosition).toBe(500);
      expect(vm.maxScrollPosition).toBe(1000);
    });

    it('test_is_at_bottom: reports bottom status correctly', () => {
      const vm = new ActivityTimelineVM(createTestConfig({ scrollBottomThreshold: 50 }));

      vm.updateScrollPosition(500, 1000);
      expect(vm.isAtBottom).toBe(false);

      vm.updateScrollPosition(1000, 1000);
      expect(vm.isAtBottom).toBe(true);

      vm.updateScrollPosition(960, 1000);
      expect(vm.isAtBottom).toBe(true);
    });

    it('test_scroll_to_card: requests scroll to card', () => {
      const onScrollRequest = vi.fn();
      const vm = new ActivityTimelineVM(createTestConfig({ onScrollRequest }));
      vm.addCards(createTestCards(3));

      vm.scrollToCard('card-1');

      expect(onScrollRequest).toHaveBeenCalledWith('card-1');
    });

    it('test_scroll_to_card_not_found: ignores scroll to invalid card', () => {
      const onScrollRequest = vi.fn();
      const vm = new ActivityTimelineVM(createTestConfig({ onScrollRequest }));
      vm.addCards(createTestCards(3));

      vm.scrollToCard('not-found');

      expect(onScrollRequest).not.toHaveBeenCalled();
    });

    it('test_scroll_to_first: scrolls to first card', () => {
      const onScrollRequest = vi.fn();
      const vm = new ActivityTimelineVM(createTestConfig({ onScrollRequest }));
      vm.addCards(createTestCards(3));

      vm.scrollToFirst();

      expect(onScrollRequest).toHaveBeenCalledWith('card-0');
    });

    it('test_scroll_to_last: scrolls to last card', () => {
      const onScrollRequest = vi.fn();
      const vm = new ActivityTimelineVM(createTestConfig({ onScrollRequest }));
      vm.addCards(createTestCards(3));

      vm.scrollToLast();

      expect(onScrollRequest).toHaveBeenCalledWith('card-2');
    });
  });

  // ===========================================================================
  // Hero Card Docking Tests
  // ===========================================================================

  describe('Hero Card Docking', () => {
    it('test_initial_not_docked: hero card is not docked initially', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      expect(vm.heroCardDocked).toBe(false);
    });

    it('test_set_docked_true: can set hero card as docked', () => {
      const vm = new ActivityTimelineVM(createTestConfig());

      vm.setHeroCardDocked(true);

      expect(vm.heroCardDocked).toBe(true);
    });

    it('test_set_docked_false: can undock hero card', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.setHeroCardDocked(true);

      vm.setHeroCardDocked(false);

      expect(vm.heroCardDocked).toBe(false);
    });
  });

  // ===========================================================================
  // Fork Position Tests
  // ===========================================================================

  describe('Fork Position', () => {
    it('test_initial_no_fork: starts with no fork', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      expect(vm.forkPosition).toBeNull();
      expect(vm.hasFork).toBe(false);
    });

    it('test_set_fork_position: sets fork position', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));

      vm.setForkPosition(2);

      expect(vm.forkPosition).toBe(2);
      expect(vm.hasFork).toBe(true);
    });

    it('test_set_fork_callback: calls onForkChange callback', () => {
      const onForkChange = vi.fn();
      const vm = new ActivityTimelineVM(createTestConfig({ onForkChange }));
      vm.addCards(createTestCards(5));

      vm.setForkPosition(2);

      expect(onForkChange).toHaveBeenCalledWith(2);
    });

    it('test_set_fork_invalid: ignores invalid fork positions', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));

      vm.setForkPosition(-1);
      expect(vm.forkPosition).toBeNull();

      vm.setForkPosition(10);
      expect(vm.forkPosition).toBeNull();
    });

    it('test_clear_fork: clears fork position', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));
      vm.setForkPosition(2);

      vm.clearFork();

      expect(vm.forkPosition).toBeNull();
      expect(vm.hasFork).toBe(false);
    });

    it('test_move_fork_up: moves fork position up', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));
      vm.setForkPosition(2);

      const result = vm.moveForkUp();

      expect(result).toBe(true);
      expect(vm.forkPosition).toBe(1);
    });

    it('test_move_fork_up_at_start: cannot move fork up at start', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));
      vm.setForkPosition(0);

      const result = vm.moveForkUp();

      expect(result).toBe(false);
      expect(vm.forkPosition).toBe(0);
    });

    it('test_move_fork_up_no_fork: returns false when no fork', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));

      const result = vm.moveForkUp();

      expect(result).toBe(false);
    });

    it('test_move_fork_down: moves fork position down', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));
      vm.setForkPosition(2);

      const result = vm.moveForkDown();

      expect(result).toBe(true);
      expect(vm.forkPosition).toBe(3);
    });

    it('test_move_fork_down_at_end: cannot move fork down at end', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));
      vm.setForkPosition(4);

      const result = vm.moveForkDown();

      expect(result).toBe(false);
      expect(vm.forkPosition).toBe(4);
    });

    it('test_set_fork_after_card: sets fork by card ID', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));

      const result = vm.setForkAfterCard('card-2');

      expect(result).toBe(true);
      expect(vm.forkPosition).toBe(2);
    });

    it('test_set_fork_after_card_not_found: returns false for invalid card', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));

      const result = vm.setForkAfterCard('not-found');

      expect(result).toBe(false);
      expect(vm.forkPosition).toBeNull();
    });

    it('test_remove_card_adjusts_fork: removing card before fork adjusts position', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));
      vm.setForkPosition(3);

      vm.removeCard('card-1');

      expect(vm.forkPosition).toBe(2);
    });

    it('test_remove_card_at_fork_adjusts: removing card at fork adjusts position', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));
      vm.setForkPosition(2);

      vm.removeCard('card-2');

      expect(vm.forkPosition).toBe(1);
    });

    it('test_clear_cards_clears_fork: clearing cards clears fork', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));
      vm.setForkPosition(2);

      vm.clearCards();

      expect(vm.forkPosition).toBeNull();
    });
  });

  // ===========================================================================
  // Dimmed Cards Tests
  // ===========================================================================

  describe('Dimmed Cards', () => {
    it('test_no_dimmed_no_fork: no dimmed cards without fork', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));

      expect(vm.dimmedCardIds.size).toBe(0);
    });

    it('test_dimmed_after_fork: cards after fork are dimmed', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));
      vm.setForkPosition(2);

      const dimmed = vm.dimmedCardIds;

      expect(dimmed.size).toBe(2);
      expect(dimmed.has('card-3')).toBe(true);
      expect(dimmed.has('card-4')).toBe(true);
    });

    it('test_is_card_dimmed: checks if specific card is dimmed', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));
      vm.setForkPosition(2);

      expect(vm.isCardDimmed('card-2')).toBe(false);
      expect(vm.isCardDimmed('card-3')).toBe(true);
    });

    it('test_active_cards: returns cards before and at fork', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));
      vm.setForkPosition(2);

      const active = vm.activeCards;

      expect(active.length).toBe(3);
      expect(active.map(c => c.id)).toEqual(['card-0', 'card-1', 'card-2']);
    });

    it('test_discarded_cards: returns cards after fork', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));
      vm.setForkPosition(2);

      const discarded = vm.discardedCards;

      expect(discarded.length).toBe(2);
      expect(discarded.map(c => c.id)).toEqual(['card-3', 'card-4']);
    });

    it('test_active_cards_no_fork: all cards are active without fork', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));

      expect(vm.activeCards.length).toBe(5);
      expect(vm.discardedCards.length).toBe(0);
    });
  });

  // ===========================================================================
  // Search Tests
  // ===========================================================================

  describe('Search', () => {
    it('test_initial_no_search: starts with no search', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      expect(vm.searchState).toBeNull();
      expect(vm.isSearching).toBe(false);
      expect(vm.searchQuery).toBe('');
      expect(vm.searchMatchCount).toBe(0);
    });

    it('test_start_search: starts a search', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards([
        createTestCard({ id: 'a', content: { text: 'Hello world' } }),
        createTestCard({ id: 'b', content: { text: 'Hello there' } }),
        createTestCard({ id: 'c', content: { text: 'Goodbye' } }),
      ]);

      vm.startSearch('Hello');

      expect(vm.isSearching).toBe(true);
      expect(vm.searchQuery).toBe('Hello');
      expect(vm.searchMatchCount).toBe(2);
    });

    it('test_start_search_selects_first_match: search selects first match', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards([
        createTestCard({ id: 'a', content: { text: 'Hello world' } }),
        createTestCard({ id: 'b', content: { text: 'Hello there' } }),
      ]);

      vm.startSearch('Hello');

      expect(vm.selectedCardId).toBe('a');
      expect(vm.currentMatchCardId).toBe('a');
      expect(vm.currentMatchNumber).toBe(1);
    });

    it('test_start_search_callback: calls onSearchChange callback', () => {
      const onSearchChange = vi.fn();
      const vm = new ActivityTimelineVM(createTestConfig({ onSearchChange }));
      vm.addCards([createTestCard({ id: 'a', content: { text: 'Hello' } })]);

      vm.startSearch('Hello');

      expect(onSearchChange).toHaveBeenCalledWith(
        expect.objectContaining({
          query: 'Hello',
          matches: ['a'],
          currentMatchIndex: 0,
        }),
      );
    });

    it('test_update_search: updates search query', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards([
        createTestCard({ id: 'a', content: { text: 'Hello' } }),
        createTestCard({ id: 'b', content: { text: 'World' } }),
      ]);
      vm.startSearch('Hello');

      vm.updateSearch('World');

      expect(vm.searchQuery).toBe('World');
      expect(vm.searchMatchCount).toBe(1);
      expect(vm.currentMatchCardId).toBe('b');
    });

    it('test_update_search_without_start: starts search if not searching', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards([createTestCard({ id: 'a', content: { text: 'Test' } })]);

      vm.updateSearch('Test');

      expect(vm.isSearching).toBe(true);
      expect(vm.searchQuery).toBe('Test');
    });

    it('test_end_search: ends the search', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards([createTestCard({ id: 'a', content: { text: 'Test' } })]);
      vm.startSearch('Test');

      vm.endSearch();

      expect(vm.isSearching).toBe(false);
      expect(vm.searchState).toBeNull();
    });

    it('test_end_search_callback: calls onSearchChange with null', () => {
      const onSearchChange = vi.fn();
      const vm = new ActivityTimelineVM(createTestConfig({ onSearchChange }));
      vm.addCards([createTestCard({ id: 'a', content: { text: 'Test' } })]);
      vm.startSearch('Test');

      vm.endSearch();

      expect(onSearchChange).toHaveBeenLastCalledWith(null);
    });

    it('test_next_search_match: navigates to next match', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards([
        createTestCard({ id: 'a', content: { text: 'Hello' } }),
        createTestCard({ id: 'b', content: { text: 'Hello' } }),
        createTestCard({ id: 'c', content: { text: 'Hello' } }),
      ]);
      vm.startSearch('Hello');

      const result = vm.nextSearchMatch();

      expect(result).toBe(true);
      expect(vm.currentMatchCardId).toBe('b');
      expect(vm.currentMatchNumber).toBe(2);
    });

    it('test_next_search_match_wraps: wraps to first match at end', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards([
        createTestCard({ id: 'a', content: { text: 'Hello' } }),
        createTestCard({ id: 'b', content: { text: 'Hello' } }),
      ]);
      vm.startSearch('Hello');
      vm.nextSearchMatch(); // At 'b' now

      vm.nextSearchMatch(); // Should wrap to 'a'

      expect(vm.currentMatchCardId).toBe('a');
      expect(vm.currentMatchNumber).toBe(1);
    });

    it('test_next_search_match_no_search: returns false when not searching', () => {
      const vm = new ActivityTimelineVM(createTestConfig());

      const result = vm.nextSearchMatch();

      expect(result).toBe(false);
    });

    it('test_next_search_match_no_matches: returns false when no matches', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards([createTestCard({ id: 'a', content: { text: 'Test' } })]);
      vm.startSearch('notfound');

      const result = vm.nextSearchMatch();

      expect(result).toBe(false);
    });

    it('test_previous_search_match: navigates to previous match', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards([
        createTestCard({ id: 'a', content: { text: 'Hello' } }),
        createTestCard({ id: 'b', content: { text: 'Hello' } }),
        createTestCard({ id: 'c', content: { text: 'Hello' } }),
      ]);
      vm.startSearch('Hello');
      vm.nextSearchMatch(); // At 'b' now

      const result = vm.previousSearchMatch();

      expect(result).toBe(true);
      expect(vm.currentMatchCardId).toBe('a');
    });

    it('test_previous_search_match_wraps: wraps to last match at start', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards([
        createTestCard({ id: 'a', content: { text: 'Hello' } }),
        createTestCard({ id: 'b', content: { text: 'Hello' } }),
      ]);
      vm.startSearch('Hello');

      vm.previousSearchMatch(); // Should wrap to 'b'

      expect(vm.currentMatchCardId).toBe('b');
      expect(vm.currentMatchNumber).toBe(2);
    });

    it('test_is_card_matching: checks if card matches search', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards([
        createTestCard({ id: 'a', content: { text: 'Hello' } }),
        createTestCard({ id: 'b', content: { text: 'World' } }),
      ]);
      vm.startSearch('Hello');

      expect(vm.isCardMatching('a')).toBe(true);
      expect(vm.isCardMatching('b')).toBe(false);
    });

    it('test_is_card_matching_no_search: returns false when not searching', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards([createTestCard({ id: 'a', content: { text: 'Test' } })]);

      expect(vm.isCardMatching('a')).toBe(false);
    });

    it('test_search_scrolls_to_match: search scrolls to first match', () => {
      const onScrollRequest = vi.fn();
      const vm = new ActivityTimelineVM(createTestConfig({ onScrollRequest }));
      vm.addCards([
        createTestCard({ id: 'a', content: { text: 'World' } }),
        createTestCard({ id: 'b', content: { text: 'Hello' } }),
      ]);

      vm.startSearch('Hello');

      expect(onScrollRequest).toHaveBeenCalledWith('b');
    });

    it('test_search_no_matches_count_zero: reports zero matches', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards([createTestCard({ id: 'a', content: { text: 'Test' } })]);

      vm.startSearch('notfound');

      expect(vm.searchMatchCount).toBe(0);
      expect(vm.currentMatchNumber).toBe(0);
      expect(vm.currentMatchCardId).toBeNull();
    });
  });

  // ===========================================================================
  // Computed Properties Tests
  // ===========================================================================

  describe('Computed Properties', () => {
    it('test_timeline_summary_empty: shows empty summary', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      expect(vm.timelineSummary).toBe('0 cards | auto-following');
    });

    it('test_timeline_summary_with_cards: shows card count', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));
      expect(vm.timelineSummary).toContain('5 cards');
    });

    it('test_timeline_summary_singular: uses singular for 1 card', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCard(createTestCard({ id: 'a' }));
      expect(vm.timelineSummary).toContain('1 card');
    });

    it('test_timeline_summary_with_fork: shows fork position', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));
      vm.setForkPosition(2);
      expect(vm.timelineSummary).toContain('forked at 2');
    });

    it('test_timeline_summary_with_search: shows search query', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards([createTestCard({ id: 'a', content: { text: 'Test' } })]);
      vm.startSearch('Test');
      expect(vm.timelineSummary).toContain('searching "Test"');
    });

    it('test_is_empty: reports empty status', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      expect(vm.isEmpty).toBe(true);

      vm.addCard(createTestCard({ id: 'a' }));
      expect(vm.isEmpty).toBe(false);
    });

    it('test_get_cards_by_type: filters cards by type', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(6, ['thought', 'ran', 'edited']));

      const thoughts = vm.getCardsByType('thought');
      const rans = vm.getCardsByType('ran');

      expect(thoughts.length).toBe(2);
      expect(rans.length).toBe(2);
    });

    it('test_get_card_count_by_type: counts cards by type', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(6, ['thought', 'ran', 'edited']));

      expect(vm.getCardCountByType('thought')).toBe(2);
      expect(vm.getCardCountByType('ran')).toBe(2);
      expect(vm.getCardCountByType('edited')).toBe(2);
      expect(vm.getCardCountByType('deleted')).toBe(0);
    });
  });

  // ===========================================================================
  // Edge Cases Tests
  // ===========================================================================

  describe('Edge Cases', () => {
    it('test_no_callbacks: works without callbacks', () => {
      const vm = new ActivityTimelineVM({});

      // Should not throw
      vm.addCard(createTestCard({ id: 'a' }));
      vm.selectCard('a');
      vm.toggleAutoFollow();
      vm.setForkPosition(0);
      vm.startSearch('test');
      vm.endSearch();
      vm.scrollToCard('a');
    });

    it('test_rapid_card_addition: handles rapid card additions', () => {
      const vm = new ActivityTimelineVM(createTestConfig());

      for (let i = 0; i < 1000; i++) {
        vm.addCard(createTestCard({ id: `card-${i}` }));
      }

      expect(vm.cardCount).toBe(1000);
    });

    it('test_single_card_timeline: handles single card correctly', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCard(createTestCard({ id: 'only' }));

      expect(vm.firstCard?.id).toBe('only');
      expect(vm.lastCard?.id).toBe('only');

      vm.selectNextCard();
      expect(vm.selectedCardId).toBe('only'); // Wraps to self

      vm.selectPreviousCard();
      expect(vm.selectedCardId).toBe('only'); // Wraps to self
    });

    it('test_fork_at_boundaries: fork at first and last positions', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(3));

      // Fork at first
      vm.setForkPosition(0);
      expect(vm.activeCards.length).toBe(1);
      expect(vm.discardedCards.length).toBe(2);

      // Fork at last
      vm.setForkPosition(2);
      expect(vm.activeCards.length).toBe(3);
      expect(vm.discardedCards.length).toBe(0);
    });

    it('test_search_special_characters: handles special characters in search', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards([
        createTestCard({ id: 'a', content: { text: 'Hello [world]' } }),
        createTestCard({ id: 'b', content: { text: 'Hello (world)' } }),
      ]);

      // Search for brackets - should still find via JSON stringify
      vm.startSearch('[world]');
      expect(vm.searchMatchCount).toBe(1);
      expect(vm.currentMatchCardId).toBe('a');
    });

    it('test_empty_content_search: handles cards with empty content', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards([
        createTestCard({ id: 'a', content: {} }),
        createTestCard({ id: 'b', content: { text: '' } }),
        createTestCard({ id: 'c', content: { text: 'found' } }),
      ]);

      vm.startSearch('found');
      expect(vm.searchMatchCount).toBe(1);
    });

    it('test_all_card_types: handles all card types', () => {
      const types: ActivityCardType[] = [
        'thought',
        'ran',
        'edited',
        'read',
        'deleted',
        'completed',
        'user',
      ];
      const vm = new ActivityTimelineVM(createTestConfig());

      for (const type of types) {
        vm.addCard(createTestCard({ id: type, type }));
      }

      expect(vm.cardCount).toBe(7);
      for (const type of types) {
        expect(vm.getCardCountByType(type)).toBe(1);
      }
    });

    it('test_clear_removes_all_state: clear resets all state', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));
      vm.selectCard('card-2');
      vm.setForkPosition(2);
      vm.startSearch('test');

      vm.clearCards();

      expect(vm.cardCount).toBe(0);
      expect(vm.selectedCardId).toBeNull();
      expect(vm.forkPosition).toBeNull();
      expect(vm.searchState).toBeNull();
    });

    it('test_multiple_operations_sequence: handles complex operation sequence', () => {
      const vm = new ActivityTimelineVM(createTestConfig());

      // Add cards
      vm.addCards(createTestCards(5));
      expect(vm.cardCount).toBe(5);

      // Select and navigate
      vm.selectCard('card-0');
      vm.selectNextCard();
      vm.selectNextCard();
      expect(vm.selectedCardId).toBe('card-2');

      // Fork
      vm.setForkPosition(2);
      expect(vm.dimmedCardIds.size).toBe(2);

      // Search
      vm.startSearch('Content 1');
      expect(vm.searchMatchCount).toBe(1);

      // Remove card
      vm.removeCard('card-1');
      expect(vm.cardCount).toBe(4);
      expect(vm.forkPosition).toBe(1); // Adjusted

      // End search and clear
      vm.endSearch();
      vm.clearCards();
      expect(vm.isEmpty).toBe(true);
    });

    it('test_scroll_position_edge_values: handles edge scroll values', () => {
      const vm = new ActivityTimelineVM(createTestConfig({ scrollBottomThreshold: 0 }));

      // Zero threshold - only exact bottom is considered bottom
      vm.updateScrollPosition(999, 1000);
      expect(vm.isAtBottom).toBe(false);

      vm.updateScrollPosition(1000, 1000);
      expect(vm.isAtBottom).toBe(true);
    });

    it('test_concurrent_fork_and_search: fork and search work together', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards([
        createTestCard({ id: 'a', content: { text: 'Hello' } }),
        createTestCard({ id: 'b', content: { text: 'Hello' } }),
        createTestCard({ id: 'c', content: { text: 'Hello' } }),
      ]);

      // Set fork
      vm.setForkPosition(1);
      expect(vm.isCardDimmed('c')).toBe(true);

      // Search still finds all cards (including dimmed)
      vm.startSearch('Hello');
      expect(vm.searchMatchCount).toBe(3);
    });

    it('test_remove_all_cards_one_by_one: removing all cards individually', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(3));
      vm.setForkPosition(1);

      vm.removeCard('card-2');
      vm.removeCard('card-1');
      vm.removeCard('card-0');

      expect(vm.cardCount).toBe(0);
      expect(vm.forkPosition).toBeNull(); // Auto-cleared
    });

    it('test_search_after_card_removal: search updates after removing card', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards([
        createTestCard({ id: 'a', content: { text: 'Hello' } }),
        createTestCard({ id: 'b', content: { text: 'Hello' } }),
        createTestCard({ id: 'c', content: { text: 'Hello' } }),
      ]);
      vm.startSearch('Hello');
      expect(vm.searchMatchCount).toBe(3);

      vm.removeCard('b');

      expect(vm.searchMatchCount).toBe(2);
      expect(vm.isCardMatching('a')).toBe(true);
      expect(vm.isCardMatching('c')).toBe(true);
    });

    it('test_auto_follow_with_fork: auto-follow works with fork', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(3));
      vm.setForkPosition(1);

      // Enable auto-follow
      vm.enableAutoFollow();

      // Add new card - should be selected even though it's dimmed
      vm.addCard(createTestCard({ id: 'new' }));
      expect(vm.selectedCardId).toBe('new');
    });
  });

  // ===========================================================================
  // Integration Tests
  // ===========================================================================

  describe('Integration Tests', () => {
    it('test_typical_workflow: simulates typical user workflow', () => {
      const vm = new ActivityTimelineVM(createTestConfig());

      // Agent starts working - cards added automatically
      vm.addCard(
        createTestCard({ id: 't1', type: 'thought', content: { text: 'Analyzing code' } }),
      );
      vm.addCard(createTestCard({ id: 'r1', type: 'ran', content: { command: 'npm test' } }));
      vm.addCard(createTestCard({ id: 'e1', type: 'edited', content: { file: 'index.ts' } }));

      // User is auto-following
      expect(vm.isAutoFollowing).toBe(true);
      expect(vm.selectedCardId).toBe('e1');

      // User scrolls up to review
      vm.updateScrollPosition(0, 1000);
      expect(vm.isAutoFollowing).toBe(false);

      // User selects a card to potentially fork
      vm.selectCard('r1');
      expect(vm.selectedCardId).toBe('r1');

      // User sets fork position
      vm.setForkPosition(1); // Fork at r1
      expect(vm.isCardDimmed('e1')).toBe(true);

      // User decides to continue instead
      vm.clearFork();
      expect(vm.dimmedCardIds.size).toBe(0);

      // User scrolls back to bottom
      vm.updateScrollPosition(1000, 1000);
      expect(vm.isAutoFollowing).toBe(true);
    });

    it('test_search_workflow: simulates search workflow', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards([
        createTestCard({ id: 'a', type: 'thought', content: { text: 'Checking auth module' } }),
        createTestCard({ id: 'b', type: 'ran', content: { command: 'npm run lint' } }),
        createTestCard({ id: 'c', type: 'thought', content: { text: 'Found auth issue' } }),
        createTestCard({ id: 'd', type: 'edited', content: { file: 'utils.ts' } }),
        createTestCard({ id: 'e', type: 'thought', content: { text: 'Auth tests passing' } }),
      ]);

      // User searches for auth-related cards
      vm.startSearch('auth');
      expect(vm.searchMatchCount).toBe(3); // a, c, e contain "auth"
      expect(vm.selectedCardId).toBe('a');

      // Navigate through matches
      vm.nextSearchMatch();
      expect(vm.selectedCardId).toBe('c');

      vm.nextSearchMatch();
      expect(vm.selectedCardId).toBe('e');

      vm.nextSearchMatch();
      expect(vm.selectedCardId).toBe('a'); // Wrapped

      // End search
      vm.endSearch();
      expect(vm.isSearching).toBe(false);
    });

    it('test_hero_card_workflow: simulates hero card behavior', () => {
      const vm = new ActivityTimelineVM(createTestConfig());
      vm.addCards(createTestCards(5));

      // Hero card not docked initially
      expect(vm.heroCardDocked).toBe(false);

      // User scrolls up, hero card becomes docked
      vm.updateScrollPosition(100, 1000);
      vm.setHeroCardDocked(true);
      expect(vm.heroCardDocked).toBe(true);

      // User scrolls back down, hero card undocks
      vm.updateScrollPosition(1000, 1000);
      vm.setHeroCardDocked(false);
      expect(vm.heroCardDocked).toBe(false);
    });
  });
});
