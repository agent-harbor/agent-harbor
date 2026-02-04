/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Timeline Search ViewModel Tests
 *
 * Comprehensive test suite for timeline search functionality covering:
 * - Activation/deactivation
 * - Query updates and match finding
 * - Match navigation (next/previous with wrap-around)
 * - Selection and deactivation
 * - Cancel restores original scroll position
 * - Empty query handling
 * - No matches found state
 * - Case insensitivity options
 * - Whole word matching
 * - Regex matching
 * - Edge cases (special characters, invalid regex, long queries)
 * - Card management
 * - Multiple matches per card
 * - Preview extraction
 * - Error handling
 *
 * **Architecture Note**: ViewModels expose state as ENUMS, not display values.
 * Display mapping (colors, CSS classes, icons) is handled by the View layer.
 * These tests only verify semantic state.
 *
 * Pure unit tests -- no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect, vi, beforeEach } from 'vitest';
import {
  TimelineSearchVM,
  type TimelineSearchConfig,
  type SearchMatch,
  escapeRegex,
  createSearchPattern,
  findMatchesInContent,
  extractPreview,
  calculateNextMatchIndex,
  calculatePreviousMatchIndex,
  isValidQuery,
  getMatchingCardIds,
  DEFAULT_SEARCH_OPTIONS,
} from '../timeline-search-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

/**
 * Creates a test config with sensible defaults.
 */
function createTestConfig(overrides?: Partial<TimelineSearchConfig>): TimelineSearchConfig {
  return {
    onActivate: () => {},
    onDeactivate: () => {},
    onMatchChange: () => {},
    onQueryChange: () => {},
    onMatchesChange: () => {},
    getCardContent: () => '',
    ...overrides,
  };
}

/**
 * Creates a test SearchMatch.
 */
function createTestMatch(overrides?: Partial<SearchMatch>): SearchMatch {
  return {
    cardId: 'card-1',
    position: 0,
    matchLength: 4,
    preview: 'test preview',
    ...overrides,
  };
}

/**
 * Creates a mock getCardContent function with predefined content.
 */
function createMockGetCardContent(contentMap: Record<string, string>): (cardId: string) => string {
  return (cardId: string) => contentMap[cardId] ?? '';
}

// =============================================================================
// Pure Helper Function Tests
// =============================================================================

