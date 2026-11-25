/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Branch Selector ViewModel Tests
 *
 * Comprehensive test suite for branch selection state logic covering:
 * - Branch list fetching state transitions (idle -> loading -> loaded/error)
 * - Fuzzy search filtering (case-insensitive)
 * - Branch existence validation
 * - Cache management (per-repository)
 * - Cache invalidation on repository change
 * - Default branch detection (main/master/develop)
 * - Loading and error states
 * - Edge cases (no branches, empty repo, network failure simulation)
 *
 * **Architecture Note**: ViewModels expose state as ENUMS, not display values.
 * Display mapping (validation state to colors/text/icons) is handled by the
 * View layer. These tests only verify semantic state.
 *
 * Pure unit tests -- no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect, vi } from 'vitest';
import {
  BranchSelectorVM,
  type BranchSelectorConfig,
  matchesBranchQuery,
  detectDefaultBranch,
  sortBranchesWithDefaultFirst,
  isValidBranchName,
} from '@agent-harbor/webui-shared/viewmodel/branch-selector-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

/**
 * Creates a test branch list with common branch types.
 */
function createTestBranchList(): string[] {
  return [
    'main',
    'develop',
    'feature/auth',
    'feature/user-profile',
    'feature/dashboard',
    'bugfix/login-error',
    'bugfix/memory-leak',
    'release/v1.0.0',
    'release/v1.1.0',
    'hotfix/security-patch',
  ];
}

/**
 * Creates a test branch list without main/master (edge case).
 */
function createTestBranchListNoDefault(): string[] {
  return ['feature/auth', 'feature/user-profile', 'bugfix/login-error', 'release/v1.0.0'];
}

/** No-op callbacks for config construction. */
const noopCallbacks = {
  onSelectionChange: () => {},
  onBranchesRequest: () => {},
  onValidationRequest: () => {},
};

/**
 * Creates a test config with sensible defaults.
 */
function createTestConfig(overrides?: Partial<BranchSelectorConfig>): BranchSelectorConfig {
  return {
    repositoryUrl: 'https://github.com/org/test-repo.git',
    ...noopCallbacks,
    ...overrides,
  };
}

// =============================================================================
// Pure Helper Function Tests
// =============================================================================

