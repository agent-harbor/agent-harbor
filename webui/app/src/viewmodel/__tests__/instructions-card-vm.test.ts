/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Instructions Card ViewModel Tests
 *
 * Comprehensive test suite for user instruction input card state management covering:
 * - Text input management with validation
 * - Position state (bottom vs forked)
 * - Fork index tracking
 * - Agent selection override
 * - Submission state machine (all transitions)
 * - Optimistic UI (unconfirmed -> confirmed)
 * - Error handling on submission failure
 * - Cancel functionality
 * - Move operations (to fork, to bottom)
 * - Validation (empty text, whitespace)
 * - Edge cases
 *
 * **Architecture Note**: ViewModels expose state as ENUMS, not display values.
 * Display mapping (submission state to colors/text/icons) is handled by the
 * View layer. These tests only verify semantic state.
 *
 * Pure unit tests -- no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect, vi } from 'vitest';
import {
  InstructionsCardVM,
  type InstructionsCardConfig,
  type InstructionsSubmissionData,
  validateInstructionText,
  isTextEmpty,
  calculateTotalAgentInstances,
  canSubmitInstructions,
  isValidForkIndex,
} from '../instructions-card-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

/**
 * Creates a test agent selection map.
 */
function createTestAgentSelection(models?: Record<string, number>): Map<string, number> {
  if (!models) {
    return new Map([
      ['claude-3-opus', 2],
      ['gpt-4-turbo', 1],
    ]);
  }
  return new Map(Object.entries(models));
}

/** No-op callbacks for config construction. */
const noopCallbacks = {
  onSubmit: () => {},
  onCancel: () => {},
  onFork: () => {},
  onTextChange: () => {},
  onPositionChange: () => {},
  onAgentsChange: () => {},
};

/**
 * Creates a test config with sensible defaults.
 */
function createTestConfig(overrides?: Partial<InstructionsCardConfig>): InstructionsCardConfig {
  return {
    ...noopCallbacks,
    ...overrides,
  };
}

/**
 * Creates a VM with text already set.
 */
function createVMWithText(
  text: string,
  config?: Partial<InstructionsCardConfig>,
): InstructionsCardVM {
  const vm = new InstructionsCardVM(createTestConfig(config));
  vm.setText(text);
  return vm;
}

// =============================================================================
// Pure Helper Function Tests
// =============================================================================

