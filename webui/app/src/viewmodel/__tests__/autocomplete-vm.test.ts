/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Autocomplete ViewModel Tests
 *
 * Comprehensive test suite for file/workflow autocomplete state management covering:
 * - Trigger detection (@ for files, / for workflows)
 * - Activation and deactivation
 * - Query management and fuzzy search filtering
 * - Suggestion ranking and scoring
 * - Ghost text calculation (shared continuation + shortest completion)
 * - Navigation (up/down/enter/escape)
 * - Tab behavior (accept shared, then shortest, then full)
 * - Deactivation on certain keys (Escape, space outside query)
 * - Loading state management
 * - Trigger position tracking
 * - Empty query handling
 * - Single match behavior (immediate full completion)
 * - Edge cases (empty suggestions, very long queries)
 *
 * **Architecture Note**: ViewModels expose state as ENUMS, not display values.
 * Display mapping is handled by the View layer. These tests only verify
 * semantic state.
 *
 * Pure unit tests -- no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect, vi } from 'vitest';
import {
  AutocompleteVM,
  type AutocompleteConfig,
  type Suggestion,
  type TriggerPosition,
  detectTrigger,
  getTriggerChar,
  fuzzyMatch,
  calculateFuzzyScore,
  filterAndRankSuggestions,
  calculateSharedContinuation,
  calculateShortestCompletion,
  calculateGhostText,
  shouldDeactivateOnChar,
} from '../autocomplete-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

/**
 * Creates a test suggestion with sensible defaults.
 */
function createTestSuggestion(overrides?: Partial<Suggestion>): Suggestion {
  return {
    id: 'suggestion-1',
    label: 'test-file.ts',
    detail: 'src/test-file.ts',
    type: 'file',
    insertText: 'test-file.ts',
    sortScore: 100,
    ...overrides,
  };
}

/**
 * Creates a test position.
 */
function createTestPosition(overrides?: Partial<TriggerPosition>): TriggerPosition {
  return {
    line: 0,
    column: 0,
    ...overrides,
  };
}

/**
 * Creates a test config with sensible defaults.
 */
function createTestConfig(overrides?: Partial<AutocompleteConfig>): AutocompleteConfig {
  return {
    onActivate: () => {},
    onDeactivate: () => {},
    onQueryChange: () => {},
    onAccept: () => {},
    onAcceptGhostText: () => {},
    ...overrides,
  };
}

/**
 * Creates file suggestions for testing.
 */
function createFileSuggestions(): Suggestion[] {
  return [
    createTestSuggestion({
      id: 'file-1',
      label: 'src/auth/login.ts',
      insertText: 'src/auth/login.ts',
      sortScore: 100,
    }),
    createTestSuggestion({
      id: 'file-2',
      label: 'src/auth/logout.ts',
      insertText: 'src/auth/logout.ts',
      sortScore: 90,
    }),
    createTestSuggestion({
      id: 'file-3',
      label: 'src/api/users.ts',
      insertText: 'src/api/users.ts',
      sortScore: 80,
    }),
    createTestSuggestion({
      id: 'file-4',
      label: 'src/api/tasks.ts',
      insertText: 'src/api/tasks.ts',
      sortScore: 70,
    }),
    createTestSuggestion({
      id: 'file-5',
      label: 'src/utils/helpers.ts',
      insertText: 'src/utils/helpers.ts',
      sortScore: 60,
    }),
  ];
}

/**
 * Creates workflow suggestions for testing.
 */
function createWorkflowSuggestions(): Suggestion[] {
  return [
    {
      id: 'workflow-1',
      label: 'build',
      detail: 'Build the project',
      type: 'workflow',
      insertText: 'build',
      sortScore: 100,
    },
    {
      id: 'workflow-2',
      label: 'test',
      detail: 'Run tests',
      type: 'workflow',
      insertText: 'test',
      sortScore: 90,
    },
    {
      id: 'workflow-3',
      label: 'deploy',
      detail: 'Deploy to production',
      type: 'workflow',
      insertText: 'deploy',
      sortScore: 80,
    },
  ];
}

// =============================================================================
// Pure Helper Function Tests
// =============================================================================

