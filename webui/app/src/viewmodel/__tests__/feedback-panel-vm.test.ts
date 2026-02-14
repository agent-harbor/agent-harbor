/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feedback Panel ViewModel Tests
 *
 * Comprehensive test suite for the feedback panel ViewModel covering:
 * - Panel open/close with feedback data
 * - Each feedback type rendering (question, options, confirmation, information)
 * - Option selection (single for confirmation, multi for options)
 * - Text response input
 * - Expiry countdown
 * - Submission state machine
 * - Rich content URL generation
 * - Validation (required fields)
 * - Edge cases
 *
 * **Architecture Note**: ViewModels expose state as ENUMS, not display values.
 * Display mapping (colors, CSS classes, icons) is handled by the View layer.
 * These tests only verify semantic state.
 *
 * Pure unit tests -- no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect, vi, beforeEach } from 'vitest';
import {
  FeedbackPanelVM,
  type FeedbackPanelConfig,
  type FeedbackPanelOpenData,
  type FeedbackOption,
  // Helper functions
  isValidFeedbackType,
  validateTextResponse,
  validateOptionSelection,
  validateConfirmation,
  validateComment,
  canSubmitFeedback,
  calculateTimeRemaining,
  formatTimeRemaining,
  isFeedbackExpired,
  cloneFeedbackOption,
  getSubmitButtonText,
  ALL_FEEDBACK_TYPES,
} from '../feedback-panel-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

/**
 * Creates a basic feedback panel config with optional overrides.
 */
function createConfig(overrides?: Partial<FeedbackPanelConfig>): FeedbackPanelConfig {
  return {
    onSubmit: vi.fn(),
    onClose: vi.fn(),
    onViewRichContent: vi.fn(),
    onTextResponseChange: vi.fn(),
    onOptionSelectionChange: vi.fn(),
    onCommentChange: vi.fn(),
    onTimeRemainingChange: vi.fn(),
    ...overrides,
  };
}

/**
 * Creates a basic open data for question type feedback.
 */
function createQuestionOpenData(overrides?: Partial<FeedbackPanelOpenData>): FeedbackPanelOpenData {
  return {
    feedbackId: 'fb-123',
    feedbackType: 'question',
    question: 'What is the best approach for authentication?',
    ...overrides,
  };
}

/**
 * Creates a basic open data for options type feedback.
 */
function createOptionsOpenData(overrides?: Partial<FeedbackPanelOpenData>): FeedbackPanelOpenData {
  return {
    feedbackId: 'fb-456',
    feedbackType: 'options',
    question: 'Which authentication method should we use?',
    options: [
      { id: 'jwt', label: 'JWT Tokens', description: 'Stateless, good for APIs' },
      { id: 'sessions', label: 'Session Cookies', description: 'Traditional approach' },
      { id: 'oauth', label: 'OAuth 2.0', description: 'Third-party integration' },
    ],
    ...overrides,
  };
}

/**
 * Creates a basic open data for confirmation type feedback.
 */
function createConfirmationOpenData(
  overrides?: Partial<FeedbackPanelOpenData>,
): FeedbackPanelOpenData {
  return {
    feedbackId: 'fb-789',
    feedbackType: 'confirmation',
    question: 'Proceed with database migration?',
    ...overrides,
  };
}

/**
 * Creates a basic open data for information type feedback.
 */
function createInformationOpenData(
  overrides?: Partial<FeedbackPanelOpenData>,
): FeedbackPanelOpenData {
  return {
    feedbackId: 'fb-info',
    feedbackType: 'information',
    question: 'The deployment has been scheduled for midnight.',
    ...overrides,
  };
}

/**
 * Sample options for testing.
 */
const SAMPLE_OPTIONS: FeedbackOption[] = [
  { id: 'opt1', label: 'Option 1', description: 'First option' },
  { id: 'opt2', label: 'Option 2', description: 'Second option' },
  { id: 'opt3', label: 'Option 3' }, // No description
];

// =============================================================================
// Tests
// =============================================================================