describe('Instructions Card ViewModel Tests', () => {
  describe('validateInstructionText', () => {
    it('test_empty_text: rejects empty text', () => {
      expect(validateInstructionText('', 1, 1000)).toBe('Instructions cannot be empty');
    });

    it('test_whitespace_only: rejects whitespace-only text', () => {
      expect(validateInstructionText('   ', 1, 1000)).toBe('Instructions cannot be empty');
      expect(validateInstructionText('\t\n', 1, 1000)).toBe('Instructions cannot be empty');
    });

    it('test_valid_text: accepts valid text', () => {
      expect(validateInstructionText('Fix the bug', 1, 1000)).toBeNull();
    });

    it('test_min_length_custom: enforces custom minimum length', () => {
      expect(validateInstructionText('abc', 10, 1000)).toBe(
        'Instructions must be at least 10 characters',
      );
      expect(validateInstructionText('abcdefghij', 10, 1000)).toBeNull();
    });

    it('test_max_length: enforces maximum length', () => {
      const longText = 'a'.repeat(101);
      expect(validateInstructionText(longText, 1, 100)).toBe(
        'Instructions must be at most 100 characters',
      );
    });

    it('test_exact_max_length: accepts text at exact max length', () => {
      const exactText = 'a'.repeat(100);
      expect(validateInstructionText(exactText, 1, 100)).toBeNull();
    });

    it('test_trim_before_validation: trims whitespace before checking length', () => {
      expect(validateInstructionText('  abc  ', 1, 5)).toBeNull();
    });
  });

  describe('isTextEmpty', () => {
    it('test_empty_string: returns true for empty string', () => {
      expect(isTextEmpty('')).toBe(true);
    });

    it('test_whitespace_only: returns true for whitespace-only', () => {
      expect(isTextEmpty('   ')).toBe(true);
      expect(isTextEmpty('\t\n  ')).toBe(true);
    });

    it('test_non_empty: returns false for non-empty text', () => {
      expect(isTextEmpty('hello')).toBe(false);
      expect(isTextEmpty('  hello  ')).toBe(false);
    });
  });

  describe('calculateTotalAgentInstances', () => {
    it('test_empty_map: returns 0 for empty map', () => {
      expect(calculateTotalAgentInstances(new Map())).toBe(0);
    });

    it('test_single_model: returns count for single model', () => {
      expect(calculateTotalAgentInstances(new Map([['model-1', 3]]))).toBe(3);
    });

    it('test_multiple_models: sums counts across models', () => {
      const models = new Map([
        ['model-1', 2],
        ['model-2', 3],
        ['model-3', 1],
      ]);
      expect(calculateTotalAgentInstances(models)).toBe(6);
    });

    it('test_zero_counts: handles zero counts', () => {
      const models = new Map([
        ['model-1', 0],
        ['model-2', 5],
      ]);
      expect(calculateTotalAgentInstances(models)).toBe(5);
    });
  });

  describe('canSubmitInstructions', () => {
    it('test_valid_state: returns true when all valid', () => {
      expect(canSubmitInstructions('Fix bug', 'idle', null)).toBe(true);
    });

    it('test_submitting: returns false when submitting', () => {
      expect(canSubmitInstructions('Fix bug', 'submitting', null)).toBe(false);
    });

    it('test_unconfirmed: returns false when unconfirmed', () => {
      expect(canSubmitInstructions('Fix bug', 'unconfirmed', null)).toBe(false);
    });

    it('test_confirmed: returns true after confirmed (can submit again)', () => {
      expect(canSubmitInstructions('Fix bug', 'confirmed', null)).toBe(true);
    });

    it('test_error: returns true after error (can retry)', () => {
      expect(canSubmitInstructions('Fix bug', 'error', null)).toBe(true);
    });

    it('test_text_error: returns false with text error', () => {
      expect(canSubmitInstructions('Fix bug', 'idle', 'Too short')).toBe(false);
    });

    it('test_empty_text: returns false with empty text', () => {
      expect(canSubmitInstructions('', 'idle', null)).toBe(false);
    });

    it('test_whitespace_text: returns false with whitespace-only text', () => {
      expect(canSubmitInstructions('   ', 'idle', null)).toBe(false);
    });
  });

  describe('isValidForkIndex', () => {
    it('test_valid_index: returns true for valid index', () => {
      expect(isValidForkIndex(0, 10)).toBe(true);
      expect(isValidForkIndex(5, 10)).toBe(true);
      expect(isValidForkIndex(9, 10)).toBe(true);
    });

    it('test_negative_index: returns false for negative index', () => {
      expect(isValidForkIndex(-1, 10)).toBe(false);
    });

    it('test_index_at_max: returns false for index at max', () => {
      expect(isValidForkIndex(10, 10)).toBe(false);
    });

    it('test_index_above_max: returns false for index above max', () => {
      expect(isValidForkIndex(15, 10)).toBe(false);
    });

    it('test_non_integer: returns false for non-integer index', () => {
      expect(isValidForkIndex(2.5, 10)).toBe(false);
      expect(isValidForkIndex(NaN, 10)).toBe(false);
    });
  });

  // ===========================================================================
  // Text Management Tests
  // ===========================================================================

  describe('Text Management', () => {
    it('test_initial_empty: starts with empty text', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      expect(vm.text).toBe('');
      expect(vm.isEmpty).toBe(true);
    });

    it('test_set_text: sets text correctly', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      vm.setText('Fix bug #123');
      expect(vm.text).toBe('Fix bug #123');
      expect(vm.isEmpty).toBe(false);
    });

    it('test_trimmed_text: returns trimmed text', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      vm.setText('  Fix bug  ');
      expect(vm.trimmedText).toBe('Fix bug');
    });

    it('test_text_length: tracks text length', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      vm.setText('Hello world');
      expect(vm.textLength).toBe(11);
      expect(vm.trimmedTextLength).toBe(11);
    });

    it('test_trimmed_text_length: excludes whitespace from trimmed length', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      vm.setText('  Hello world  ');
      expect(vm.textLength).toBe(15);
      expect(vm.trimmedTextLength).toBe(11);
    });

    it('test_text_validation: validates text', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      vm.setText('');
      expect(vm.textError).toBe('Instructions cannot be empty');
      expect(vm.hasTextError).toBe(true);

      vm.setText('Valid text');
      expect(vm.textError).toBeNull();
      expect(vm.hasTextError).toBe(false);
    });

    it('test_clear_text: clears text', () => {
      const vm = createVMWithText('Some text');
      vm.clearText();
      expect(vm.text).toBe('');
      expect(vm.isEmpty).toBe(true);
    });

    it('test_append_text: appends to existing text', () => {
      const vm = createVMWithText('Hello');
      vm.appendText(' World');
      expect(vm.text).toBe('Hello World');
    });

    it('test_max_text_length_config: respects max length config', () => {
      const vm = new InstructionsCardVM(createTestConfig({ maxTextLength: 50 }));
      expect(vm.maxTextLength).toBe(50);

      const longText = 'a'.repeat(51);
      vm.setText(longText);
      expect(vm.textError).toBe('Instructions must be at most 50 characters');
    });

    it('test_min_text_length_config: respects min length config', () => {
      const vm = new InstructionsCardVM(createTestConfig({ minTextLength: 10 }));
      expect(vm.minTextLength).toBe(10);

      vm.setText('short');
      expect(vm.textError).toBe('Instructions must be at least 10 characters');
    });

    it('test_is_at_max_length: reports max length status', () => {
      const vm = new InstructionsCardVM(createTestConfig({ maxTextLength: 10 }));
      vm.setText('12345');
      expect(vm.isAtMaxLength).toBe(false);

      vm.setText('1234567890');
      expect(vm.isAtMaxLength).toBe(true);
    });

    it('test_text_change_callback: calls onTextChange callback', () => {
      const onTextChange = vi.fn();
      const vm = new InstructionsCardVM(createTestConfig({ onTextChange }));
      vm.setText('New text');
      expect(onTextChange).toHaveBeenCalledWith('New text');
    });
  });

  // ===========================================================================
  // Position Management Tests
  // ===========================================================================

  describe('Position State', () => {
    it('test_initial_bottom: starts at bottom position', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      expect(vm.position).toBe('bottom');
      expect(vm.isAtBottom).toBe(true);
      expect(vm.isForked).toBe(false);
    });

    it('test_initial_null_fork_index: starts with null fork index', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      expect(vm.forkIndex).toBeNull();
    });

    it('test_move_to_fork: moves to fork position', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      vm.moveToFork(5);

      expect(vm.position).toBe('forked');
      expect(vm.isAtBottom).toBe(false);
      expect(vm.isForked).toBe(true);
      expect(vm.forkIndex).toBe(5);
    });

    it('test_move_to_bottom: moves back to bottom', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      vm.moveToFork(5);
      vm.moveToBottom();

      expect(vm.position).toBe('bottom');
      expect(vm.isAtBottom).toBe(true);
      expect(vm.isForked).toBe(false);
      expect(vm.forkIndex).toBeNull();
    });

    it('test_fork_callback: calls onFork callback', () => {
      const onFork = vi.fn();
      const vm = new InstructionsCardVM(createTestConfig({ onFork }));

      vm.moveToFork(3);
      expect(onFork).toHaveBeenCalledWith(3);

      vm.moveToBottom();
      expect(onFork).toHaveBeenCalledWith(null);
    });

    it('test_position_change_callback: calls onPositionChange callback', () => {
      const onPositionChange = vi.fn();
      const vm = new InstructionsCardVM(createTestConfig({ onPositionChange }));

      vm.moveToFork(7);
      expect(onPositionChange).toHaveBeenCalledWith('forked', 7);

      vm.moveToBottom();
      expect(onPositionChange).toHaveBeenCalledWith('bottom', null);
    });

    it('test_set_position_forked: sets position via setPosition', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      vm.setPosition('forked', 4);

      expect(vm.position).toBe('forked');
      expect(vm.forkIndex).toBe(4);
    });

    it('test_set_position_bottom: sets position via setPosition', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      vm.moveToFork(5);
      vm.setPosition('bottom');

      expect(vm.position).toBe('bottom');
      expect(vm.forkIndex).toBeNull();
    });

    it('test_creates_branch: reports branch creation for fork', () => {
      const vm = new InstructionsCardVM(createTestConfig());

      expect(vm.createsBranch).toBe(false);

      vm.moveToFork(5);
      expect(vm.createsBranch).toBe(true);

      vm.moveToBottom();
      expect(vm.createsBranch).toBe(false);
    });

    it('test_invalid_fork_index_negative: rejects negative fork index', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      vm.moveToFork(-1);

      expect(vm.position).toBe('bottom');
      expect(vm.forkIndex).toBeNull();
    });

    it('test_invalid_fork_index_non_integer: rejects non-integer fork index', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      vm.moveToFork(2.5);

      expect(vm.position).toBe('bottom');
      expect(vm.forkIndex).toBeNull();
    });

    it('test_move_to_bottom_when_already_bottom: no callback when already at bottom', () => {
      const onPositionChange = vi.fn();
      const vm = new InstructionsCardVM(createTestConfig({ onPositionChange }));

      vm.moveToBottom();
      expect(onPositionChange).not.toHaveBeenCalled();
    });

    it('test_update_fork_index: updates fork index when already forked', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      vm.moveToFork(5);
      vm.moveToFork(10);

      expect(vm.position).toBe('forked');
      expect(vm.forkIndex).toBe(10);
    });
  });

  // ===========================================================================
  // Agent Selection Tests
  // ===========================================================================

  describe('Agent Selection Override', () => {
    it('test_initial_no_agents: starts with empty agents (no default)', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      expect(vm.selectedAgents.size).toBe(0);
      expect(vm.hasAgents).toBe(false);
    });

    it('test_initial_default_agents: starts with default agents if provided', () => {
      const defaultAgents = createTestAgentSelection({ 'claude-3-opus': 1 });
      const vm = new InstructionsCardVM(createTestConfig({ defaultAgents }));

      expect(vm.selectedAgents.get('claude-3-opus')).toBe(1);
      expect(vm.hasAgents).toBe(true);
    });

    it('test_set_agents: sets agent selection', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      const agents = createTestAgentSelection();
      vm.setAgents(agents);

      expect(vm.selectedAgents.size).toBe(2);
      expect(vm.hasAgents).toBe(true);
    });

    it('test_total_agent_instances: calculates total instances', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      vm.setAgents(
        new Map([
          ['model-1', 2],
          ['model-2', 3],
        ]),
      );

      expect(vm.totalAgentInstances).toBe(5);
    });

    it('test_selected_model_count: returns distinct model count', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      vm.setAgents(
        new Map([
          ['model-1', 5],
          ['model-2', 3],
          ['model-3', 1],
        ]),
      );

      expect(vm.selectedModelCount).toBe(3);
    });

    it('test_has_agents_requires_instances: requires non-zero instances', () => {
      const vm = new InstructionsCardVM(createTestConfig());

      vm.setAgents(new Map());
      expect(vm.hasAgents).toBe(false);

      vm.setAgents(new Map([['model-1', 0]]));
      expect(vm.hasAgents).toBe(false);

      vm.setAgents(new Map([['model-1', 1]]));
      expect(vm.hasAgents).toBe(true);
    });

    it('test_set_agent_count: sets count for specific model', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      vm.setAgentCount('model-1', 3);

      expect(vm.selectedAgents.get('model-1')).toBe(3);
    });

    it('test_set_agent_count_zero: removes model when count is zero', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      vm.setAgentCount('model-1', 3);
      vm.setAgentCount('model-1', 0);

      expect(vm.selectedAgents.has('model-1')).toBe(false);
    });

    it('test_increment_agent_count: increments count', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      vm.setAgentCount('model-1', 2);
      vm.incrementAgentCount('model-1');

      expect(vm.selectedAgents.get('model-1')).toBe(3);
    });

    it('test_increment_agent_count_from_zero: increments from zero', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      vm.incrementAgentCount('model-1');

      expect(vm.selectedAgents.get('model-1')).toBe(1);
    });

    it('test_decrement_agent_count: decrements count', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      vm.setAgentCount('model-1', 3);
      vm.decrementAgentCount('model-1');

      expect(vm.selectedAgents.get('model-1')).toBe(2);
    });

    it("test_decrement_agent_count_floor: won't go below zero", () => {
      const vm = new InstructionsCardVM(createTestConfig());
      vm.setAgentCount('model-1', 1);
      vm.decrementAgentCount('model-1', 5);

      // Should be removed since count would be <= 0
      expect(vm.selectedAgents.has('model-1')).toBe(false);
    });

    it('test_reset_agents: resets to defaults', () => {
      const defaultAgents = createTestAgentSelection({ 'default-model': 2 });
      const vm = new InstructionsCardVM(createTestConfig({ defaultAgents }));

      vm.setAgents(createTestAgentSelection({ 'other-model': 5 }));
      vm.resetAgents();

      expect(vm.selectedAgents.get('default-model')).toBe(2);
      expect(vm.selectedAgents.has('other-model')).toBe(false);
    });

    it('test_clear_agents: clears all agents', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      vm.setAgents(createTestAgentSelection());
      vm.clearAgents();

      expect(vm.selectedAgents.size).toBe(0);
      expect(vm.hasAgents).toBe(false);
    });

    it('test_has_agent_override_no_defaults: returns true when agents set and no defaults', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      expect(vm.hasAgentOverride).toBe(false);

      vm.setAgentCount('model-1', 1);
      expect(vm.hasAgentOverride).toBe(true);
    });

    it('test_has_agent_override_with_defaults: detects override from defaults', () => {
      const defaultAgents = createTestAgentSelection({ 'model-1': 2 });
      const vm = new InstructionsCardVM(createTestConfig({ defaultAgents }));

      expect(vm.hasAgentOverride).toBe(false);

      vm.setAgentCount('model-1', 3);
      expect(vm.hasAgentOverride).toBe(true);
    });

    it('test_has_agent_override_different_models: detects different model selection', () => {
      const defaultAgents = createTestAgentSelection({ 'model-1': 2 });
      const vm = new InstructionsCardVM(createTestConfig({ defaultAgents }));

      vm.setAgents(createTestAgentSelection({ 'model-2': 2 }));
      expect(vm.hasAgentOverride).toBe(true);
    });

    it('test_agents_callback: calls onAgentsChange callback', () => {
      const onAgentsChange = vi.fn();
      const vm = new InstructionsCardVM(createTestConfig({ onAgentsChange }));

      vm.setAgentCount('model-1', 2);
      expect(onAgentsChange).toHaveBeenCalled();
    });

    it('test_selected_agents_returns_copy: prevents external mutation', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      vm.setAgentCount('model-1', 2);

      const agents = vm.selectedAgents;
      agents.set('model-1', 100);

      expect(vm.selectedAgents.get('model-1')).toBe(2);
    });
  });

  // ===========================================================================
  // Submission State Machine Tests
  // ===========================================================================

  describe('Submission State Machine', () => {
    it('test_initial_idle: starts in idle state', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      expect(vm.submissionState).toBe('idle');
      expect(vm.isIdle).toBe(true);
    });

    it('test_submit_transitions_to_submitting: submit() transitions to submitting', () => {
      const vm = createVMWithText('Fix the bug');
      const result = vm.submit();

      expect(result).toBe(true);
      expect(vm.submissionState).toBe('submitting');
      expect(vm.isSubmitting).toBe(true);
    });

    it('test_mark_unconfirmed: transitions to unconfirmed', () => {
      const vm = createVMWithText('Fix the bug');
      vm.submit();
      vm.markUnconfirmed();

      expect(vm.submissionState).toBe('unconfirmed');
      expect(vm.isUnconfirmed).toBe(true);
    });

    it('test_confirm_from_submitting: confirms directly from submitting', () => {
      const vm = createVMWithText('Fix the bug');
      vm.submit();
      vm.confirmSubmission();

      expect(vm.submissionState).toBe('confirmed');
      expect(vm.isConfirmed).toBe(true);
    });

    it('test_confirm_from_unconfirmed: confirms from unconfirmed', () => {
      const vm = createVMWithText('Fix the bug');
      vm.submit();
      vm.markUnconfirmed();
      vm.confirmSubmission();

      expect(vm.submissionState).toBe('confirmed');
      expect(vm.isConfirmed).toBe(true);
    });

    it('test_fail_from_submitting: fails from submitting', () => {
      const vm = createVMWithText('Fix the bug');
      vm.submit();
      vm.failSubmission('Network error');

      expect(vm.submissionState).toBe('error');
      expect(vm.hasSubmissionError).toBe(true);
      expect(vm.submissionError).toBe('Network error');
    });

    it('test_fail_from_unconfirmed: fails from unconfirmed', () => {
      const vm = createVMWithText('Fix the bug');
      vm.submit();
      vm.markUnconfirmed();
      vm.failSubmission('Server rejected');

      expect(vm.submissionState).toBe('error');
      expect(vm.hasSubmissionError).toBe(true);
    });

    it('test_fail_default_error: uses default error message', () => {
      const vm = createVMWithText('Fix the bug');
      vm.submit();
      vm.failSubmission();

      expect(vm.submissionError).toBe('Failed to submit instructions');
    });

    it('test_reset_submission_state: resets to idle', () => {
      const vm = createVMWithText('Fix the bug');
      vm.submit();
      vm.failSubmission('Error');
      vm.resetSubmissionState();

      expect(vm.submissionState).toBe('idle');
      expect(vm.submissionError).toBeNull();
    });

    it('test_retry_after_error: retries from error state', () => {
      const onSubmit = vi.fn();
      const vm = createVMWithText('Fix the bug', { onSubmit });
      vm.submit();
      vm.failSubmission('Error');

      const result = vm.retry();

      expect(result).toBe(true);
      expect(vm.submissionState).toBe('submitting');
      expect(onSubmit).toHaveBeenCalledTimes(2);
    });

    it('test_retry_not_in_error: returns false when not in error state', () => {
      const vm = createVMWithText('Fix the bug');
      const result = vm.retry();

      expect(result).toBe(false);
    });

    it('test_cannot_submit_when_submitting: blocks submission when already submitting', () => {
      const vm = createVMWithText('Fix the bug');
      vm.submit();

      expect(vm.canSubmit).toBe(false);
      expect(vm.submit()).toBe(false);
    });

    it('test_cannot_submit_when_unconfirmed: blocks submission when unconfirmed', () => {
      const vm = createVMWithText('Fix the bug');
      vm.submit();
      vm.markUnconfirmed();

      expect(vm.canSubmit).toBe(false);
    });

    it('test_can_submit_after_confirm: allows submission after confirmation', () => {
      const vm = createVMWithText('Fix the bug');
      vm.submit();
      vm.confirmSubmission();

      // Text is cleared after confirmation, need to set new text
      vm.setText('New instruction');
      expect(vm.canSubmit).toBe(true);
    });

    it('test_can_submit_after_error: allows submission after error', () => {
      const vm = createVMWithText('Fix the bug');
      vm.submit();
      vm.failSubmission('Error');

      expect(vm.canSubmit).toBe(true);
    });

    it('test_submission_in_progress: reports in-progress state', () => {
      const vm = createVMWithText('Fix the bug');

      expect(vm.isSubmissionInProgress).toBe(false);

      vm.submit();
      expect(vm.isSubmissionInProgress).toBe(true);

      vm.markUnconfirmed();
      expect(vm.isSubmissionInProgress).toBe(true);

      vm.confirmSubmission();
      expect(vm.isSubmissionInProgress).toBe(false);
    });

    it('test_confirm_clears_text: confirmation clears text', () => {
      const vm = createVMWithText('Fix the bug');
      vm.submit();
      vm.confirmSubmission();

      expect(vm.text).toBe('');
      expect(vm.textError).toBeNull();
    });

    it('test_confirm_resets_position: confirmation resets to bottom', () => {
      const vm = createVMWithText('Fix the bug');
      vm.moveToFork(5);
      vm.submit();
      vm.confirmSubmission();

      expect(vm.position).toBe('bottom');
      expect(vm.forkIndex).toBeNull();
    });

    it('test_mark_unconfirmed_only_from_submitting: only works from submitting', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      vm.markUnconfirmed();

      expect(vm.submissionState).toBe('idle');
    });

    it('test_confirm_only_from_valid_states: only works from submitting/unconfirmed', () => {
      const vm = createVMWithText('Test');
      vm.confirmSubmission();

      expect(vm.submissionState).toBe('idle');
    });

    it('test_fail_only_from_valid_states: only works from submitting/unconfirmed', () => {
      const vm = createVMWithText('Test');
      vm.failSubmission('Error');

      expect(vm.submissionState).toBe('idle');
      expect(vm.submissionError).toBeNull();
    });

    it('test_pending_submission_id_set: sets pending ID on submit', () => {
      const vm = createVMWithText('Fix the bug');
      vm.submit();

      expect(vm.pendingSubmissionId).not.toBeNull();
      expect(vm.pendingSubmissionId).toMatch(/^sub-/);
    });

    it('test_pending_submission_id_cleared_on_confirm: clears ID on confirmation', () => {
      const vm = createVMWithText('Fix the bug');
      vm.submit();
      vm.confirmSubmission();

      expect(vm.pendingSubmissionId).toBeNull();
    });

    it('test_pending_submission_id_cleared_on_fail: clears ID on failure', () => {
      const vm = createVMWithText('Fix the bug');
      vm.submit();
      vm.failSubmission('Error');

      expect(vm.pendingSubmissionId).toBeNull();
    });
  });

  // ===========================================================================
  // Optimistic UI Tests
  // ===========================================================================

  describe('Optimistic UI Flow', () => {
    it('test_optimistic_success_flow: complete optimistic success flow', () => {
      const onSubmit = vi.fn();
      const vm = createVMWithText('Fix the bug', { onSubmit });

      // User submits
      vm.submit();
      expect(vm.isSubmitting).toBe(true);
      expect(onSubmit).toHaveBeenCalledTimes(1);

      // Request sent, waiting for server
      vm.markUnconfirmed();
      expect(vm.isUnconfirmed).toBe(true);

      // Server confirms
      vm.confirmSubmission();
      expect(vm.isConfirmed).toBe(true);
      expect(vm.text).toBe(''); // Text cleared
    });

    it('test_optimistic_failure_flow: complete optimistic failure flow', () => {
      const vm = createVMWithText('Fix the bug');

      vm.submit();
      vm.markUnconfirmed();

      // Server rejects
      vm.failSubmission('Request rejected');

      expect(vm.hasSubmissionError).toBe(true);
      expect(vm.text).toBe('Fix the bug'); // Text preserved
    });

    it('test_optimistic_retry_flow: retry after optimistic failure', () => {
      const onSubmit = vi.fn();
      const vm = createVMWithText('Fix the bug', { onSubmit });

      vm.submit();
      vm.markUnconfirmed();
      vm.failSubmission('Network error');

      // User retries
      vm.retry();

      expect(vm.isSubmitting).toBe(true);
      expect(onSubmit).toHaveBeenCalledTimes(2);
    });
  });

  // ===========================================================================
  // Cancel Functionality Tests
  // ===========================================================================

  describe('Cancel Functionality', () => {
    it('test_cancel_clears_text: cancel clears text', () => {
      const vm = createVMWithText('Some text');
      vm.cancel();

      expect(vm.text).toBe('');
    });

    it('test_cancel_resets_position: cancel resets to bottom', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      vm.moveToFork(5);
      vm.cancel();

      expect(vm.position).toBe('bottom');
      expect(vm.forkIndex).toBeNull();
    });

    it('test_cancel_stops_submission: cancel stops in-progress submission', () => {
      const vm = createVMWithText('Fix the bug');
      vm.submit();
      vm.cancel();

      expect(vm.submissionState).toBe('idle');
      expect(vm.isSubmitting).toBe(false);
    });

    it('test_cancel_clears_error: cancel clears error state', () => {
      const vm = createVMWithText('Fix the bug');
      vm.submit();
      vm.failSubmission('Error');
      vm.cancel();

      expect(vm.submissionState).toBe('idle');
      expect(vm.submissionError).toBeNull();
    });

    it('test_cancel_callback: calls onCancel callback', () => {
      const onCancel = vi.fn();
      const vm = createVMWithText('Some text', { onCancel });
      vm.cancel();

      expect(onCancel).toHaveBeenCalledTimes(1);
    });

    it('test_cancel_unconfirmed: cancels from unconfirmed state', () => {
      const vm = createVMWithText('Fix the bug');
      vm.submit();
      vm.markUnconfirmed();
      vm.cancel();

      expect(vm.submissionState).toBe('idle');
    });
  });

  // ===========================================================================
  // Validation Tests
  // ===========================================================================

  describe('Input Validation', () => {
    it('test_cannot_submit_empty: cannot submit empty text', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      expect(vm.canSubmit).toBe(false);
      expect(vm.submit()).toBe(false);
    });

    it('test_cannot_submit_whitespace: cannot submit whitespace-only text', () => {
      const vm = createVMWithText('   ');
      expect(vm.canSubmit).toBe(false);
    });

    it('test_cannot_submit_with_error: cannot submit with validation error', () => {
      const vm = new InstructionsCardVM(createTestConfig({ minTextLength: 10 }));
      vm.setText('short');

      expect(vm.hasTextError).toBe(true);
      expect(vm.canSubmit).toBe(false);
    });

    it('test_can_submit_valid: can submit valid text', () => {
      const vm = createVMWithText('Valid instruction text');
      expect(vm.canSubmit).toBe(true);
    });

    it('test_validation_on_set_text: validates on setText', () => {
      const vm = new InstructionsCardVM(createTestConfig({ maxTextLength: 10 }));

      vm.setText('short');
      expect(vm.hasTextError).toBe(false);

      vm.setText('this is too long');
      expect(vm.hasTextError).toBe(true);
    });
  });

  // ===========================================================================
  // Submit Callback Tests
  // ===========================================================================

  describe('Submit Callback', () => {
    it('test_submit_callback_called: calls onSubmit with data', () => {
      const onSubmit = vi.fn();
      const vm = createVMWithText('Fix the bug', { onSubmit });
      vm.setAgentCount('claude', 2);
      vm.moveToFork(3);

      vm.submit();

      expect(onSubmit).toHaveBeenCalledTimes(1);
      const data: InstructionsSubmissionData = onSubmit.mock.calls[0]![0];

      expect(data.text).toBe('Fix the bug');
      expect(data.trimmedText).toBe('Fix the bug');
      expect(data.position).toBe('forked');
      expect(data.forkIndex).toBe(3);
      expect(data.createsBranch).toBe(true);
      expect(data.agents.get('claude')).toBe(2);
    });

    it('test_submit_callback_bottom_position: includes bottom position data', () => {
      const onSubmit = vi.fn();
      const vm = createVMWithText('Fix the bug', { onSubmit });

      vm.submit();

      const data: InstructionsSubmissionData = onSubmit.mock.calls[0]![0];
      expect(data.position).toBe('bottom');
      expect(data.forkIndex).toBeNull();
      expect(data.createsBranch).toBe(false);
    });

    it('test_get_submission_data: getSubmissionData returns correct structure', () => {
      const vm = createVMWithText('  Test text  ');
      vm.setAgentCount('model-1', 3);
      vm.moveToFork(5);

      const data = vm.getSubmissionData();

      expect(data.text).toBe('  Test text  ');
      expect(data.trimmedText).toBe('Test text');
      expect(data.position).toBe('forked');
      expect(data.forkIndex).toBe(5);
      expect(data.agents.get('model-1')).toBe(3);
      expect(data.createsBranch).toBe(true);
    });
  });

  // ===========================================================================
  // Reset Tests
  // ===========================================================================

  describe('Reset Functionality', () => {
    it('test_reset_clears_all_state: reset clears all state', () => {
      const defaultAgents = createTestAgentSelection({ default: 1 });
      const vm = new InstructionsCardVM(createTestConfig({ defaultAgents }));

      vm.setText('Some text');
      vm.moveToFork(5);
      vm.setAgentCount('other', 3);
      vm.submit();
      vm.failSubmission('Error');

      vm.reset();

      expect(vm.text).toBe('');
      expect(vm.textError).toBeNull();
      expect(vm.position).toBe('bottom');
      expect(vm.forkIndex).toBeNull();
      expect(vm.selectedAgents.get('default')).toBe(1);
      expect(vm.selectedAgents.has('other')).toBe(false);
      expect(vm.submissionState).toBe('idle');
      expect(vm.submissionError).toBeNull();
      expect(vm.pendingSubmissionId).toBeNull();
    });
  });

  // ===========================================================================
  // Computed Properties Tests
  // ===========================================================================

  describe('Computed Properties', () => {
    it('test_summary_empty: shows minimal summary when empty', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      const summary = vm.summary;

      expect(summary).toContain('position: bottom');
      expect(summary).toContain('state: idle');
    });

    it('test_summary_with_content: shows content in summary', () => {
      const vm = createVMWithText('Fix the authentication bug');
      vm.moveToFork(3);
      vm.setAgentCount('model-1', 2);

      const summary = vm.summary;

      expect(summary).toContain('"Fix the authenticati..."');
      expect(summary).toContain('position: forked');
      expect(summary).toContain('fork: 3');
      expect(summary).toContain('agents: 2');
    });

    it('test_has_content: reports content presence', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      expect(vm.hasContent).toBe(false);

      vm.setText('Some text');
      expect(vm.hasContent).toBe(true);

      vm.clearText();
      vm.moveToFork(5);
      expect(vm.hasContent).toBe(true);

      vm.moveToBottom();
      vm.setAgentCount('model', 1);
      expect(vm.hasContent).toBe(true);
    });

    it('test_has_unsaved_changes: reports unsaved changes', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      expect(vm.hasUnsavedChanges).toBe(false);

      vm.setText('Some text');
      expect(vm.hasUnsavedChanges).toBe(true);

      vm.submit();
      expect(vm.hasUnsavedChanges).toBe(false);
    });
  });

  // ===========================================================================
  // Edge Cases Tests
  // ===========================================================================

  describe('Edge Cases', () => {
    it('test_no_callbacks: works without callbacks', () => {
      const vm = new InstructionsCardVM({});

      vm.setText('Test');
      vm.moveToFork(5);
      vm.setAgentCount('model', 2);
      vm.submit();
      vm.confirmSubmission();
      vm.cancel();
      // Should not throw
    });

    it('test_rapid_text_changes: handles rapid text changes', () => {
      const vm = new InstructionsCardVM(createTestConfig());

      for (let i = 0; i < 100; i++) {
        vm.setText(`Text ${i}`);
      }

      expect(vm.text).toBe('Text 99');
    });

    it('test_unicode_text: handles unicode in text', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      vm.setText('Fix bug with emoji and special chars: \u2603 \u{1F600}');

      expect(vm.text).toContain('\u2603');
      expect(vm.hasTextError).toBe(false);
    });

    it('test_very_long_text: handles very long text', () => {
      const vm = new InstructionsCardVM(createTestConfig({ maxTextLength: 200000 }));
      const longText = 'a'.repeat(100000);

      vm.setText(longText);

      expect(vm.textLength).toBe(100000);
      expect(vm.hasTextError).toBe(false);
    });

    it('test_multiple_fork_moves: handles multiple fork position changes', () => {
      const vm = new InstructionsCardVM(createTestConfig());

      vm.moveToFork(1);
      vm.moveToFork(5);
      vm.moveToFork(10);
      vm.moveToBottom();
      vm.moveToFork(3);

      expect(vm.position).toBe('forked');
      expect(vm.forkIndex).toBe(3);
    });

    it('test_submission_id_uniqueness: generates unique submission IDs', () => {
      const vm = createVMWithText('Test');
      const ids = new Set<string>();

      for (let i = 0; i < 10; i++) {
        vm.submit();
        ids.add(vm.pendingSubmissionId!);
        vm.failSubmission('Error');
      }

      expect(ids.size).toBe(10);
    });

    it('test_default_config_values: uses default config values', () => {
      const vm = new InstructionsCardVM({});

      expect(vm.minTextLength).toBe(1);
      expect(vm.maxTextLength).toBe(100000);
    });

    it('test_fork_zero_index: allows fork at index 0', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      vm.moveToFork(0);

      expect(vm.position).toBe('forked');
      expect(vm.forkIndex).toBe(0);
    });

    it('test_agent_copy_isolation: agent maps are isolated copies', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      vm.setAgentCount('model-1', 2);

      const agents1 = vm.selectedAgents;
      const agents2 = vm.selectedAgents;

      agents1.set('model-1', 100);

      expect(agents2.get('model-1')).toBe(2);
      expect(vm.selectedAgents.get('model-1')).toBe(2);
    });

    it('test_submission_data_agent_copy: submission data has agent copy', () => {
      const vm = createVMWithText('Test');
      vm.setAgentCount('model-1', 2);

      const data = vm.getSubmissionData();
      data.agents.set('model-1', 100);

      expect(vm.selectedAgents.get('model-1')).toBe(2);
    });

    it('test_confirm_when_already_confirmed: confirm is idempotent', () => {
      const vm = createVMWithText('Test');
      vm.submit();
      vm.confirmSubmission();
      vm.confirmSubmission(); // Should not throw or change state

      expect(vm.submissionState).toBe('confirmed');
    });

    it('test_multiline_text: handles multiline text', () => {
      const vm = new InstructionsCardVM(createTestConfig());
      vm.setText('Line 1\nLine 2\nLine 3');

      expect(vm.text).toBe('Line 1\nLine 2\nLine 3');
      expect(vm.hasTextError).toBe(false);
    });
  });

  // ===========================================================================
  // Integration-Style Tests
  // ===========================================================================

  describe('Integration Scenarios', () => {
    it('test_complete_fork_submit_flow: complete fork and submit flow', () => {
      const onSubmit = vi.fn();
      const onFork = vi.fn();
      const vm = new InstructionsCardVM(createTestConfig({ onSubmit, onFork }));

      // User types instruction
      vm.setText('Revert to this point and try a different approach');

      // User positions card at fork point
      vm.moveToFork(5);
      expect(onFork).toHaveBeenCalledWith(5);

      // User overrides agent
      vm.setAgentCount('claude-3-opus', 2);

      // User submits
      vm.submit();
      expect(onSubmit).toHaveBeenCalled();

      const data: InstructionsSubmissionData = onSubmit.mock.calls[0]![0];
      expect(data.createsBranch).toBe(true);
      expect(data.forkIndex).toBe(5);
      expect(data.agents.get('claude-3-opus')).toBe(2);

      // Server confirms
      vm.markUnconfirmed();
      vm.confirmSubmission();

      expect(vm.text).toBe('');
      expect(vm.position).toBe('bottom');
    });

    it('test_error_recovery_flow: error recovery with retry', () => {
      const onSubmit = vi.fn();
      const vm = createVMWithText('Fix the bug', { onSubmit });

      // First attempt fails
      vm.submit();
      vm.failSubmission('Network timeout');

      expect(vm.submissionState).toBe('error');
      expect(vm.text).toBe('Fix the bug'); // Text preserved

      // User retries
      vm.retry();
      vm.confirmSubmission();

      expect(vm.submissionState).toBe('confirmed');
      expect(vm.text).toBe(''); // Now cleared
      expect(onSubmit).toHaveBeenCalledTimes(2);
    });

    it('test_cancel_during_submission: user cancels during submission', () => {
      const onCancel = vi.fn();
      const vm = createVMWithText('Fix the bug', { onCancel });

      vm.submit();
      vm.cancel();

      expect(vm.submissionState).toBe('idle');
      expect(vm.text).toBe('');
      expect(onCancel).toHaveBeenCalled();
    });
  });
});