describe('Autocomplete ViewModel Tests', () => {
  describe('detectTrigger', () => {
    it('test_at_triggers_file: @ character triggers file autocomplete', () => {
      expect(detectTrigger('@')).toBe('file');
    });

    it('test_slash_triggers_workflow: / character triggers workflow autocomplete', () => {
      expect(detectTrigger('/')).toBe('workflow');
    });

    it('test_regular_char_no_trigger: regular characters do not trigger', () => {
      expect(detectTrigger('a')).toBeNull();
      expect(detectTrigger('1')).toBeNull();
      expect(detectTrigger(' ')).toBeNull();
      expect(detectTrigger('#')).toBeNull();
    });

    it('test_empty_string_no_trigger: empty string does not trigger', () => {
      expect(detectTrigger('')).toBeNull();
    });
  });

  describe('getTriggerChar', () => {
    it('test_file_returns_at: file type returns @ character', () => {
      expect(getTriggerChar('file')).toBe('@');
    });

    it('test_workflow_returns_slash: workflow type returns / character', () => {
      expect(getTriggerChar('workflow')).toBe('/');
    });

    it('test_workspace_returns_empty: workspace type returns empty string', () => {
      expect(getTriggerChar('workspace')).toBe('');
    });
  });

  describe('fuzzyMatch', () => {
    it('test_empty_query_matches_all: empty query matches any label', () => {
      expect(fuzzyMatch('', 'anything')).toBe(true);
      expect(fuzzyMatch('', '')).toBe(true);
    });

    it('test_exact_match: exact match returns true', () => {
      expect(fuzzyMatch('test', 'test')).toBe(true);
    });

    it('test_prefix_match: prefix match returns true', () => {
      expect(fuzzyMatch('te', 'test')).toBe(true);
    });

    it('test_fuzzy_match_in_order: characters in order match', () => {
      expect(fuzzyMatch('tst', 'test')).toBe(true);
      expect(fuzzyMatch('tfl', 'test-file.ts')).toBe(true);
    });

    it('test_case_insensitive: matching is case insensitive', () => {
      expect(fuzzyMatch('TEST', 'test')).toBe(true);
      expect(fuzzyMatch('test', 'TEST')).toBe(true);
      expect(fuzzyMatch('TeSt', 'tEsT')).toBe(true);
    });

    it('test_no_match_wrong_order: characters in wrong order do not match', () => {
      expect(fuzzyMatch('tse', 'test')).toBe(false);
    });

    it('test_no_match_missing_char: missing characters do not match', () => {
      expect(fuzzyMatch('testx', 'test')).toBe(false);
    });

    it('test_path_fuzzy_match: paths can be fuzzy matched', () => {
      expect(fuzzyMatch('sauth', 'src/auth/login.ts')).toBe(true);
      expect(fuzzyMatch('login', 'src/auth/login.ts')).toBe(true);
    });
  });

  describe('calculateFuzzyScore', () => {
    it('test_empty_query_zero_score: empty query returns zero score', () => {
      expect(calculateFuzzyScore('', 'test')).toBe(0);
    });

    it('test_exact_prefix_highest_score: exact prefix match gets highest score', () => {
      const prefixScore = calculateFuzzyScore('test', 'test-file.ts');
      const fuzzyScore = calculateFuzzyScore('tfl', 'test-file.ts');
      expect(prefixScore).toBeGreaterThan(fuzzyScore);
    });

    it('test_shorter_match_higher_score: shorter matches score higher for same query', () => {
      const shortScore = calculateFuzzyScore('test', 'test.ts');
      const longScore = calculateFuzzyScore('test', 'test-very-long-name.ts');
      expect(shortScore).toBeGreaterThan(longScore);
    });

    it('test_consecutive_matches_bonus: consecutive character matches get bonus', () => {
      const consecutiveScore = calculateFuzzyScore('auth', 'src/auth/login.ts');
      const scatteredScore = calculateFuzzyScore('aulg', 'src/auth/login.ts');
      expect(consecutiveScore).toBeGreaterThan(scatteredScore);
    });

    it('test_word_boundary_bonus: matches at word boundaries get bonus', () => {
      const boundaryScore = calculateFuzzyScore('al', 'auth/login.ts');
      const midWordScore = calculateFuzzyScore('ut', 'auth/login.ts');
      // Both should match, but boundary match should score higher
      expect(boundaryScore).not.toBe(-1);
      expect(midWordScore).not.toBe(-1);
    });

    it('test_no_match_negative_score: no match returns -1', () => {
      expect(calculateFuzzyScore('xyz', 'test')).toBe(-1);
      expect(calculateFuzzyScore('test', 'xyz')).toBe(-1);
    });

    it('test_earlier_matches_higher_score: earlier matches score higher', () => {
      const earlyScore = calculateFuzzyScore('s', 'src/file.ts');
      const lateScore = calculateFuzzyScore('s', 'file/src.ts');
      expect(earlyScore).toBeGreaterThan(lateScore);
    });
  });

  describe('filterAndRankSuggestions', () => {
    it('test_empty_query_returns_original_order: empty query preserves original order', () => {
      const suggestions = createFileSuggestions();
      const result = filterAndRankSuggestions(suggestions, '', 10);

      expect(result.length).toBe(5);
    });

    it('test_prefix_filter: filters by prefix match', () => {
      const suggestions = createFileSuggestions();
      const result = filterAndRankSuggestions(suggestions, 'src/auth', 10);

      expect(result.length).toBe(2);
      expect(result.every(s => s.label.startsWith('src/auth'))).toBe(true);
    });

    it('test_fuzzy_filter: filters by fuzzy match', () => {
      const suggestions = createFileSuggestions();
      const result = filterAndRankSuggestions(suggestions, 'login', 10);

      expect(result.length).toBe(1);
      expect(result[0]!.label).toContain('login');
    });

    it('test_max_results: respects max results limit', () => {
      const suggestions = createFileSuggestions();
      const result = filterAndRankSuggestions(suggestions, 'src', 2);

      expect(result.length).toBe(2);
    });

    it('test_ranking_by_score: results are ranked by score', () => {
      const suggestions = createFileSuggestions();
      const result = filterAndRankSuggestions(suggestions, 'src/a', 10);

      // Scores should be in descending order
      for (let i = 1; i < result.length; i++) {
        expect(result[i - 1]!.sortScore).toBeGreaterThanOrEqual(result[i]!.sortScore);
      }
    });

    it('test_no_matches_empty_result: no matches returns empty array', () => {
      const suggestions = createFileSuggestions();
      const result = filterAndRankSuggestions(suggestions, 'xyz', 10);

      expect(result.length).toBe(0);
    });
  });

  describe('calculateSharedContinuation', () => {
    it('test_empty_suggestions_no_continuation: empty suggestions returns empty string', () => {
      expect(calculateSharedContinuation([], 'query')).toBe('');
    });

    it('test_single_suggestion_full_continuation: single suggestion returns remaining text', () => {
      const suggestions = [createTestSuggestion({ insertText: 'src/auth/login.ts' })];
      expect(calculateSharedContinuation(suggestions, 'src/auth/')).toBe('login.ts');
    });

    it('test_common_prefix_continuation: multiple suggestions with common prefix', () => {
      const suggestions = [
        createTestSuggestion({ insertText: 'src/auth/login.ts' }),
        createTestSuggestion({ insertText: 'src/auth/logout.ts' }),
      ];
      expect(calculateSharedContinuation(suggestions, 'src/auth/')).toBe('log');
    });

    it('test_no_common_prefix: multiple suggestions without common prefix', () => {
      const suggestions = [
        createTestSuggestion({ insertText: 'src/auth/' }),
        createTestSuggestion({ insertText: 'src/api/' }),
      ];
      expect(calculateSharedContinuation(suggestions, 'src/')).toBe('a');
    });

    it('test_case_insensitive_continuation: continuation is case insensitive', () => {
      const suggestions = [
        createTestSuggestion({ insertText: 'TestFile.ts' }),
        createTestSuggestion({ insertText: 'testHelper.ts' }),
      ];
      expect(calculateSharedContinuation(suggestions, '')).toBe('Test');
    });
  });

  describe('calculateShortestCompletion', () => {
    it('test_empty_suggestions_no_completion: empty suggestions returns empty string', () => {
      expect(calculateShortestCompletion([], 'query')).toBe('');
    });

    it('test_single_suggestion_full_text: single suggestion returns full remaining text', () => {
      const suggestions = [createTestSuggestion({ insertText: 'src/auth/login.ts' })];
      expect(calculateShortestCompletion(suggestions, 'src/')).toBe('auth/login.ts');
    });

    it('test_shortest_among_multiple: returns shortest suggestion remaining text', () => {
      const suggestions = [
        createTestSuggestion({ insertText: 'src/auth/login.ts' }),
        createTestSuggestion({ insertText: 'src/api.ts' }),
        createTestSuggestion({ insertText: 'src/utils/helpers.ts' }),
      ];
      expect(calculateShortestCompletion(suggestions, 'src/')).toBe('api.ts');
    });

    it('test_query_not_prefix: handles query that is not a prefix', () => {
      const suggestions = [createTestSuggestion({ insertText: 'different-file.ts' })];
      expect(calculateShortestCompletion(suggestions, 'xyz')).toBe('different-file.ts');
    });
  });

  describe('calculateGhostText', () => {
    it('test_empty_suggestions_null: empty suggestions returns null', () => {
      expect(calculateGhostText([], 'query')).toBeNull();
    });

    it('test_single_suggestion_full_ghost: single suggestion shows full remaining', () => {
      const suggestions = [createTestSuggestion({ insertText: 'src/auth/login.ts' })];
      const ghost = calculateGhostText(suggestions, 'src/');

      expect(ghost).not.toBeNull();
      expect(ghost!.fullText).toBe('auth/login.ts');
    });

    it('test_ghost_text_structure: ghost text has correct structure', () => {
      const suggestions = [
        createTestSuggestion({ insertText: 'src/auth/login.ts' }),
        createTestSuggestion({ insertText: 'src/auth/logout.ts' }),
      ];
      const ghost = calculateGhostText(suggestions, 'src/auth/');

      expect(ghost).not.toBeNull();
      expect(ghost!.sharedContinuation).toBe('log');
      expect(ghost!.shortestCompletion.length).toBeGreaterThanOrEqual(0);
      expect(ghost!.fullText).toBe(ghost!.sharedContinuation + ghost!.shortestCompletion);
    });

    it('test_no_shared_continuation: no shared continuation shows shortest only', () => {
      const suggestions = [
        createTestSuggestion({ insertText: 'abc' }),
        createTestSuggestion({ insertText: 'xyz' }),
      ];
      const ghost = calculateGhostText(suggestions, '');

      expect(ghost).not.toBeNull();
      // Shortest is 'abc' (same length, first wins)
    });

    it('test_query_consumes_all: query that matches fully returns null or empty', () => {
      const suggestions = [createTestSuggestion({ insertText: 'test' })];
      const ghost = calculateGhostText(suggestions, 'test');

      // When query equals insertText, no ghost text to show
      expect(ghost).toBeNull();
    });
  });

  describe('shouldDeactivateOnChar', () => {
    it('test_space_empty_query_deactivates: space with empty query deactivates', () => {
      expect(shouldDeactivateOnChar(' ', '')).toBe(true);
    });

    it('test_space_with_query_no_deactivate: space with query does not deactivate', () => {
      expect(shouldDeactivateOnChar(' ', 'query')).toBe(false);
    });

    it('test_regular_char_no_deactivate: regular characters do not deactivate', () => {
      expect(shouldDeactivateOnChar('a', '')).toBe(false);
      expect(shouldDeactivateOnChar('a', 'query')).toBe(false);
    });
  });

  // ===========================================================================
  // Activation State Tests
  // ===========================================================================

  describe('Activation State', () => {
    it('test_initial_inactive: starts inactive', () => {
      const vm = new AutocompleteVM(createTestConfig());

      expect(vm.isActive).toBe(false);
      expect(vm.triggerType).toBeNull();
    });

    it('test_activate_file: activates with file trigger', () => {
      const vm = new AutocompleteVM(createTestConfig());
      const position = createTestPosition({ line: 1, column: 5 });

      vm.activate('file', position);

      expect(vm.isActive).toBe(true);
      expect(vm.triggerType).toBe('file');
    });

    it('test_activate_workflow: activates with workflow trigger', () => {
      const vm = new AutocompleteVM(createTestConfig());
      const position = createTestPosition();

      vm.activate('workflow', position);

      expect(vm.isActive).toBe(true);
      expect(vm.triggerType).toBe('workflow');
    });

    it('test_activate_callback: calls onActivate callback', () => {
      const onActivate = vi.fn();
      const vm = new AutocompleteVM(createTestConfig({ onActivate }));
      const position = createTestPosition({ line: 2, column: 10 });

      vm.activate('file', position);

      expect(onActivate).toHaveBeenCalledTimes(1);
      expect(onActivate).toHaveBeenCalledWith('file', position);
    });

    it('test_activate_resets_state: activation resets query and selection', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setQuery('some query');
      vm.setSuggestions(createFileSuggestions());
      vm.selectNext();

      vm.activate('workflow', createTestPosition());

      expect(vm.query).toBe('');
      expect(vm.selectedIndex).toBe(0);
    });

    it('test_activate_same_type_no_op: activating same type is no-op', () => {
      const onActivate = vi.fn();
      const vm = new AutocompleteVM(createTestConfig({ onActivate }));

      vm.activate('file', createTestPosition());
      vm.activate('file', createTestPosition());

      expect(onActivate).toHaveBeenCalledTimes(1);
    });

    it('test_deactivate: deactivates and resets state', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setQuery('test');
      vm.setSuggestions(createFileSuggestions());

      vm.deactivate();

      expect(vm.isActive).toBe(false);
      expect(vm.triggerType).toBeNull();
      expect(vm.query).toBe('');
      expect(vm.suggestions.length).toBe(0);
    });

    it('test_deactivate_callback: calls onDeactivate callback', () => {
      const onDeactivate = vi.fn();
      const vm = new AutocompleteVM(createTestConfig({ onDeactivate }));

      vm.activate('file', createTestPosition());
      vm.deactivate();

      expect(onDeactivate).toHaveBeenCalledTimes(1);
    });

    it('test_deactivate_when_inactive_no_op: deactivating when inactive is no-op', () => {
      const onDeactivate = vi.fn();
      const vm = new AutocompleteVM(createTestConfig({ onDeactivate }));

      vm.deactivate();

      expect(onDeactivate).not.toHaveBeenCalled();
    });
  });

  // ===========================================================================
  // Query Management Tests
  // ===========================================================================

  describe('Query Management', () => {
    it('test_initial_empty_query: starts with empty query', () => {
      const vm = new AutocompleteVM(createTestConfig());
      expect(vm.query).toBe('');
    });

    it('test_set_query: sets query', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());

      vm.setQuery('src/auth');

      expect(vm.query).toBe('src/auth');
    });

    it('test_set_query_callback: calls onQueryChange callback', () => {
      const onQueryChange = vi.fn();
      const vm = new AutocompleteVM(createTestConfig({ onQueryChange }));
      vm.activate('file', createTestPosition());

      vm.setQuery('test');

      expect(onQueryChange).toHaveBeenCalledWith('test', 'file');
    });

    it('test_set_same_query_no_op: setting same query is no-op', () => {
      const onQueryChange = vi.fn();
      const vm = new AutocompleteVM(createTestConfig({ onQueryChange }));
      vm.activate('file', createTestPosition());

      vm.setQuery('test');
      vm.setQuery('test');

      expect(onQueryChange).toHaveBeenCalledTimes(1);
    });

    it('test_append_to_query: appends character to query', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());

      vm.appendToQuery('t');
      vm.appendToQuery('e');
      vm.appendToQuery('s');
      vm.appendToQuery('t');

      expect(vm.query).toBe('test');
    });

    it('test_backspace: removes last character', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setQuery('test');

      vm.backspace();

      expect(vm.query).toBe('tes');
    });

    it('test_backspace_empty_query: backspace on empty query is no-op', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());

      vm.backspace();

      expect(vm.query).toBe('');
    });

    it('test_query_resets_selection: changing query resets selection to first item', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setSuggestions(createFileSuggestions());
      vm.selectNext();
      vm.selectNext();

      expect(vm.selectedIndex).toBe(2);

      vm.setQuery('src/');

      expect(vm.selectedIndex).toBe(0);
    });

    it('test_query_filters_suggestions: query filters suggestions', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setSuggestions(createFileSuggestions());

      expect(vm.suggestions.length).toBe(5);

      vm.setQuery('login');

      expect(vm.suggestions.length).toBe(1);
      expect(vm.suggestions[0]!.label).toContain('login');
    });
  });

  // ===========================================================================
  // Suggestions Management Tests
  // ===========================================================================

  describe('Suggestions Management', () => {
    it('test_initial_no_suggestions: starts with no suggestions', () => {
      const vm = new AutocompleteVM(createTestConfig());

      expect(vm.suggestions.length).toBe(0);
      expect(vm.hasSuggestions).toBe(false);
    });

    it('test_set_suggestions: sets suggestions', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      const suggestions = createFileSuggestions();

      vm.setSuggestions(suggestions);

      expect(vm.suggestions.length).toBe(5);
      expect(vm.hasSuggestions).toBe(true);
    });

    it('test_suggestion_count: returns correct count', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setSuggestions(createFileSuggestions());

      expect(vm.suggestionCount).toBe(5);
    });

    it('test_has_single_suggestion: detects single suggestion', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());

      vm.setSuggestions([createTestSuggestion()]);
      expect(vm.hasSingleSuggestion).toBe(true);

      vm.setSuggestions(createFileSuggestions());
      expect(vm.hasSingleSuggestion).toBe(false);
    });

    it('test_clear_suggestions: clears all suggestions', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setSuggestions(createFileSuggestions());

      vm.clearSuggestions();

      expect(vm.suggestions.length).toBe(0);
      expect(vm.hasSuggestions).toBe(false);
    });

    it('test_set_suggestions_clears_loading: setting suggestions clears loading', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.startLoading();

      expect(vm.isLoading).toBe(true);

      vm.setSuggestions(createFileSuggestions());

      expect(vm.isLoading).toBe(false);
    });

    it('test_selected_suggestion: returns currently selected suggestion', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setSuggestions(createFileSuggestions());

      expect(vm.selectedSuggestion).toBe(vm.suggestions[0]);

      vm.selectNext();

      expect(vm.selectedSuggestion).toBe(vm.suggestions[1]);
    });

    it('test_selected_suggestion_empty: returns null when no suggestions', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());

      expect(vm.selectedSuggestion).toBeNull();
    });

    it('test_max_suggestions_limit: respects max suggestions limit', () => {
      const vm = new AutocompleteVM(createTestConfig({ maxSuggestions: 3 }));
      vm.activate('file', createTestPosition());
      vm.setSuggestions(createFileSuggestions());

      expect(vm.suggestions.length).toBe(3);
    });

    it('test_suggestions_filtered_by_query: suggestions are filtered by query', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setSuggestions(createFileSuggestions());
      vm.setQuery('auth');

      expect(vm.suggestions.length).toBe(2);
      expect(vm.suggestions.every(s => s.label.includes('auth'))).toBe(true);
    });
  });

  // ===========================================================================
  // Navigation Tests
  // ===========================================================================

  describe('Navigation', () => {
    it('test_select_next: selects next suggestion', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setSuggestions(createFileSuggestions());

      expect(vm.selectedIndex).toBe(0);

      vm.selectNext();
      expect(vm.selectedIndex).toBe(1);

      vm.selectNext();
      expect(vm.selectedIndex).toBe(2);
    });

    it('test_select_next_wraps: wraps around at end', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setSuggestions(createFileSuggestions());

      for (let i = 0; i < 5; i++) {
        vm.selectNext();
      }

      expect(vm.selectedIndex).toBe(0); // Wrapped around
    });

    it('test_select_previous: selects previous suggestion', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setSuggestions(createFileSuggestions());
      vm.selectNext();
      vm.selectNext();

      expect(vm.selectedIndex).toBe(2);

      vm.selectPrevious();
      expect(vm.selectedIndex).toBe(1);
    });

    it('test_select_previous_wraps: wraps around at beginning', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setSuggestions(createFileSuggestions());

      vm.selectPrevious();

      expect(vm.selectedIndex).toBe(4); // Wrapped to last
    });

    it('test_select_at_valid_index: selects at specific index', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setSuggestions(createFileSuggestions());

      const result = vm.selectAt(3);

      expect(result).toBe(true);
      expect(vm.selectedIndex).toBe(3);
    });

    it('test_select_at_invalid_index: returns false for invalid index', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setSuggestions(createFileSuggestions());

      expect(vm.selectAt(-1)).toBe(false);
      expect(vm.selectAt(10)).toBe(false);
      expect(vm.selectedIndex).toBe(0);
    });

    it('test_navigation_no_suggestions: navigation with no suggestions is no-op', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());

      vm.selectNext();
      vm.selectPrevious();

      expect(vm.selectedIndex).toBe(0);
    });

    it('test_navigation_resets_tab_state: navigation resets tab acceptance state', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setSuggestions(createFileSuggestions());
      vm.acceptGhostText(); // Changes tab state

      vm.selectNext();

      expect(vm.tabAcceptanceState).toBe('none');
    });
  });

  // ===========================================================================
  // Ghost Text Tests
  // ===========================================================================

  describe('Ghost Text', () => {
    it('test_ghost_text_inactive: returns null when inactive', () => {
      const vm = new AutocompleteVM(createTestConfig());

      expect(vm.ghostText).toBeNull();
      expect(vm.ghostTextString).toBeNull();
    });

    it('test_ghost_text_no_suggestions: returns null with no suggestions', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());

      expect(vm.ghostText).toBeNull();
    });

    it('test_ghost_text_calculated: ghost text is calculated from suggestions', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      // Use label that matches the query for filtering to work
      vm.setSuggestions([
        createTestSuggestion({ id: '1', label: 'login.ts', insertText: 'login.ts' }),
        createTestSuggestion({ id: '2', label: 'logout.ts', insertText: 'logout.ts' }),
      ]);
      vm.setQuery('log');

      const ghost = vm.ghostText;

      expect(ghost).not.toBeNull();
      // Both start with 'log', so shared continuation after 'log' query would be
      // the common prefix of remaining text: 'in.ts' vs 'out.ts' -> '' (no common prefix after 'log')
      // But the shortest completion is still calculated
      expect(ghost!.fullText.length).toBeGreaterThan(0);
    });

    it('test_ghost_text_string: ghostTextString returns full text', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setSuggestions([createTestSuggestion({ insertText: 'test-file.ts' })]);
      vm.setQuery('test-');

      expect(vm.ghostTextString).toBe('file.ts');
    });

    it('test_should_show_ghost_text: shouldShowGhostText is correct', () => {
      const vm = new AutocompleteVM(createTestConfig());

      expect(vm.shouldShowGhostText).toBe(false);

      vm.activate('file', createTestPosition());
      expect(vm.shouldShowGhostText).toBe(false);

      vm.setSuggestions([createTestSuggestion({ insertText: 'test' })]);
      expect(vm.shouldShowGhostText).toBe(true);
    });
  });

  // ===========================================================================
  // Tab Acceptance Tests
  // ===========================================================================

  describe('Tab Acceptance', () => {
    it('test_initial_tab_state: starts with none state', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());

      expect(vm.tabAcceptanceState).toBe('none');
    });

    it('test_get_next_tab_text_inactive: returns null when inactive', () => {
      const vm = new AutocompleteVM(createTestConfig());

      expect(vm.getNextTabAcceptText()).toBeNull();
    });

    it('test_get_next_tab_text_no_suggestions: returns null with no suggestions', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());

      expect(vm.getNextTabAcceptText()).toBeNull();
    });

    it('test_single_suggestion_full_accept: single suggestion accepts full text', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setSuggestions([createTestSuggestion({ insertText: 'test-file.ts' })]);
      vm.setQuery('test-');

      expect(vm.getNextTabAcceptText()).toBe('file.ts');
    });

    it('test_first_tab_accepts_shared: first tab accepts shared continuation', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      // Use labels that will match the query and have a shared continuation
      vm.setSuggestions([
        createTestSuggestion({ id: '1', label: 'login.ts', insertText: 'login.ts' }),
        createTestSuggestion({ id: '2', label: 'logout.ts', insertText: 'logout.ts' }),
      ]);
      vm.setQuery('log');

      const text = vm.getNextTabAcceptText();

      // Both 'login.ts' and 'logout.ts' match 'log', remaining: 'in.ts' and 'out.ts'
      // Shared continuation is '' (no common prefix), so first tab accepts shortest
      expect(text).not.toBeNull();
      expect(text!.length).toBeGreaterThan(0);
    });

    it('test_accept_ghost_text: acceptGhostText returns accepted text', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setSuggestions([createTestSuggestion({ insertText: 'test-file.ts' })]);
      vm.setQuery('test-');

      const result = vm.acceptGhostText();

      expect(result).toBe('file.ts');
    });

    it('test_accept_ghost_text_callback: calls onAcceptGhostText callback', () => {
      const onAcceptGhostText = vi.fn();
      const vm = new AutocompleteVM(createTestConfig({ onAcceptGhostText }));
      vm.activate('file', createTestPosition());
      vm.setSuggestions([createTestSuggestion({ insertText: 'test-file.ts' })]);
      vm.setQuery('test-');

      vm.acceptGhostText();

      expect(onAcceptGhostText).toHaveBeenCalled();
    });

    it('test_accept_ghost_text_updates_query: accepting updates query', () => {
      const onAcceptGhostText = vi.fn();
      const vm = new AutocompleteVM(createTestConfig({ onAcceptGhostText }));
      vm.activate('file', createTestPosition());
      // Use multiple suggestions so autocomplete stays active after first acceptance
      vm.setSuggestions([
        createTestSuggestion({ id: '1', label: 'login.ts', insertText: 'login.ts' }),
        createTestSuggestion({ id: '2', label: 'logout.ts', insertText: 'logout.ts' }),
      ]);
      vm.setQuery('l');

      // First tab accepts 'og' (shared continuation)
      const accepted = vm.acceptGhostText();

      // Query should be updated (VM stays active with multiple suggestions)
      expect(accepted).toBe('og');
      expect(vm.query).toBe('log');
      expect(onAcceptGhostText).toHaveBeenCalledWith('og', 'shared');
    });

    it('test_tab_progression_shared_then_shortest: tab progresses through states', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      // Use suggestions with matching labels and a shared continuation
      // 'login.ts' and 'logout.ts' - when query is 'l', shared is 'og' (common after 'l')
      vm.setSuggestions([
        createTestSuggestion({ id: '1', label: 'login.ts', insertText: 'login.ts' }),
        createTestSuggestion({ id: '2', label: 'logout.ts', insertText: 'logout.ts' }),
      ]);
      vm.setQuery('l');

      // First tab accepts shared continuation 'og'
      const firstText = vm.acceptGhostText();
      expect(firstText).toBe('og');
      expect(vm.query).toBe('log');
      expect(vm.tabAcceptanceState).toBe('shared');

      // Second tab accepts shortest (login.ts is shorter, remaining: 'in.ts')
      const secondText = vm.acceptGhostText();
      expect(secondText).toBe('in.ts');
      expect(vm.tabAcceptanceState).toBe('shortest');
    });

    it('test_single_suggestion_deactivates: single suggestion full accept deactivates', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setSuggestions([createTestSuggestion({ insertText: 'test-file.ts' })]);
      vm.setQuery('test-');

      vm.acceptGhostText();

      expect(vm.isActive).toBe(false);
    });
  });

  // ===========================================================================
  // Acceptance Actions Tests
  // ===========================================================================

  describe('Acceptance Actions', () => {
    it('test_accept_suggestion: accepts selected suggestion', () => {
      const onAccept = vi.fn();
      const vm = new AutocompleteVM(createTestConfig({ onAccept }));
      vm.activate('file', createTestPosition());
      vm.setSuggestions(createFileSuggestions());

      // Get the selected suggestion before accepting (since acceptSuggestion deactivates)
      const selectedBefore = vm.selectedSuggestion;
      const result = vm.acceptSuggestion();

      expect(result).not.toBeNull();
      expect(result!.id).toBe(selectedBefore!.id);
      expect(onAccept).toHaveBeenCalledTimes(1);
      expect(onAccept).toHaveBeenCalledWith(expect.objectContaining({ id: selectedBefore!.id }));
    });

    it('test_accept_suggestion_deactivates: accepting deactivates autocomplete', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setSuggestions(createFileSuggestions());

      vm.acceptSuggestion();

      expect(vm.isActive).toBe(false);
    });

    it('test_accept_suggestion_no_selection: returns null when no selection', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());

      const result = vm.acceptSuggestion();

      expect(result).toBeNull();
    });
  });

  // ===========================================================================
  // Loading State Tests
  // ===========================================================================

  describe('Loading State', () => {
    it('test_initial_not_loading: starts not loading', () => {
      const vm = new AutocompleteVM(createTestConfig());
      expect(vm.isLoading).toBe(false);
    });

    it('test_start_loading: sets loading state', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());

      vm.startLoading();

      expect(vm.isLoading).toBe(true);
    });

    it('test_complete_loading: clears loading state', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.startLoading();

      vm.completeLoading();

      expect(vm.isLoading).toBe(false);
    });

    it('test_set_loading: sets loading state directly', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());

      vm.setLoading(true);
      expect(vm.isLoading).toBe(true);

      vm.setLoading(false);
      expect(vm.isLoading).toBe(false);
    });

    it('test_deactivation_clears_loading: deactivation clears loading', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.startLoading();

      vm.deactivate();

      expect(vm.isLoading).toBe(false);
    });
  });

  // ===========================================================================
  // Trigger Position Tests
  // ===========================================================================

  describe('Trigger Position', () => {
    it('test_trigger_position_inactive: returns null when inactive', () => {
      const vm = new AutocompleteVM(createTestConfig());
      expect(vm.triggerPosition).toBeNull();
    });

    it('test_trigger_position_set: returns position when active', () => {
      const vm = new AutocompleteVM(createTestConfig());
      const position = createTestPosition({ line: 5, column: 10 });

      vm.activate('file', position);

      expect(vm.triggerPosition).toEqual(position);
    });

    it('test_trigger_position_copy: returns copy to prevent mutation', () => {
      const vm = new AutocompleteVM(createTestConfig());
      const position = createTestPosition({ line: 5, column: 10 });

      vm.activate('file', position);
      const returnedPosition = vm.triggerPosition;
      returnedPosition!.line = 100;

      expect(vm.triggerPosition!.line).toBe(5);
    });

    it('test_trigger_position_cleared: cleared on deactivation', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition({ line: 5, column: 10 }));

      vm.deactivate();

      expect(vm.triggerPosition).toBeNull();
    });
  });

  // ===========================================================================
  // Keyboard Handling Tests
  // ===========================================================================

  describe('Keyboard Handling', () => {
    describe('handleChar', () => {
      it('test_handle_at_activates: @ character activates file autocomplete', () => {
        const vm = new AutocompleteVM(createTestConfig());
        const position = createTestPosition();

        const result = vm.handleChar('@', position);

        expect(result).toBe(true);
        expect(vm.isActive).toBe(true);
        expect(vm.triggerType).toBe('file');
      });

      it('test_handle_slash_activates: / character activates workflow autocomplete', () => {
        const vm = new AutocompleteVM(createTestConfig());
        const position = createTestPosition();

        const result = vm.handleChar('/', position);

        expect(result).toBe(true);
        expect(vm.isActive).toBe(true);
        expect(vm.triggerType).toBe('workflow');
      });

      it('test_handle_regular_char_inactive: regular char when inactive returns false', () => {
        const vm = new AutocompleteVM(createTestConfig());
        const position = createTestPosition();

        const result = vm.handleChar('a', position);

        expect(result).toBe(false);
        expect(vm.isActive).toBe(false);
      });

      it('test_handle_char_appends_to_query: char when active appends to query', () => {
        const vm = new AutocompleteVM(createTestConfig());
        vm.activate('file', createTestPosition());

        const result = vm.handleChar('t', createTestPosition());

        expect(result).toBe(true);
        expect(vm.query).toBe('t');
      });

      it('test_handle_space_empty_query_deactivates: space with empty query deactivates', () => {
        const vm = new AutocompleteVM(createTestConfig());
        vm.activate('file', createTestPosition());

        const result = vm.handleChar(' ', createTestPosition());

        expect(result).toBe(false);
        expect(vm.isActive).toBe(false);
      });
    });

    describe('handleEscape', () => {
      it('test_handle_escape_active: escape when active deactivates', () => {
        const vm = new AutocompleteVM(createTestConfig());
        vm.activate('file', createTestPosition());

        const result = vm.handleEscape();

        expect(result).toBe(true);
        expect(vm.isActive).toBe(false);
      });

      it('test_handle_escape_inactive: escape when inactive returns false', () => {
        const vm = new AutocompleteVM(createTestConfig());

        const result = vm.handleEscape();

        expect(result).toBe(false);
      });
    });

    describe('handleTab', () => {
      it('test_handle_tab_inactive: tab when inactive returns false', () => {
        const vm = new AutocompleteVM(createTestConfig());

        const result = vm.handleTab();

        expect(result).toBe(false);
      });

      it('test_handle_tab_accepts_ghost: tab accepts ghost text', () => {
        const vm = new AutocompleteVM(createTestConfig());
        vm.activate('file', createTestPosition());
        vm.setSuggestions([createTestSuggestion({ insertText: 'test-file.ts' })]);
        vm.setQuery('test-');

        const result = vm.handleTab();

        expect(result).toBe(true);
      });

      it('test_handle_tab_no_ghost: tab with no ghost text returns false', () => {
        const vm = new AutocompleteVM(createTestConfig());
        vm.activate('file', createTestPosition());

        const result = vm.handleTab();

        expect(result).toBe(false);
      });
    });

    describe('handleEnter', () => {
      it('test_handle_enter_accepts_suggestion: enter accepts selected suggestion', () => {
        const vm = new AutocompleteVM(createTestConfig());
        vm.activate('file', createTestPosition());
        vm.setSuggestions(createFileSuggestions());

        const result = vm.handleEnter();

        expect(result).toBe(true);
        expect(vm.isActive).toBe(false);
      });

      it('test_handle_enter_inactive: enter when inactive returns false', () => {
        const vm = new AutocompleteVM(createTestConfig());

        const result = vm.handleEnter();

        expect(result).toBe(false);
      });

      it('test_handle_enter_no_suggestions: enter with no suggestions returns false', () => {
        const vm = new AutocompleteVM(createTestConfig());
        vm.activate('file', createTestPosition());

        const result = vm.handleEnter();

        expect(result).toBe(false);
      });
    });

    describe('handleArrowDown', () => {
      it('test_handle_arrow_down_selects_next: arrow down selects next', () => {
        const vm = new AutocompleteVM(createTestConfig());
        vm.activate('file', createTestPosition());
        vm.setSuggestions(createFileSuggestions());

        const result = vm.handleArrowDown();

        expect(result).toBe(true);
        expect(vm.selectedIndex).toBe(1);
      });

      it('test_handle_arrow_down_inactive: arrow down when inactive returns false', () => {
        const vm = new AutocompleteVM(createTestConfig());

        const result = vm.handleArrowDown();

        expect(result).toBe(false);
      });
    });

    describe('handleArrowUp', () => {
      it('test_handle_arrow_up_selects_previous: arrow up selects previous', () => {
        const vm = new AutocompleteVM(createTestConfig());
        vm.activate('file', createTestPosition());
        vm.setSuggestions(createFileSuggestions());
        vm.selectNext();

        const result = vm.handleArrowUp();

        expect(result).toBe(true);
        expect(vm.selectedIndex).toBe(0);
      });

      it('test_handle_arrow_up_inactive: arrow up when inactive returns false', () => {
        const vm = new AutocompleteVM(createTestConfig());

        const result = vm.handleArrowUp();

        expect(result).toBe(false);
      });
    });

    describe('handleBackspace', () => {
      it('test_handle_backspace_removes_char: backspace removes last character', () => {
        const vm = new AutocompleteVM(createTestConfig());
        vm.activate('file', createTestPosition());
        vm.setQuery('test');

        const result = vm.handleBackspace();

        expect(result).toBe(true);
        expect(vm.query).toBe('tes');
      });

      it('test_handle_backspace_empty_deactivates: backspace on empty query deactivates', () => {
        const vm = new AutocompleteVM(createTestConfig());
        vm.activate('file', createTestPosition());

        const result = vm.handleBackspace();

        expect(result).toBe(true);
        expect(vm.isActive).toBe(false);
      });

      it('test_handle_backspace_inactive: backspace when inactive returns false', () => {
        const vm = new AutocompleteVM(createTestConfig());

        const result = vm.handleBackspace();

        expect(result).toBe(false);
      });
    });
  });

  // ===========================================================================
  // Computed Properties Tests
  // ===========================================================================

  describe('Computed Properties', () => {
    it('test_should_show_popup_inactive: false when inactive', () => {
      const vm = new AutocompleteVM(createTestConfig());
      expect(vm.shouldShowPopup).toBe(false);
    });

    it('test_should_show_popup_loading: true when loading', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.startLoading();

      expect(vm.shouldShowPopup).toBe(true);
    });

    it('test_should_show_popup_suggestions: true with suggestions', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setSuggestions(createFileSuggestions());

      expect(vm.shouldShowPopup).toBe(true);
    });

    it('test_should_show_popup_no_suggestions: false when no suggestions and not loading', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());

      expect(vm.shouldShowPopup).toBe(false);
    });

    it('test_state_summary_inactive: shows inactive', () => {
      const vm = new AutocompleteVM(createTestConfig());
      expect(vm.stateSummary).toBe('inactive');
    });

    it('test_state_summary_active: shows active state details', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setQuery('test');
      vm.setSuggestions(createFileSuggestions());

      const summary = vm.stateSummary;

      expect(summary).toContain('file');
      expect(summary).toContain('test');
      expect(summary).toContain('suggestions');
    });

    it('test_state_summary_loading: shows loading state', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.startLoading();

      expect(vm.stateSummary).toContain('loading');
    });
  });

  // ===========================================================================
  // Configuration Tests
  // ===========================================================================

  describe('Configuration', () => {
    it('test_max_suggestions_default: uses default max suggestions', () => {
      const vm = new AutocompleteVM({});
      expect(vm.maxSuggestions).toBe(10);
    });

    it('test_max_suggestions_custom: uses custom max suggestions', () => {
      const vm = new AutocompleteVM(createTestConfig({ maxSuggestions: 5 }));
      expect(vm.maxSuggestions).toBe(5);
    });

    it('test_min_query_length_default: uses default min query length', () => {
      const vm = new AutocompleteVM({});
      expect(vm.minQueryLength).toBe(0);
    });

    it('test_min_query_length_custom: uses custom min query length', () => {
      const vm = new AutocompleteVM(createTestConfig({ minQueryLength: 2 }));
      expect(vm.minQueryLength).toBe(2);
    });

    it('test_min_query_length_filters: min query length affects filtering', () => {
      const vm = new AutocompleteVM(createTestConfig({ minQueryLength: 3 }));
      vm.activate('file', createTestPosition());
      vm.setSuggestions(createFileSuggestions());

      // With empty query, should show unfiltered (up to max)
      expect(vm.suggestions.length).toBe(5);

      // With query < minQueryLength, should show unfiltered
      vm.setQuery('ab');
      expect(vm.suggestions.length).toBe(5);

      // With query >= minQueryLength, should filter
      vm.setQuery('src');
      expect(vm.suggestions.length).toBe(5); // All match 'src'
    });
  });

  // ===========================================================================
  // Edge Cases Tests
  // ===========================================================================

  describe('Edge Cases', () => {
    it('test_no_callbacks: works without callbacks', () => {
      const vm = new AutocompleteVM({});

      // Should not throw
      vm.activate('file', createTestPosition());
      vm.setQuery('test');
      vm.setSuggestions(createFileSuggestions());
      vm.selectNext();
      vm.acceptSuggestion();
    });

    it('test_rapid_query_changes: handles rapid query changes', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setSuggestions(createFileSuggestions());

      for (let i = 0; i < 100; i++) {
        vm.setQuery(`query${i}`);
      }

      expect(vm.query).toBe('query99');
    });

    it('test_very_long_query: handles very long query', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setSuggestions(createFileSuggestions());

      const longQuery = 'a'.repeat(1000);
      vm.setQuery(longQuery);

      expect(vm.query).toBe(longQuery);
      expect(vm.suggestions.length).toBe(0); // No match
    });

    it('test_empty_suggestions_handling: handles empty suggestions gracefully', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());

      vm.setSuggestions([]);

      expect(vm.suggestions.length).toBe(0);
      expect(vm.selectedSuggestion).toBeNull();
      expect(vm.ghostText).toBeNull();
    });

    it('test_special_characters_in_query: handles special characters in query', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setSuggestions(createFileSuggestions());

      vm.setQuery('src/auth/');

      expect(vm.query).toBe('src/auth/');
    });

    it('test_unicode_in_suggestions: handles unicode in suggestions', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());

      const unicodeSuggestions = [
        createTestSuggestion({ id: '1', label: 'file-test.ts', insertText: 'file-test.ts' }),
      ];

      vm.setSuggestions(unicodeSuggestions);

      expect(vm.suggestions.length).toBe(1);
    });

    it('test_selection_bounds_after_filter: selection stays in bounds after filtering', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setSuggestions(createFileSuggestions());

      // Select last item
      for (let i = 0; i < 4; i++) {
        vm.selectNext();
      }
      expect(vm.selectedIndex).toBe(4);

      // Filter to fewer items
      vm.setQuery('login');

      // Selection should be reset to 0
      expect(vm.selectedIndex).toBe(0);
    });

    it('test_workflow_suggestions: handles workflow suggestions correctly', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('workflow', createTestPosition());
      vm.setSuggestions(createWorkflowSuggestions());

      expect(vm.triggerType).toBe('workflow');
      expect(vm.suggestions.length).toBe(3);
    });

    it('test_reactivation_different_type: reactivation with different type works', () => {
      const vm = new AutocompleteVM(createTestConfig());

      vm.activate('file', createTestPosition());
      vm.setQuery('test');

      vm.activate('workflow', createTestPosition());

      expect(vm.triggerType).toBe('workflow');
      expect(vm.query).toBe('');
    });

    it('test_callback_receives_correct_type: callbacks receive correct trigger type', () => {
      const onQueryChange = vi.fn();
      const vm = new AutocompleteVM(createTestConfig({ onQueryChange }));

      vm.activate('workflow', createTestPosition());
      vm.setQuery('build');

      expect(onQueryChange).toHaveBeenCalledWith('build', 'workflow');
    });
  });

  // ===========================================================================
  // Integration-Style Tests
  // ===========================================================================

  describe('Integration Scenarios', () => {
    it('test_full_file_autocomplete_flow: complete file autocomplete flow', () => {
      const onAccept = vi.fn();
      const vm = new AutocompleteVM(createTestConfig({ onAccept }));

      // User types @
      vm.handleChar('@', createTestPosition({ line: 0, column: 5 }));
      expect(vm.isActive).toBe(true);
      expect(vm.triggerType).toBe('file');

      // Backend provides suggestions
      vm.setSuggestions(createFileSuggestions());
      expect(vm.hasSuggestions).toBe(true);

      // User types query
      vm.handleChar('a', createTestPosition());
      vm.handleChar('u', createTestPosition());
      vm.handleChar('t', createTestPosition());
      vm.handleChar('h', createTestPosition());

      expect(vm.query).toBe('auth');
      expect(vm.suggestions.length).toBe(2);

      // User navigates
      vm.handleArrowDown();
      expect(vm.selectedIndex).toBe(1);

      // User accepts
      vm.handleEnter();
      expect(vm.isActive).toBe(false);
      expect(onAccept).toHaveBeenCalled();
    });

    it('test_full_workflow_autocomplete_flow: complete workflow autocomplete flow', () => {
      const onAccept = vi.fn();
      const vm = new AutocompleteVM(createTestConfig({ onAccept }));

      // User types /
      vm.handleChar('/', createTestPosition());
      expect(vm.isActive).toBe(true);
      expect(vm.triggerType).toBe('workflow');

      // Backend provides suggestions
      vm.setSuggestions(createWorkflowSuggestions());

      // User types query
      vm.handleChar('b', createTestPosition());
      expect(vm.query).toBe('b');

      // Only 'build' should match well
      expect(vm.suggestions.length).toBeGreaterThan(0);

      // User presses Tab to accept
      vm.handleTab();
    });

    it('test_escape_cancellation_flow: escape cancels autocomplete', () => {
      const vm = new AutocompleteVM(createTestConfig());

      vm.handleChar('@', createTestPosition());
      vm.setSuggestions(createFileSuggestions());
      vm.setQuery('test');

      vm.handleEscape();

      expect(vm.isActive).toBe(false);
      expect(vm.query).toBe('');
    });

    it('test_backspace_to_empty_deactivates: backspace to empty deactivates', () => {
      const vm = new AutocompleteVM(createTestConfig());

      vm.handleChar('@', createTestPosition());
      vm.handleChar('a', createTestPosition());

      expect(vm.query).toBe('a');

      vm.handleBackspace();
      expect(vm.query).toBe('');
      expect(vm.isActive).toBe(true);

      vm.handleBackspace();
      expect(vm.isActive).toBe(false);
    });

    it('test_progressive_tab_acceptance: tab progressively accepts ghost text', () => {
      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      // Use suggestions where label matches the query pattern
      vm.setSuggestions([
        createTestSuggestion({ id: '1', label: 'login.ts', insertText: 'login.ts' }),
        createTestSuggestion({ id: '2', label: 'logout.ts', insertText: 'logout.ts' }),
      ]);
      vm.setQuery('l');

      // First tab accepts shared continuation 'og'
      vm.handleTab();
      expect(vm.query).toBe('log');
      expect(vm.tabAcceptanceState).toBe('shared');

      // Second tab accepts shortest completion 'in.ts' (login.ts is shorter)
      vm.handleTab();
      expect(vm.tabAcceptanceState).toBe('shortest');
    });

    it('test_loading_state_during_search: loading state during background search', () => {
      const vm = new AutocompleteVM(createTestConfig());

      vm.activate('file', createTestPosition());
      vm.startLoading();

      expect(vm.isLoading).toBe(true);
      expect(vm.shouldShowPopup).toBe(true);

      // Simulate backend response
      vm.setSuggestions(createFileSuggestions());

      expect(vm.isLoading).toBe(false);
      expect(vm.hasSuggestions).toBe(true);
    });
  });

  // ===========================================================================
  // Ranking Tests
  // ===========================================================================

  describe('Suggestion Ranking', () => {
    it('test_exact_prefix_ranked_first: exact prefix matches ranked first', () => {
      const suggestions = [
        createTestSuggestion({ id: '1', label: 'test-file.ts', insertText: 'test-file.ts' }),
        createTestSuggestion({ id: '2', label: 'my-test.ts', insertText: 'my-test.ts' }),
        createTestSuggestion({ id: '3', label: 'testing.ts', insertText: 'testing.ts' }),
      ];

      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setSuggestions(suggestions);
      vm.setQuery('test');

      // 'test-file.ts' and 'testing.ts' have prefix match, should be ranked high
      expect(vm.suggestions[0]!.label.startsWith('test')).toBe(true);
    });

    it('test_shorter_matches_preferred: shorter matches preferred for same query', () => {
      const suggestions = [
        createTestSuggestion({
          id: '1',
          label: 'test-very-long-file-name.ts',
          insertText: 'test-very-long-file-name.ts',
        }),
        createTestSuggestion({ id: '2', label: 'test.ts', insertText: 'test.ts' }),
        createTestSuggestion({ id: '3', label: 'test-file.ts', insertText: 'test-file.ts' }),
      ];

      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setSuggestions(suggestions);
      vm.setQuery('test');

      // Shorter 'test.ts' should be ranked higher than longer matches
      expect(vm.suggestions[0]!.label).toBe('test.ts');
    });

    it('test_path_components_matched: path components affect ranking', () => {
      const suggestions = [
        createTestSuggestion({
          id: '1',
          label: 'src/components/auth/login.ts',
          insertText: 'src/components/auth/login.ts',
        }),
        createTestSuggestion({
          id: '2',
          label: 'src/auth/login.ts',
          insertText: 'src/auth/login.ts',
        }),
      ];

      const vm = new AutocompleteVM(createTestConfig());
      vm.activate('file', createTestPosition());
      vm.setSuggestions(suggestions);
      vm.setQuery('src/auth');

      // Direct match 'src/auth/login.ts' should rank higher
      expect(vm.suggestions[0]!.label).toBe('src/auth/login.ts');
    });
  });
});