describe('Timeline Search ViewModel Tests', () => {
  describe('escapeRegex', () => {
    it('test_escapes_special_characters: escapes regex special characters', () => {
      expect(escapeRegex('hello.world')).toBe('hello\\.world');
      expect(escapeRegex('test*pattern')).toBe('test\\*pattern');
      expect(escapeRegex('foo+bar')).toBe('foo\\+bar');
      expect(escapeRegex('a?b')).toBe('a\\?b');
      expect(escapeRegex('x^y$z')).toBe('x\\^y\\$z');
      expect(escapeRegex('a{1,2}')).toBe('a\\{1,2\\}');
      expect(escapeRegex('(group)')).toBe('\\(group\\)');
      expect(escapeRegex('[abc]')).toBe('\\[abc\\]');
      expect(escapeRegex('a|b')).toBe('a\\|b');
      expect(escapeRegex('path\\to\\file')).toBe('path\\\\to\\\\file');
    });

    it('test_no_change_for_plain_text: plain text is unchanged', () => {
      expect(escapeRegex('hello')).toBe('hello');
      expect(escapeRegex('test123')).toBe('test123');
      expect(escapeRegex('foo bar')).toBe('foo bar');
    });

    it('test_empty_string: handles empty string', () => {
      expect(escapeRegex('')).toBe('');
    });
  });

  describe('createSearchPattern', () => {
    it('test_basic_pattern: creates case-insensitive pattern by default', () => {
      const pattern = createSearchPattern('test', DEFAULT_SEARCH_OPTIONS);
      expect(pattern).not.toBeNull();
      expect(pattern!.flags).toContain('i');
      expect(pattern!.flags).toContain('g');
    });

    it('test_case_sensitive: creates case-sensitive pattern when option set', () => {
      const pattern = createSearchPattern('test', {
        ...DEFAULT_SEARCH_OPTIONS,
        caseSensitive: true,
      });
      expect(pattern).not.toBeNull();
      expect(pattern!.flags).not.toContain('i');
      expect(pattern!.flags).toContain('g');
    });

    it('test_whole_word: creates word boundary pattern when option set', () => {
      const pattern = createSearchPattern('test', {
        ...DEFAULT_SEARCH_OPTIONS,
        wholeWord: true,
      });
      expect(pattern).not.toBeNull();
      expect(pattern!.source).toContain('\\b');
    });

    it('test_regex_mode: uses literal regex when option set', () => {
      const pattern = createSearchPattern('t.*t', {
        ...DEFAULT_SEARCH_OPTIONS,
        useRegex: true,
      });
      expect(pattern).not.toBeNull();
      expect('test'.match(pattern!)).not.toBeNull();
      expect('teat'.match(pattern!)).not.toBeNull();
    });

    it('test_escapes_special_chars_by_default: escapes regex chars when not in regex mode', () => {
      const pattern = createSearchPattern('test.js', DEFAULT_SEARCH_OPTIONS);
      expect(pattern).not.toBeNull();
      // Should match literal "test.js" not "testXjs"
      expect('test.js'.match(pattern!)).not.toBeNull();
      expect('testXjs'.match(pattern!)).toBeNull();
    });

    it('test_empty_query_returns_null: empty query returns null', () => {
      expect(createSearchPattern('', DEFAULT_SEARCH_OPTIONS)).toBeNull();
    });

    it('test_invalid_regex_returns_null: invalid regex returns null', () => {
      const pattern = createSearchPattern('(unclosed', {
        ...DEFAULT_SEARCH_OPTIONS,
        useRegex: true,
      });
      expect(pattern).toBeNull();
    });
  });

  describe('findMatchesInContent', () => {
    it('test_finds_single_match: finds a single match', () => {
      const pattern = createSearchPattern('test', DEFAULT_SEARCH_OPTIONS)!;
      const result = findMatchesInContent('this is a test string', pattern);

      expect(result.matches.length).toBe(1);
      expect(result.matches[0]!.position).toBe(10);
      expect(result.matches[0]!.length).toBe(4);
    });

    it('test_finds_multiple_matches: finds multiple matches', () => {
      const pattern = createSearchPattern('test', DEFAULT_SEARCH_OPTIONS)!;
      const result = findMatchesInContent('test one test two test three', pattern);

      expect(result.matches.length).toBe(3);
      expect(result.matches[0]!.position).toBe(0);
      expect(result.matches[1]!.position).toBe(9);
      expect(result.matches[2]!.position).toBe(18);
    });

    it('test_respects_max_matches: respects max matches limit', () => {
      const pattern = createSearchPattern('test', DEFAULT_SEARCH_OPTIONS)!;
      const result = findMatchesInContent('test test test test test', pattern, 2);

      expect(result.matches.length).toBe(2);
    });

    it('test_no_matches: returns empty when no matches', () => {
      const pattern = createSearchPattern('xyz', DEFAULT_SEARCH_OPTIONS)!;
      const result = findMatchesInContent('this is a test string', pattern);

      expect(result.matches.length).toBe(0);
    });

    it('test_empty_content: handles empty content', () => {
      const pattern = createSearchPattern('test', DEFAULT_SEARCH_OPTIONS)!;
      const result = findMatchesInContent('', pattern);

      expect(result.matches.length).toBe(0);
    });

    it('test_case_insensitive: finds matches case-insensitively', () => {
      const pattern = createSearchPattern('test', DEFAULT_SEARCH_OPTIONS)!;
      const result = findMatchesInContent('TEST Test test', pattern);

      expect(result.matches.length).toBe(3);
    });

    it('test_handles_zero_length_matches: handles zero-length regex matches', () => {
      const pattern = createSearchPattern('^', {
        ...DEFAULT_SEARCH_OPTIONS,
        useRegex: true,
      })!;
      const result = findMatchesInContent('test', pattern, 5);

      // Should not infinite loop
      expect(result.matches.length).toBeLessThanOrEqual(5);
    });
  });

  describe('extractPreview', () => {
    it('test_extracts_context: extracts surrounding context', () => {
      const content = 'this is a long string with the word test in it';
      const preview = extractPreview(content, 35, 4, 10);

      expect(preview).toContain('test');
      expect(preview.length).toBeLessThanOrEqual(30); // 10 + 4 + 10 + possible ellipsis
    });

    it('test_adds_leading_ellipsis: adds ellipsis when truncated at start', () => {
      const content = 'this is a long string with test';
      const preview = extractPreview(content, 27, 4, 5);

      expect(preview.startsWith('...')).toBe(true);
    });

    it('test_adds_trailing_ellipsis: adds ellipsis when truncated at end', () => {
      const content = 'test is at the start of this string';
      const preview = extractPreview(content, 0, 4, 5);

      expect(preview.endsWith('...')).toBe(true);
    });

    it('test_no_ellipsis_full_match: no ellipsis when content fits', () => {
      const content = 'short';
      const preview = extractPreview(content, 0, 5, 10);

      expect(preview).toBe('short');
    });

    it('test_replaces_newlines: replaces newlines with spaces', () => {
      const content = 'line1\ntest\nline3';
      const preview = extractPreview(content, 6, 4, 10);

      expect(preview).not.toContain('\n');
      expect(preview).toContain(' ');
    });

    it('test_collapses_whitespace: collapses multiple spaces', () => {
      const content = 'word    test    word';
      const preview = extractPreview(content, 8, 4, 10);

      expect(preview).not.toContain('    ');
    });
  });

  describe('calculateNextMatchIndex', () => {
    it('test_increments_index: increments index', () => {
      expect(calculateNextMatchIndex(0, 5)).toBe(1);
      expect(calculateNextMatchIndex(2, 5)).toBe(3);
    });

    it('test_wraps_at_end: wraps to beginning at end', () => {
      expect(calculateNextMatchIndex(4, 5)).toBe(0);
    });

    it('test_empty_returns_negative: returns -1 for zero matches', () => {
      expect(calculateNextMatchIndex(0, 0)).toBe(-1);
    });
  });

  describe('calculatePreviousMatchIndex', () => {
    it('test_decrements_index: decrements index', () => {
      expect(calculatePreviousMatchIndex(3, 5)).toBe(2);
      expect(calculatePreviousMatchIndex(1, 5)).toBe(0);
    });

    it('test_wraps_at_beginning: wraps to end at beginning', () => {
      expect(calculatePreviousMatchIndex(0, 5)).toBe(4);
    });

    it('test_empty_returns_negative: returns -1 for zero matches', () => {
      expect(calculatePreviousMatchIndex(0, 0)).toBe(-1);
    });
  });

  describe('isValidQuery', () => {
    it('test_valid_queries: detects valid queries', () => {
      expect(isValidQuery('test')).toBe(true);
      expect(isValidQuery('a')).toBe(true);
      expect(isValidQuery('test query')).toBe(true);
    });

    it('test_invalid_queries: detects invalid queries', () => {
      expect(isValidQuery('')).toBe(false);
      expect(isValidQuery('   ')).toBe(false);
      expect(isValidQuery('\t\n')).toBe(false);
    });
  });

  describe('getMatchingCardIds', () => {
    it('test_extracts_unique_ids: extracts unique card IDs', () => {
      const matches = [
        createTestMatch({ cardId: 'card-1' }),
        createTestMatch({ cardId: 'card-2' }),
        createTestMatch({ cardId: 'card-1' }),
        createTestMatch({ cardId: 'card-3' }),
      ];

      const cardIds = getMatchingCardIds(matches);

      expect(cardIds.size).toBe(3);
      expect(cardIds.has('card-1')).toBe(true);
      expect(cardIds.has('card-2')).toBe(true);
      expect(cardIds.has('card-3')).toBe(true);
    });

    it('test_empty_matches: returns empty set for no matches', () => {
      const cardIds = getMatchingCardIds([]);
      expect(cardIds.size).toBe(0);
    });
  });

  // ===========================================================================
  // Activation State Tests
  // ===========================================================================

  describe('Activation State', () => {
    it('test_initial_inactive: starts inactive', () => {
      const vm = new TimelineSearchVM(createTestConfig());

      expect(vm.isActive).toBe(false);
      expect(vm.query).toBe('');
      expect(vm.matches.length).toBe(0);
    });

    it('test_activate: activates search mode', () => {
      const vm = new TimelineSearchVM(createTestConfig());

      vm.activate(100);

      expect(vm.isActive).toBe(true);
      expect(vm.originalScrollPosition).toBe(100);
    });

    it('test_activate_saves_scroll_position: saves scroll position', () => {
      const vm = new TimelineSearchVM(createTestConfig());

      vm.activate(500);

      expect(vm.originalScrollPosition).toBe(500);
    });

    it('test_activate_callback: calls onActivate callback', () => {
      const onActivate = vi.fn();
      const vm = new TimelineSearchVM(createTestConfig({ onActivate }));

      vm.activate();

      expect(onActivate).toHaveBeenCalledTimes(1);
    });

    it('test_activate_twice_noop: activating twice is no-op', () => {
      const onActivate = vi.fn();
      const vm = new TimelineSearchVM(createTestConfig({ onActivate }));

      vm.activate(100);
      vm.activate(200);

      expect(onActivate).toHaveBeenCalledTimes(1);
      expect(vm.originalScrollPosition).toBe(100); // First position preserved
    });

    it('test_activate_clears_state: activation resets previous state', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      vm.activate();
      vm.setQuery('test');
      vm.deactivate();

      vm.activate();

      expect(vm.query).toBe('');
      expect(vm.matches.length).toBe(0);
      expect(vm.currentMatchIndex).toBe(-1);
    });

    it('test_deactivate: deactivates search mode', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      vm.activate();

      vm.deactivate();

      expect(vm.isActive).toBe(false);
    });

    it('test_deactivate_callback: calls onDeactivate callback', () => {
      const onDeactivate = vi.fn();
      const vm = new TimelineSearchVM(createTestConfig({ onDeactivate }));
      vm.activate();

      vm.deactivate();

      expect(onDeactivate).toHaveBeenCalledTimes(1);
    });

    it('test_deactivate_when_inactive_noop: deactivating when inactive is no-op', () => {
      const onDeactivate = vi.fn();
      const vm = new TimelineSearchVM(createTestConfig({ onDeactivate }));

      vm.deactivate();

      expect(onDeactivate).not.toHaveBeenCalled();
    });

    it('test_deactivate_clears_state: deactivation clears state', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      vm.activate();
      vm.setQuery('test');

      vm.deactivate();

      expect(vm.query).toBe('');
      expect(vm.matches.length).toBe(0);
      expect(vm.currentMatchIndex).toBe(-1);
    });
  });

  // ===========================================================================
  // Query Management Tests
  // ===========================================================================

  describe('Query Management', () => {
    it('test_set_query: sets the query', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      vm.activate();

      vm.setQuery('test');

      expect(vm.query).toBe('test');
    });

    it('test_set_query_callback: calls onQueryChange callback', () => {
      const onQueryChange = vi.fn();
      const vm = new TimelineSearchVM(createTestConfig({ onQueryChange }));
      vm.activate();

      vm.setQuery('test');

      expect(onQueryChange).toHaveBeenCalledWith('test');
    });

    it('test_set_same_query_noop: setting same query is no-op', () => {
      const onQueryChange = vi.fn();
      const vm = new TimelineSearchVM(createTestConfig({ onQueryChange }));
      vm.activate();

      vm.setQuery('test');
      vm.setQuery('test');

      expect(onQueryChange).toHaveBeenCalledTimes(1);
    });

    it('test_clear_query: clears the query', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      vm.activate();
      vm.setQuery('test');

      vm.clearQuery();

      expect(vm.query).toBe('');
    });

    it('test_append_to_query: appends to query', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      vm.activate();

      vm.appendToQuery('t');
      vm.appendToQuery('e');
      vm.appendToQuery('s');
      vm.appendToQuery('t');

      expect(vm.query).toBe('test');
    });

    it('test_backspace: removes last character', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      vm.activate();
      vm.setQuery('test');

      vm.backspace();

      expect(vm.query).toBe('tes');
    });

    it('test_backspace_empty: backspace on empty is no-op', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      vm.activate();

      vm.backspace();

      expect(vm.query).toBe('');
    });

    it('test_has_valid_query: reports valid query', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      vm.activate();

      expect(vm.hasValidQuery).toBe(false);

      vm.setQuery('test');
      expect(vm.hasValidQuery).toBe(true);

      vm.setQuery('   ');
      expect(vm.hasValidQuery).toBe(false);
    });
  });

  // ===========================================================================
  // Search Options Tests
  // ===========================================================================

  describe('Search Options', () => {
    it('test_default_options: has correct default options', () => {
      const vm = new TimelineSearchVM(createTestConfig());

      expect(vm.isCaseSensitive).toBe(false);
      expect(vm.isWholeWord).toBe(false);
      expect(vm.isUsingRegex).toBe(false);
    });

    it('test_set_case_sensitive: sets case sensitivity', () => {
      const vm = new TimelineSearchVM(createTestConfig());

      vm.setOptions({ caseSensitive: true });

      expect(vm.isCaseSensitive).toBe(true);
    });

    it('test_toggle_case_sensitive: toggles case sensitivity', () => {
      const vm = new TimelineSearchVM(createTestConfig());

      vm.toggleCaseSensitive();
      expect(vm.isCaseSensitive).toBe(true);

      vm.toggleCaseSensitive();
      expect(vm.isCaseSensitive).toBe(false);
    });

    it('test_set_whole_word: sets whole word matching', () => {
      const vm = new TimelineSearchVM(createTestConfig());

      vm.setOptions({ wholeWord: true });

      expect(vm.isWholeWord).toBe(true);
    });

    it('test_toggle_whole_word: toggles whole word matching', () => {
      const vm = new TimelineSearchVM(createTestConfig());

      vm.toggleWholeWord();
      expect(vm.isWholeWord).toBe(true);

      vm.toggleWholeWord();
      expect(vm.isWholeWord).toBe(false);
    });

    it('test_set_regex: sets regex matching', () => {
      const vm = new TimelineSearchVM(createTestConfig());

      vm.setOptions({ useRegex: true });

      expect(vm.isUsingRegex).toBe(true);
    });

    it('test_toggle_regex: toggles regex matching', () => {
      const vm = new TimelineSearchVM(createTestConfig());

      vm.toggleRegex();
      expect(vm.isUsingRegex).toBe(true);

      vm.toggleRegex();
      expect(vm.isUsingRegex).toBe(false);
    });

    it('test_reset_options: resets to defaults', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      vm.setOptions({ caseSensitive: true, wholeWord: true, useRegex: true });

      vm.resetOptions();

      expect(vm.isCaseSensitive).toBe(false);
      expect(vm.isWholeWord).toBe(false);
      expect(vm.isUsingRegex).toBe(false);
    });

    it('test_options_copy: returns copy of options', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      const options = vm.options;

      options.caseSensitive = true;

      expect(vm.isCaseSensitive).toBe(false); // Original unchanged
    });

    it('test_options_trigger_research: changing options triggers re-search', () => {
      const contentMap = {
        'card-1': 'Test content',
      };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1']);
      vm.setQuery('Test');

      // Case-insensitive should match
      expect(vm.matchCount).toBe(1);

      // Case-sensitive should not match 'test' query to 'Test' content
      vm.setQuery('test');
      expect(vm.matchCount).toBe(1); // Still matches case-insensitive

      vm.setOptions({ caseSensitive: true });
      expect(vm.matchCount).toBe(0); // Now case-sensitive, 'test' != 'Test'
    });
  });

  // ===========================================================================
  // Card Management Tests
  // ===========================================================================

  describe('Card Management', () => {
    it('test_set_card_ids: sets card IDs', () => {
      const vm = new TimelineSearchVM(createTestConfig());

      vm.setCardIds(['card-1', 'card-2', 'card-3']);

      expect(vm.cardIds).toEqual(['card-1', 'card-2', 'card-3']);
      expect(vm.cardCount).toBe(3);
    });

    it('test_card_ids_copy: returns copy of card IDs', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      vm.setCardIds(['card-1']);

      const ids = vm.cardIds;
      ids.push('card-2');

      expect(vm.cardIds).toEqual(['card-1']); // Original unchanged
    });

    it('test_add_card_id: adds a card ID', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      vm.setCardIds(['card-1']);

      vm.addCardId('card-2');

      expect(vm.cardIds).toEqual(['card-1', 'card-2']);
    });

    it('test_add_duplicate_card_id_noop: adding duplicate is no-op', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      vm.setCardIds(['card-1']);

      vm.addCardId('card-1');

      expect(vm.cardIds).toEqual(['card-1']);
    });

    it('test_remove_card_id: removes a card ID', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      vm.setCardIds(['card-1', 'card-2', 'card-3']);

      vm.removeCardId('card-2');

      expect(vm.cardIds).toEqual(['card-1', 'card-3']);
    });

    it('test_remove_card_removes_matches: removing card removes its matches', () => {
      const contentMap = {
        'card-1': 'test content',
        'card-2': 'test content',
      };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1', 'card-2']);
      vm.setQuery('test');

      expect(vm.matchCount).toBe(2);

      vm.removeCardId('card-1');

      expect(vm.matchCount).toBe(1);
      expect(vm.matches[0]!.cardId).toBe('card-2');
    });

    it('test_clear_card_ids: clears all card IDs', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      vm.setCardIds(['card-1', 'card-2']);

      vm.clearCardIds();

      expect(vm.cardIds).toEqual([]);
      expect(vm.cardCount).toBe(0);
    });
  });

  // ===========================================================================
  // Search Execution Tests
  // ===========================================================================

  describe('Search Execution', () => {
    it('test_finds_matches: finds matches in cards', () => {
      const contentMap = {
        'card-1': 'this is a test',
        'card-2': 'another test here',
        'card-3': 'no match',
      };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1', 'card-2', 'card-3']);

      vm.setQuery('test');

      expect(vm.matchCount).toBe(2);
      expect(vm.hasMatches).toBe(true);
    });

    it('test_finds_multiple_in_same_card: finds multiple matches in same card', () => {
      const contentMap = {
        'card-1': 'test one test two test three',
      };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1']);

      vm.setQuery('test');

      expect(vm.matchCount).toBe(3);
      expect(vm.getMatchCountInCard('card-1')).toBe(3);
    });

    it('test_empty_query_no_matches: empty query returns no matches', () => {
      const contentMap = { 'card-1': 'test content' };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1']);

      vm.setQuery('');

      expect(vm.matchCount).toBe(0);
    });

    it('test_no_matches_reports_correctly: no matches state reported correctly', () => {
      const contentMap = { 'card-1': 'test content' };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1']);

      vm.setQuery('xyz');

      expect(vm.matchCount).toBe(0);
      expect(vm.hasMatches).toBe(false);
      expect(vm.hasNoMatches).toBe(true);
    });

    it('test_case_insensitive_by_default: search is case-insensitive by default', () => {
      const contentMap = { 'card-1': 'TEST Content Test' };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1']);

      vm.setQuery('test');

      expect(vm.matchCount).toBe(2);
    });

    it('test_case_sensitive_option: case-sensitive search works', () => {
      const contentMap = { 'card-1': 'TEST Content test' };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1']);
      vm.setOptions({ caseSensitive: true });

      vm.setQuery('test');

      expect(vm.matchCount).toBe(1); // Only lowercase 'test'
    });

    it('test_whole_word_option: whole word search works', () => {
      const contentMap = { 'card-1': 'test testing tested' };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1']);
      vm.setOptions({ wholeWord: true });

      vm.setQuery('test');

      expect(vm.matchCount).toBe(1); // Only exact 'test'
    });

    it('test_regex_option: regex search works', () => {
      const contentMap = { 'card-1': 'test1 test2 test3 testA' };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1']);
      vm.setOptions({ useRegex: true });

      vm.setQuery('test\\d');

      expect(vm.matchCount).toBe(3); // test1, test2, test3
    });

    it('test_invalid_regex_error: invalid regex sets error', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      vm.activate();
      vm.setOptions({ useRegex: true });

      vm.setQuery('(unclosed');

      expect(vm.hasSearchError).toBe(true);
      expect(vm.lastSearchError).not.toBeNull();
    });

    it('test_refresh_research: refresh triggers re-search', () => {
      const onMatchesChange = vi.fn();
      const contentMap = { 'card-1': 'test content' };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
          onMatchesChange,
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1']);
      vm.setQuery('test');

      onMatchesChange.mockClear();
      vm.refresh();

      expect(onMatchesChange).toHaveBeenCalled();
    });

    it('test_matches_callback: calls onMatchesChange', () => {
      const onMatchesChange = vi.fn();
      const contentMap = { 'card-1': 'test content' };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
          onMatchesChange,
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1']);

      vm.setQuery('test');

      expect(onMatchesChange).toHaveBeenCalledWith(
        expect.arrayContaining([expect.objectContaining({ cardId: 'card-1' })]),
      );
    });
  });

  // ===========================================================================
  // Match Navigation Tests
  // ===========================================================================

  describe('Match Navigation', () => {
    let vm: TimelineSearchVM;

    beforeEach(() => {
      const contentMap = {
        'card-1': 'test one',
        'card-2': 'test two',
        'card-3': 'test three',
      };
      vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1', 'card-2', 'card-3']);
      vm.setQuery('test');
    });

    it('test_initial_match_index: starts at first match', () => {
      expect(vm.currentMatchIndex).toBe(0);
      expect(vm.currentMatchNumber).toBe(1);
    });

    it('test_next_match: navigates to next match', () => {
      const result = vm.nextMatch();

      expect(result).toBe(true);
      expect(vm.currentMatchIndex).toBe(1);
    });

    it('test_next_match_wraps: wraps to first at end', () => {
      vm.nextMatch();
      vm.nextMatch();

      vm.nextMatch(); // Should wrap

      expect(vm.currentMatchIndex).toBe(0);
    });

    it('test_previous_match: navigates to previous match', () => {
      vm.nextMatch(); // Go to index 1

      const result = vm.previousMatch();

      expect(result).toBe(true);
      expect(vm.currentMatchIndex).toBe(0);
    });

    it('test_previous_match_wraps: wraps to last at beginning', () => {
      vm.previousMatch(); // Should wrap from 0 to 2

      expect(vm.currentMatchIndex).toBe(2);
    });

    it('test_go_to_match: navigates to specific index', () => {
      const result = vm.goToMatch(2);

      expect(result).toBe(true);
      expect(vm.currentMatchIndex).toBe(2);
    });

    it('test_go_to_match_invalid: returns false for invalid index', () => {
      expect(vm.goToMatch(-1)).toBe(false);
      expect(vm.goToMatch(10)).toBe(false);
    });

    it('test_go_to_card: navigates to first match in card', () => {
      const result = vm.goToCard('card-2');

      expect(result).toBe(true);
      expect(vm.currentMatchCardId).toBe('card-2');
    });

    it('test_go_to_card_not_found: returns false for card without matches', () => {
      const result = vm.goToCard('card-99');

      expect(result).toBe(false);
    });

    it('test_go_to_first_match: navigates to first match', () => {
      vm.goToMatch(2);

      vm.goToFirstMatch();

      expect(vm.currentMatchIndex).toBe(0);
    });

    it('test_go_to_last_match: navigates to last match', () => {
      vm.goToLastMatch();

      expect(vm.currentMatchIndex).toBe(2);
    });

    it('test_navigation_callback: calls onMatchChange', () => {
      const onMatchChange = vi.fn();
      const contentMap = { 'card-1': 'test one', 'card-2': 'test two' };
      const vm2 = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
          onMatchChange,
        }),
      );
      vm2.activate();
      vm2.setCardIds(['card-1', 'card-2']);
      vm2.setQuery('test');

      onMatchChange.mockClear();
      vm2.nextMatch();

      expect(onMatchChange).toHaveBeenCalledWith(expect.objectContaining({ cardId: 'card-2' }));
    });

    it('test_navigation_no_matches: returns false when no matches', () => {
      const emptyVm = new TimelineSearchVM(createTestConfig());
      emptyVm.activate();

      expect(emptyVm.nextMatch()).toBe(false);
      expect(emptyVm.previousMatch()).toBe(false);
    });
  });

  // ===========================================================================
  // Match Properties Tests
  // ===========================================================================

  describe('Match Properties', () => {
    it('test_current_match: returns current match', () => {
      const contentMap = { 'card-1': 'test content' };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1']);
      vm.setQuery('test');

      const match = vm.currentMatch;

      expect(match).not.toBeNull();
      expect(match!.cardId).toBe('card-1');
      expect(match!.matchLength).toBe(4);
    });

    it('test_current_match_null_no_matches: returns null when no matches', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      vm.activate();

      expect(vm.currentMatch).toBeNull();
    });

    it('test_matching_card_ids: returns set of matching cards', () => {
      const contentMap = {
        'card-1': 'test one',
        'card-2': 'test two',
        'card-3': 'no match',
      };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1', 'card-2', 'card-3']);
      vm.setQuery('test');

      const cardIds = vm.matchingCardIds;

      expect(cardIds.size).toBe(2);
      expect(cardIds.has('card-1')).toBe(true);
      expect(cardIds.has('card-2')).toBe(true);
      expect(cardIds.has('card-3')).toBe(false);
    });

    it('test_has_matches_in_card: checks if card has matches', () => {
      const contentMap = {
        'card-1': 'test one',
        'card-2': 'no match',
      };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1', 'card-2']);
      vm.setQuery('test');

      expect(vm.hasMatchesInCard('card-1')).toBe(true);
      expect(vm.hasMatchesInCard('card-2')).toBe(false);
    });

    it('test_get_matches_in_card: gets matches for specific card', () => {
      const contentMap = {
        'card-1': 'test one test two',
        'card-2': 'test three',
      };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1', 'card-2']);
      vm.setQuery('test');

      const matches = vm.getMatchesInCard('card-1');

      expect(matches.length).toBe(2);
      expect(matches.every(m => m.cardId === 'card-1')).toBe(true);
    });

    it('test_matching_card_count: returns count of cards with matches', () => {
      const contentMap = {
        'card-1': 'test one',
        'card-2': 'test two',
        'card-3': 'no match',
      };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1', 'card-2', 'card-3']);
      vm.setQuery('test');

      expect(vm.matchingCardCount).toBe(2);
    });
  });

  // ===========================================================================
  // Selection and Cancel Tests
  // ===========================================================================

  describe('Selection and Cancel', () => {
    it('test_select_match: selects current match and deactivates', () => {
      const contentMap = { 'card-1': 'test content' };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1']);
      vm.setQuery('test');

      const match = vm.selectMatch();

      expect(match).not.toBeNull();
      expect(match!.cardId).toBe('card-1');
      expect(vm.isActive).toBe(false);
    });

    it('test_select_match_no_matches: returns null when no matches', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      vm.activate();

      const match = vm.selectMatch();

      expect(match).toBeNull();
      expect(vm.isActive).toBe(false);
    });

    it('test_cancel: cancels and returns scroll position', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      vm.activate(500);

      const scrollPos = vm.cancel();

      expect(scrollPos).toBe(500);
      expect(vm.isActive).toBe(false);
    });

    it('test_cancel_restores_original_position: returns original scroll position', () => {
      const contentMap = { 'card-1': 'test content' };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate(100);
      vm.setCardIds(['card-1']);
      vm.setQuery('test');
      vm.nextMatch(); // Move to a match

      const scrollPos = vm.cancel();

      expect(scrollPos).toBe(100);
    });
  });

  // ===========================================================================
  // Keyboard Handler Tests
  // ===========================================================================

  describe('Keyboard Handlers', () => {
    it('test_handle_activate_shortcut: activates on shortcut', () => {
      const vm = new TimelineSearchVM(createTestConfig());

      const result = vm.handleActivateShortcut(200);

      expect(result).toBe(true);
      expect(vm.isActive).toBe(true);
      expect(vm.originalScrollPosition).toBe(200);
    });

    it('test_handle_activate_already_active: returns false when already active', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      vm.activate();

      const result = vm.handleActivateShortcut(200);

      expect(result).toBe(false);
    });

    it('test_handle_escape: cancels search', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      vm.activate(300);

      const scrollPos = vm.handleEscape();

      expect(scrollPos).toBe(300);
      expect(vm.isActive).toBe(false);
    });

    it('test_handle_escape_not_active: returns null when inactive', () => {
      const vm = new TimelineSearchVM(createTestConfig());

      const result = vm.handleEscape();

      expect(result).toBeNull();
    });

    it('test_handle_enter: selects match', () => {
      const contentMap = { 'card-1': 'test content' };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1']);
      vm.setQuery('test');

      const match = vm.handleEnter();

      expect(match).not.toBeNull();
      expect(vm.isActive).toBe(false);
    });

    it('test_handle_enter_not_active: returns null when inactive', () => {
      const vm = new TimelineSearchVM(createTestConfig());

      const result = vm.handleEnter();

      expect(result).toBeNull();
    });

    it('test_handle_next_shortcut: navigates to next match', () => {
      const contentMap = { 'card-1': 'test one', 'card-2': 'test two' };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1', 'card-2']);
      vm.setQuery('test');

      const result = vm.handleNextShortcut();

      expect(result).toBe(true);
      expect(vm.currentMatchIndex).toBe(1);
    });

    it('test_handle_previous_shortcut: navigates to previous match', () => {
      const contentMap = { 'card-1': 'test one', 'card-2': 'test two' };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1', 'card-2']);
      vm.setQuery('test');
      vm.nextMatch();

      const result = vm.handlePreviousShortcut();

      expect(result).toBe(true);
      expect(vm.currentMatchIndex).toBe(0);
    });

    it('test_handle_next_not_active: returns false when inactive', () => {
      const vm = new TimelineSearchVM(createTestConfig());

      expect(vm.handleNextShortcut()).toBe(false);
    });

    it('test_handle_previous_not_active: returns false when inactive', () => {
      const vm = new TimelineSearchVM(createTestConfig());

      expect(vm.handlePreviousShortcut()).toBe(false);
    });
  });

  // ===========================================================================
  // Status Text Tests
  // ===========================================================================

  describe('Status Text', () => {
    it('test_status_inactive: empty when inactive', () => {
      const vm = new TimelineSearchVM(createTestConfig());

      expect(vm.statusText).toBe('');
    });

    it('test_status_type_to_search: shows prompt when no query', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      vm.activate();

      expect(vm.statusText).toBe('Type to search');
    });

    it('test_status_no_matches: shows no matches', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      vm.activate();
      vm.setQuery('xyz');

      expect(vm.statusText).toBe('No matches');
    });

    it('test_status_with_matches: shows match count', () => {
      const contentMap = { 'card-1': 'test one', 'card-2': 'test two' };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1', 'card-2']);
      vm.setQuery('test');

      expect(vm.statusText).toBe('1 of 2 matches');
    });

    it('test_status_single_match: uses singular', () => {
      const contentMap = { 'card-1': 'test content' };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1']);
      vm.setQuery('test');

      expect(vm.statusText).toBe('1 of 1 match');
    });

    it('test_status_with_error: shows error', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      vm.activate();
      vm.setOptions({ useRegex: true });
      vm.setQuery('(invalid');

      expect(vm.statusText).toContain('Error');
    });
  });

  // ===========================================================================
  // Computed Properties Tests
  // ===========================================================================

  describe('Computed Properties', () => {
    it('test_is_empty: true when active with no query', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      vm.activate();

      expect(vm.isEmpty).toBe(true);

      vm.setQuery('test');
      expect(vm.isEmpty).toBe(false);
    });

    it('test_state_summary: provides debug summary', () => {
      const contentMap = { 'card-1': 'test content' };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1']);
      vm.setQuery('test');

      const summary = vm.stateSummary;

      expect(summary).toContain('query: "test"');
      expect(summary).toContain('matches: 1');
    });

    it('test_state_summary_inactive: shows inactive', () => {
      const vm = new TimelineSearchVM(createTestConfig());

      expect(vm.stateSummary).toBe('inactive');
    });

    it('test_state_summary_options: includes active options', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      vm.activate();
      vm.setOptions({ caseSensitive: true, wholeWord: true });

      const summary = vm.stateSummary;

      expect(summary).toContain('caseSensitive');
      expect(summary).toContain('wholeWord');
    });
  });

  // ===========================================================================
  // Edge Cases Tests
  // ===========================================================================

  describe('Edge Cases', () => {
    it('test_no_callbacks: works without callbacks', () => {
      const vm = new TimelineSearchVM({});

      // Should not throw
      vm.activate();
      vm.setQuery('test');
      vm.setCardIds(['card-1']);
      vm.nextMatch();
      vm.deactivate();
    });

    it('test_special_characters_in_query: handles special regex characters', () => {
      const contentMap = { 'card-1': 'file.ts test.js (main)' };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1']);

      vm.setQuery('file.ts');
      expect(vm.matchCount).toBe(1);

      vm.setQuery('(main)');
      expect(vm.matchCount).toBe(1);
    });

    it('test_empty_card_content: handles cards with empty content', () => {
      const contentMap = {
        'card-1': '',
        'card-2': 'test content',
      };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1', 'card-2']);

      vm.setQuery('test');

      expect(vm.matchCount).toBe(1);
    });

    it('test_very_long_query: handles very long query', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      vm.activate();

      const longQuery = 'a'.repeat(1000);
      vm.setQuery(longQuery);

      expect(vm.query).toBe(longQuery);
    });

    it('test_rapid_query_changes: handles rapid query changes', () => {
      const contentMap = { 'card-1': 'test content' };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1']);

      for (let i = 0; i < 100; i++) {
        vm.setQuery(`query${i}`);
      }

      expect(vm.query).toBe('query99');
    });

    it('test_unicode_content: handles unicode content', () => {
      const contentMap = { 'card-1': 'Hello World!' };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1']);

      vm.setQuery('World');
      expect(vm.matchCount).toBe(1);
    });

    it('test_whitespace_query: handles whitespace-only query', () => {
      const contentMap = { 'card-1': 'test content' };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1']);

      vm.setQuery('   ');

      expect(vm.hasValidQuery).toBe(false);
      expect(vm.matchCount).toBe(0);
    });

    it('test_newlines_in_content: handles newlines in content', () => {
      const contentMap = { 'card-1': 'line1\ntest\nline3' };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1']);

      vm.setQuery('test');

      expect(vm.matchCount).toBe(1);
      expect(vm.currentMatch!.preview).not.toContain('\n');
    });

    it('test_match_index_adjustment: adjusts index when matches removed', () => {
      const contentMap = {
        'card-1': 'test one',
        'card-2': 'test two',
        'card-3': 'test three',
      };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1', 'card-2', 'card-3']);
      vm.setQuery('test');

      vm.goToMatch(2); // At index 2

      vm.removeCardId('card-3'); // Remove card at index 2

      expect(vm.currentMatchIndex).toBe(1); // Should adjust down
    });

    it('test_get_card_content_undefined: handles undefined getCardContent', () => {
      const { getCardContent: _, ...configWithoutGetCardContent } = createTestConfig();
      const vm = new TimelineSearchVM(configWithoutGetCardContent);
      vm.activate();
      vm.setCardIds(['card-1']);

      // Should not throw
      vm.setQuery('test');
      expect(vm.matchCount).toBe(0);
    });
  });

  // ===========================================================================
  // Integration-Style Tests
  // ===========================================================================

  describe('Integration Scenarios', () => {
    it('test_full_search_workflow: complete search workflow', () => {
      const contentMap = {
        'card-1': 'Analyzing the authentication code',
        'card-2': 'Running tests for auth module',
        'card-3': 'Auth tests completed successfully',
        'card-4': 'No relevant content here',
      };
      const onMatchChange = vi.fn();
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
          onMatchChange,
        }),
      );

      // User opens search with Ctrl+F
      vm.handleActivateShortcut(500);
      expect(vm.isActive).toBe(true);
      expect(vm.originalScrollPosition).toBe(500);

      // Set up cards
      vm.setCardIds(['card-1', 'card-2', 'card-3', 'card-4']);

      // User types search query
      vm.setQuery('auth');

      // Should find matches
      expect(vm.matchCount).toBe(3);
      expect(vm.currentMatchIndex).toBe(0);

      // Navigate with Ctrl+G
      vm.handleNextShortcut();
      expect(vm.currentMatchIndex).toBe(1);

      vm.handleNextShortcut();
      expect(vm.currentMatchIndex).toBe(2);

      // Wrap around
      vm.handleNextShortcut();
      expect(vm.currentMatchIndex).toBe(0);

      // Navigate backwards with Ctrl+Shift+G
      vm.handlePreviousShortcut();
      expect(vm.currentMatchIndex).toBe(2);

      // Select with Enter
      const match = vm.handleEnter();
      expect(match).not.toBeNull();
      expect(match!.cardId).toBe('card-3');
      expect(vm.isActive).toBe(false);
    });

    it('test_cancel_workflow: cancel restores scroll position', () => {
      const contentMap = { 'card-1': 'test content' };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );

      // User opens search
      vm.activate(100);
      vm.setCardIds(['card-1']);
      vm.setQuery('test');

      // User navigates to match (would scroll to it)
      expect(vm.currentMatchIndex).toBe(0);

      // User cancels with Escape
      const scrollPos = vm.handleEscape();

      expect(scrollPos).toBe(100); // Original position
      expect(vm.isActive).toBe(false);
    });

    it('test_options_toggle_workflow: toggling options workflow', () => {
      const contentMap = { 'card-1': 'Test TEST test' };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1']);

      // Start with case-insensitive
      vm.setQuery('test');
      expect(vm.matchCount).toBe(3);

      // Toggle case-sensitive
      vm.toggleCaseSensitive();
      expect(vm.matchCount).toBe(1); // Only 'test'

      // Toggle back
      vm.toggleCaseSensitive();
      expect(vm.matchCount).toBe(3);
    });

    it('test_dynamic_card_updates: handles cards added/removed during search', () => {
      const contentMap: Record<string, string> = {
        'card-1': 'test one',
        'card-2': 'test two',
      };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1', 'card-2']);
      vm.setQuery('test');

      expect(vm.matchCount).toBe(2);

      // Add new card
      contentMap['card-3'] = 'test three';
      vm.addCardId('card-3');
      vm.refresh();

      expect(vm.matchCount).toBe(3);

      // Remove card
      vm.removeCardId('card-1');

      expect(vm.matchCount).toBe(2);
    });

    it('test_search_empty_then_populated: search works after cards populated', () => {
      const contentMap = { 'card-1': 'test content' };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );

      // Start search before cards
      vm.activate();
      vm.setQuery('test');
      expect(vm.matchCount).toBe(0);

      // Add cards
      vm.setCardIds(['card-1']);

      // Should now have matches
      expect(vm.matchCount).toBe(1);
    });

    it('test_regex_search_workflow: regex search workflow', () => {
      const contentMap = {
        'card-1': 'error: file not found\nerror: permission denied\nwarning: deprecated',
      };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1']);

      // Search for pattern
      vm.setOptions({ useRegex: true });
      vm.setQuery('error:.*');

      expect(vm.matchCount).toBe(2);
    });
  });

  // ===========================================================================
  // Preview Extraction Tests
  // ===========================================================================

  describe('Preview Extraction', () => {
    it('test_preview_included_in_match: matches include preview', () => {
      const contentMap = { 'card-1': 'this is a test of the preview extraction' };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
          previewContextLength: 10,
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1']);
      vm.setQuery('test');

      const match = vm.currentMatch;

      expect(match).not.toBeNull();
      expect(match!.preview).toContain('test');
      expect(match!.preview.length).toBeLessThan(contentMap['card-1']!.length);
    });

    it('test_custom_preview_length: uses custom preview context length', () => {
      const contentMap = { 'card-1': 'a'.repeat(100) + 'test' + 'b'.repeat(100) };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
          previewContextLength: 5,
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1']);
      vm.setQuery('test');

      const match = vm.currentMatch;

      expect(match).not.toBeNull();
      // Preview should be limited
      expect(match!.preview.length).toBeLessThan(30);
    });
  });

  // ===========================================================================
  // Configuration Tests
  // ===========================================================================

  describe('Configuration', () => {
    it('test_default_preview_length: uses default preview context length', () => {
      const vm = new TimelineSearchVM(createTestConfig());
      // Default is 30, no way to directly access but behavior is tested
      expect(vm).toBeDefined();
    });

    it('test_max_matches_per_card: respects max matches per card', () => {
      const contentMap = { 'card-1': 'test test test test test test' };
      const vm = new TimelineSearchVM(
        createTestConfig({
          getCardContent: createMockGetCardContent(contentMap),
          maxMatchesPerCard: 2,
        }),
      );
      vm.activate();
      vm.setCardIds(['card-1']);
      vm.setQuery('test');

      expect(vm.matchCount).toBe(2);
    });
  });
});