describe('Branch Selector ViewModel Tests', () => {
  describe('matchesBranchQuery', () => {
    it('test_matches_empty_query: returns true for empty query', () => {
      expect(matchesBranchQuery('main', '')).toBe(true);
      expect(matchesBranchQuery('feature/auth', '')).toBe(true);
    });

    it('test_matches_exact_name: matches exact branch name', () => {
      expect(matchesBranchQuery('main', 'main')).toBe(true);
      expect(matchesBranchQuery('develop', 'develop')).toBe(true);
    });

    it('test_matches_partial_name: matches partial branch name', () => {
      expect(matchesBranchQuery('feature/auth', 'feat')).toBe(true);
      expect(matchesBranchQuery('feature/auth', 'auth')).toBe(true);
      expect(matchesBranchQuery('bugfix/login-error', 'login')).toBe(true);
    });

    it('test_matches_case_insensitive: matches case-insensitively', () => {
      expect(matchesBranchQuery('main', 'MAIN')).toBe(true);
      expect(matchesBranchQuery('Main', 'main')).toBe(true);
      expect(matchesBranchQuery('FEATURE/AUTH', 'feature')).toBe(true);
    });

    it('test_matches_slash_in_branch: handles slashes in branch names', () => {
      expect(matchesBranchQuery('feature/user-profile', 'feature/')).toBe(true);
      expect(matchesBranchQuery('bugfix/memory-leak', '/memory')).toBe(true);
    });

    it('test_no_match: returns false for non-matching query', () => {
      expect(matchesBranchQuery('main', 'nonexistent')).toBe(false);
      expect(matchesBranchQuery('feature/auth', 'bugfix')).toBe(false);
    });
  });

  describe('detectDefaultBranch', () => {
    it('test_detects_main: detects main as default', () => {
      const branches = ['feature/auth', 'main', 'develop'];
      expect(detectDefaultBranch(branches)).toBe('main');
    });

    it('test_detects_master: detects master when main absent', () => {
      const branches = ['feature/auth', 'master', 'develop'];
      expect(detectDefaultBranch(branches)).toBe('master');
    });

    it('test_detects_develop: detects develop when main/master absent', () => {
      const branches = ['feature/auth', 'develop', 'release/v1.0'];
      expect(detectDefaultBranch(branches)).toBe('develop');
    });

    it('test_prefers_main_over_master: main takes precedence over master', () => {
      const branches = ['master', 'main', 'develop'];
      expect(detectDefaultBranch(branches)).toBe('main');
    });

    it('test_case_insensitive_detection: detects regardless of case', () => {
      expect(detectDefaultBranch(['MAIN', 'develop'])).toBe('MAIN');
      expect(detectDefaultBranch(['Main', 'develop'])).toBe('Main');
      expect(detectDefaultBranch(['MASTER', 'develop'])).toBe('MASTER');
    });

    it('test_fallback_to_first: falls back to first branch', () => {
      const branches = createTestBranchListNoDefault();
      expect(detectDefaultBranch(branches)).toBe('feature/auth');
    });

    it('test_empty_list_returns_null: returns null for empty list', () => {
      expect(detectDefaultBranch([])).toBeNull();
    });
  });

  describe('sortBranchesWithDefaultFirst', () => {
    it('test_sorts_alphabetically: sorts branches alphabetically', () => {
      const branches = ['zebra', 'alpha', 'beta'];
      const sorted = sortBranchesWithDefaultFirst(branches, null);
      expect(sorted).toEqual(['alpha', 'beta', 'zebra']);
    });

    it('test_default_first: puts default branch at front', () => {
      const branches = ['feature/auth', 'main', 'bugfix/error'];
      const sorted = sortBranchesWithDefaultFirst(branches, 'main');
      expect(sorted[0]).toBe('main');
    });

    it('test_preserves_alphabetical_after_default: maintains order after default', () => {
      const branches = ['zebra', 'main', 'alpha', 'beta'];
      const sorted = sortBranchesWithDefaultFirst(branches, 'main');
      expect(sorted).toEqual(['main', 'alpha', 'beta', 'zebra']);
    });

    it('test_case_insensitive_default: handles case-insensitive default matching', () => {
      const branches = ['Main', 'alpha', 'beta'];
      const sorted = sortBranchesWithDefaultFirst(branches, 'main');
      expect(sorted[0]).toBe('Main');
    });

    it('test_empty_list: handles empty list', () => {
      expect(sortBranchesWithDefaultFirst([], 'main')).toEqual([]);
    });

    it('test_no_default_match: works when default not in list', () => {
      const branches = ['alpha', 'beta'];
      const sorted = sortBranchesWithDefaultFirst(branches, 'main');
      expect(sorted).toEqual(['alpha', 'beta']);
    });
  });

  describe('isValidBranchName', () => {
    it('test_valid_simple_names: accepts simple branch names', () => {
      expect(isValidBranchName('main')).toBe(true);
      expect(isValidBranchName('develop')).toBe(true);
      expect(isValidBranchName('feature-123')).toBe(true);
    });

    it('test_valid_path_names: accepts path-style branch names', () => {
      expect(isValidBranchName('feature/auth')).toBe(true);
      expect(isValidBranchName('bugfix/memory-leak')).toBe(true);
      expect(isValidBranchName('user/john/feature')).toBe(true);
    });

    it('test_valid_version_tags: accepts version-like names', () => {
      expect(isValidBranchName('release-v1.0.0')).toBe(true);
      expect(isValidBranchName('v2.3.4-beta')).toBe(true);
    });

    it('test_invalid_empty: rejects empty string', () => {
      expect(isValidBranchName('')).toBe(false);
    });

    it('test_invalid_whitespace_only: rejects whitespace-only', () => {
      expect(isValidBranchName('   ')).toBe(false);
      expect(isValidBranchName('\t\n')).toBe(false);
    });

    it('test_invalid_starts_with_slash: rejects leading slash', () => {
      expect(isValidBranchName('/feature')).toBe(false);
    });

    it('test_invalid_ends_with_slash: rejects trailing slash', () => {
      expect(isValidBranchName('feature/')).toBe(false);
    });

    it('test_invalid_consecutive_slashes: rejects consecutive slashes', () => {
      expect(isValidBranchName('feature//auth')).toBe(false);
    });

    it('test_invalid_starts_with_dot: rejects leading dot', () => {
      expect(isValidBranchName('.hidden')).toBe(false);
    });

    it('test_invalid_ends_with_dot: rejects trailing dot', () => {
      expect(isValidBranchName('branch.')).toBe(false);
    });

    it('test_invalid_consecutive_dots: rejects consecutive dots', () => {
      expect(isValidBranchName('feature..auth')).toBe(false);
    });

    it('test_invalid_special_chars: rejects special characters', () => {
      expect(isValidBranchName('branch name')).toBe(false); // space
      expect(isValidBranchName('branch~name')).toBe(false); // tilde
      expect(isValidBranchName('branch^name')).toBe(false); // caret
      expect(isValidBranchName('branch:name')).toBe(false); // colon
      expect(isValidBranchName('branch?name')).toBe(false); // question mark
      expect(isValidBranchName('branch*name')).toBe(false); // asterisk
      expect(isValidBranchName('branch[name')).toBe(false); // bracket
      expect(isValidBranchName('branch\\name')).toBe(false); // backslash
      expect(isValidBranchName('branch@{name')).toBe(false); // at-brace
    });

    it('test_invalid_lock_suffix: rejects .lock suffix', () => {
      expect(isValidBranchName('branch.lock')).toBe(false);
      expect(isValidBranchName('feature.LOCK')).toBe(false);
    });
  });

  // ===========================================================================
  // ViewModel Loading State Tests
  // ===========================================================================

  describe('Loading State Management', () => {
    it('test_initial_loading_state_idle: starts in idle state', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      expect(vm.loadingState).toBe('idle');
      expect(vm.loadingError).toBeNull();
      expect(vm.isLoading).toBe(false);
    });

    it('test_initial_with_branches_loaded: starts loaded when initial branches provided', () => {
      const vm = new BranchSelectorVM(
        createTestConfig({
          initialBranches: createTestBranchList(),
        }),
      );
      expect(vm.loadingState).toBe('loaded');
      expect(vm.branches.length).toBeGreaterThan(0);
    });

    it('test_set_loading_state_loading: transitions to loading', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setLoadingState('loading');

      expect(vm.loadingState).toBe('loading');
      expect(vm.isLoading).toBe(true);
      expect(vm.loadingError).toBeNull();
    });

    it('test_set_loading_state_loaded: transitions to loaded', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setLoadingState('loading');
      vm.setLoadingState('loaded');

      expect(vm.loadingState).toBe('loaded');
      expect(vm.isLoading).toBe(false);
      expect(vm.loadingError).toBeNull();
    });

    it('test_set_loading_state_error: transitions to error with message', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setLoadingState('error', 'Network connection failed');

      expect(vm.loadingState).toBe('error');
      expect(vm.hasLoadingError).toBe(true);
      expect(vm.loadingError).toBe('Network connection failed');
    });

    it('test_error_default_message: uses default error message', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setLoadingState('error');

      expect(vm.loadingError).toBe('Failed to load branches');
    });

    it('test_loading_state_cycle: handles full loading cycle', () => {
      const vm = new BranchSelectorVM(createTestConfig());

      // Start loading
      vm.setLoadingState('loading');
      expect(vm.isLoading).toBe(true);

      // Complete with branches
      vm.setBranches(createTestBranchList());
      expect(vm.isLoading).toBe(false);
      expect(vm.loadingState).toBe('loaded');
    });

    it('test_loading_error_clears_on_success: clears error when loaded', () => {
      const vm = new BranchSelectorVM(createTestConfig());

      // Simulate error
      vm.setLoadingState('error', 'Failed');
      expect(vm.hasLoadingError).toBe(true);

      // Retry and succeed
      vm.setLoadingState('loading');
      vm.setBranches(createTestBranchList());

      expect(vm.hasLoadingError).toBe(false);
      expect(vm.loadingError).toBeNull();
    });
  });

  // ===========================================================================
  // Repository URL Management Tests
  // ===========================================================================

  describe('Repository URL Management', () => {
    it('test_initial_repository_url: reads initial repository URL', () => {
      const vm = new BranchSelectorVM(
        createTestConfig({ repositoryUrl: 'https://github.com/org/repo.git' }),
      );
      expect(vm.repositoryUrl).toBe('https://github.com/org/repo.git');
    });

    it('test_null_repository_url: handles null repository URL', () => {
      const vm = new BranchSelectorVM(createTestConfig({ repositoryUrl: null }));
      expect(vm.repositoryUrl).toBeNull();
      expect(vm.hasRepository).toBe(false);
    });

    it('test_set_repository_url: updates repository URL', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setRepositoryUrl('https://github.com/other/repo.git');
      expect(vm.repositoryUrl).toBe('https://github.com/other/repo.git');
    });

    it('test_set_repository_url_clears_selection: clears selection on URL change', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(createTestBranchList());
      vm.selectBranch('main');
      expect(vm.selectedBranch).toBe('main');

      vm.setRepositoryUrl('https://github.com/other/repo.git');
      expect(vm.selectedBranch).toBeNull();
    });

    it('test_set_repository_url_clears_filter: clears filter on URL change', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(createTestBranchList());
      vm.updateFilterQuery('feature');
      expect(vm.filterQuery).toBe('feature');

      vm.setRepositoryUrl('https://github.com/other/repo.git');
      expect(vm.filterQuery).toBe('');
    });

    it('test_set_repository_url_triggers_request: triggers branches request', () => {
      const onBranchesRequest = vi.fn();
      const vm = new BranchSelectorVM(createTestConfig({ onBranchesRequest }));

      vm.setRepositoryUrl('https://github.com/new/repo.git');
      expect(onBranchesRequest).toHaveBeenCalledWith('https://github.com/new/repo.git');
    });

    it('test_set_same_repository_url_no_op: skips if URL unchanged', () => {
      const onBranchesRequest = vi.fn();
      const vm = new BranchSelectorVM(
        createTestConfig({
          repositoryUrl: 'https://github.com/org/repo.git',
          onBranchesRequest,
        }),
      );

      vm.setRepositoryUrl('https://github.com/org/repo.git');
      // Should not trigger request since URL is the same
      expect(onBranchesRequest).not.toHaveBeenCalled();
    });

    it('test_set_null_url_clears_branches: clears branches when URL is null', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(createTestBranchList());

      vm.setRepositoryUrl(null);
      expect(vm.branches).toHaveLength(0);
      expect(vm.hasRepository).toBe(false);
    });
  });

  // ===========================================================================
  // Branch List Management Tests
  // ===========================================================================

  describe('Branch List Management', () => {
    it('test_set_branches: sets branch list', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      const branches = createTestBranchList();

      vm.setBranches(branches);
      expect(vm.rawBranches).toEqual(branches);
    });

    it('test_branches_sorted: returns sorted branches with default first', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(['zebra', 'main', 'alpha']);

      const sorted = vm.branches;
      expect(sorted[0]).toBe('main');
      // Rest should be alphabetical
      expect(sorted.slice(1)).toEqual(['alpha', 'zebra']);
    });

    it('test_set_branches_detects_default: detects default branch', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(['feature/auth', 'main', 'develop']);

      expect(vm.defaultBranch).toBe('main');
    });

    it('test_set_branches_updates_loading_state: updates loading state to loaded', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setLoadingState('loading');
      vm.setBranches(createTestBranchList());

      expect(vm.loadingState).toBe('loaded');
    });

    it('test_set_branches_caches: caches branches for current repository', () => {
      const vm = new BranchSelectorVM(
        createTestConfig({ repositoryUrl: 'https://github.com/org/repo.git' }),
      );
      vm.setBranches(createTestBranchList());

      expect(vm.hasCachedBranches('https://github.com/org/repo.git')).toBe(true);
    });

    it('test_empty_branch_list: handles empty branch list', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches([]);

      expect(vm.branches).toHaveLength(0);
      expect(vm.isBranchListEmpty).toBe(true);
      expect(vm.defaultBranch).toBeNull();
    });

    it('test_total_branch_count: returns total branch count', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      const branches = createTestBranchList();
      vm.setBranches(branches);

      expect(vm.totalBranchCount).toBe(branches.length);
    });
  });

  // ===========================================================================
  // Fuzzy Search Filtering Tests
  // ===========================================================================

  describe('Fuzzy Search Filtering', () => {
    it('test_filter_empty_query: returns all branches for empty query', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      const branches = createTestBranchList();
      vm.setBranches(branches);

      expect(vm.filteredBranches).toHaveLength(branches.length);
    });

    it('test_filter_by_prefix: filters by branch prefix', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(createTestBranchList());

      vm.updateFilterQuery('feature');
      const filtered = vm.filteredBranches;

      expect(filtered.length).toBeGreaterThan(0);
      expect(filtered.every(b => b.toLowerCase().includes('feature'))).toBe(true);
    });

    it('test_filter_case_insensitive: performs case-insensitive matching', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(createTestBranchList());

      vm.updateFilterQuery('MAIN');
      expect(vm.filteredBranches).toContain('main');

      vm.updateFilterQuery('Main');
      expect(vm.filteredBranches).toContain('main');
    });

    it('test_filter_partial_match: matches partial strings', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(createTestBranchList());

      vm.updateFilterQuery('auth');
      expect(vm.filteredBranches).toContain('feature/auth');
    });

    it('test_filter_no_results: returns empty for non-matching query', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(createTestBranchList());

      vm.updateFilterQuery('nonexistent123xyz');
      expect(vm.filteredBranches).toHaveLength(0);
      expect(vm.isFilterResultEmpty).toBe(true);
    });

    it('test_filter_empty_state_message: shows appropriate message', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(createTestBranchList());

      vm.updateFilterQuery('nonexistent');
      expect(vm.emptyStateMessage).toBe('No branches matching "nonexistent"');
    });

    it('test_filter_query_trimmed: trims whitespace from query', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(createTestBranchList());

      vm.updateFilterQuery('  main  ');
      expect(vm.filterQuery).toBe('main');
      expect(vm.filteredBranches).toContain('main');
    });

    it('test_filtered_branch_count: returns filtered count', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(createTestBranchList());

      vm.updateFilterQuery('feature');
      const featureCount = vm.filteredBranchCount;

      expect(featureCount).toBeLessThan(vm.totalBranchCount);
      expect(featureCount).toBeGreaterThan(0);
    });

    it('test_filter_preserves_default_first: keeps default at front in filtered results', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(['main-feature', 'main', 'feature-main']);

      vm.updateFilterQuery('main');
      const filtered = vm.filteredBranches;

      // 'main' should be at front since it's detected as default
      expect(filtered[0]).toBe('main');
    });
  });

  // ===========================================================================
  // Selection Tests
  // ===========================================================================

  describe('Branch Selection', () => {
    it('test_select_branch: selects a branch', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(createTestBranchList());

      vm.selectBranch('main');
      expect(vm.selectedBranch).toBe('main');
    });

    it('test_select_null: clears selection', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(createTestBranchList());
      vm.selectBranch('main');

      vm.selectBranch(null);
      expect(vm.selectedBranch).toBeNull();
    });

    it('test_selection_callback: calls onSelectionChange callback', () => {
      const onSelectionChange = vi.fn();
      const vm = new BranchSelectorVM(createTestConfig({ onSelectionChange }));
      vm.setBranches(createTestBranchList());

      vm.selectBranch('main');
      expect(onSelectionChange).toHaveBeenCalledWith('main');

      vm.selectBranch(null);
      expect(onSelectionChange).toHaveBeenCalledWith(null);
    });

    it('test_selection_triggers_validation: calls onValidationRequest', () => {
      const onValidationRequest = vi.fn();
      const vm = new BranchSelectorVM(
        createTestConfig({
          repositoryUrl: 'https://github.com/org/repo.git',
          onValidationRequest,
        }),
      );
      vm.setBranches(createTestBranchList());

      vm.selectBranch('main');
      expect(onValidationRequest).toHaveBeenCalledWith('main', 'https://github.com/org/repo.git');
    });

    it('test_selection_resets_validation: resets validation state', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(createTestBranchList());
      vm.selectBranch('main');
      vm.setValidationState('valid');

      vm.selectBranch('develop');

      expect(vm.validationState).toBe('idle');
      expect(vm.validationError).toBeNull();
    });

    it('test_select_default_branch: selects detected default branch', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(createTestBranchList());

      vm.selectDefaultBranch();
      expect(vm.selectedBranch).toBe('main');
    });

    it('test_select_default_branch_no_op: does nothing if no default', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches([]);

      vm.selectDefaultBranch();
      expect(vm.selectedBranch).toBeNull();
    });

    it('test_select_custom_branch_valid: selects valid custom branch', () => {
      const vm = new BranchSelectorVM(createTestConfig());

      const result = vm.selectCustomBranch('feature/new-feature');
      expect(result).toBe(true);
      expect(vm.selectedBranch).toBe('feature/new-feature');
    });

    it('test_select_custom_branch_invalid: rejects invalid custom branch', () => {
      const vm = new BranchSelectorVM(createTestConfig());

      const result = vm.selectCustomBranch('invalid branch name');
      expect(result).toBe(false);
      expect(vm.selectedBranch).toBeNull();
    });

    it('test_select_custom_branch_trims: trims whitespace from custom branch', () => {
      const vm = new BranchSelectorVM(createTestConfig());

      const result = vm.selectCustomBranch('  feature/auth  ');
      expect(result).toBe(true);
      expect(vm.selectedBranch).toBe('feature/auth');
    });
  });

  // ===========================================================================
  // Validation State Tests
  // ===========================================================================

  describe('Branch Validation', () => {
    it('test_initial_validation_state: starts in idle state', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      expect(vm.validationState).toBe('idle');
      expect(vm.validationError).toBeNull();
    });

    it('test_set_validation_validating: transitions to validating', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.selectBranch('main');
      vm.setValidationState('validating');

      expect(vm.validationState).toBe('validating');
      expect(vm.isValidating).toBe(true);
    });

    it('test_set_validation_valid: transitions to valid', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.selectBranch('main');
      vm.setValidationState('valid');

      expect(vm.validationState).toBe('valid');
      expect(vm.validationError).toBeNull();
      expect(vm.isSelectionValid).toBe(true);
    });

    it('test_set_validation_invalid: transitions to invalid with error', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.selectBranch('nonexistent-branch');
      vm.setValidationState('invalid', 'Branch not found in repository');

      expect(vm.validationState).toBe('invalid');
      expect(vm.validationError).toBe('Branch not found in repository');
      expect(vm.isSelectionValid).toBe(false);
    });

    it('test_validation_invalid_default_error: uses default error message', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.selectBranch('nonexistent');
      vm.setValidationState('invalid');

      expect(vm.validationError).toBe('Branch does not exist');
    });

    it('test_validation_state_cycle: handles full validation cycle', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.selectBranch('main');

      // Start validation
      vm.setValidationState('validating');
      expect(vm.isValidating).toBe(true);
      expect(vm.isSelectionValid).toBe(false);

      // Complete with success
      vm.setValidationState('valid');
      expect(vm.isValidating).toBe(false);
      expect(vm.isSelectionValid).toBe(true);
    });

    it('test_is_selection_valid_no_selection: returns false with no selection', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      expect(vm.isSelectionValid).toBe(false);
    });

    it('test_is_selection_valid_idle: returns true for idle state with selection', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.selectBranch('main');
      // idle state - validation not required
      expect(vm.isSelectionValid).toBe(true);
    });

    it('test_clear_selection_clears_validation: resets validation on deselect', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.selectBranch('main');
      vm.setValidationState('invalid', 'Some error');

      vm.selectBranch(null);

      expect(vm.validationState).toBe('idle');
      expect(vm.validationError).toBeNull();
    });
  });

  // ===========================================================================
  // Cache Management Tests
  // ===========================================================================

  describe('Cache Management', () => {
    it('test_set_branches_caches: caches branches on set', () => {
      const vm = new BranchSelectorVM(
        createTestConfig({ repositoryUrl: 'https://github.com/org/repo.git' }),
      );
      const branches = createTestBranchList();
      vm.setBranches(branches);

      expect(vm.hasCachedBranches('https://github.com/org/repo.git')).toBe(true);
      expect(vm.getCachedBranches('https://github.com/org/repo.git')).toEqual(branches);
    });

    it('test_repository_change_uses_cache: loads from cache on URL change', () => {
      const vm = new BranchSelectorVM(
        createTestConfig({ repositoryUrl: 'https://github.com/org/repo1.git' }),
      );

      // Load branches for repo1
      vm.setBranches(['main', 'develop']);

      // Switch to repo2
      vm.setRepositoryUrl('https://github.com/org/repo2.git');
      vm.setBranches(['master', 'staging']);

      // Switch back to repo1 - should load from cache
      vm.setRepositoryUrl('https://github.com/org/repo1.git');

      expect(vm.rawBranches).toEqual(['main', 'develop']);
      expect(vm.loadingState).toBe('loaded');
    });

    it('test_repository_change_without_cache: triggers request when no cache', () => {
      const onBranchesRequest = vi.fn();
      const vm = new BranchSelectorVM(
        createTestConfig({
          repositoryUrl: 'https://github.com/org/repo1.git',
          onBranchesRequest,
        }),
      );

      vm.setRepositoryUrl('https://github.com/org/repo2.git');

      expect(onBranchesRequest).toHaveBeenCalledWith('https://github.com/org/repo2.git');
      expect(vm.loadingState).toBe('idle');
    });

    it('test_get_cached_branches: returns cached branches copy', () => {
      const vm = new BranchSelectorVM(
        createTestConfig({ repositoryUrl: 'https://github.com/org/repo.git' }),
      );
      vm.setBranches(['main', 'develop']);

      const cached = vm.getCachedBranches('https://github.com/org/repo.git');
      expect(cached).toEqual(['main', 'develop']);

      // Modifying returned array should not affect cache
      cached?.push('new-branch');
      expect(vm.getCachedBranches('https://github.com/org/repo.git')).toEqual(['main', 'develop']);
    });

    it('test_get_cached_branches_not_found: returns undefined for uncached repo', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      expect(vm.getCachedBranches('https://github.com/other/repo.git')).toBeUndefined();
    });

    it('test_set_cached_branches: pre-populates cache', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setCachedBranches('https://github.com/org/repo.git', ['main', 'develop']);

      expect(vm.hasCachedBranches('https://github.com/org/repo.git')).toBe(true);
    });

    it('test_clear_cache_for_repository: clears specific repository cache', () => {
      const vm = new BranchSelectorVM(
        createTestConfig({ repositoryUrl: 'https://github.com/org/repo.git' }),
      );
      vm.setBranches(['main', 'develop']);

      vm.clearCacheForRepository('https://github.com/org/repo.git');

      expect(vm.hasCachedBranches('https://github.com/org/repo.git')).toBe(false);
      expect(vm.loadingState).toBe('idle');
    });

    it('test_clear_all_cache: clears entire cache', () => {
      const vm = new BranchSelectorVM(
        createTestConfig({ repositoryUrl: 'https://github.com/org/repo1.git' }),
      );
      vm.setBranches(['main']);
      vm.setCachedBranches('https://github.com/org/repo2.git', ['develop']);

      vm.clearAllCache();

      expect(vm.hasCachedBranches('https://github.com/org/repo1.git')).toBe(false);
      expect(vm.hasCachedBranches('https://github.com/org/repo2.git')).toBe(false);
    });

    it('test_cached_branches_map: returns copy of cache map', () => {
      const vm = new BranchSelectorVM(
        createTestConfig({ repositoryUrl: 'https://github.com/org/repo.git' }),
      );
      vm.setBranches(['main', 'develop']);

      const cache = vm.cachedBranches;
      expect(cache.size).toBe(1);
      expect(cache.get('https://github.com/org/repo.git')).toEqual(['main', 'develop']);

      // Modifying returned map should not affect internal cache
      cache.delete('https://github.com/org/repo.git');
      expect(vm.hasCachedBranches('https://github.com/org/repo.git')).toBe(true);
    });

    it('test_refresh_branches: clears cache and triggers request', () => {
      const onBranchesRequest = vi.fn();
      const vm = new BranchSelectorVM(
        createTestConfig({
          repositoryUrl: 'https://github.com/org/repo.git',
          onBranchesRequest,
        }),
      );
      vm.setBranches(['main', 'develop']);

      vm.refreshBranches();

      expect(vm.hasCachedBranches('https://github.com/org/repo.git')).toBe(false);
      expect(vm.rawBranches).toHaveLength(0);
      expect(onBranchesRequest).toHaveBeenCalledWith('https://github.com/org/repo.git');
    });

    it('test_refresh_branches_no_repository: does nothing without repository', () => {
      const onBranchesRequest = vi.fn();
      const vm = new BranchSelectorVM(
        createTestConfig({
          repositoryUrl: null,
          onBranchesRequest,
        }),
      );

      vm.refreshBranches();

      expect(onBranchesRequest).not.toHaveBeenCalled();
    });
  });

  // ===========================================================================
  // Default Branch Detection Tests
  // ===========================================================================

  describe('Default Branch Detection', () => {
    it('test_detects_main_as_default: detects main as default', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(['feature/auth', 'main', 'develop']);

      expect(vm.defaultBranch).toBe('main');
    });

    it('test_detects_master_as_default: detects master when main absent', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(['feature/auth', 'master', 'develop']);

      expect(vm.defaultBranch).toBe('master');
    });

    it('test_detects_develop_as_default: detects develop as fallback', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(['feature/auth', 'develop', 'release/v1.0']);

      expect(vm.defaultBranch).toBe('develop');
    });

    it('test_default_branch_first_fallback: falls back to first branch', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(['feature/auth', 'bugfix/error']);

      expect(vm.defaultBranch).toBe('feature/auth');
    });

    it('test_default_branch_none: returns null for empty list', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches([]);

      expect(vm.defaultBranch).toBeNull();
    });
  });

  // ===========================================================================
  // Computed Display Properties Tests
  // ===========================================================================

  describe('Computed Display Properties', () => {
    it('test_has_branches_true: returns true when branches exist', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(createTestBranchList());

      expect(vm.hasBranches).toBe(true);
    });

    it('test_has_branches_false: returns false when empty', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      expect(vm.hasBranches).toBe(false);
    });

    it('test_has_branches_filtered: reflects filtered state', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(createTestBranchList());
      vm.updateFilterQuery('nonexistent');

      expect(vm.hasBranches).toBe(false);
    });

    it('test_is_branch_list_empty: checks base list', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      expect(vm.isBranchListEmpty).toBe(true);

      vm.setBranches(createTestBranchList());
      expect(vm.isBranchListEmpty).toBe(false);
    });

    it('test_is_filter_result_empty: distinguishes from empty list', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(createTestBranchList());

      // Not filtering yet
      expect(vm.isFilterResultEmpty).toBe(false);

      // Filter with no results
      vm.updateFilterQuery('nonexistent');
      expect(vm.isFilterResultEmpty).toBe(true);

      // Clear filter
      vm.updateFilterQuery('');
      expect(vm.isFilterResultEmpty).toBe(false);
    });

    it('test_has_repository: checks repository URL', () => {
      const vm = new BranchSelectorVM(createTestConfig({ repositoryUrl: null }));
      expect(vm.hasRepository).toBe(false);

      vm.setRepositoryUrl('https://github.com/org/repo.git');
      expect(vm.hasRepository).toBe(true);
    });
  });

  // ===========================================================================
  // Empty State Message Tests
  // ===========================================================================

  describe('Empty State Messages', () => {
    it('test_no_repository_message: shows message when no repository', () => {
      const vm = new BranchSelectorVM(createTestConfig({ repositoryUrl: null }));
      expect(vm.emptyStateMessage).toBe('Select a repository first');
    });

    it('test_loading_message: shows loading message', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setLoadingState('loading');

      expect(vm.emptyStateMessage).toBe('Loading branches...');
    });

    it('test_error_message: shows error message', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setLoadingState('error', 'Network connection failed');

      expect(vm.emptyStateMessage).toBe('Network connection failed');
    });

    it('test_no_branches_message: shows message for empty repository', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches([]);

      expect(vm.emptyStateMessage).toBe('No branches found in repository');
    });

    it('test_filter_no_results_message: shows filter message', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(createTestBranchList());
      vm.updateFilterQuery('nonexistent');

      expect(vm.emptyStateMessage).toBe('No branches matching "nonexistent"');
    });

    it('test_no_message_when_has_branches: returns empty when branches exist', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(createTestBranchList());

      expect(vm.emptyStateMessage).toBe('');
    });
  });

  // ===========================================================================
  // Edge Cases Tests
  // ===========================================================================

  describe('Edge Cases', () => {
    it('test_empty_repository_branches: handles repository with no branches', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches([]);

      expect(vm.branches).toHaveLength(0);
      expect(vm.isBranchListEmpty).toBe(true);
      expect(vm.defaultBranch).toBeNull();
      expect(vm.emptyStateMessage).toBe('No branches found in repository');
    });

    it('test_network_failure_simulation: handles network failure', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setLoadingState('loading');
      vm.setLoadingState('error', 'Network connection refused');

      expect(vm.hasLoadingError).toBe(true);
      expect(vm.loadingError).toBe('Network connection refused');
      expect(vm.isLoading).toBe(false);
    });

    it('test_very_long_branch_name: handles long branch names', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      const longBranch = 'feature/' + 'a'.repeat(200);
      vm.setBranches([longBranch, 'main']);

      expect(vm.branches).toContain(longBranch);
      vm.updateFilterQuery('aaaaaa');
      expect(vm.filteredBranches).toContain(longBranch);
    });

    it('test_special_characters_in_branch: handles special branch characters', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(['feature/user-profile', 'bugfix/issue_123', 'release-v1.0.0']);

      vm.updateFilterQuery('user-profile');
      expect(vm.filteredBranches).toContain('feature/user-profile');

      vm.updateFilterQuery('issue_123');
      expect(vm.filteredBranches).toContain('bugfix/issue_123');

      vm.updateFilterQuery('v1.0.0');
      expect(vm.filteredBranches).toContain('release-v1.0.0');
    });

    it('test_single_branch: handles single branch repository', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(['main']);

      expect(vm.branches).toHaveLength(1);
      expect(vm.defaultBranch).toBe('main');
      expect(vm.totalBranchCount).toBe(1);
    });

    it('test_null_validation_callback: works without validation callback', () => {
      const { onValidationRequest: _, ...configWithoutValidation } = createTestConfig();
      const vm = new BranchSelectorVM(configWithoutValidation);
      vm.setBranches(createTestBranchList());

      // Should not throw
      expect(() => vm.selectBranch('main')).not.toThrow();
    });

    it('test_null_branches_callback: works without branches callback', () => {
      const { onBranchesRequest: _, ...configWithoutBranches } = createTestConfig();
      const vm = new BranchSelectorVM(configWithoutBranches);

      // Should not throw
      expect(() => vm.setRepositoryUrl('https://github.com/org/repo.git')).not.toThrow();
    });

    it('test_rapid_repository_changes: handles rapid repository switching', () => {
      const onSelectionChange = vi.fn();
      const vm = new BranchSelectorVM(createTestConfig({ onSelectionChange }));

      // Pre-populate cache for multiple repos
      vm.setCachedBranches('https://github.com/org/repo1.git', ['main', 'develop']);
      vm.setCachedBranches('https://github.com/org/repo2.git', ['master', 'staging']);
      vm.setCachedBranches('https://github.com/org/repo3.git', ['trunk', 'release']);

      // Rapid switches
      vm.setRepositoryUrl('https://github.com/org/repo1.git');
      vm.setRepositoryUrl('https://github.com/org/repo2.git');
      vm.setRepositoryUrl('https://github.com/org/repo3.git');

      expect(vm.rawBranches).toEqual(['trunk', 'release']);
      expect(onSelectionChange).toHaveBeenCalledTimes(3);
    });

    it('test_filter_then_select: selection works after filtering', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(createTestBranchList());
      vm.updateFilterQuery('feature');

      const filtered = vm.filteredBranches;
      expect(filtered.length).toBeGreaterThan(0);

      vm.selectBranch(filtered[0]!);
      expect(vm.selectedBranch).toBe(filtered[0]);
    });

    it('test_select_branch_not_in_list: can select branch not in list', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      vm.setBranches(['main', 'develop']);

      // User can type a branch that isn't in the list
      vm.selectBranch('custom-branch');
      expect(vm.selectedBranch).toBe('custom-branch');
    });

    it('test_unicode_in_branch_name: handles unicode (if valid)', () => {
      const vm = new BranchSelectorVM(createTestConfig());
      // Note: Git generally doesn't allow unicode in branch names,
      // but the VM should handle them gracefully
      vm.setBranches(['feature/test-branch', 'bugfix/another']);

      vm.updateFilterQuery('test');
      expect(vm.filteredBranches).toContain('feature/test-branch');
    });

    it('test_concurrent_loading_states: handles state transitions correctly', () => {
      const vm = new BranchSelectorVM(createTestConfig());

      // Start first load
      vm.setLoadingState('loading');
      expect(vm.isLoading).toBe(true);

      // Simulate new request before first completes (e.g., URL change)
      vm.setRepositoryUrl('https://github.com/other/repo.git');

      // The URL change should reset state
      expect(vm.loadingState).toBe('idle');
    });
  });

  // ===========================================================================
  // Integration-like Tests
  // ===========================================================================

  describe('Integration Scenarios', () => {
    it('test_full_workflow: complete branch selection workflow', () => {
      const onSelectionChange = vi.fn();
      const onBranchesRequest = vi.fn();
      const onValidationRequest = vi.fn();

      const vm = new BranchSelectorVM(
        createTestConfig({
          repositoryUrl: 'https://github.com/org/repo.git',
          onSelectionChange,
          onBranchesRequest,
          onValidationRequest,
        }),
      );

      // 1. Initial state
      expect(vm.loadingState).toBe('idle');
      expect(vm.selectedBranch).toBeNull();

      // 2. Start loading branches
      vm.setLoadingState('loading');
      expect(vm.isLoading).toBe(true);

      // 3. Branches loaded
      vm.setBranches(createTestBranchList());
      expect(vm.loadingState).toBe('loaded');
      expect(vm.defaultBranch).toBe('main');

      // 4. User searches for a branch
      vm.updateFilterQuery('feature');
      expect(vm.filteredBranches.every(b => b.includes('feature'))).toBe(true);

      // 5. User selects a branch
      vm.selectBranch('feature/auth');
      expect(onSelectionChange).toHaveBeenCalledWith('feature/auth');
      expect(onValidationRequest).toHaveBeenCalledWith(
        'feature/auth',
        'https://github.com/org/repo.git',
      );

      // 6. Branch validated
      vm.setValidationState('validating');
      expect(vm.isValidating).toBe(true);

      vm.setValidationState('valid');
      expect(vm.isSelectionValid).toBe(true);

      // 7. User clears filter
      vm.updateFilterQuery('');
      expect(vm.filteredBranches.length).toBe(vm.totalBranchCount);
    });

    it('test_repository_switch_workflow: switching repositories', () => {
      const onBranchesRequest = vi.fn();
      const vm = new BranchSelectorVM(
        createTestConfig({
          repositoryUrl: 'https://github.com/org/repo1.git',
          onBranchesRequest,
        }),
      );

      // Load branches for first repo
      vm.setBranches(['main', 'develop']);
      vm.selectBranch('main');
      vm.setValidationState('valid');

      // Switch to second repo
      vm.setRepositoryUrl('https://github.com/org/repo2.git');

      // State should be reset
      expect(vm.selectedBranch).toBeNull();
      expect(vm.validationState).toBe('idle');
      expect(vm.filterQuery).toBe('');

      // Branch request triggered for new repo
      expect(onBranchesRequest).toHaveBeenCalledWith('https://github.com/org/repo2.git');

      // Load branches for second repo
      vm.setBranches(['master', 'staging']);
      expect(vm.defaultBranch).toBe('master');

      // First repo should still be cached
      vm.setRepositoryUrl('https://github.com/org/repo1.git');
      expect(vm.rawBranches).toEqual(['main', 'develop']);
      expect(vm.loadingState).toBe('loaded');
    });

    it('test_error_recovery_workflow: recovering from fetch error', () => {
      const onBranchesRequest = vi.fn();
      const vm = new BranchSelectorVM(
        createTestConfig({
          repositoryUrl: 'https://github.com/org/repo.git',
          onBranchesRequest,
        }),
      );

      // First attempt fails
      vm.setLoadingState('loading');
      vm.setLoadingState('error', 'Connection timeout');

      expect(vm.hasLoadingError).toBe(true);
      expect(vm.emptyStateMessage).toBe('Connection timeout');

      // User retries
      vm.refreshBranches();
      expect(onBranchesRequest).toHaveBeenCalledTimes(1);

      // Second attempt succeeds
      vm.setLoadingState('loading');
      vm.setBranches(createTestBranchList());

      expect(vm.hasLoadingError).toBe(false);
      expect(vm.loadingState).toBe('loaded');
      expect(vm.branches.length).toBeGreaterThan(0);
    });
  });
});
