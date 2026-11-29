/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Advanced Options ViewModel Tests
 *
 * Comprehensive test suite for advanced task launch options state management covering:
 * - Modal open/close state transitions
 * - Strategy selection and dependent field visibility
 * - Max iterations for iterative strategies only
 * - Review mode visibility only when review enabled
 * - Session timeout configuration and validation
 * - Target branch handling and validation
 * - Create PR toggle
 * - Context attachment add/remove/reorder
 * - Reset to defaults
 * - Validation of numeric fields (maxIterations, sessionTimeout)
 * - Edge cases (empty values, boundary conditions)
 *
 * **Architecture Note**: ViewModels expose state as ENUMS, not display values.
 * Display mapping (strategy to colors/text/icons) is handled by the
 * View layer. These tests only verify semantic state.
 *
 * Pure unit tests -- no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect, vi } from 'vitest';
import {
  AdvancedOptionsVM,
  type AdvancedOptionsConfig,
  type AdvancedOptionsData,
  type ExecutionStrategy,
  type ReviewMode,
  isIterativeStrategy,
  validateMaxIterations,
  validateSessionTimeout,
  validateTargetBranch,
  validateAttachmentPath,
  ITERATIVE_STRATEGIES,
} from '@agent-harbor/webui-shared/viewmodel/advanced-options-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

/**
 * Creates a test config with sensible defaults.
 */
function createTestConfig(overrides?: Partial<AdvancedOptionsConfig>): AdvancedOptionsConfig {
  return {
    onOpen: () => {},
    onClose: () => {},
    onChange: () => {},
    ...overrides,
  };
}

/**
 * Creates test options data with all fields populated.
 */
function createPopulatedOptionsData(): AdvancedOptionsData {
  return {
    executionStrategy: 'planning',
    maxIterations: 10,
    reviewEnabled: true,
    reviewMode: 'parallel',
    sessionTimeout: 60,
    targetBranch: 'feature/test',
    createPR: true,
    contextAttachments: ['/path/to/file1.ts', '/path/to/file2.ts'],
  };
}

// =============================================================================
// Pure Helper Function Tests
// =============================================================================