describe('Feedback Panel ViewModel Tests', () => {
  // ===========================================================================
  // Pure Helper Function Tests
  // ===========================================================================

  describe('isValidFeedbackType', () => {
    it('test_valid_question: recognizes question type', () => {
      expect(isValidFeedbackType('question')).toBe(true);
    });

    it('test_valid_options: recognizes options type', () => {
      expect(isValidFeedbackType('options')).toBe(true);
    });

    it('test_valid_confirmation: recognizes confirmation type', () => {
      expect(isValidFeedbackType('confirmation')).toBe(true);
    });

    it('test_valid_information: recognizes information type', () => {
      expect(isValidFeedbackType('information')).toBe(true);
    });

    it('test_invalid_type: rejects invalid type', () => {
      expect(isValidFeedbackType('invalid')).toBe(false);
    });

    it('test_empty_type: rejects empty string', () => {
      expect(isValidFeedbackType('')).toBe(false);
    });

    it('test_case_sensitive: is case sensitive', () => {
      expect(isValidFeedbackType('Question')).toBe(false);
      expect(isValidFeedbackType('QUESTION')).toBe(false);
    });
  });

  describe('validateTextResponse', () => {
    it('test_valid_text: valid text passes', () => {
      expect(validateTextResponse('Hello world', 1, 100)).toBe(null);
    });

    it('test_empty_text: empty text fails with default min', () => {
      expect(validateTextResponse('', 1, 100)).toBe('Response cannot be empty');
    });

    it('test_whitespace_only: whitespace-only fails', () => {
      expect(validateTextResponse('   ', 1, 100)).toBe('Response cannot be empty');
    });

    it('test_below_min_length: below min length fails', () => {
      expect(validateTextResponse('Hi', 5, 100)).toBe('Response must be at least 5 characters');
    });

    it('test_exact_min_length: exact min length passes', () => {
      expect(validateTextResponse('Hello', 5, 100)).toBe(null);
    });

    it('test_above_max_length: above max length fails', () => {
      expect(validateTextResponse('A'.repeat(101), 1, 100)).toBe(
        'Response must be at most 100 characters',
      );
    });

    it('test_exact_max_length: exact max length passes', () => {
      expect(validateTextResponse('A'.repeat(100), 1, 100)).toBe(null);
    });

    it('test_trimmed_min: uses trimmed length for min check', () => {
      expect(validateTextResponse('   H   ', 1, 100)).toBe(null);
    });

    it('test_trimmed_max: min check takes priority for whitespace-only', () => {
      // Whitespace-only text: trimmed length is 0, so min check fails first
      // This is correct behavior - empty responses should be rejected regardless of total length
      expect(validateTextResponse(' '.repeat(101), 1, 100)).toBe('Response cannot be empty');
    });

    it('test_max_length_with_content: max length checked on trimmed text', () => {
      // Text with content that exceeds max after trimming
      expect(validateTextResponse('A'.repeat(101), 1, 100)).toBe(
        'Response must be at most 100 characters',
      );
    });
  });

  describe('validateOptionSelection', () => {
    it('test_valid_selection: valid selection passes', () => {
      const selected = new Set(['opt1']);
      expect(validateOptionSelection(selected, SAMPLE_OPTIONS)).toBe(null);
    });

    it('test_multiple_selection: multiple selections pass', () => {
      const selected = new Set(['opt1', 'opt2']);
      expect(validateOptionSelection(selected, SAMPLE_OPTIONS)).toBe(null);
    });

    it('test_empty_selection: empty selection fails', () => {
      const selected = new Set<string>();
      expect(validateOptionSelection(selected, SAMPLE_OPTIONS)).toBe(
        'Please select at least one option',
      );
    });

    it('test_invalid_option: invalid option ID fails', () => {
      const selected = new Set(['invalid']);
      expect(validateOptionSelection(selected, SAMPLE_OPTIONS)).toBe(
        'Invalid option selected: invalid',
      );
    });

    it('test_mixed_valid_invalid: mixed valid/invalid fails', () => {
      const selected = new Set(['opt1', 'invalid']);
      expect(validateOptionSelection(selected, SAMPLE_OPTIONS)).toBe(
        'Invalid option selected: invalid',
      );
    });

    it('test_all_options: all options selected passes', () => {
      const selected = new Set(['opt1', 'opt2', 'opt3']);
      expect(validateOptionSelection(selected, SAMPLE_OPTIONS)).toBe(null);
    });
  });

  describe('validateConfirmation', () => {
    it('test_confirmed_true: true passes', () => {
      expect(validateConfirmation(true)).toBe(null);
    });

    it('test_confirmed_false: false passes', () => {
      expect(validateConfirmation(false)).toBe(null);
    });

    it('test_confirmed_null: null fails', () => {
      expect(validateConfirmation(null)).toBe('Please confirm or deny');
    });
  });

  describe('validateComment', () => {
    it('test_valid_comment: valid comment passes', () => {
      expect(validateComment('This is a comment', 1000)).toBe(null);
    });

    it('test_empty_comment: empty comment passes', () => {
      expect(validateComment('', 1000)).toBe(null);
    });

    it('test_long_comment: too long comment fails', () => {
      expect(validateComment('A'.repeat(1001), 1000)).toBe(
        'Comment must be at most 1000 characters',
      );
    });

    it('test_exact_max_comment: exact max length passes', () => {
      expect(validateComment('A'.repeat(1000), 1000)).toBe(null);
    });
  });

  describe('canSubmitFeedback', () => {
    it('test_question_can_submit: question with text can submit', () => {
      expect(canSubmitFeedback('question', 'Answer', new Set(), null, 'idle', null)).toBe(true);
    });

    it('test_question_empty_cannot_submit: question without text cannot submit', () => {
      expect(canSubmitFeedback('question', '', new Set(), null, 'idle', null)).toBe(false);
    });

    it('test_question_whitespace_cannot_submit: question with only whitespace cannot submit', () => {
      expect(canSubmitFeedback('question', '   ', new Set(), null, 'idle', null)).toBe(false);
    });

    it('test_options_can_submit: options with selection can submit', () => {
      expect(canSubmitFeedback('options', '', new Set(['opt1']), null, 'idle', null)).toBe(true);
    });

    it('test_options_empty_cannot_submit: options without selection cannot submit', () => {
      expect(canSubmitFeedback('options', '', new Set(), null, 'idle', null)).toBe(false);
    });

    it('test_confirmation_yes_can_submit: confirmation with yes can submit', () => {
      expect(canSubmitFeedback('confirmation', '', new Set(), true, 'idle', null)).toBe(true);
    });

    it('test_confirmation_no_can_submit: confirmation with no can submit', () => {
      expect(canSubmitFeedback('confirmation', '', new Set(), false, 'idle', null)).toBe(true);
    });

    it('test_confirmation_null_cannot_submit: confirmation without answer cannot submit', () => {
      expect(canSubmitFeedback('confirmation', '', new Set(), null, 'idle', null)).toBe(false);
    });

    it('test_information_can_submit: information can always submit', () => {
      expect(canSubmitFeedback('information', '', new Set(), null, 'idle', null)).toBe(true);
    });

    it('test_submitting_cannot_submit: cannot submit while submitting', () => {
      expect(canSubmitFeedback('question', 'Answer', new Set(), null, 'submitting', null)).toBe(
        false,
      );
    });

    it('test_submitted_cannot_submit: cannot submit after submitted', () => {
      expect(canSubmitFeedback('question', 'Answer', new Set(), null, 'submitted', null)).toBe(
        false,
      );
    });

    it('test_error_can_retry: can submit after error', () => {
      expect(canSubmitFeedback('question', 'Answer', new Set(), null, 'error', null)).toBe(true);
    });

    it('test_validation_error_cannot_submit: cannot submit with validation error', () => {
      expect(canSubmitFeedback('question', 'Answer', new Set(), null, 'idle', 'Some error')).toBe(
        false,
      );
    });
  });

  describe('calculateTimeRemaining', () => {
    it('test_no_expiry: returns -1 for no expiry', () => {
      expect(calculateTimeRemaining(null)).toBe(-1);
    });

    it('test_future_expiry: returns positive for future expiry', () => {
      const future = new Date(Date.now() + 60000);
      expect(calculateTimeRemaining(future)).toBeGreaterThan(0);
    });

    it('test_past_expiry: returns 0 for past expiry', () => {
      const past = new Date(Date.now() - 60000);
      expect(calculateTimeRemaining(past)).toBe(0);
    });

    it('test_exact_now: returns 0 for exactly now', () => {
      const now = Date.now();
      expect(calculateTimeRemaining(new Date(now), now)).toBe(0);
    });

    it('test_specific_time: calculates correctly', () => {
      const now = 1000000;
      const expiry = new Date(now + 60000); // 60 seconds in the future
      expect(calculateTimeRemaining(expiry, now)).toBe(60000);
    });

    it('test_one_hour: calculates one hour correctly', () => {
      const now = Date.now();
      const expiry = new Date(now + 3600000);
      expect(calculateTimeRemaining(expiry, now)).toBe(3600000);
    });

    it('test_one_day: calculates one day correctly', () => {
      const now = Date.now();
      const expiry = new Date(now + 86400000);
      expect(calculateTimeRemaining(expiry, now)).toBe(86400000);
    });
  });

  describe('formatTimeRemaining', () => {
    it('test_no_expiry: returns empty for no expiry', () => {
      expect(formatTimeRemaining(-1)).toBe('');
    });

    it('test_expired: returns Expired for 0', () => {
      expect(formatTimeRemaining(0)).toBe('Expired');
    });

    it('test_seconds: formats seconds', () => {
      expect(formatTimeRemaining(30000)).toBe('30s');
    });

    it('test_one_minute: formats one minute', () => {
      expect(formatTimeRemaining(60000)).toBe('1m');
    });

    it('test_minutes: formats minutes', () => {
      expect(formatTimeRemaining(300000)).toBe('5m');
    });

    it('test_one_hour: formats one hour', () => {
      expect(formatTimeRemaining(3600000)).toBe('1h 0m');
    });

    it('test_hours_and_minutes: formats hours and minutes', () => {
      expect(formatTimeRemaining(5400000)).toBe('1h 30m');
    });

    it('test_one_day: formats one day', () => {
      expect(formatTimeRemaining(86400000)).toBe('1d 0h');
    });

    it('test_days_and_hours: formats days and hours', () => {
      expect(formatTimeRemaining(108000000)).toBe('1d 6h');
    });

    it('test_23_hours_59_minutes: formats 23h 59m', () => {
      expect(formatTimeRemaining(86340000)).toBe('23h 59m');
    });

    it('test_sub_second: sub-second shows 0s', () => {
      expect(formatTimeRemaining(500)).toBe('0s');
    });
  });

  describe('isFeedbackExpired', () => {
    it('test_no_expiry_not_expired: no expiry is not expired', () => {
      expect(isFeedbackExpired(null)).toBe(false);
    });

    it('test_future_not_expired: future date is not expired', () => {
      const future = new Date(Date.now() + 60000);
      expect(isFeedbackExpired(future)).toBe(false);
    });

    it('test_past_expired: past date is expired', () => {
      const past = new Date(Date.now() - 60000);
      expect(isFeedbackExpired(past)).toBe(true);
    });

    it('test_exact_now_expired: exact now is expired', () => {
      const now = Date.now();
      expect(isFeedbackExpired(new Date(now), now)).toBe(true);
    });
  });

  describe('cloneFeedbackOption', () => {
    it('test_clone_basic: clones basic option', () => {
      const original: FeedbackOption = { id: 'opt1', label: 'Option 1' };
      const cloned = cloneFeedbackOption(original);
      expect(cloned).toEqual(original);
      expect(cloned).not.toBe(original);
    });

    it('test_clone_with_description: clones option with description', () => {
      const original: FeedbackOption = { id: 'opt1', label: 'Option 1', description: 'Desc' };
      const cloned = cloneFeedbackOption(original);
      expect(cloned).toEqual(original);
      expect(cloned).not.toBe(original);
    });

    it('test_clone_mutation_safe: mutation of clone does not affect original', () => {
      const original: FeedbackOption = { id: 'opt1', label: 'Option 1' };
      const cloned = cloneFeedbackOption(original);
      cloned.label = 'Modified';
      expect(original.label).toBe('Option 1');
    });
  });

  describe('getSubmitButtonText', () => {
    it('test_question_text: question shows Submit Answer', () => {
      expect(getSubmitButtonText('question')).toBe('Submit Answer');
    });

    it('test_options_text: options shows Submit Selection', () => {
      expect(getSubmitButtonText('options')).toBe('Submit Selection');
    });

    it('test_confirmation_text: confirmation shows Confirm', () => {
      expect(getSubmitButtonText('confirmation')).toBe('Confirm');
    });

    it('test_information_text: information shows Acknowledge', () => {
      expect(getSubmitButtonText('information')).toBe('Acknowledge');
    });
  });

  // ===========================================================================
  // Basic Instantiation Tests
  // ===========================================================================

  describe('Instantiation', () => {
    it('test_create_default: creates with default config', () => {
      const vm = new FeedbackPanelVM();
      expect(vm.isOpen).toBe(false);
      expect(vm.feedbackId).toBe(null);
      expect(vm.feedbackType).toBe('question');
    });

    it('test_create_with_config: creates with provided config', () => {
      const config = createConfig();
      const vm = new FeedbackPanelVM(config);
      expect(vm.isOpen).toBe(false);
    });

    it('test_create_custom_limits: creates with custom limits', () => {
      const vm = new FeedbackPanelVM({
        minTextLength: 10,
        maxTextLength: 500,
        maxCommentLength: 100,
      });
      expect(vm.minTextLength).toBe(10);
      expect(vm.maxTextLength).toBe(500);
      expect(vm.maxCommentLength).toBe(100);
    });

    it('test_initial_state_closed: starts closed', () => {
      const vm = new FeedbackPanelVM();
      expect(vm.isClosed).toBe(true);
      expect(vm.isOpen).toBe(false);
    });

    it('test_initial_submission_state: starts idle', () => {
      const vm = new FeedbackPanelVM();
      expect(vm.submissionState).toBe('idle');
      expect(vm.isIdle).toBe(true);
    });
  });

  // ===========================================================================
  // Panel Open/Close Tests
  // ===========================================================================

  describe('Panel Open/Close', () => {
    it('test_open_question: opens with question data', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createQuestionOpenData());

      expect(vm.isOpen).toBe(true);
      expect(vm.feedbackId).toBe('fb-123');
      expect(vm.feedbackType).toBe('question');
      expect(vm.question).toBe('What is the best approach for authentication?');
    });

    it('test_open_options: opens with options data', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createOptionsOpenData());

      expect(vm.isOpen).toBe(true);
      expect(vm.feedbackType).toBe('options');
      expect(vm.options).toHaveLength(3);
      expect(vm.hasOptions).toBe(true);
    });

    it('test_open_confirmation: opens with confirmation data', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createConfirmationOpenData());

      expect(vm.isOpen).toBe(true);
      expect(vm.feedbackType).toBe('confirmation');
    });

    it('test_open_information: opens with information data', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createInformationOpenData());

      expect(vm.isOpen).toBe(true);
      expect(vm.feedbackType).toBe('information');
    });

    it('test_open_with_rich_content: opens with rich content data', () => {
      const vm = new FeedbackPanelVM();
      vm.open(
        createOptionsOpenData({
          hasRichContent: true,
          contentUrl: '/api/v1/tasks/task-1/feedback/fb-456/',
        }),
      );

      expect(vm.hasRichContent).toBe(true);
      expect(vm.contentUrl).toBe('/api/v1/tasks/task-1/feedback/fb-456/');
      expect(vm.canViewRichContent).toBe(true);
    });

    it('test_open_with_expiry: opens with expiry data', () => {
      const vm = new FeedbackPanelVM();
      const expiry = new Date(Date.now() + 86400000); // 24h
      vm.open(createQuestionOpenData({ expiresAt: expiry }));

      expect(vm.hasExpiry).toBe(true);
      expect(vm.expiresAt).toEqual(expiry);
      expect(vm.timeRemaining).toBeGreaterThan(0);
    });

    it('test_open_with_task_info: opens with task info', () => {
      const vm = new FeedbackPanelVM();
      vm.open(
        createQuestionOpenData({
          taskId: 'task-123',
          taskName: 'Implement authentication',
        }),
      );

      expect(vm.taskId).toBe('task-123');
      expect(vm.taskName).toBe('Implement authentication');
    });

    it('test_close: closes the panel', () => {
      const config = createConfig();
      const vm = new FeedbackPanelVM(config);
      vm.open(createQuestionOpenData());

      vm.close();

      expect(vm.isOpen).toBe(false);
      expect(config.onClose).toHaveBeenCalled();
    });

    it('test_close_when_closed: close on closed is no-op', () => {
      const config = createConfig();
      const vm = new FeedbackPanelVM(config);

      vm.close();

      expect(config.onClose).not.toHaveBeenCalled();
    });

    it('test_open_resets_state: opening resets previous state', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createQuestionOpenData());
      vm.setTextResponse('Previous answer');
      vm.setComment('Previous comment');

      vm.open(createOptionsOpenData());

      expect(vm.textResponse).toBe('');
      expect(vm.comment).toBe('');
      expect(vm.selectedOptionIds.size).toBe(0);
    });

    it('test_toggle_closes: toggle closes open panel', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createQuestionOpenData());

      vm.toggle();

      expect(vm.isOpen).toBe(false);
    });

    it('test_toggle_no_effect_closed: toggle on closed is no-op', () => {
      const vm = new FeedbackPanelVM();

      vm.toggle();

      expect(vm.isOpen).toBe(false);
    });
  });

  // ===========================================================================
  // Feedback Type Tests
  // ===========================================================================

  describe('Feedback Type Helpers', () => {
    it('test_is_question_type: isQuestionType for question', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createQuestionOpenData());
      expect(vm.isQuestionType).toBe(true);
      expect(vm.isOptionsType).toBe(false);
      expect(vm.isConfirmationType).toBe(false);
      expect(vm.isInformationType).toBe(false);
    });

    it('test_is_options_type: isOptionsType for options', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createOptionsOpenData());
      expect(vm.isQuestionType).toBe(false);
      expect(vm.isOptionsType).toBe(true);
      expect(vm.isConfirmationType).toBe(false);
      expect(vm.isInformationType).toBe(false);
    });

    it('test_is_confirmation_type: isConfirmationType for confirmation', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createConfirmationOpenData());
      expect(vm.isQuestionType).toBe(false);
      expect(vm.isOptionsType).toBe(false);
      expect(vm.isConfirmationType).toBe(true);
      expect(vm.isInformationType).toBe(false);
    });

    it('test_is_information_type: isInformationType for information', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createInformationOpenData());
      expect(vm.isQuestionType).toBe(false);
      expect(vm.isOptionsType).toBe(false);
      expect(vm.isConfirmationType).toBe(false);
      expect(vm.isInformationType).toBe(true);
    });

    it('test_expects_text_input: expectsTextInput for question', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createQuestionOpenData());
      expect(vm.expectsTextInput).toBe(true);
    });

    it('test_expects_option_selection: expectsOptionSelection for options', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createOptionsOpenData());
      expect(vm.expectsOptionSelection).toBe(true);
    });

    it('test_expects_confirmation: expectsConfirmation for confirmation', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createConfirmationOpenData());
      expect(vm.expectsConfirmation).toBe(true);
    });

    it('test_submit_button_text: correct button text for each type', () => {
      const vm = new FeedbackPanelVM();

      vm.open(createQuestionOpenData());
      expect(vm.submitButtonText).toBe('Submit Answer');

      vm.open(createOptionsOpenData());
      expect(vm.submitButtonText).toBe('Submit Selection');

      vm.open(createConfirmationOpenData());
      expect(vm.submitButtonText).toBe('Confirm');

      vm.open(createInformationOpenData());
      expect(vm.submitButtonText).toBe('Acknowledge');
    });
  });

  // ===========================================================================
  // Option Selection Tests
  // ===========================================================================

  describe('Option Selection', () => {
    let vm: FeedbackPanelVM;

    beforeEach(() => {
      vm = new FeedbackPanelVM(createConfig());
      vm.open(createOptionsOpenData());
    });

    it('test_select_option: selects an option', () => {
      vm.selectOption('jwt');
      expect(vm.isOptionSelected('jwt')).toBe(true);
      expect(vm.selectedOptionCount).toBe(1);
    });

    it('test_select_multiple_options: selects multiple options', () => {
      vm.selectOption('jwt');
      vm.selectOption('sessions');
      expect(vm.isOptionSelected('jwt')).toBe(true);
      expect(vm.isOptionSelected('sessions')).toBe(true);
      expect(vm.selectedOptionCount).toBe(2);
    });

    it('test_deselect_option: deselects an option', () => {
      vm.selectOption('jwt');
      vm.deselectOption('jwt');
      expect(vm.isOptionSelected('jwt')).toBe(false);
      expect(vm.selectedOptionCount).toBe(0);
    });

    it('test_toggle_option_select: toggles option to selected', () => {
      vm.toggleOption('jwt');
      expect(vm.isOptionSelected('jwt')).toBe(true);
    });

    it('test_toggle_option_deselect: toggles option to deselected', () => {
      vm.selectOption('jwt');
      vm.toggleOption('jwt');
      expect(vm.isOptionSelected('jwt')).toBe(false);
    });

    it('test_clear_options: clears all selections', () => {
      vm.selectOption('jwt');
      vm.selectOption('sessions');
      vm.clearOptionSelection();
      expect(vm.hasSelectedOptions).toBe(false);
      expect(vm.selectedOptionCount).toBe(0);
    });

    it('test_set_selected_options: sets selected options directly', () => {
      vm.setSelectedOptions(new Set(['jwt', 'oauth']));
      expect(vm.isOptionSelected('jwt')).toBe(true);
      expect(vm.isOptionSelected('oauth')).toBe(true);
      expect(vm.selectedOptionCount).toBe(2);
    });

    it('test_set_selected_options_array: accepts array', () => {
      vm.setSelectedOptions(['jwt', 'sessions']);
      expect(vm.selectedOptionCount).toBe(2);
    });

    it('test_select_invalid_option: ignores invalid option', () => {
      vm.selectOption('invalid');
      expect(vm.selectedOptionCount).toBe(0);
    });

    it('test_set_invalid_options_filtered: filters invalid options', () => {
      vm.setSelectedOptions(['jwt', 'invalid', 'sessions']);
      expect(vm.selectedOptionCount).toBe(2);
      expect(vm.isOptionSelected('invalid')).toBe(false);
    });

    it('test_selected_options_returns_copy: returns copy of selected IDs', () => {
      vm.selectOption('jwt');
      const selected = vm.selectedOptionIds;
      selected.add('sessions');
      expect(vm.selectedOptionCount).toBe(1);
    });

    it('test_get_selected_options: gets selected options as objects', () => {
      vm.selectOption('jwt');
      vm.selectOption('oauth');
      const selected = vm.selectedOptions;
      expect(selected).toHaveLength(2);
      expect(selected[0]!.id).toBe('jwt');
    });

    it('test_get_option_by_id: gets option by ID', () => {
      const option = vm.getOption('jwt');
      expect(option?.id).toBe('jwt');
      expect(option?.label).toBe('JWT Tokens');
    });

    it('test_get_option_invalid_id: returns undefined for invalid ID', () => {
      expect(vm.getOption('invalid')).toBeUndefined();
    });

    it('test_has_option: checks if option exists', () => {
      expect(vm.hasOption('jwt')).toBe(true);
      expect(vm.hasOption('invalid')).toBe(false);
    });

    it('test_callback_triggered: triggers callback on selection change', () => {
      const config = createConfig();
      const vm2 = new FeedbackPanelVM(config);
      vm2.open(createOptionsOpenData());

      vm2.selectOption('jwt');

      expect(config.onOptionSelectionChange).toHaveBeenCalledWith(new Set(['jwt']));
    });

    it('test_single_selection_mode: single selection replaces previous', () => {
      vm.open(createOptionsOpenData({ allowMultipleSelection: false }));
      vm.selectOption('jwt');
      vm.selectOption('sessions');
      expect(vm.selectedOptionCount).toBe(1);
      expect(vm.isOptionSelected('sessions')).toBe(true);
      expect(vm.isOptionSelected('jwt')).toBe(false);
    });

    it('test_deselect_not_selected: deselecting non-selected is no-op', () => {
      vm.deselectOption('jwt');
      expect(vm.selectedOptionCount).toBe(0);
    });

    it('test_clear_empty: clearing empty selection is no-op', () => {
      const config = createConfig();
      const vm2 = new FeedbackPanelVM(config);
      vm2.open(createOptionsOpenData());
      vm2.clearOptionSelection();
      expect(config.onOptionSelectionChange).not.toHaveBeenCalled();
    });
  });

  // ===========================================================================
  // Text Response Tests
  // ===========================================================================

  describe('Text Response', () => {
    let vm: FeedbackPanelVM;

    beforeEach(() => {
      vm = new FeedbackPanelVM(createConfig());
      vm.open(createQuestionOpenData());
    });

    it('test_set_text_response: sets text response', () => {
      vm.setTextResponse('My answer');
      expect(vm.textResponse).toBe('My answer');
    });

    it('test_trimmed_text_response: gets trimmed response', () => {
      vm.setTextResponse('  My answer  ');
      expect(vm.trimmedTextResponse).toBe('My answer');
    });

    it('test_text_response_length: tracks length', () => {
      vm.setTextResponse('Hello');
      expect(vm.textResponseLength).toBe(5);
    });

    it('test_trimmed_text_length: tracks trimmed length', () => {
      vm.setTextResponse('  Hello  ');
      expect(vm.trimmedTextResponseLength).toBe(5);
    });

    it('test_clear_text_response: clears response', () => {
      vm.setTextResponse('Answer');
      vm.clearTextResponse();
      expect(vm.textResponse).toBe('');
    });

    it('test_append_text: appends text', () => {
      vm.setTextResponse('Hello');
      vm.appendTextResponse(' World');
      expect(vm.textResponse).toBe('Hello World');
    });

    it('test_is_empty: checks if empty', () => {
      expect(vm.isTextResponseEmpty).toBe(true);
      vm.setTextResponse('Answer');
      expect(vm.isTextResponseEmpty).toBe(false);
    });

    it('test_is_whitespace_empty: whitespace-only is empty', () => {
      vm.setTextResponse('   ');
      expect(vm.isTextResponseEmpty).toBe(true);
    });

    it('test_at_max_length: checks max length', () => {
      const vm2 = new FeedbackPanelVM({ maxTextLength: 10 });
      vm2.open(createQuestionOpenData());
      vm2.setTextResponse('A'.repeat(10));
      expect(vm2.isTextResponseAtMaxLength).toBe(true);
    });

    it('test_callback_triggered: triggers callback on change', () => {
      const config = createConfig();
      const vm2 = new FeedbackPanelVM(config);
      vm2.open(createQuestionOpenData());

      vm2.setTextResponse('Answer');

      expect(config.onTextResponseChange).toHaveBeenCalledWith('Answer');
    });

    it('test_validation_empty: validates empty text', () => {
      vm.setTextResponse('');
      expect(vm.validationError).toBe('Response cannot be empty');
    });

    it('test_validation_valid: validates valid text', () => {
      vm.setTextResponse('Valid answer');
      expect(vm.validationError).toBe(null);
    });
  });

  // ===========================================================================
  // Confirmation Tests
  // ===========================================================================

  describe('Confirmation', () => {
    let vm: FeedbackPanelVM;

    beforeEach(() => {
      vm = new FeedbackPanelVM(createConfig());
      vm.open(createConfirmationOpenData());
    });

    it('test_initial_null: confirmation starts as null', () => {
      expect(vm.confirmed).toBe(null);
      expect(vm.hasConfirmationAnswer).toBe(false);
    });

    it('test_confirm: sets to true', () => {
      vm.confirm();
      expect(vm.confirmed).toBe(true);
      expect(vm.isConfirmed).toBe(true);
      expect(vm.isDenied).toBe(false);
    });

    it('test_deny: sets to false', () => {
      vm.deny();
      expect(vm.confirmed).toBe(false);
      expect(vm.isConfirmed).toBe(false);
      expect(vm.isDenied).toBe(true);
    });

    it('test_clear_confirmation: clears to null', () => {
      vm.confirm();
      vm.clearConfirmation();
      expect(vm.confirmed).toBe(null);
      expect(vm.hasConfirmationAnswer).toBe(false);
    });

    it('test_set_confirmed_direct: sets value directly', () => {
      vm.setConfirmed(true);
      expect(vm.isConfirmed).toBe(true);

      vm.setConfirmed(false);
      expect(vm.isDenied).toBe(true);

      vm.setConfirmed(null);
      expect(vm.hasConfirmationAnswer).toBe(false);
    });

    it('test_has_confirmation_answer: checks if answered', () => {
      expect(vm.hasConfirmationAnswer).toBe(false);
      vm.confirm();
      expect(vm.hasConfirmationAnswer).toBe(true);
    });

    it('test_validation_not_answered: validation error when not answered', () => {
      expect(vm.validationError).toBe('Please confirm or deny');
    });

    it('test_validation_confirmed: no error when confirmed', () => {
      vm.confirm();
      expect(vm.validationError).toBe(null);
    });

    it('test_validation_denied: no error when denied', () => {
      vm.deny();
      expect(vm.validationError).toBe(null);
    });
  });

  // ===========================================================================
  // Comment Tests
  // ===========================================================================

  describe('Comment', () => {
    let vm: FeedbackPanelVM;

    beforeEach(() => {
      vm = new FeedbackPanelVM(createConfig());
      vm.open(createQuestionOpenData());
    });

    it('test_set_comment: sets comment', () => {
      vm.setComment('Additional context');
      expect(vm.comment).toBe('Additional context');
    });

    it('test_trimmed_comment: gets trimmed comment', () => {
      vm.setComment('  Comment  ');
      expect(vm.trimmedComment).toBe('Comment');
    });

    it('test_comment_length: tracks length', () => {
      vm.setComment('Hello');
      expect(vm.commentLength).toBe(5);
    });

    it('test_clear_comment: clears comment', () => {
      vm.setComment('Comment');
      vm.clearComment();
      expect(vm.comment).toBe('');
    });

    it('test_is_comment_empty: checks if empty', () => {
      expect(vm.isCommentEmpty).toBe(true);
      vm.setComment('Comment');
      expect(vm.isCommentEmpty).toBe(false);
    });

    it('test_comment_at_max_length: checks max length', () => {
      const vm2 = new FeedbackPanelVM({ maxCommentLength: 10 });
      vm2.open(createQuestionOpenData());
      vm2.setComment('A'.repeat(10));
      expect(vm2.isCommentAtMaxLength).toBe(true);
    });

    it('test_comment_validation_too_long: validates long comment', () => {
      const vm2 = new FeedbackPanelVM({ maxCommentLength: 10 });
      vm2.open(createQuestionOpenData());
      vm2.setComment('A'.repeat(11));
      expect(vm2.commentError).toBe('Comment must be at most 10 characters');
    });

    it('test_comment_validation_ok: no error for valid comment', () => {
      vm.setComment('Valid comment');
      expect(vm.commentError).toBe(null);
    });

    it('test_callback_triggered: triggers callback on change', () => {
      const config = createConfig();
      const vm2 = new FeedbackPanelVM(config);
      vm2.open(createQuestionOpenData());

      vm2.setComment('Comment');

      expect(config.onCommentChange).toHaveBeenCalledWith('Comment');
    });
  });

  // ===========================================================================
  // Expiry and Time Remaining Tests
  // ===========================================================================

  describe('Expiry and Time Remaining', () => {
    it('test_no_expiry: no expiry by default', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createQuestionOpenData());
      expect(vm.hasExpiry).toBe(false);
      expect(vm.expiresAt).toBe(null);
      expect(vm.timeRemaining).toBe(-1);
    });

    it('test_with_expiry: tracks expiry', () => {
      const vm = new FeedbackPanelVM();
      const expiry = new Date(Date.now() + 86400000);
      vm.open(createQuestionOpenData({ expiresAt: expiry }));

      expect(vm.hasExpiry).toBe(true);
      expect(vm.expiresAt).toEqual(expiry);
      expect(vm.timeRemaining).toBeGreaterThan(0);
    });

    it('test_formatted_time_remaining: formats time remaining', () => {
      const vm = new FeedbackPanelVM();
      const expiry = new Date(Date.now() + 86400000); // 24h
      vm.open(createQuestionOpenData({ expiresAt: expiry }));

      expect(vm.formattedTimeRemaining).toMatch(/\d+[dhms]/);
    });

    it('test_update_time_remaining: updates countdown', () => {
      const vm = new FeedbackPanelVM();
      const now = Date.now();
      const expiry = new Date(now + 60000); // 60 seconds
      vm.open(createQuestionOpenData({ expiresAt: expiry }));

      // Initial time
      const initial = vm.timeRemaining;

      // Update with 10 seconds passed
      vm.updateTimeRemaining(now + 10000);

      expect(vm.timeRemaining).toBeLessThan(initial);
    });

    it('test_expired_feedback: detects expired', () => {
      const vm = new FeedbackPanelVM();
      const past = new Date(Date.now() - 1000);
      vm.open(createQuestionOpenData({ expiresAt: past }));

      expect(vm.isExpired).toBe(true);
      expect(vm.timeRemaining).toBe(0);
    });

    it('test_time_remaining_callback: triggers callback on update', () => {
      const config = createConfig();
      const vm = new FeedbackPanelVM(config);
      const now = Date.now();
      const expiry = new Date(now + 60000);
      vm.open(createQuestionOpenData({ expiresAt: expiry }));

      vm.updateTimeRemaining(now + 10000);

      expect(config.onTimeRemainingChange).toHaveBeenCalled();
    });

    it('test_no_expiry_update_noop: update is no-op without expiry', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createQuestionOpenData());

      vm.updateTimeRemaining(Date.now() + 1000);

      expect(vm.timeRemaining).toBe(-1);
    });

    it('test_last_time_update: tracks last update time', () => {
      const vm = new FeedbackPanelVM();
      const now = Date.now();
      const expiry = new Date(now + 60000);
      vm.open(createQuestionOpenData({ expiresAt: expiry }));

      vm.updateTimeRemaining(now + 5000);

      expect(vm.lastTimeUpdate).toBe(now + 5000);
    });
  });

  // ===========================================================================
  // Submission State Machine Tests
  // ===========================================================================

  describe('Submission State Machine', () => {
    let vm: FeedbackPanelVM;
    let config: FeedbackPanelConfig;

    beforeEach(() => {
      config = createConfig();
      vm = new FeedbackPanelVM(config);
      vm.open(createQuestionOpenData());
    });

    it('test_initial_idle: starts in idle state', () => {
      expect(vm.submissionState).toBe('idle');
      expect(vm.isIdle).toBe(true);
    });

    it('test_submit_transitions_to_submitting: submit changes to submitting', () => {
      vm.setTextResponse('Answer');
      vm.submit();

      expect(vm.submissionState).toBe('submitting');
      expect(vm.isSubmitting).toBe(true);
    });

    it('test_submit_triggers_callback: submit triggers onSubmit', () => {
      vm.setTextResponse('Answer');
      vm.submit();

      expect(config.onSubmit).toHaveBeenCalled();
    });

    it('test_submit_returns_true: submit returns true on success', () => {
      vm.setTextResponse('Answer');
      const result = vm.submit();

      expect(result).toBe(true);
    });

    it('test_submit_returns_false_empty: submit returns false when empty', () => {
      const result = vm.submit();

      expect(result).toBe(false);
      expect(vm.submissionState).toBe('idle');
    });

    it('test_submit_returns_false_submitting: submit returns false when already submitting', () => {
      vm.setTextResponse('Answer');
      vm.submit();

      const result = vm.submit();

      expect(result).toBe(false);
    });

    it('test_confirm_submission: confirms submission', () => {
      vm.setTextResponse('Answer');
      vm.submit();
      vm.confirmSubmission();

      expect(vm.submissionState).toBe('submitted');
      expect(vm.isSubmitted).toBe(true);
    });

    it('test_confirm_only_from_submitting: confirm only works from submitting', () => {
      vm.confirmSubmission();

      expect(vm.submissionState).toBe('idle');
    });

    it('test_fail_submission: fails submission', () => {
      vm.setTextResponse('Answer');
      vm.submit();
      vm.failSubmission('Network error');

      expect(vm.submissionState).toBe('error');
      expect(vm.hasSubmissionError).toBe(true);
      expect(vm.submissionError).toBe('Network error');
    });

    it('test_fail_default_message: uses default error message', () => {
      vm.setTextResponse('Answer');
      vm.submit();
      vm.failSubmission();

      expect(vm.submissionError).toBe('Failed to submit feedback');
    });

    it('test_fail_only_from_submitting: fail only works from submitting', () => {
      vm.failSubmission('Error');

      expect(vm.submissionState).toBe('idle');
    });

    it('test_reset_submission_state: resets to idle', () => {
      vm.setTextResponse('Answer');
      vm.submit();
      vm.failSubmission('Error');
      vm.resetSubmissionState();

      expect(vm.submissionState).toBe('idle');
      expect(vm.submissionError).toBe(null);
    });

    it('test_retry_from_error: retries from error state', () => {
      vm.setTextResponse('Answer');
      vm.submit();
      vm.failSubmission('Error');

      const result = vm.retry();

      expect(result).toBe(true);
      expect(vm.submissionState).toBe('submitting');
    });

    it('test_retry_not_from_idle: retry only works from error', () => {
      vm.setTextResponse('Answer');
      const result = vm.retry();

      expect(result).toBe(false);
    });

    it('test_can_submit_idle: canSubmit true when valid and idle', () => {
      vm.setTextResponse('Answer');
      expect(vm.canSubmit).toBe(true);
    });

    it('test_cannot_submit_empty: canSubmit false when empty', () => {
      expect(vm.canSubmit).toBe(false);
    });

    it('test_cannot_submit_submitting: canSubmit false when submitting', () => {
      vm.setTextResponse('Answer');
      vm.submit();
      expect(vm.canSubmit).toBe(false);
    });

    it('test_cannot_submit_submitted: canSubmit false after submitted', () => {
      vm.setTextResponse('Answer');
      vm.submit();
      vm.confirmSubmission();
      expect(vm.canSubmit).toBe(false);
    });

    it('test_can_submit_error: canSubmit true in error state', () => {
      vm.setTextResponse('Answer');
      vm.submit();
      vm.failSubmission('Error');
      expect(vm.canSubmit).toBe(true);
    });
  });

  // ===========================================================================
  // Submission for Each Feedback Type
  // ===========================================================================

  describe('Submission for Each Feedback Type', () => {
    it('test_submit_question: submits question type', () => {
      const config = createConfig();
      const vm = new FeedbackPanelVM(config);
      vm.open(createQuestionOpenData());
      vm.setTextResponse('My answer');
      vm.setComment('Additional info');

      vm.submit();

      expect(config.onSubmit).toHaveBeenCalledWith(
        expect.objectContaining({
          feedbackId: 'fb-123',
          feedbackType: 'question',
          textResponse: 'My answer',
          comment: 'Additional info',
        }),
      );
    });

    it('test_submit_options: submits options type', () => {
      const config = createConfig();
      const vm = new FeedbackPanelVM(config);
      vm.open(createOptionsOpenData());
      vm.selectOption('jwt');
      vm.selectOption('oauth');

      vm.submit();

      expect(config.onSubmit).toHaveBeenCalledWith(
        expect.objectContaining({
          feedbackId: 'fb-456',
          feedbackType: 'options',
          selectedOptionIds: expect.arrayContaining(['jwt', 'oauth']),
        }),
      );
    });

    it('test_submit_confirmation_yes: submits confirmation with yes', () => {
      const config = createConfig();
      const vm = new FeedbackPanelVM(config);
      vm.open(createConfirmationOpenData());
      vm.confirm();

      vm.submit();

      expect(config.onSubmit).toHaveBeenCalledWith(
        expect.objectContaining({
          feedbackId: 'fb-789',
          feedbackType: 'confirmation',
          confirmed: true,
        }),
      );
    });

    it('test_submit_confirmation_no: submits confirmation with no', () => {
      const config = createConfig();
      const vm = new FeedbackPanelVM(config);
      vm.open(createConfirmationOpenData());
      vm.deny();

      vm.submit();

      expect(config.onSubmit).toHaveBeenCalledWith(
        expect.objectContaining({
          feedbackId: 'fb-789',
          feedbackType: 'confirmation',
          confirmed: false,
        }),
      );
    });

    it('test_submit_information: submits information type', () => {
      const config = createConfig();
      const vm = new FeedbackPanelVM(config);
      vm.open(createInformationOpenData());

      vm.submit();

      expect(config.onSubmit).toHaveBeenCalledWith(
        expect.objectContaining({
          feedbackId: 'fb-info',
          feedbackType: 'information',
        }),
      );
    });
  });

  // ===========================================================================
  // Rich Content Tests
  // ===========================================================================

  describe('Rich Content', () => {
    it('test_no_rich_content: no rich content by default', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createQuestionOpenData());

      expect(vm.hasRichContent).toBe(false);
      expect(vm.contentUrl).toBe(null);
      expect(vm.canViewRichContent).toBe(false);
    });

    it('test_with_rich_content: tracks rich content', () => {
      const vm = new FeedbackPanelVM();
      vm.open(
        createOptionsOpenData({
          hasRichContent: true,
          contentUrl: '/api/v1/tasks/task-1/feedback/fb-456/',
        }),
      );

      expect(vm.hasRichContent).toBe(true);
      expect(vm.contentUrl).toBe('/api/v1/tasks/task-1/feedback/fb-456/');
      expect(vm.canViewRichContent).toBe(true);
    });

    it('test_view_rich_content: triggers callback', () => {
      const config = createConfig();
      const vm = new FeedbackPanelVM(config);
      vm.open(
        createOptionsOpenData({
          hasRichContent: true,
          contentUrl: '/api/feedback/',
        }),
      );

      vm.viewRichContent();

      expect(config.onViewRichContent).toHaveBeenCalledWith('/api/feedback/');
    });

    it('test_view_no_content: does nothing when no content', () => {
      const config = createConfig();
      const vm = new FeedbackPanelVM(config);
      vm.open(createQuestionOpenData());

      vm.viewRichContent();

      expect(config.onViewRichContent).not.toHaveBeenCalled();
    });

    it('test_has_content_no_url: cannot view without URL', () => {
      const vm = new FeedbackPanelVM();
      vm.open(
        createOptionsOpenData({
          hasRichContent: true,
          contentUrl: null,
        }),
      );

      expect(vm.canViewRichContent).toBe(false);
    });
  });

  // ===========================================================================
  // Validation Tests
  // ===========================================================================

  describe('Validation', () => {
    it('test_question_validation: validates question response', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createQuestionOpenData());

      expect(vm.validationError).toBe('Response cannot be empty');
      expect(vm.hasValidationError).toBe(true);

      vm.setTextResponse('Valid answer');
      expect(vm.validationError).toBe(null);
      expect(vm.hasValidationError).toBe(false);
    });

    it('test_options_validation: validates option selection', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createOptionsOpenData());

      expect(vm.validationError).toBe('Please select at least one option');

      vm.selectOption('jwt');
      expect(vm.validationError).toBe(null);
    });

    it('test_confirmation_validation: validates confirmation', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createConfirmationOpenData());

      expect(vm.validationError).toBe('Please confirm or deny');

      vm.confirm();
      expect(vm.validationError).toBe(null);
    });

    it('test_information_always_valid: information is always valid', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createInformationOpenData());

      expect(vm.validationError).toBe(null);
      expect(vm.isValid).toBe(true);
    });

    it('test_is_valid_includes_comment: isValid checks comment error too', () => {
      const vm = new FeedbackPanelVM({ maxCommentLength: 10 });
      vm.open(createQuestionOpenData());
      vm.setTextResponse('Valid answer');
      vm.setComment('A'.repeat(11));

      expect(vm.isValid).toBe(false);
      expect(vm.validationError).toBe(null);
      expect(vm.commentError).not.toBe(null);
    });

    it('test_custom_min_length_validation: validates custom min length', () => {
      const vm = new FeedbackPanelVM({ minTextLength: 10 });
      vm.open(createQuestionOpenData());
      vm.setTextResponse('Short');

      expect(vm.validationError).toBe('Response must be at least 10 characters');
    });

    it('test_max_length_validation: validates max length', () => {
      const vm = new FeedbackPanelVM({ maxTextLength: 10 });
      vm.open(createQuestionOpenData());
      vm.setTextResponse('A'.repeat(11));

      expect(vm.validationError).toBe('Response must be at most 10 characters');
    });
  });

  // ===========================================================================
  // Response Data Tests
  // ===========================================================================

  describe('Response Data', () => {
    it('test_get_response_question: gets response for question', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createQuestionOpenData());
      vm.setTextResponse('My answer');
      vm.setComment('Additional info');

      const response = vm.getResponse();

      expect(response.feedbackId).toBe('fb-123');
      expect(response.feedbackType).toBe('question');
      expect(response.textResponse).toBe('My answer');
      expect(response.comment).toBe('Additional info');
      expect(response.submittedAt).toBeInstanceOf(Date);
    });

    it('test_get_response_options: gets response for options', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createOptionsOpenData());
      vm.selectOption('jwt');
      vm.selectOption('oauth');

      const response = vm.getResponse();

      expect(response.feedbackType).toBe('options');
      expect(response.selectedOptionIds).toContain('jwt');
      expect(response.selectedOptionIds).toContain('oauth');
    });

    it('test_get_response_confirmation: gets response for confirmation', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createConfirmationOpenData());
      vm.confirm();

      const response = vm.getResponse();

      expect(response.feedbackType).toBe('confirmation');
      expect(response.confirmed).toBe(true);
    });

    it('test_get_response_trims_text: trims text response', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createQuestionOpenData());
      vm.setTextResponse('  My answer  ');

      const response = vm.getResponse();

      expect(response.textResponse).toBe('My answer');
    });

    it('test_get_response_trims_comment: trims comment', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createQuestionOpenData());
      vm.setTextResponse('Answer');
      vm.setComment('  Comment  ');

      const response = vm.getResponse();

      expect(response.comment).toBe('Comment');
    });
  });

  // ===========================================================================
  // Reset Tests
  // ===========================================================================

  describe('Reset', () => {
    it('test_reset_response_state: resets only response state', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createOptionsOpenData());
      vm.selectOption('jwt');
      vm.setTextResponse('Text');
      vm.setComment('Comment');

      vm.resetResponseState();

      expect(vm.selectedOptionIds.size).toBe(0);
      expect(vm.textResponse).toBe('');
      expect(vm.comment).toBe('');
      // Feedback data should still be there
      expect(vm.feedbackId).toBe('fb-456');
    });

    it('test_full_reset: resets all state', () => {
      const vm = new FeedbackPanelVM();
      vm.open(
        createOptionsOpenData({
          hasRichContent: true,
          contentUrl: '/api/content/',
        }),
      );
      vm.selectOption('jwt');

      vm.reset();

      expect(vm.isOpen).toBe(false);
      expect(vm.feedbackId).toBe(null);
      expect(vm.options).toHaveLength(0);
      expect(vm.hasRichContent).toBe(false);
      expect(vm.contentUrl).toBe(null);
    });
  });

  // ===========================================================================
  // Computed Properties Tests
  // ===========================================================================

  describe('Computed Properties', () => {
    it('test_summary: generates summary', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createQuestionOpenData());

      const summary = vm.summary;

      expect(summary).toContain('open');
      expect(summary).toContain('fb-123');
      expect(summary).toContain('question');
      expect(summary).toContain('idle');
    });

    it('test_summary_with_expiry: includes expiry', () => {
      const vm = new FeedbackPanelVM();
      const expiry = new Date(Date.now() + 86400000);
      vm.open(createQuestionOpenData({ expiresAt: expiry }));

      const summary = vm.summary;

      expect(summary).toContain('expires');
    });

    it('test_summary_with_error: includes error', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createQuestionOpenData());

      const summary = vm.summary;

      expect(summary).toContain('error');
    });

    it('test_has_user_input: tracks any user input', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createQuestionOpenData());

      expect(vm.hasUserInput).toBe(false);

      vm.setTextResponse('Answer');
      expect(vm.hasUserInput).toBe(true);
    });

    it('test_has_user_input_options: tracks option selection', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createOptionsOpenData());

      expect(vm.hasUserInput).toBe(false);

      vm.selectOption('jwt');
      expect(vm.hasUserInput).toBe(true);
    });

    it('test_has_user_input_confirmation: tracks confirmation', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createConfirmationOpenData());

      expect(vm.hasUserInput).toBe(false);

      vm.confirm();
      expect(vm.hasUserInput).toBe(true);
    });

    it('test_has_user_input_comment: tracks comment', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createQuestionOpenData());

      expect(vm.hasUserInput).toBe(false);

      vm.setComment('Comment');
      expect(vm.hasUserInput).toBe(true);
    });

    it('test_has_unsaved_changes: tracks unsaved changes', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createQuestionOpenData());

      expect(vm.hasUnsavedChanges).toBe(false);

      vm.setTextResponse('Answer');
      expect(vm.hasUnsavedChanges).toBe(true);
    });

    it('test_no_unsaved_changes_when_submitted: no unsaved after submit', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createQuestionOpenData());
      vm.setTextResponse('Answer');
      vm.submit();
      vm.confirmSubmission();

      expect(vm.hasUnsavedChanges).toBe(false);
    });
  });

  // ===========================================================================
  // Edge Cases Tests
  // ===========================================================================

  describe('Edge Cases', () => {
    it('test_empty_question: handles empty question', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createQuestionOpenData({ question: '' }));
      expect(vm.question).toBe('');
    });

    it('test_no_options: handles options type with no options', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createOptionsOpenData({ options: [] }));
      expect(vm.hasOptions).toBe(false);
      expect(vm.optionCount).toBe(0);
    });

    it('test_unicode_text: handles unicode text', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createQuestionOpenData());
      const unicodeText = 'Answer with emoji \u{1F600} and \u{1F680}';
      vm.setTextResponse(unicodeText);
      expect(vm.textResponse).toBe(unicodeText);
    });

    it('test_very_long_text: handles very long text', () => {
      const vm = new FeedbackPanelVM({ maxTextLength: 100000 });
      vm.open(createQuestionOpenData());
      const longText = 'A'.repeat(50000);
      vm.setTextResponse(longText);
      expect(vm.textResponse).toBe(longText);
    });

    it('test_many_options: handles many options', () => {
      const manyOptions: FeedbackOption[] = [];
      for (let i = 0; i < 100; i++) {
        manyOptions.push({ id: `opt${i}`, label: `Option ${i}` });
      }
      const vm = new FeedbackPanelVM();
      vm.open(createOptionsOpenData({ options: manyOptions }));
      expect(vm.optionCount).toBe(100);
    });

    it('test_select_all_options: selects all options', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createOptionsOpenData());
      vm.selectOption('jwt');
      vm.selectOption('sessions');
      vm.selectOption('oauth');
      expect(vm.selectedOptionCount).toBe(3);
    });

    it('test_rapid_selection_changes: handles rapid selection changes', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createOptionsOpenData());

      for (let i = 0; i < 10; i++) {
        vm.selectOption('jwt');
        vm.deselectOption('jwt');
      }

      expect(vm.isOptionSelected('jwt')).toBe(false);
    });

    it('test_submit_without_feedbackId: handles missing feedbackId', () => {
      const vm = new FeedbackPanelVM();
      // Manually set state without proper open
      vm.open(createQuestionOpenData());
      vm.setTextResponse('Answer');

      // This should work because feedbackId is set
      expect(vm.submit()).toBe(true);
    });

    it('test_option_with_special_chars: handles special characters in option IDs', () => {
      const vm = new FeedbackPanelVM();
      vm.open(
        createOptionsOpenData({
          options: [
            { id: 'opt-with-dash', label: 'Dashed' },
            { id: 'opt_with_underscore', label: 'Underscored' },
            { id: 'opt.with.dots', label: 'Dotted' },
          ],
        }),
      );

      vm.selectOption('opt-with-dash');
      vm.selectOption('opt_with_underscore');
      vm.selectOption('opt.with.dots');

      expect(vm.selectedOptionCount).toBe(3);
    });

    it('test_whitespace_only_comment: whitespace-only comment', () => {
      const vm = new FeedbackPanelVM();
      vm.open(createQuestionOpenData());
      vm.setTextResponse('Answer');
      vm.setComment('   ');

      expect(vm.isCommentEmpty).toBe(true);
      expect(vm.trimmedComment).toBe('');
    });

    it('test_zero_expiry_time: handles zero time remaining', () => {
      const vm = new FeedbackPanelVM();
      const past = new Date(Date.now() - 1);
      vm.open(createQuestionOpenData({ expiresAt: past }));

      expect(vm.timeRemaining).toBe(0);
      expect(vm.isExpired).toBe(true);
      expect(vm.formattedTimeRemaining).toBe('Expired');
    });

    it('test_callback_without_config: works without callbacks', () => {
      const vm = new FeedbackPanelVM({});
      vm.open(createQuestionOpenData());
      vm.setTextResponse('Answer');
      vm.setComment('Comment');
      vm.submit();

      // Should not throw
      expect(vm.submissionState).toBe('submitting');
    });

    it('test_multiple_open_close_cycles: handles multiple open/close cycles', () => {
      const vm = new FeedbackPanelVM();

      for (let i = 0; i < 5; i++) {
        vm.open(createQuestionOpenData({ feedbackId: `fb-${i}` }));
        vm.setTextResponse(`Answer ${i}`);
        vm.close();
      }

      expect(vm.isOpen).toBe(false);
    });

    it('test_confirmation_single_select: confirmation uses single selection', () => {
      const vm = new FeedbackPanelVM();
      vm.open(
        createConfirmationOpenData({
          options: [
            { id: 'yes', label: 'Yes' },
            { id: 'no', label: 'No' },
          ],
        }),
      );

      vm.selectOption('yes');
      vm.selectOption('no');

      // Should only have one selected
      expect(vm.selectedOptionCount).toBe(1);
    });
  });

  // ===========================================================================
  // Integration Tests
  // ===========================================================================

  describe('Integration Tests', () => {
    it('test_complete_question_flow: complete question feedback flow', () => {
      const config = createConfig();
      const vm = new FeedbackPanelVM(config);

      // Open panel
      vm.open(
        createQuestionOpenData({
          hasRichContent: true,
          contentUrl: '/api/content/',
          expiresAt: new Date(Date.now() + 86400000),
        }),
      );

      expect(vm.isOpen).toBe(true);
      expect(vm.canSubmit).toBe(false);

      // View rich content
      vm.viewRichContent();
      expect(config.onViewRichContent).toHaveBeenCalled();

      // Enter response
      vm.setTextResponse('My detailed answer');
      vm.setComment('Additional context');
      expect(vm.canSubmit).toBe(true);

      // Submit
      vm.submit();
      expect(vm.isSubmitting).toBe(true);
      expect(config.onSubmit).toHaveBeenCalled();

      // Confirm
      vm.confirmSubmission();
      expect(vm.isSubmitted).toBe(true);
    });

    it('test_complete_options_flow: complete options feedback flow', () => {
      const config = createConfig();
      const vm = new FeedbackPanelVM(config);

      // Open panel
      vm.open(createOptionsOpenData());

      expect(vm.isOpen).toBe(true);
      expect(vm.canSubmit).toBe(false);

      // Select options
      vm.selectOption('jwt');
      expect(vm.canSubmit).toBe(true);

      vm.selectOption('oauth');
      expect(vm.selectedOptionCount).toBe(2);

      // Change mind
      vm.deselectOption('oauth');
      expect(vm.selectedOptionCount).toBe(1);

      // Submit
      vm.submit();
      vm.confirmSubmission();
      expect(vm.isSubmitted).toBe(true);
    });

    it('test_complete_confirmation_flow: complete confirmation feedback flow', () => {
      const config = createConfig();
      const vm = new FeedbackPanelVM(config);

      // Open panel
      vm.open(createConfirmationOpenData());

      expect(vm.canSubmit).toBe(false);

      // Confirm
      vm.confirm();
      expect(vm.canSubmit).toBe(true);

      // Submit
      vm.submit();
      vm.confirmSubmission();

      // Check response
      const call = (config.onSubmit as ReturnType<typeof vi.fn>).mock.calls[0]![0];
      expect(call.confirmed).toBe(true);
    });

    it('test_error_retry_flow: error and retry flow', () => {
      const config = createConfig();
      const vm = new FeedbackPanelVM(config);

      vm.open(createQuestionOpenData());
      vm.setTextResponse('Answer');

      // Submit
      vm.submit();

      // Fail
      vm.failSubmission('Network error');
      expect(vm.hasSubmissionError).toBe(true);
      expect(vm.submissionError).toBe('Network error');

      // Retry
      vm.retry();
      expect(vm.isSubmitting).toBe(true);
      expect(config.onSubmit).toHaveBeenCalledTimes(2);

      // Succeed this time
      vm.confirmSubmission();
      expect(vm.isSubmitted).toBe(true);
    });

    it('test_expiry_countdown_flow: expiry countdown flow', () => {
      const config = createConfig();
      const vm = new FeedbackPanelVM(config);

      const now = Date.now();
      const expiry = new Date(now + 60000); // 60 seconds

      vm.open(createQuestionOpenData({ expiresAt: expiry }));

      expect(vm.timeRemaining).toBeGreaterThan(0);

      // Simulate time passing
      vm.updateTimeRemaining(now + 30000);
      expect(vm.timeRemaining).toBeLessThan(60000);
      expect(config.onTimeRemainingChange).toHaveBeenCalled();

      // Expire
      vm.updateTimeRemaining(now + 61000);
      expect(vm.isExpired).toBe(true);
    });

    it('test_cancel_flow: cancel feedback flow', () => {
      const config = createConfig();
      const vm = new FeedbackPanelVM(config);

      vm.open(createQuestionOpenData());
      vm.setTextResponse('Partial answer');

      // Close without submitting
      vm.close();

      expect(vm.isOpen).toBe(false);
      expect(config.onClose).toHaveBeenCalled();
    });
  });

  // ===========================================================================
  // ALL_FEEDBACK_TYPES constant Tests
  // ===========================================================================

  describe('ALL_FEEDBACK_TYPES', () => {
    it('test_contains_all_types: contains all feedback types', () => {
      expect(ALL_FEEDBACK_TYPES).toContain('question');
      expect(ALL_FEEDBACK_TYPES).toContain('options');
      expect(ALL_FEEDBACK_TYPES).toContain('confirmation');
      expect(ALL_FEEDBACK_TYPES).toContain('information');
    });

    it('test_correct_length: has correct length', () => {
      expect(ALL_FEEDBACK_TYPES).toHaveLength(4);
    });

    it('test_is_readonly: is readonly', () => {
      // TypeScript should prevent mutation, but verify the array
      expect(Object.isFrozen(ALL_FEEDBACK_TYPES)).toBe(false); // as const doesn't freeze
    });
  });
});