describe('Advanced Options ViewModel Tests', () => {
  describe('isIterativeStrategy', () => {
    it('test_auto_not_iterative: auto strategy is not iterative', () => {
      expect(isIterativeStrategy('auto')).toBe(false);
    });

    it('test_one_off_not_iterative: one-off strategy is not iterative', () => {
      expect(isIterativeStrategy('one-off')).toBe(false);
    });

    it('test_planning_is_iterative: planning strategy is iterative', () => {
      expect(isIterativeStrategy('planning')).toBe(true);
    });

    it('test_research_is_iterative: research strategy is iterative', () => {
      expect(isIterativeStrategy('research')).toBe(true);
    });

    it('test_custom_is_iterative: custom strategy is iterative', () => {
      expect(isIterativeStrategy('custom')).toBe(true);
    });

    it('test_iterative_strategies_constant: ITERATIVE_STRATEGIES contains expected values', () => {
      expect(ITERATIVE_STRATEGIES).toContain('planning');
      expect(ITERATIVE_STRATEGIES).toContain('research');
      expect(ITERATIVE_STRATEGIES).toContain('custom');
      expect(ITERATIVE_STRATEGIES).not.toContain('auto');
      expect(ITERATIVE_STRATEGIES).not.toContain('one-off');
    });
  });

  describe('validateMaxIterations', () => {
    it('test_null_is_valid: null value is valid (means auto)', () => {
      expect(validateMaxIterations(null, 1, 100)).toBeNull();
    });

    it('test_valid_value: valid integer is accepted', () => {
      expect(validateMaxIterations(10, 1, 100)).toBeNull();
    });

    it('test_min_value: minimum value is accepted', () => {
      expect(validateMaxIterations(1, 1, 100)).toBeNull();
    });

    it('test_max_value: maximum value is accepted', () => {
      expect(validateMaxIterations(100, 1, 100)).toBeNull();
    });

    it('test_below_min: value below minimum is rejected', () => {
      expect(validateMaxIterations(0, 1, 100)).toBe('Max iterations must be at least 1');
    });

    it('test_above_max: value above maximum is rejected', () => {
      expect(validateMaxIterations(101, 1, 100)).toBe('Max iterations must be at most 100');
    });

    it('test_non_integer: non-integer is rejected', () => {
      expect(validateMaxIterations(5.5, 1, 100)).toBe('Max iterations must be a whole number');
    });

    it('test_negative_value: negative value is rejected', () => {
      expect(validateMaxIterations(-5, 1, 100)).toBe('Max iterations must be at least 1');
    });
  });

  describe('validateSessionTimeout', () => {
    it('test_null_is_valid: null value is valid (means no timeout)', () => {
      expect(validateSessionTimeout(null, 1, 480)).toBeNull();
    });

    it('test_valid_value: valid integer is accepted', () => {
      expect(validateSessionTimeout(60, 1, 480)).toBeNull();
    });

    it('test_min_value_singular: minimum of 1 uses singular form', () => {
      expect(validateSessionTimeout(0, 1, 480)).toBe('Session timeout must be at least 1 minute');
    });

    it('test_min_value_plural: minimum > 1 uses plural form', () => {
      expect(validateSessionTimeout(4, 5, 480)).toBe('Session timeout must be at least 5 minutes');
    });

    it('test_max_value: maximum value is accepted', () => {
      expect(validateSessionTimeout(480, 1, 480)).toBeNull();
    });

    it('test_above_max: value above maximum is rejected', () => {
      expect(validateSessionTimeout(500, 1, 480)).toBe(
        'Session timeout must be at most 480 minutes',
      );
    });

    it('test_non_integer: non-integer is rejected', () => {
      expect(validateSessionTimeout(30.5, 1, 480)).toBe('Session timeout must be a whole number');
    });
  });

  describe('validateTargetBranch', () => {
    it('test_null_is_valid: null value is valid (means no target)', () => {
      expect(validateTargetBranch(null)).toBeNull();
    });

    it('test_valid_branch: valid branch name is accepted', () => {
      expect(validateTargetBranch('main')).toBeNull();
      expect(validateTargetBranch('feature/new-feature')).toBeNull();
      expect(validateTargetBranch('release-1.0')).toBeNull();
    });

    it('test_empty_string: empty string is rejected', () => {
      expect(validateTargetBranch('')).toBe('Target branch cannot be empty');
    });

    it('test_whitespace_only: whitespace-only is rejected', () => {
      expect(validateTargetBranch('   ')).toBe('Target branch cannot be empty');
    });

    it('test_starts_with_slash: leading slash is rejected', () => {
      expect(validateTargetBranch('/branch')).toBe('Branch name cannot start or end with /');
    });

    it('test_ends_with_slash: trailing slash is rejected', () => {
      expect(validateTargetBranch('branch/')).toBe('Branch name cannot start or end with /');
    });

    it('test_double_dot: double dot is rejected', () => {
      expect(validateTargetBranch('branch..name')).toBe('Branch name cannot contain ..');
    });

    it('test_invalid_characters: special characters are rejected', () => {
      expect(validateTargetBranch('branch~name')).toBe('Branch name contains invalid characters');
      expect(validateTargetBranch('branch^name')).toBe('Branch name contains invalid characters');
      expect(validateTargetBranch('branch:name')).toBe('Branch name contains invalid characters');
      expect(validateTargetBranch('branch?name')).toBe('Branch name contains invalid characters');
      expect(validateTargetBranch('branch*name')).toBe('Branch name contains invalid characters');
      expect(validateTargetBranch('branch[name')).toBe('Branch name contains invalid characters');
    });

    it('test_consecutive_slashes: consecutive slashes are rejected', () => {
      expect(validateTargetBranch('branch//name')).toBe(
        'Branch name cannot contain consecutive slashes',
      );
    });

    it('test_dot_lock_ending: .lock ending is rejected', () => {
      expect(validateTargetBranch('branch.lock')).toBe('Branch name cannot end with .lock');
    });

    it('test_starts_with_dash: leading dash is rejected', () => {
      expect(validateTargetBranch('-branch')).toBe('Branch name cannot start with -');
    });
  });

  describe('validateAttachmentPath', () => {
    it('test_valid_path: valid file path is accepted', () => {
      expect(validateAttachmentPath('/path/to/file.ts')).toBeNull();
      expect(validateAttachmentPath('relative/path/file.ts')).toBeNull();
      expect(validateAttachmentPath('file.ts')).toBeNull();
    });

    it('test_empty_path: empty path is rejected', () => {
      expect(validateAttachmentPath('')).toBe('File path cannot be empty');
    });

    it('test_whitespace_path: whitespace-only path is rejected', () => {
      expect(validateAttachmentPath('   ')).toBe('File path cannot be empty');
    });

    it('test_null_character: null character is rejected', () => {
      expect(validateAttachmentPath('path\0file')).toBe('File path contains invalid characters');
    });
  });

  // ===========================================================================
  // Modal State Tests
  // ===========================================================================

  describe('Modal State Management', () => {
    it('test_initial_closed: starts with modal closed', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      expect(vm.isOpen).toBe(false);
    });

    it('test_open_modal: opens modal', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.open();
      expect(vm.isOpen).toBe(true);
    });

    it('test_close_modal: closes modal', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.open();
      vm.close();
      expect(vm.isOpen).toBe(false);
    });

    it('test_toggle_modal: toggles modal state', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      vm.toggle();
      expect(vm.isOpen).toBe(true);

      vm.toggle();
      expect(vm.isOpen).toBe(false);
    });

    it('test_open_callback: calls onOpen callback', () => {
      const onOpen = vi.fn();
      const vm = new AdvancedOptionsVM(createTestConfig({ onOpen }));

      vm.open();
      expect(onOpen).toHaveBeenCalledTimes(1);
    });

    it('test_close_callback: calls onClose callback', () => {
      const onClose = vi.fn();
      const vm = new AdvancedOptionsVM(createTestConfig({ onClose }));

      vm.open();
      vm.close();
      expect(onClose).toHaveBeenCalledTimes(1);
    });

    it('test_open_already_open: does nothing when already open', () => {
      const onOpen = vi.fn();
      const vm = new AdvancedOptionsVM(createTestConfig({ onOpen }));

      vm.open();
      vm.open();
      expect(onOpen).toHaveBeenCalledTimes(1);
    });

    it('test_close_already_closed: does nothing when already closed', () => {
      const onClose = vi.fn();
      const vm = new AdvancedOptionsVM(createTestConfig({ onClose }));

      vm.close();
      expect(onClose).not.toHaveBeenCalled();
    });
  });

  // ===========================================================================
  // Strategy Selection Tests
  // ===========================================================================

  describe('Strategy Selection', () => {
    it('test_initial_strategy: starts with auto strategy by default', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      expect(vm.executionStrategy).toBe('auto');
    });

    it('test_custom_default_strategy: uses custom default strategy from config', () => {
      const vm = new AdvancedOptionsVM(createTestConfig({ defaultStrategy: 'planning' }));
      expect(vm.executionStrategy).toBe('planning');
    });

    it('test_set_strategy_auto: sets auto strategy', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setStrategy('auto');
      expect(vm.executionStrategy).toBe('auto');
      expect(vm.isIterative).toBe(false);
    });

    it('test_set_strategy_one_off: sets one-off strategy', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setStrategy('one-off');
      expect(vm.executionStrategy).toBe('one-off');
      expect(vm.isIterative).toBe(false);
    });

    it('test_set_strategy_planning: sets planning strategy', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setStrategy('planning');
      expect(vm.executionStrategy).toBe('planning');
      expect(vm.isIterative).toBe(true);
    });

    it('test_set_strategy_research: sets research strategy', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setStrategy('research');
      expect(vm.executionStrategy).toBe('research');
      expect(vm.isIterative).toBe(true);
    });

    it('test_set_strategy_custom: sets custom strategy', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setStrategy('custom');
      expect(vm.executionStrategy).toBe('custom');
      expect(vm.isIterative).toBe(true);
    });

    it('test_invalid_strategy_throws: throws for invalid strategy', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      expect(() => vm.setStrategy('invalid' as ExecutionStrategy)).toThrow(
        'Invalid execution strategy: invalid',
      );
    });

    it('test_strategy_change_callback: calls onChange on strategy change', () => {
      const onChange = vi.fn();
      const vm = new AdvancedOptionsVM(createTestConfig({ onChange }));

      vm.setStrategy('planning');

      expect(onChange).toHaveBeenCalledWith(
        expect.objectContaining({
          executionStrategy: 'planning',
        }),
      );
    });

    it('test_strategy_to_non_iterative_clears_max_iterations: clears max iterations when switching to non-iterative', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      vm.setStrategy('planning');
      vm.setMaxIterations(10);
      expect(vm.maxIterations).toBe(10);

      vm.setStrategy('auto');
      expect(vm.maxIterations).toBeNull();
    });

    it('test_strategy_between_iterative_preserves_max_iterations: preserves max iterations between iterative strategies', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      vm.setStrategy('planning');
      vm.setMaxIterations(10);

      vm.setStrategy('research');
      expect(vm.maxIterations).toBe(10);
    });
  });

  // ===========================================================================
  // Max Iterations Tests
  // ===========================================================================

  describe('Max Iterations Management', () => {
    it('test_initial_max_iterations: starts with null (auto)', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      expect(vm.maxIterations).toBeNull();
    });

    it('test_custom_default_max_iterations: uses custom default from config', () => {
      const vm = new AdvancedOptionsVM(
        createTestConfig({
          defaultStrategy: 'planning',
          defaultMaxIterations: 15,
        }),
      );
      expect(vm.maxIterations).toBe(15);
    });

    it('test_show_max_iterations_for_iterative: shows max iterations for iterative strategies', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      vm.setStrategy('planning');
      expect(vm.showMaxIterations).toBe(true);

      vm.setStrategy('research');
      expect(vm.showMaxIterations).toBe(true);

      vm.setStrategy('custom');
      expect(vm.showMaxIterations).toBe(true);
    });

    it('test_hide_max_iterations_for_non_iterative: hides max iterations for non-iterative strategies', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      vm.setStrategy('auto');
      expect(vm.showMaxIterations).toBe(false);

      vm.setStrategy('one-off');
      expect(vm.showMaxIterations).toBe(false);
    });

    it('test_set_max_iterations_iterative: sets max iterations for iterative strategy', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setStrategy('planning');

      vm.setMaxIterations(20);

      expect(vm.maxIterations).toBe(20);
      expect(vm.maxIterationsError).toBeNull();
    });

    it('test_set_max_iterations_non_iterative_ignored: ignores max iterations for non-iterative strategy', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setStrategy('auto');

      vm.setMaxIterations(20);

      expect(vm.maxIterations).toBeNull();
    });

    it('test_set_max_iterations_null: sets max iterations to null (auto)', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setStrategy('planning');
      vm.setMaxIterations(10);

      vm.setMaxIterations(null);

      expect(vm.maxIterations).toBeNull();
      expect(vm.maxIterationsError).toBeNull();
    });

    it('test_max_iterations_below_min: validates below minimum', () => {
      const vm = new AdvancedOptionsVM(createTestConfig({ minMaxIterations: 1 }));
      vm.setStrategy('planning');

      vm.setMaxIterations(0);

      expect(vm.maxIterations).toBe(0);
      expect(vm.maxIterationsError).toBe('Max iterations must be at least 1');
      expect(vm.hasMaxIterationsError).toBe(true);
    });

    it('test_max_iterations_above_max: validates above maximum', () => {
      const vm = new AdvancedOptionsVM(createTestConfig({ maxMaxIterations: 100 }));
      vm.setStrategy('planning');

      vm.setMaxIterations(150);

      expect(vm.maxIterations).toBe(150);
      expect(vm.maxIterationsError).toBe('Max iterations must be at most 100');
      expect(vm.hasMaxIterationsError).toBe(true);
    });

    it('test_max_iterations_non_integer: validates non-integer', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setStrategy('planning');

      vm.setMaxIterations(5.5);

      expect(vm.maxIterationsError).toBe('Max iterations must be a whole number');
    });

    it('test_min_max_iterations_getter: exposes min limit', () => {
      const vm = new AdvancedOptionsVM(createTestConfig({ minMaxIterations: 5 }));
      expect(vm.minMaxIterations).toBe(5);
    });

    it('test_max_max_iterations_getter: exposes max limit', () => {
      const vm = new AdvancedOptionsVM(createTestConfig({ maxMaxIterations: 50 }));
      expect(vm.maxMaxIterationsLimit).toBe(50);
    });
  });

  // ===========================================================================
  // Review Settings Tests
  // ===========================================================================

  describe('Review Settings Management', () => {
    it('test_initial_review_disabled: starts with review disabled', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      expect(vm.reviewEnabled).toBe(false);
    });

    it('test_custom_default_review_enabled: uses custom default from config', () => {
      const vm = new AdvancedOptionsVM(createTestConfig({ defaultReviewEnabled: true }));
      expect(vm.reviewEnabled).toBe(true);
    });

    it('test_set_review_enabled: sets review enabled', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setReviewEnabled(true);
      expect(vm.reviewEnabled).toBe(true);
    });

    it('test_set_review_disabled: sets review disabled', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setReviewEnabled(true);
      vm.setReviewEnabled(false);
      expect(vm.reviewEnabled).toBe(false);
    });

    it('test_toggle_review: toggles review enabled state', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      vm.toggleReviewEnabled();
      expect(vm.reviewEnabled).toBe(true);

      vm.toggleReviewEnabled();
      expect(vm.reviewEnabled).toBe(false);
    });

    it('test_initial_review_mode: starts with sequential review mode', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      expect(vm.reviewMode).toBe('sequential');
    });

    it('test_custom_default_review_mode: uses custom default from config', () => {
      const vm = new AdvancedOptionsVM(createTestConfig({ defaultReviewMode: 'parallel' }));
      expect(vm.reviewMode).toBe('parallel');
    });

    it('test_set_review_mode_sequential: sets sequential review mode', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setReviewMode('sequential');
      expect(vm.reviewMode).toBe('sequential');
    });

    it('test_set_review_mode_parallel: sets parallel review mode', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setReviewMode('parallel');
      expect(vm.reviewMode).toBe('parallel');
    });

    it('test_invalid_review_mode_throws: throws for invalid review mode', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      expect(() => vm.setReviewMode('invalid' as ReviewMode)).toThrow(
        'Invalid review mode: invalid',
      );
    });

    it('test_show_review_mode_when_enabled: shows review mode when review enabled', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      vm.setReviewEnabled(true);
      expect(vm.showReviewMode).toBe(true);
    });

    it('test_hide_review_mode_when_disabled: hides review mode when review disabled', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      vm.setReviewEnabled(false);
      expect(vm.showReviewMode).toBe(false);
    });

    it('test_review_mode_error_always_null: review mode error is always null', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      expect(vm.reviewModeError).toBeNull();
    });
  });

  // ===========================================================================
  // Session Timeout Tests
  // ===========================================================================

  describe('Session Timeout Management', () => {
    it('test_initial_session_timeout: starts with null (no timeout)', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      expect(vm.sessionTimeout).toBeNull();
    });

    it('test_custom_default_session_timeout: uses custom default from config', () => {
      const vm = new AdvancedOptionsVM(createTestConfig({ defaultSessionTimeout: 120 }));
      expect(vm.sessionTimeout).toBe(120);
    });

    it('test_set_session_timeout: sets session timeout', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      vm.setSessionTimeout(60);

      expect(vm.sessionTimeout).toBe(60);
      expect(vm.sessionTimeoutError).toBeNull();
    });

    it('test_set_session_timeout_null: sets session timeout to null (no timeout)', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setSessionTimeout(60);

      vm.setSessionTimeout(null);

      expect(vm.sessionTimeout).toBeNull();
      expect(vm.sessionTimeoutError).toBeNull();
    });

    it('test_session_timeout_below_min: validates below minimum', () => {
      const vm = new AdvancedOptionsVM(createTestConfig({ minSessionTimeout: 5 }));

      vm.setSessionTimeout(3);

      expect(vm.sessionTimeout).toBe(3);
      expect(vm.sessionTimeoutError).toBe('Session timeout must be at least 5 minutes');
      expect(vm.hasSessionTimeoutError).toBe(true);
    });

    it('test_session_timeout_above_max: validates above maximum', () => {
      const vm = new AdvancedOptionsVM(createTestConfig({ maxSessionTimeout: 480 }));

      vm.setSessionTimeout(500);

      expect(vm.sessionTimeout).toBe(500);
      expect(vm.sessionTimeoutError).toBe('Session timeout must be at most 480 minutes');
      expect(vm.hasSessionTimeoutError).toBe(true);
    });

    it('test_session_timeout_non_integer: validates non-integer', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      vm.setSessionTimeout(30.5);

      expect(vm.sessionTimeoutError).toBe('Session timeout must be a whole number');
    });

    it('test_min_session_timeout_getter: exposes min limit', () => {
      const vm = new AdvancedOptionsVM(createTestConfig({ minSessionTimeout: 10 }));
      expect(vm.minSessionTimeout).toBe(10);
    });

    it('test_max_session_timeout_getter: exposes max limit', () => {
      const vm = new AdvancedOptionsVM(createTestConfig({ maxSessionTimeout: 240 }));
      expect(vm.maxSessionTimeoutLimit).toBe(240);
    });
  });

  // ===========================================================================
  // Target Branch Tests
  // ===========================================================================

  describe('Target Branch Management', () => {
    it('test_initial_target_branch: starts with null', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      expect(vm.targetBranch).toBeNull();
      expect(vm.hasTargetBranch).toBe(false);
    });

    it('test_set_target_branch: sets target branch', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      vm.setTargetBranch('feature/new-feature');

      expect(vm.targetBranch).toBe('feature/new-feature');
      expect(vm.hasTargetBranch).toBe(true);
      expect(vm.targetBranchError).toBeNull();
    });

    it('test_set_target_branch_null: sets target branch to null', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setTargetBranch('main');

      vm.setTargetBranch(null);

      expect(vm.targetBranch).toBeNull();
      expect(vm.hasTargetBranch).toBe(false);
    });

    it('test_clear_target_branch: clears target branch', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setTargetBranch('main');

      vm.clearTargetBranch();

      expect(vm.targetBranch).toBeNull();
      expect(vm.hasTargetBranch).toBe(false);
    });

    it('test_target_branch_empty_string_error: validates empty string', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      vm.setTargetBranch('');

      expect(vm.targetBranchError).toBe('Target branch cannot be empty');
      expect(vm.hasTargetBranchError).toBe(true);
    });

    it('test_target_branch_whitespace_error: validates whitespace', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      vm.setTargetBranch('   ');

      expect(vm.targetBranchError).toBe('Target branch cannot be empty');
    });

    it('test_target_branch_invalid_characters_error: validates invalid characters', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      vm.setTargetBranch('branch~name');

      expect(vm.targetBranchError).toBe('Branch name contains invalid characters');
    });

    it('test_has_target_branch_whitespace: hasTargetBranch returns false for whitespace', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      vm.setTargetBranch('   ');

      expect(vm.hasTargetBranch).toBe(false);
    });
  });

  // ===========================================================================
  // Create PR Tests
  // ===========================================================================

  describe('Create PR Management', () => {
    it('test_initial_create_pr: starts with false', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      expect(vm.createPR).toBe(false);
    });

    it('test_custom_default_create_pr: uses custom default from config', () => {
      const vm = new AdvancedOptionsVM(createTestConfig({ defaultCreatePR: true }));
      expect(vm.createPR).toBe(true);
    });

    it('test_set_create_pr_true: sets create PR to true', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setCreatePR(true);
      expect(vm.createPR).toBe(true);
    });

    it('test_set_create_pr_false: sets create PR to false', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setCreatePR(true);
      vm.setCreatePR(false);
      expect(vm.createPR).toBe(false);
    });

    it('test_toggle_create_pr: toggles create PR', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      vm.toggleCreatePR();
      expect(vm.createPR).toBe(true);

      vm.toggleCreatePR();
      expect(vm.createPR).toBe(false);
    });
  });

  // ===========================================================================
  // Context Attachments Tests
  // ===========================================================================

  describe('Context Attachments Management', () => {
    it('test_initial_empty_attachments: starts with empty attachments', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      expect(vm.contextAttachments).toEqual([]);
      expect(vm.attachmentCount).toBe(0);
    });

    it('test_add_attachment: adds attachment', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      const result = vm.addAttachment('/path/to/file.ts');

      expect(result).toBe(true);
      expect(vm.contextAttachments).toContain('/path/to/file.ts');
      expect(vm.attachmentCount).toBe(1);
    });

    it('test_add_multiple_attachments: adds multiple attachments', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      vm.addAttachment('/path/to/file1.ts');
      vm.addAttachment('/path/to/file2.ts');
      vm.addAttachment('/path/to/file3.ts');

      expect(vm.attachmentCount).toBe(3);
      expect(vm.contextAttachments).toEqual([
        '/path/to/file1.ts',
        '/path/to/file2.ts',
        '/path/to/file3.ts',
      ]);
    });

    it('test_add_duplicate_attachment_rejected: rejects duplicate attachment', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      vm.addAttachment('/path/to/file.ts');
      const result = vm.addAttachment('/path/to/file.ts');

      expect(result).toBe(false);
      expect(vm.attachmentCount).toBe(1);
      expect(vm.attachmentsError).toBe('File is already attached');
    });

    it('test_add_empty_path_rejected: rejects empty path', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      const result = vm.addAttachment('');

      expect(result).toBe(false);
      expect(vm.attachmentsError).toBe('File path cannot be empty');
    });

    it('test_add_whitespace_path_rejected: rejects whitespace-only path', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      const result = vm.addAttachment('   ');

      expect(result).toBe(false);
      expect(vm.attachmentsError).toBe('File path cannot be empty');
    });

    it('test_add_attachment_trims_path: trims whitespace from path', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      vm.addAttachment('  /path/to/file.ts  ');

      expect(vm.contextAttachments).toContain('/path/to/file.ts');
    });

    it('test_add_attachment_at_max_rejected: rejects when at max attachments', () => {
      const vm = new AdvancedOptionsVM(createTestConfig({ maxAttachments: 2 }));

      vm.addAttachment('/path/to/file1.ts');
      vm.addAttachment('/path/to/file2.ts');
      const result = vm.addAttachment('/path/to/file3.ts');

      expect(result).toBe(false);
      expect(vm.attachmentCount).toBe(2);
      expect(vm.attachmentsError).toBe('Maximum 2 attachments allowed');
    });

    it('test_remove_attachment: removes attachment', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.addAttachment('/path/to/file.ts');

      const result = vm.removeAttachment('/path/to/file.ts');

      expect(result).toBe(true);
      expect(vm.contextAttachments).not.toContain('/path/to/file.ts');
      expect(vm.attachmentCount).toBe(0);
    });

    it('test_remove_nonexistent_attachment: returns false for nonexistent attachment', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      const result = vm.removeAttachment('/path/to/nonexistent.ts');

      expect(result).toBe(false);
    });

    it('test_is_attached: checks if file is attached', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.addAttachment('/path/to/file.ts');

      expect(vm.isAttached('/path/to/file.ts')).toBe(true);
      expect(vm.isAttached('/path/to/other.ts')).toBe(false);
    });

    it('test_clear_attachments: clears all attachments', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.addAttachment('/path/to/file1.ts');
      vm.addAttachment('/path/to/file2.ts');

      vm.clearAttachments();

      expect(vm.attachmentCount).toBe(0);
      expect(vm.contextAttachments).toEqual([]);
    });

    it('test_clear_empty_attachments: no-op when already empty', () => {
      const onChange = vi.fn();
      const vm = new AdvancedOptionsVM(createTestConfig({ onChange }));

      vm.clearAttachments();

      expect(onChange).not.toHaveBeenCalled();
    });

    it('test_reorder_attachment: reorders attachment', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.addAttachment('/path/to/file1.ts');
      vm.addAttachment('/path/to/file2.ts');
      vm.addAttachment('/path/to/file3.ts');

      const result = vm.reorderAttachment(0, 2);

      expect(result).toBe(true);
      expect(vm.contextAttachments).toEqual([
        '/path/to/file2.ts',
        '/path/to/file3.ts',
        '/path/to/file1.ts',
      ]);
    });

    it('test_reorder_attachment_same_index: returns true for same index', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.addAttachment('/path/to/file1.ts');
      vm.addAttachment('/path/to/file2.ts');

      const result = vm.reorderAttachment(0, 0);

      expect(result).toBe(true);
    });

    it('test_reorder_attachment_invalid_from: returns false for invalid from index', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.addAttachment('/path/to/file.ts');

      expect(vm.reorderAttachment(-1, 0)).toBe(false);
      expect(vm.reorderAttachment(5, 0)).toBe(false);
    });

    it('test_reorder_attachment_invalid_to: returns false for invalid to index', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.addAttachment('/path/to/file.ts');

      expect(vm.reorderAttachment(0, -1)).toBe(false);
      expect(vm.reorderAttachment(0, 5)).toBe(false);
    });

    it('test_attachments_returns_copy: returns copy to prevent mutation', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.addAttachment('/path/to/file.ts');

      const attachments = vm.contextAttachments;
      attachments.push('/path/to/malicious.ts');

      expect(vm.attachmentCount).toBe(1);
    });

    it('test_max_attachments_getter: exposes max attachments limit', () => {
      const vm = new AdvancedOptionsVM(createTestConfig({ maxAttachments: 25 }));
      expect(vm.maxAttachments).toBe(25);
    });

    it('test_is_at_max_attachments: reports when at max', () => {
      const vm = new AdvancedOptionsVM(createTestConfig({ maxAttachments: 2 }));

      expect(vm.isAtMaxAttachments).toBe(false);

      vm.addAttachment('/path/to/file1.ts');
      expect(vm.isAtMaxAttachments).toBe(false);

      vm.addAttachment('/path/to/file2.ts');
      expect(vm.isAtMaxAttachments).toBe(true);
    });

    it('test_add_attachment_clears_error_on_success: clears error on successful add', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      // Create an error
      vm.addAttachment('');
      expect(vm.attachmentsError).not.toBeNull();

      // Successful add clears error
      vm.addAttachment('/path/to/file.ts');
      expect(vm.attachmentsError).toBeNull();
    });

    it('test_remove_attachment_clears_error: clears error on remove', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.addAttachment('/path/to/file.ts');

      // Create an error
      vm.addAttachment('/path/to/file.ts'); // duplicate
      expect(vm.attachmentsError).not.toBeNull();

      // Remove clears error
      vm.removeAttachment('/path/to/file.ts');
      expect(vm.attachmentsError).toBeNull();
    });
  });

  // ===========================================================================
  // Validation Tests
  // ===========================================================================

  describe('Validation', () => {
    it('test_initial_valid: starts in valid state', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      expect(vm.isValid).toBe(true);
      expect(vm.hasErrors).toBe(false);
    });

    it('test_validation_object: returns complete validation state', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      const validation = vm.validation;

      expect(validation).toEqual({
        maxIterationsError: null,
        sessionTimeoutError: null,
        targetBranchError: null,
        attachmentsError: null,
      });
    });

    it('test_validation_with_errors: reports errors correctly', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setStrategy('planning');
      vm.setMaxIterations(-1);
      vm.setSessionTimeout(-1);
      vm.setTargetBranch('');

      expect(vm.isValid).toBe(false);
      expect(vm.hasErrors).toBe(true);
      expect(vm.validation.maxIterationsError).not.toBeNull();
      expect(vm.validation.sessionTimeoutError).not.toBeNull();
      expect(vm.validation.targetBranchError).not.toBeNull();
    });

    it('test_validate_method: re-validates all fields', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setStrategy('planning');
      vm.setMaxIterations(10);
      vm.setSessionTimeout(60);

      const result = vm.validate();

      expect(result).toBe(true);
      expect(vm.isValid).toBe(true);
    });

    it('test_validate_method_with_invalid: returns false when invalid', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setStrategy('planning');
      vm.setMaxIterations(-1);

      const result = vm.validate();

      expect(result).toBe(false);
    });

    it('test_validate_skips_max_iterations_for_non_iterative: skips max iterations validation for non-iterative strategies', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      // Set an invalid max iterations value while iterative
      vm.setStrategy('planning');
      vm.setMaxIterations(-1);
      expect(vm.maxIterationsError).not.toBeNull();

      // Switch to non-iterative - error should clear
      vm.setStrategy('auto');
      vm.validate();
      expect(vm.maxIterationsError).toBeNull();
    });
  });

  // ===========================================================================
  // Reset Tests
  // ===========================================================================

  describe('Reset', () => {
    it('test_reset_to_defaults: resets all values to defaults', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      // Modify all values
      vm.setStrategy('research');
      vm.setMaxIterations(20);
      vm.setReviewEnabled(true);
      vm.setReviewMode('parallel');
      vm.setSessionTimeout(120);
      vm.setTargetBranch('feature/test');
      vm.setCreatePR(true);
      vm.addAttachment('/path/to/file.ts');

      vm.reset();

      expect(vm.executionStrategy).toBe('auto');
      expect(vm.maxIterations).toBeNull();
      expect(vm.reviewEnabled).toBe(false);
      expect(vm.reviewMode).toBe('sequential');
      expect(vm.sessionTimeout).toBeNull();
      expect(vm.targetBranch).toBeNull();
      expect(vm.createPR).toBe(false);
      expect(vm.contextAttachments).toEqual([]);
    });

    it('test_reset_clears_errors: clears all validation errors', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setStrategy('planning');

      // Create errors
      vm.setMaxIterations(-1);
      vm.setSessionTimeout(-1);
      vm.setTargetBranch('');
      vm.addAttachment('');

      expect(vm.hasErrors).toBe(true);

      vm.reset();

      expect(vm.isValid).toBe(true);
      expect(vm.maxIterationsError).toBeNull();
      expect(vm.sessionTimeoutError).toBeNull();
      expect(vm.targetBranchError).toBeNull();
      expect(vm.attachmentsError).toBeNull();
    });

    it('test_reset_to_custom_defaults: resets to custom default values', () => {
      const vm = new AdvancedOptionsVM(
        createTestConfig({
          defaultStrategy: 'planning',
          defaultMaxIterations: 15,
          defaultReviewEnabled: true,
          defaultReviewMode: 'parallel',
          defaultSessionTimeout: 60,
          defaultCreatePR: true,
        }),
      );

      // Modify values
      vm.setStrategy('auto');
      vm.setReviewEnabled(false);

      vm.reset();

      expect(vm.executionStrategy).toBe('planning');
      expect(vm.maxIterations).toBe(15);
      expect(vm.reviewEnabled).toBe(true);
      expect(vm.reviewMode).toBe('parallel');
      expect(vm.sessionTimeout).toBe(60);
      expect(vm.createPR).toBe(true);
    });

    it('test_reset_does_not_close_modal: does not close the modal', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.open();

      vm.reset();

      expect(vm.isOpen).toBe(true);
    });

    it('test_reset_triggers_on_change: triggers onChange callback', () => {
      const onChange = vi.fn();
      const vm = new AdvancedOptionsVM(createTestConfig({ onChange }));
      vm.setStrategy('planning');
      onChange.mockClear();

      vm.reset();

      expect(onChange).toHaveBeenCalled();
    });
  });

  // ===========================================================================
  // Data Management Tests
  // ===========================================================================

  describe('Data Management', () => {
    it('test_get_options_data: returns current state', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setStrategy('research');
      vm.setMaxIterations(10);
      vm.setReviewEnabled(true);
      vm.setReviewMode('parallel');
      vm.setSessionTimeout(60);
      vm.setTargetBranch('main');
      vm.setCreatePR(true);
      vm.addAttachment('/path/to/file.ts');

      const data = vm.getOptionsData();

      expect(data).toEqual({
        executionStrategy: 'research',
        maxIterations: 10,
        reviewEnabled: true,
        reviewMode: 'parallel',
        sessionTimeout: 60,
        targetBranch: 'main',
        createPR: true,
        contextAttachments: ['/path/to/file.ts'],
      });
    });

    it('test_get_options_data_returns_copy: returns copy of attachments', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.addAttachment('/path/to/file.ts');

      const data = vm.getOptionsData();
      data.contextAttachments.push('/path/to/malicious.ts');

      expect(vm.attachmentCount).toBe(1);
    });

    it('test_load_options_data_full: loads all options', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      const data = createPopulatedOptionsData();

      vm.loadOptionsData(data);

      expect(vm.executionStrategy).toBe(data.executionStrategy);
      expect(vm.maxIterations).toBe(data.maxIterations);
      expect(vm.reviewEnabled).toBe(data.reviewEnabled);
      expect(vm.reviewMode).toBe(data.reviewMode);
      expect(vm.sessionTimeout).toBe(data.sessionTimeout);
      expect(vm.targetBranch).toBe(data.targetBranch);
      expect(vm.createPR).toBe(data.createPR);
      expect(vm.contextAttachments).toEqual(data.contextAttachments);
    });

    it('test_load_options_data_partial: loads partial options', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      vm.loadOptionsData({
        executionStrategy: 'research',
        reviewEnabled: true,
      });

      expect(vm.executionStrategy).toBe('research');
      expect(vm.reviewEnabled).toBe(true);
      // Other fields should retain their values
      expect(vm.maxIterations).toBeNull();
      expect(vm.sessionTimeout).toBeNull();
    });

    it('test_load_options_data_validates: validates after loading', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      vm.loadOptionsData({
        executionStrategy: 'planning',
        maxIterations: -1, // Invalid
      });

      expect(vm.maxIterationsError).not.toBeNull();
    });

    it('test_load_options_data_copies_attachments: loads copy of attachments', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      const attachments = ['/path/to/file.ts'];

      vm.loadOptionsData({ contextAttachments: attachments });
      attachments.push('/path/to/malicious.ts');

      expect(vm.attachmentCount).toBe(1);
    });
  });

  // ===========================================================================
  // Computed Properties Tests
  // ===========================================================================

  describe('Computed Properties', () => {
    it('test_options_summary_default: shows strategy only for defaults', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      expect(vm.optionsSummary).toBe('auto');
    });

    it('test_options_summary_with_iterations: includes iterations for iterative strategies', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setStrategy('planning');
      vm.setMaxIterations(10);

      expect(vm.optionsSummary).toContain('planning');
      expect(vm.optionsSummary).toContain('10 iterations');
    });

    it('test_options_summary_with_review: includes review info', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setReviewEnabled(true);
      vm.setReviewMode('parallel');

      expect(vm.optionsSummary).toContain('review (parallel)');
    });

    it('test_options_summary_with_timeout: includes timeout info', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setSessionTimeout(120);

      expect(vm.optionsSummary).toContain('120min timeout');
    });

    it('test_options_summary_with_target_branch: includes target branch', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setTargetBranch('main');

      expect(vm.optionsSummary).toContain('main');
    });

    it('test_options_summary_with_pr: includes PR indicator', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setCreatePR(true);

      expect(vm.optionsSummary).toContain('+ PR');
    });

    it('test_options_summary_with_attachments_singular: includes singular attachment count', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.addAttachment('/path/to/file.ts');

      expect(vm.optionsSummary).toContain('1 file');
    });

    it('test_options_summary_with_attachments_plural: includes plural attachment count', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.addAttachment('/path/to/file1.ts');
      vm.addAttachment('/path/to/file2.ts');

      expect(vm.optionsSummary).toContain('2 files');
    });

    it('test_is_modified_false_for_defaults: reports not modified for defaults', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      expect(vm.isModified).toBe(false);
      expect(vm.isDefault).toBe(true);
    });

    it('test_is_modified_strategy_change: reports modified on strategy change', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setStrategy('planning');

      expect(vm.isModified).toBe(true);
      expect(vm.isDefault).toBe(false);
    });

    it('test_is_modified_max_iterations_change: reports modified on max iterations change', () => {
      const vm = new AdvancedOptionsVM(createTestConfig({ defaultStrategy: 'planning' }));
      vm.setMaxIterations(10);

      expect(vm.isModified).toBe(true);
    });

    it('test_is_modified_review_change: reports modified on review change', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setReviewEnabled(true);

      expect(vm.isModified).toBe(true);
    });

    it('test_is_modified_review_mode_change: reports modified on review mode change', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setReviewMode('parallel');

      expect(vm.isModified).toBe(true);
    });

    it('test_is_modified_timeout_change: reports modified on timeout change', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setSessionTimeout(60);

      expect(vm.isModified).toBe(true);
    });

    it('test_is_modified_target_branch_change: reports modified on target branch change', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setTargetBranch('main');

      expect(vm.isModified).toBe(true);
    });

    it('test_is_modified_create_pr_change: reports modified on create PR change', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setCreatePR(true);

      expect(vm.isModified).toBe(true);
    });

    it('test_is_modified_attachments_change: reports modified on attachments change', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.addAttachment('/path/to/file.ts');

      expect(vm.isModified).toBe(true);
    });
  });

  // ===========================================================================
  // Edge Cases Tests
  // ===========================================================================

  describe('Edge Cases', () => {
    it('test_no_callbacks: works without callbacks', () => {
      const vm = new AdvancedOptionsVM({});

      // Should not throw
      vm.open();
      vm.setStrategy('planning');
      vm.setMaxIterations(10);
      vm.addAttachment('/path/to/file.ts');
      vm.reset();
      vm.close();
    });

    it('test_rapid_state_changes: handles rapid state changes', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      for (let i = 0; i < 100; i++) {
        vm.setStrategy(i % 2 === 0 ? 'planning' : 'research');
        if (vm.isIterative) {
          vm.setMaxIterations(i);
        }
      }

      expect(vm.executionStrategy).toBe('research');
    });

    it('test_default_config_values: uses sensible defaults for all limits', () => {
      const vm = new AdvancedOptionsVM({});

      expect(vm.minMaxIterations).toBe(1);
      expect(vm.maxMaxIterationsLimit).toBe(100);
      expect(vm.minSessionTimeout).toBe(1);
      expect(vm.maxSessionTimeoutLimit).toBe(480);
      expect(vm.maxAttachments).toBe(50);
    });

    it('test_unicode_target_branch: handles unicode in target branch', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setTargetBranch('feature/test-branch');

      expect(vm.targetBranch).toBe('feature/test-branch');
      expect(vm.targetBranchError).toBeNull();
    });

    it('test_many_attachments: handles many attachments', () => {
      const vm = new AdvancedOptionsVM(createTestConfig({ maxAttachments: 100 }));

      for (let i = 0; i < 50; i++) {
        vm.addAttachment(`/path/to/file${i}.ts`);
      }

      expect(vm.attachmentCount).toBe(50);
    });

    it('test_boundary_max_iterations: handles boundary values for max iterations', () => {
      const vm = new AdvancedOptionsVM(
        createTestConfig({
          minMaxIterations: 1,
          maxMaxIterations: 100,
        }),
      );
      vm.setStrategy('planning');

      vm.setMaxIterations(1);
      expect(vm.maxIterationsError).toBeNull();

      vm.setMaxIterations(100);
      expect(vm.maxIterationsError).toBeNull();
    });

    it('test_boundary_session_timeout: handles boundary values for session timeout', () => {
      const vm = new AdvancedOptionsVM(
        createTestConfig({
          minSessionTimeout: 1,
          maxSessionTimeout: 480,
        }),
      );

      vm.setSessionTimeout(1);
      expect(vm.sessionTimeoutError).toBeNull();

      vm.setSessionTimeout(480);
      expect(vm.sessionTimeoutError).toBeNull();
    });

    it('test_callbacks_receive_correct_data: callbacks receive correct data', () => {
      const onChange = vi.fn();
      const vm = new AdvancedOptionsVM(createTestConfig({ onChange }));

      vm.setStrategy('planning');
      vm.setMaxIterations(10);

      expect(onChange).toHaveBeenLastCalledWith(
        expect.objectContaining({
          executionStrategy: 'planning',
          maxIterations: 10,
        }),
      );
    });
  });

  // ===========================================================================
  // Strategy Transition Tests
  // ===========================================================================

  describe('Strategy Transitions', () => {
    it('test_auto_to_planning: transitions correctly', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      vm.setStrategy('auto');
      expect(vm.showMaxIterations).toBe(false);

      vm.setStrategy('planning');
      expect(vm.showMaxIterations).toBe(true);
    });

    it('test_planning_to_auto: clears max iterations', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      vm.setStrategy('planning');
      vm.setMaxIterations(10);
      expect(vm.maxIterations).toBe(10);

      vm.setStrategy('auto');
      expect(vm.maxIterations).toBeNull();
      expect(vm.maxIterationsError).toBeNull();
    });

    it('test_planning_to_research: preserves max iterations', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      vm.setStrategy('planning');
      vm.setMaxIterations(10);

      vm.setStrategy('research');
      expect(vm.maxIterations).toBe(10);
    });

    it('test_one_off_to_custom: enables max iterations', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      vm.setStrategy('one-off');
      expect(vm.showMaxIterations).toBe(false);

      vm.setStrategy('custom');
      expect(vm.showMaxIterations).toBe(true);
    });

    it('test_all_strategies_cycle: cycles through all strategies correctly', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      const strategies: ExecutionStrategy[] = ['auto', 'one-off', 'planning', 'research', 'custom'];

      for (const strategy of strategies) {
        vm.setStrategy(strategy);
        expect(vm.executionStrategy).toBe(strategy);
        expect(vm.isIterative).toBe(ITERATIVE_STRATEGIES.includes(strategy));
      }
    });
  });

  // ===========================================================================
  // Error Recovery Tests
  // ===========================================================================

  describe('Error Recovery', () => {
    it('test_fix_max_iterations_error: can fix max iterations error', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setStrategy('planning');

      vm.setMaxIterations(-1);
      expect(vm.hasMaxIterationsError).toBe(true);

      vm.setMaxIterations(10);
      expect(vm.hasMaxIterationsError).toBe(false);
    });

    it('test_fix_session_timeout_error: can fix session timeout error', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      vm.setSessionTimeout(-1);
      expect(vm.hasSessionTimeoutError).toBe(true);

      vm.setSessionTimeout(60);
      expect(vm.hasSessionTimeoutError).toBe(false);
    });

    it('test_fix_target_branch_error: can fix target branch error', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      vm.setTargetBranch('');
      expect(vm.hasTargetBranchError).toBe(true);

      vm.setTargetBranch('main');
      expect(vm.hasTargetBranchError).toBe(false);
    });

    it('test_fix_attachments_error: can fix attachments error', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());

      vm.addAttachment('');
      expect(vm.hasAttachmentsError).toBe(true);

      vm.addAttachment('/path/to/valid.ts');
      expect(vm.hasAttachmentsError).toBe(false);
    });

    it('test_clear_null_fixes_validation: setting null clears validation errors', () => {
      const vm = new AdvancedOptionsVM(createTestConfig());
      vm.setStrategy('planning');

      vm.setMaxIterations(-1);
      expect(vm.hasMaxIterationsError).toBe(true);

      vm.setMaxIterations(null);
      expect(vm.hasMaxIterationsError).toBe(false);

      vm.setSessionTimeout(-1);
      expect(vm.hasSessionTimeoutError).toBe(true);

      vm.setSessionTimeout(null);
      expect(vm.hasSessionTimeoutError).toBe(false);
    });
  });
});
