/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feedback Queue ViewModel Tests
 *
 * Comprehensive test suite for the feedback queue ViewModel covering:
 * - Queue population from API (addRequest, setRequests)
 * - Item addition/removal
 * - Sorting by expiry (urgent first)
 * - Expand/collapse state
 * - Badge count updates (totalCount)
 * - Opening specific requests
 * - Time remaining updates
 * - Empty queue handling
 * - Multiple tasks with feedback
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
  FeedbackQueueVM,
  type FeedbackQueueConfig,
  type FeedbackQueueItem,
  type FeedbackQueueAddData,
  type FeedbackType,
  // Helper functions
  ALL_FEEDBACK_TYPES,
  ALL_URGENCY_LEVELS,
  isValidFeedbackType,
  calculateTimeRemaining,
  formatTimeRemaining,
  getUrgencyLevel,
  isFeedbackExpired,
  truncateText,
  cloneFeedbackQueueItem,
  compareByExpiry,
  validateFeedbackQueueAddData,
  countByType,
  countByUrgency,
  countByTask,
  filterByTask,
  filterByType,
  filterByUrgency,
  findItemById,
  itemExists,
  getMostUrgent,
  getFirstExpired,
  getExpiredItems,
  getUniqueTaskIds,
} from '../feedback-queue-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

/**
 * Creates a basic feedback queue config with optional overrides.
 */
function createConfig(overrides?: Partial<FeedbackQueueConfig>): FeedbackQueueConfig {
  return {
    onOpenRequest: vi.fn(),
    onToggle: vi.fn(),
    onRequestAdded: vi.fn(),
    onRequestRemoved: vi.fn(),
    onTimeRemainingUpdate: vi.fn(),
    ...overrides,
  };
}

/**
 * Creates a basic feedback queue add data.
 */
function createAddData(overrides?: Partial<FeedbackQueueAddData>): FeedbackQueueAddData {
  return {
    id: 'fb-123',
    taskId: 'task-1',
    taskName: 'Implement authentication',
    question: 'Which authentication method should we use?',
    type: 'options',
    ...overrides,
  };
}

/**
 * Creates a feedback queue item.
 */
function createItem(overrides?: Partial<FeedbackQueueItem>): FeedbackQueueItem {
  return {
    id: 'fb-123',
    taskId: 'task-1',
    taskName: 'Implement authentication',
    question: 'Which authentication method should we use?',
    type: 'options',
    expiresAt: null,
    timeRemaining: -1,
    ...overrides,
  };
}

/**
 * Creates multiple requests for testing.
 */
function createMultipleRequests(): FeedbackQueueAddData[] {
  const now = Date.now();
  return [
    {
      id: 'fb-1',
      taskId: 'task-1',
      taskName: 'Implement auth',
      question: 'Which auth method?',
      type: 'options',
      expiresAt: new Date(now + 24 * 60 * 60 * 1000), // 24h
    },
    {
      id: 'fb-2',
      taskId: 'task-1',
      taskName: 'Implement auth',
      question: 'Database schema approval?',
      type: 'confirmation',
      expiresAt: new Date(now + 48 * 60 * 60 * 1000), // 48h
    },
    {
      id: 'fb-3',
      taskId: 'task-2',
      taskName: 'UI redesign',
      question: 'UI layout preference?',
      type: 'options',
      expiresAt: new Date(now + 72 * 60 * 60 * 1000), // 72h
    },
    {
      id: 'fb-4',
      taskId: 'task-2',
      taskName: 'UI redesign',
      question: 'Color scheme info',
      type: 'information',
      // No expiry
    },
  ];
}

// =============================================================================
// Tests
// =============================================================================

describe('Feedback Queue ViewModel Tests', () => {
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
      expect(isValidFeedbackType('OPTIONS')).toBe(false);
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
      const expiry = new Date(now + 60000);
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
      expect(formatTimeRemaining(3600000)).toBe('1h');
    });

    it('test_hours: formats multiple hours', () => {
      expect(formatTimeRemaining(7200000)).toBe('2h');
    });

    it('test_one_day: formats one day', () => {
      expect(formatTimeRemaining(86400000)).toBe('1d');
    });

    it('test_days: formats multiple days', () => {
      expect(formatTimeRemaining(172800000)).toBe('2d');
    });

    it('test_sub_second: sub-second shows 0s', () => {
      expect(formatTimeRemaining(500)).toBe('0s');
    });
  });

  describe('getUrgencyLevel', () => {
    it('test_no_expiry: returns none for -1', () => {
      expect(getUrgencyLevel(-1)).toBe('none');
    });

    it('test_expired: returns expired for 0', () => {
      expect(getUrgencyLevel(0)).toBe('expired');
    });

    it('test_critical: returns critical for < 1 hour', () => {
      expect(getUrgencyLevel(30 * 60 * 1000)).toBe('critical'); // 30 min
    });

    it('test_urgent: returns urgent for < 24 hours', () => {
      expect(getUrgencyLevel(12 * 60 * 60 * 1000)).toBe('urgent'); // 12 hours
    });

    it('test_normal: returns normal for >= 24 hours', () => {
      expect(getUrgencyLevel(48 * 60 * 60 * 1000)).toBe('normal'); // 48 hours
    });

    it('test_boundary_critical: 59 minutes is critical', () => {
      expect(getUrgencyLevel(59 * 60 * 1000)).toBe('critical');
    });

    it('test_boundary_urgent: 1 hour is urgent', () => {
      expect(getUrgencyLevel(60 * 60 * 1000)).toBe('urgent');
    });

    it('test_boundary_normal: 24 hours is normal', () => {
      expect(getUrgencyLevel(24 * 60 * 60 * 1000)).toBe('normal');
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

  describe('truncateText', () => {
    it('test_short_text: returns unchanged when under limit', () => {
      expect(truncateText('Hello', 10)).toBe('Hello');
    });

    it('test_exact_length: returns unchanged when exactly at limit', () => {
      expect(truncateText('Hello', 5)).toBe('Hello');
    });

    it('test_long_text: truncates with ellipsis', () => {
      expect(truncateText('Hello World', 8)).toBe('Hello...');
    });

    it('test_empty_text: handles empty string', () => {
      expect(truncateText('', 10)).toBe('');
    });

    it('test_one_char_limit: handles very small limit', () => {
      expect(truncateText('Hello', 4)).toBe('H...');
    });
  });

  describe('cloneFeedbackQueueItem', () => {
    it('test_clone_creates_copy: creates a copy with same values', () => {
      const original = createItem();
      const clone = cloneFeedbackQueueItem(original);

      expect(clone.id).toBe(original.id);
      expect(clone.taskId).toBe(original.taskId);
      expect(clone.question).toBe(original.question);
      expect(clone).not.toBe(original);
    });

    it('test_clone_with_expiry: clones expiry date', () => {
      const original = createItem({ expiresAt: new Date(2024, 1, 1) });
      const clone = cloneFeedbackQueueItem(original);

      expect(clone.expiresAt).not.toBe(original.expiresAt);
      expect(clone.expiresAt?.getTime()).toBe(original.expiresAt?.getTime());
    });

    it('test_clone_is_independent: mutation of clone does not affect original', () => {
      const original = createItem();
      const clone = cloneFeedbackQueueItem(original);

      clone.question = 'Modified';
      expect(original.question).toBe('Which authentication method should we use?');
    });
  });

  describe('compareByExpiry', () => {
    it('test_both_no_expiry: maintains order when both have no expiry', () => {
      const a = createItem({ timeRemaining: -1 });
      const b = createItem({ timeRemaining: -1 });
      expect(compareByExpiry(a, b)).toBe(0);
    });

    it('test_first_no_expiry: item without expiry goes last', () => {
      const a = createItem({ timeRemaining: -1 });
      const b = createItem({ timeRemaining: 1000 });
      expect(compareByExpiry(a, b)).toBeGreaterThan(0);
    });

    it('test_second_no_expiry: item without expiry goes last', () => {
      const a = createItem({ timeRemaining: 1000 });
      const b = createItem({ timeRemaining: -1 });
      expect(compareByExpiry(a, b)).toBeLessThan(0);
    });

    it('test_both_with_expiry_ascending: lower time remaining comes first', () => {
      const a = createItem({ timeRemaining: 1000 });
      const b = createItem({ timeRemaining: 2000 });
      expect(compareByExpiry(a, b)).toBeLessThan(0);
    });

    it('test_both_with_expiry_descending: higher time remaining comes last', () => {
      const a = createItem({ timeRemaining: 2000 });
      const b = createItem({ timeRemaining: 1000 });
      expect(compareByExpiry(a, b)).toBeGreaterThan(0);
    });

    it('test_equal_time_remaining: equal times maintain order', () => {
      const a = createItem({ timeRemaining: 1000 });
      const b = createItem({ timeRemaining: 1000 });
      expect(compareByExpiry(a, b)).toBe(0);
    });

    it('test_expired_first: expired items (0) come before others', () => {
      const a = createItem({ timeRemaining: 0 });
      const b = createItem({ timeRemaining: 1000 });
      expect(compareByExpiry(a, b)).toBeLessThan(0);
    });
  });

  describe('validateFeedbackQueueAddData', () => {
    it('test_valid_data: valid data has no errors', () => {
      const data = createAddData();
      expect(validateFeedbackQueueAddData(data)).toEqual([]);
    });

    it('test_empty_id: empty ID is invalid', () => {
      const data = createAddData({ id: '' });
      expect(validateFeedbackQueueAddData(data)).toContain('Feedback ID is required');
    });

    it('test_whitespace_id: whitespace ID is invalid', () => {
      const data = createAddData({ id: '   ' });
      expect(validateFeedbackQueueAddData(data)).toContain('Feedback ID is required');
    });

    it('test_empty_task_id: empty task ID is invalid', () => {
      const data = createAddData({ taskId: '' });
      expect(validateFeedbackQueueAddData(data)).toContain('Task ID is required');
    });

    it('test_empty_task_name: empty task name is invalid', () => {
      const data = createAddData({ taskName: '' });
      expect(validateFeedbackQueueAddData(data)).toContain('Task name is required');
    });

    it('test_empty_question: empty question is invalid', () => {
      const data = createAddData({ question: '' });
      expect(validateFeedbackQueueAddData(data)).toContain('Question is required');
    });

    it('test_invalid_type: invalid type is rejected', () => {
      const data = createAddData({ type: 'invalid' as FeedbackType });
      expect(validateFeedbackQueueAddData(data).some((e) => e.includes('Invalid feedback type'))).toBe(true);
    });

    it('test_multiple_errors: multiple errors are collected', () => {
      const data = { id: '', taskId: '', taskName: '', question: '', type: 'options' as FeedbackType };
      const errors = validateFeedbackQueueAddData(data);
      expect(errors.length).toBeGreaterThan(1);
    });
  });

  describe('countByType', () => {
    it('test_empty_list: returns zeros for empty list', () => {
      const counts = countByType([]);
      expect(counts.get('question')).toBe(0);
      expect(counts.get('options')).toBe(0);
      expect(counts.get('confirmation')).toBe(0);
      expect(counts.get('information')).toBe(0);
    });

    it('test_single_type: counts single type', () => {
      const items = [
        createItem({ type: 'options' }),
        createItem({ type: 'options' }),
      ];
      const counts = countByType(items);
      expect(counts.get('options')).toBe(2);
      expect(counts.get('question')).toBe(0);
    });

    it('test_mixed_types: counts mixed types', () => {
      const items = [
        createItem({ type: 'options' }),
        createItem({ type: 'question' }),
        createItem({ type: 'options' }),
        createItem({ type: 'confirmation' }),
      ];
      const counts = countByType(items);
      expect(counts.get('options')).toBe(2);
      expect(counts.get('question')).toBe(1);
      expect(counts.get('confirmation')).toBe(1);
      expect(counts.get('information')).toBe(0);
    });
  });

  describe('countByUrgency', () => {
    it('test_empty_list: returns zeros for empty list', () => {
      const counts = countByUrgency([]);
      for (const urgency of ALL_URGENCY_LEVELS) {
        expect(counts.get(urgency)).toBe(0);
      }
    });

    it('test_mixed_urgencies: counts different urgencies', () => {
      const items = [
        createItem({ timeRemaining: -1 }), // none
        createItem({ timeRemaining: 0 }), // expired
        createItem({ timeRemaining: 30 * 60 * 1000 }), // critical (30 min)
        createItem({ timeRemaining: 12 * 60 * 60 * 1000 }), // urgent (12 hours)
        createItem({ timeRemaining: 48 * 60 * 60 * 1000 }), // normal (48 hours)
      ];
      const counts = countByUrgency(items);
      expect(counts.get('none')).toBe(1);
      expect(counts.get('expired')).toBe(1);
      expect(counts.get('critical')).toBe(1);
      expect(counts.get('urgent')).toBe(1);
      expect(counts.get('normal')).toBe(1);
    });
  });

  describe('countByTask', () => {
    it('test_empty_list: returns empty map for empty list', () => {
      const counts = countByTask([]);
      expect(counts.size).toBe(0);
    });

    it('test_single_task: counts single task', () => {
      const items = [
        createItem({ taskId: 'task-1' }),
        createItem({ taskId: 'task-1' }),
      ];
      const counts = countByTask(items);
      expect(counts.get('task-1')).toBe(2);
    });

    it('test_multiple_tasks: counts multiple tasks', () => {
      const items = [
        createItem({ taskId: 'task-1' }),
        createItem({ taskId: 'task-2' }),
        createItem({ taskId: 'task-1' }),
      ];
      const counts = countByTask(items);
      expect(counts.get('task-1')).toBe(2);
      expect(counts.get('task-2')).toBe(1);
    });
  });

  describe('filterByTask', () => {
    it('test_empty_list: returns empty for empty list', () => {
      expect(filterByTask([], 'task-1')).toEqual([]);
    });

    it('test_filters_by_task: filters items by task ID', () => {
      const items = [
        createItem({ id: 'fb-1', taskId: 'task-1' }),
        createItem({ id: 'fb-2', taskId: 'task-2' }),
        createItem({ id: 'fb-3', taskId: 'task-1' }),
      ];
      const filtered = filterByTask(items, 'task-1');
      expect(filtered).toHaveLength(2);
      expect(filtered[0].id).toBe('fb-1');
      expect(filtered[1].id).toBe('fb-3');
    });

    it('test_no_match: returns empty when no match', () => {
      const items = [createItem({ taskId: 'task-1' })];
      expect(filterByTask(items, 'task-99')).toEqual([]);
    });
  });

  describe('filterByType', () => {
    it('test_filters_by_type: filters items by type', () => {
      const items = [
        createItem({ id: 'fb-1', type: 'options' }),
        createItem({ id: 'fb-2', type: 'question' }),
        createItem({ id: 'fb-3', type: 'options' }),
      ];
      const filtered = filterByType(items, 'options');
      expect(filtered).toHaveLength(2);
    });
  });

  describe('filterByUrgency', () => {
    it('test_filters_by_urgency: filters items by urgency', () => {
      const items = [
        createItem({ id: 'fb-1', timeRemaining: 0 }), // expired
        createItem({ id: 'fb-2', timeRemaining: 30 * 60 * 1000 }), // critical
        createItem({ id: 'fb-3', timeRemaining: -1 }), // none
      ];
      const filtered = filterByUrgency(items, 'expired');
      expect(filtered).toHaveLength(1);
      expect(filtered[0].id).toBe('fb-1');
    });
  });

  describe('findItemById', () => {
    it('test_find_existing: finds existing item', () => {
      const items = [
        createItem({ id: 'fb-1' }),
        createItem({ id: 'fb-2' }),
      ];
      const found = findItemById(items, 'fb-2');
      expect(found?.id).toBe('fb-2');
    });

    it('test_not_found: returns undefined when not found', () => {
      const items = [createItem({ id: 'fb-1' })];
      expect(findItemById(items, 'fb-99')).toBeUndefined();
    });

    it('test_empty_list: returns undefined for empty list', () => {
      expect(findItemById([], 'fb-1')).toBeUndefined();
    });
  });

  describe('itemExists', () => {
    it('test_exists: returns true for existing item', () => {
      const items = [createItem({ id: 'fb-1' })];
      expect(itemExists(items, 'fb-1')).toBe(true);
    });

    it('test_not_exists: returns false for nonexistent', () => {
      const items = [createItem({ id: 'fb-1' })];
      expect(itemExists(items, 'fb-99')).toBe(false);
    });
  });

  describe('getMostUrgent', () => {
    it('test_empty_list: returns undefined for empty list', () => {
      expect(getMostUrgent([])).toBeUndefined();
    });

    it('test_single_item: returns single item', () => {
      const items = [createItem({ id: 'fb-1' })];
      expect(getMostUrgent(items)?.id).toBe('fb-1');
    });

    it('test_returns_most_urgent: returns item with lowest time remaining', () => {
      const items = [
        createItem({ id: 'fb-1', timeRemaining: 2000 }),
        createItem({ id: 'fb-2', timeRemaining: 1000 }),
        createItem({ id: 'fb-3', timeRemaining: 3000 }),
      ];
      expect(getMostUrgent(items)?.id).toBe('fb-2');
    });

    it('test_expired_is_most_urgent: expired item is returned first', () => {
      const items = [
        createItem({ id: 'fb-1', timeRemaining: 1000 }),
        createItem({ id: 'fb-2', timeRemaining: 0 }),
      ];
      expect(getMostUrgent(items)?.id).toBe('fb-2');
    });
  });

  describe('getFirstExpired', () => {
    it('test_no_expired: returns undefined when none expired', () => {
      const items = [createItem({ timeRemaining: 1000 })];
      expect(getFirstExpired(items)).toBeUndefined();
    });

    it('test_has_expired: returns first expired', () => {
      const items = [
        createItem({ id: 'fb-1', timeRemaining: 1000 }),
        createItem({ id: 'fb-2', timeRemaining: 0 }),
      ];
      expect(getFirstExpired(items)?.id).toBe('fb-2');
    });
  });

  describe('getExpiredItems', () => {
    it('test_no_expired: returns empty when none expired', () => {
      const items = [createItem({ timeRemaining: 1000 })];
      expect(getExpiredItems(items)).toEqual([]);
    });

    it('test_has_expired: returns all expired', () => {
      const items = [
        createItem({ id: 'fb-1', timeRemaining: 1000 }),
        createItem({ id: 'fb-2', timeRemaining: 0 }),
        createItem({ id: 'fb-3', timeRemaining: 0 }),
      ];
      const expired = getExpiredItems(items);
      expect(expired).toHaveLength(2);
    });
  });

  describe('getUniqueTaskIds', () => {
    it('test_empty_list: returns empty set for empty list', () => {
      expect(getUniqueTaskIds([])).toEqual(new Set());
    });

    it('test_unique_tasks: returns unique task IDs', () => {
      const items = [
        createItem({ taskId: 'task-1' }),
        createItem({ taskId: 'task-2' }),
        createItem({ taskId: 'task-1' }),
      ];
      const taskIds = getUniqueTaskIds(items);
      expect(taskIds.size).toBe(2);
      expect(taskIds.has('task-1')).toBe(true);
      expect(taskIds.has('task-2')).toBe(true);
    });
  });

  // ===========================================================================
  // Basic Instantiation Tests
  // ===========================================================================

  describe('Instantiation', () => {
    it('test_create_default: creates with default config', () => {
      const vm = new FeedbackQueueVM();
      expect(vm.totalCount).toBe(0);
      expect(vm.isExpanded).toBe(false);
      expect(vm.isEmpty).toBe(true);
    });

    it('test_create_with_config: creates with provided config', () => {
      const config = createConfig();
      const vm = new FeedbackQueueVM(config);
      expect(vm.totalCount).toBe(0);
    });

    it('test_create_with_initial_requests: creates with initial requests', () => {
      const vm = new FeedbackQueueVM({
        requests: createMultipleRequests(),
      });
      expect(vm.totalCount).toBe(4);
    });

    it('test_create_expanded: creates expanded', () => {
      const vm = new FeedbackQueueVM({ expanded: true });
      expect(vm.isExpanded).toBe(true);
    });

    it('test_custom_max_lengths: creates with custom max lengths', () => {
      const vm = new FeedbackQueueVM({
        maxQuestionLength: 100,
        maxTaskNameLength: 50,
      });
      expect(vm.maxQuestionLength).toBe(100);
      expect(vm.maxTaskNameLength).toBe(50);
    });
  });

  // ===========================================================================
  // Request List Accessor Tests
  // ===========================================================================

  describe('Request List Accessors', () => {
    it('test_get_requests: returns copy of requests', () => {
      const vm = new FeedbackQueueVM({ requests: createMultipleRequests() });
      const requests = vm.requests;

      expect(requests.length).toBe(4);
      // Verify it's a copy
      requests[0].question = 'Modified';
      expect(vm.requests[0].question).not.toBe('Modified');
    });

    it('test_total_count: returns correct count', () => {
      const vm = new FeedbackQueueVM({ requests: createMultipleRequests() });
      expect(vm.totalCount).toBe(4);
    });

    it('test_has_requests_true: returns true when has requests', () => {
      const vm = new FeedbackQueueVM({ requests: [createAddData()] });
      expect(vm.hasRequests).toBe(true);
    });

    it('test_has_requests_false: returns false when empty', () => {
      const vm = new FeedbackQueueVM();
      expect(vm.hasRequests).toBe(false);
    });

    it('test_has_multiple_requests_true: returns true for multiple', () => {
      const vm = new FeedbackQueueVM({ requests: createMultipleRequests() });
      expect(vm.hasMultipleRequests).toBe(true);
    });

    it('test_has_multiple_requests_false: returns false for one', () => {
      const vm = new FeedbackQueueVM({ requests: [createAddData()] });
      expect(vm.hasMultipleRequests).toBe(false);
    });

    it('test_is_empty_true: returns true when empty', () => {
      const vm = new FeedbackQueueVM();
      expect(vm.isEmpty).toBe(true);
    });

    it('test_is_empty_false: returns false when has requests', () => {
      const vm = new FeedbackQueueVM({ requests: [createAddData()] });
      expect(vm.isEmpty).toBe(false);
    });
  });

  // ===========================================================================
  // Expand/Collapse State Tests
  // ===========================================================================

  describe('Expand/Collapse State', () => {
    it('test_initial_collapsed: starts collapsed', () => {
      const vm = new FeedbackQueueVM();
      expect(vm.isExpanded).toBe(false);
      expect(vm.isCollapsed).toBe(true);
    });

    it('test_expand: expands the queue', () => {
      const config = createConfig();
      const vm = new FeedbackQueueVM(config);

      vm.expand();

      expect(vm.isExpanded).toBe(true);
      expect(vm.isCollapsed).toBe(false);
      expect(config.onToggle).toHaveBeenCalledWith(true);
    });

    it('test_collapse: collapses the queue', () => {
      const config = createConfig({ expanded: true });
      const vm = new FeedbackQueueVM(config);

      vm.collapse();

      expect(vm.isExpanded).toBe(false);
      expect(config.onToggle).toHaveBeenCalledWith(false);
    });

    it('test_expand_when_expanded: expand when expanded is no-op', () => {
      const config = createConfig({ expanded: true });
      const vm = new FeedbackQueueVM(config);

      vm.expand();

      expect(config.onToggle).not.toHaveBeenCalled();
    });

    it('test_collapse_when_collapsed: collapse when collapsed is no-op', () => {
      const config = createConfig();
      const vm = new FeedbackQueueVM(config);

      vm.collapse();

      expect(config.onToggle).not.toHaveBeenCalled();
    });

    it('test_toggle_expands: toggle expands when collapsed', () => {
      const vm = new FeedbackQueueVM();

      vm.toggle();

      expect(vm.isExpanded).toBe(true);
    });

    it('test_toggle_collapses: toggle collapses when expanded', () => {
      const vm = new FeedbackQueueVM({ expanded: true });

      vm.toggle();

      expect(vm.isExpanded).toBe(false);
    });

    it('test_set_expanded: sets expanded state directly', () => {
      const vm = new FeedbackQueueVM();

      vm.setExpanded(true);
      expect(vm.isExpanded).toBe(true);

      vm.setExpanded(false);
      expect(vm.isExpanded).toBe(false);
    });
  });

  // ===========================================================================
  // Request Management Tests
  // ===========================================================================

  describe('Request Management', () => {
    let vm: FeedbackQueueVM;
    let config: FeedbackQueueConfig;

    beforeEach(() => {
      config = createConfig();
      vm = new FeedbackQueueVM(config);
    });

    it('test_add_request: adds a new request', () => {
      const item = vm.addRequest(createAddData({ id: 'fb-1' }));

      expect(item).not.toBeNull();
      expect(item?.id).toBe('fb-1');
      expect(vm.totalCount).toBe(1);
      expect(config.onRequestAdded).toHaveBeenCalled();
    });

    it('test_add_request_with_expiry: adds request with expiry', () => {
      const expiry = new Date(Date.now() + 60000);
      const item = vm.addRequest(createAddData({ expiresAt: expiry }));

      expect(item?.expiresAt).toEqual(expiry);
      expect(item?.timeRemaining).toBeGreaterThan(0);
    });

    it('test_add_request_no_expiry: adds request without expiry', () => {
      const item = vm.addRequest(createAddData({ expiresAt: undefined }));

      expect(item?.expiresAt).toBeNull();
      expect(item?.timeRemaining).toBe(-1);
    });

    it('test_add_request_duplicate_id: returns null for duplicate ID', () => {
      vm.addRequest(createAddData({ id: 'fb-1' }));
      const second = vm.addRequest(createAddData({ id: 'fb-1' }));

      expect(second).toBeNull();
      expect(vm.totalCount).toBe(1);
    });

    it('test_add_request_invalid_data: returns null for invalid data', () => {
      const item = vm.addRequest(createAddData({ id: '' }));

      expect(item).toBeNull();
      expect(vm.totalCount).toBe(0);
    });

    it('test_remove_request: removes a request', () => {
      vm.addRequest(createAddData({ id: 'fb-1' }));

      const result = vm.removeRequest('fb-1');

      expect(result).toBe(true);
      expect(vm.totalCount).toBe(0);
      expect(config.onRequestRemoved).toHaveBeenCalledWith('fb-1');
    });

    it('test_remove_request_not_found: returns false when not found', () => {
      const result = vm.removeRequest('fb-99');

      expect(result).toBe(false);
      expect(config.onRequestRemoved).not.toHaveBeenCalled();
    });

    it('test_open_request: opens a request', () => {
      vm.addRequest(createAddData({ id: 'fb-1' }));

      const result = vm.openRequest('fb-1');

      expect(result).toBe(true);
      expect(config.onOpenRequest).toHaveBeenCalled();
    });

    it('test_open_request_not_found: returns false when not found', () => {
      const result = vm.openRequest('fb-99');

      expect(result).toBe(false);
      expect(config.onOpenRequest).not.toHaveBeenCalled();
    });

    it('test_clear_all: clears all requests', () => {
      vm.addRequest(createAddData({ id: 'fb-1' }));
      vm.addRequest(createAddData({ id: 'fb-2' }));

      vm.clearAll();

      expect(vm.totalCount).toBe(0);
      expect(config.onRequestRemoved).toHaveBeenCalledTimes(2);
    });

    it('test_set_requests: replaces all requests', () => {
      vm.addRequest(createAddData({ id: 'fb-1' }));

      vm.setRequests([
        createAddData({ id: 'fb-new-1' }),
        createAddData({ id: 'fb-new-2' }),
      ]);

      expect(vm.totalCount).toBe(2);
      expect(vm.hasRequest('fb-1')).toBe(false);
      expect(vm.hasRequest('fb-new-1')).toBe(true);
    });
  });

  // ===========================================================================
  // Sorting Tests
  // ===========================================================================

  describe('Sorting', () => {
    it('test_sorted_by_expiry: requests are sorted by expiry', () => {
      const now = Date.now();
      const vm = new FeedbackQueueVM({
        requests: [
          createAddData({ id: 'fb-3', expiresAt: new Date(now + 3000) }),
          createAddData({ id: 'fb-1', expiresAt: new Date(now + 1000) }),
          createAddData({ id: 'fb-2', expiresAt: new Date(now + 2000) }),
        ],
      });

      const requests = vm.requests;
      expect(requests[0].id).toBe('fb-1');
      expect(requests[1].id).toBe('fb-2');
      expect(requests[2].id).toBe('fb-3');
    });

    it('test_no_expiry_last: items without expiry go last', () => {
      const now = Date.now();
      const vm = new FeedbackQueueVM({
        requests: [
          createAddData({ id: 'fb-1' }), // no expiry
          createAddData({ id: 'fb-2', expiresAt: new Date(now + 1000) }),
        ],
      });

      const requests = vm.requests;
      expect(requests[0].id).toBe('fb-2');
      expect(requests[1].id).toBe('fb-1');
    });

    it('test_expired_first: expired items come first', () => {
      const now = Date.now();
      const vm = new FeedbackQueueVM({
        requests: [
          createAddData({ id: 'fb-1', expiresAt: new Date(now + 1000) }),
          createAddData({ id: 'fb-2', expiresAt: new Date(now - 1000) }), // expired
        ],
      });

      const requests = vm.requests;
      expect(requests[0].id).toBe('fb-2');
    });

    it('test_sort_by_expiry_method: sortByExpiry method works', () => {
      const now = Date.now();
      const vm = new FeedbackQueueVM({
        requests: [
          createAddData({ id: 'fb-2', expiresAt: new Date(now + 2000) }),
          createAddData({ id: 'fb-1', expiresAt: new Date(now + 1000) }),
        ],
      });

      vm.sortByExpiry();

      const requests = vm.requests;
      expect(requests[0].id).toBe('fb-1');
    });
  });

  // ===========================================================================
  // Time Remaining Updates Tests
  // ===========================================================================

  describe('Time Remaining Updates', () => {
    it('test_update_time_remaining: updates countdown', () => {
      const now = Date.now();
      const vm = new FeedbackQueueVM({
        requests: [
          createAddData({ id: 'fb-1', expiresAt: new Date(now + 60000) }),
        ],
      });

      const initialTime = vm.requests[0].timeRemaining;

      // Update with 10 seconds passed
      vm.updateTimeRemaining(now + 10000);

      expect(vm.requests[0].timeRemaining).toBeLessThan(initialTime);
    });

    it('test_update_triggers_resort: re-sorts after update', () => {
      const now = Date.now();
      const config = createConfig();
      const vm = new FeedbackQueueVM({
        ...config,
        requests: [
          createAddData({ id: 'fb-1', expiresAt: new Date(now + 10000) }),
          createAddData({ id: 'fb-2', expiresAt: new Date(now + 5000) }),
        ],
      });

      // fb-2 should be first (less time)
      expect(vm.requests[0].id).toBe('fb-2');

      // After time passes, fb-1 should still be second
      vm.updateTimeRemaining(now + 3000);
      expect(vm.requests[0].id).toBe('fb-2');
    });

    it('test_update_triggers_callback: triggers callback on change', () => {
      const now = Date.now();
      const config = createConfig();
      const vm = new FeedbackQueueVM({
        ...config,
        requests: [
          createAddData({ id: 'fb-1', expiresAt: new Date(now + 60000) }),
        ],
      });

      vm.updateTimeRemaining(now + 10000);

      expect(config.onTimeRemainingUpdate).toHaveBeenCalled();
    });

    it('test_update_no_change: no callback when times unchanged', () => {
      const now = Date.now();
      const config = createConfig();
      const vm = new FeedbackQueueVM({
        ...config,
        requests: [
          createAddData({ id: 'fb-1' }), // no expiry
        ],
      });

      vm.updateTimeRemaining(now + 10000);

      expect(config.onTimeRemainingUpdate).not.toHaveBeenCalled();
    });

    it('test_last_time_update: tracks last update time', () => {
      const now = Date.now();
      const vm = new FeedbackQueueVM({
        requests: [createAddData({ expiresAt: new Date(now + 60000) })],
      });

      vm.updateTimeRemaining(now + 5000);

      expect(vm.lastTimeUpdate).toBe(now + 5000);
    });
  });

  // ===========================================================================
  // Lookup Methods Tests
  // ===========================================================================

  describe('Lookup Methods', () => {
    let vm: FeedbackQueueVM;

    beforeEach(() => {
      vm = new FeedbackQueueVM({ requests: createMultipleRequests() });
    });

    it('test_get_request: gets request by ID', () => {
      const request = vm.getRequest('fb-1');
      expect(request?.id).toBe('fb-1');
    });

    it('test_get_request_not_found: returns undefined when not found', () => {
      expect(vm.getRequest('fb-99')).toBeUndefined();
    });

    it('test_has_request_true: returns true for existing', () => {
      expect(vm.hasRequest('fb-1')).toBe(true);
    });

    it('test_has_request_false: returns false for nonexistent', () => {
      expect(vm.hasRequest('fb-99')).toBe(false);
    });

    it('test_first_request: gets first (most urgent) request', () => {
      expect(vm.firstRequest).toBeDefined();
    });

    it('test_first_request_empty: returns undefined when empty', () => {
      const emptyVm = new FeedbackQueueVM();
      expect(emptyVm.firstRequest).toBeUndefined();
    });

    it('test_last_request: gets last (least urgent) request', () => {
      expect(vm.lastRequest).toBeDefined();
    });

    it('test_last_request_empty: returns undefined when empty', () => {
      const emptyVm = new FeedbackQueueVM();
      expect(emptyVm.lastRequest).toBeUndefined();
    });

    it('test_most_urgent: gets most urgent request', () => {
      const urgent = vm.mostUrgent;
      expect(urgent).toBeDefined();
    });
  });

  // ===========================================================================
  // Filtering by Task Tests
  // ===========================================================================

  describe('Filtering by Task', () => {
    let vm: FeedbackQueueVM;

    beforeEach(() => {
      vm = new FeedbackQueueVM({ requests: createMultipleRequests() });
    });

    it('test_get_requests_for_task: gets requests for task', () => {
      const requests = vm.getRequestsForTask('task-1');
      expect(requests).toHaveLength(2);
    });

    it('test_get_count_for_task: gets count for task', () => {
      expect(vm.getCountForTask('task-1')).toBe(2);
      expect(vm.getCountForTask('task-2')).toBe(2);
    });

    it('test_has_requests_for_task_true: returns true when has requests', () => {
      expect(vm.hasRequestsForTask('task-1')).toBe(true);
    });

    it('test_has_requests_for_task_false: returns false when none', () => {
      expect(vm.hasRequestsForTask('task-99')).toBe(false);
    });

    it('test_task_ids: gets unique task IDs', () => {
      const taskIds = vm.taskIds;
      expect(taskIds).toContain('task-1');
      expect(taskIds).toContain('task-2');
    });

    it('test_task_count: gets number of unique tasks', () => {
      expect(vm.taskCount).toBe(2);
    });
  });

  // ===========================================================================
  // Filtering by Type Tests
  // ===========================================================================

  describe('Filtering by Type', () => {
    let vm: FeedbackQueueVM;

    beforeEach(() => {
      vm = new FeedbackQueueVM({ requests: createMultipleRequests() });
    });

    it('test_get_requests_by_type: gets requests by type', () => {
      const optionsRequests = vm.getRequestsByType('options');
      expect(optionsRequests).toHaveLength(2);
    });

    it('test_get_count_by_type: gets count by type', () => {
      expect(vm.getCountByType('options')).toBe(2);
      expect(vm.getCountByType('confirmation')).toBe(1);
      expect(vm.getCountByType('information')).toBe(1);
      expect(vm.getCountByType('question')).toBe(0);
    });

    it('test_type_counts: gets counts for all types', () => {
      const counts = vm.typeCounts;
      expect(counts.get('options')).toBe(2);
      expect(counts.get('confirmation')).toBe(1);
    });
  });

  // ===========================================================================
  // Filtering by Urgency Tests
  // ===========================================================================

  describe('Filtering by Urgency', () => {
    it('test_get_requests_by_urgency: gets requests by urgency', () => {
      const now = Date.now();
      const vm = new FeedbackQueueVM({
        requests: [
          createAddData({ id: 'fb-1', expiresAt: new Date(now + 30 * 60 * 1000) }), // critical
          createAddData({ id: 'fb-2', expiresAt: new Date(now + 12 * 60 * 60 * 1000) }), // urgent
        ],
      });

      const criticalRequests = vm.getRequestsByUrgency('critical');
      expect(criticalRequests).toHaveLength(1);
      expect(criticalRequests[0].id).toBe('fb-1');
    });

    it('test_get_count_by_urgency: gets count by urgency', () => {
      const now = Date.now();
      const vm = new FeedbackQueueVM({
        requests: [
          createAddData({ id: 'fb-1', expiresAt: new Date(now + 30 * 60 * 1000) }), // critical
          createAddData({ id: 'fb-2', expiresAt: new Date(now + 30 * 60 * 1000) }), // critical
        ],
      });

      expect(vm.getCountByUrgency('critical')).toBe(2);
    });

    it('test_urgency_counts: gets counts for all urgencies', () => {
      const now = Date.now();
      const vm = new FeedbackQueueVM({
        requests: [
          createAddData({ id: 'fb-1', expiresAt: new Date(now - 1000) }), // expired
          createAddData({ id: 'fb-2' }), // no expiry (none)
        ],
      });

      const counts = vm.urgencyCounts;
      expect(counts.get('expired')).toBe(1);
      expect(counts.get('none')).toBe(1);
    });

    it('test_get_urgency: gets urgency for specific request', () => {
      const now = Date.now();
      const vm = new FeedbackQueueVM({
        requests: [
          createAddData({ id: 'fb-1', expiresAt: new Date(now + 30 * 60 * 1000) }),
        ],
      });

      expect(vm.getUrgency('fb-1')).toBe('critical');
    });

    it('test_get_urgency_not_found: returns undefined when not found', () => {
      const vm = new FeedbackQueueVM();
      expect(vm.getUrgency('fb-99')).toBeUndefined();
    });
  });

  // ===========================================================================
  // Expired Items Tests
  // ===========================================================================

  describe('Expired Items', () => {
    it('test_has_expired_true: returns true when has expired', () => {
      const vm = new FeedbackQueueVM({
        requests: [
          createAddData({ expiresAt: new Date(Date.now() - 1000) }),
        ],
      });
      expect(vm.hasExpired).toBe(true);
    });

    it('test_has_expired_false: returns false when none expired', () => {
      const vm = new FeedbackQueueVM({
        requests: [
          createAddData({ expiresAt: new Date(Date.now() + 60000) }),
        ],
      });
      expect(vm.hasExpired).toBe(false);
    });

    it('test_expired_count: gets count of expired', () => {
      const vm = new FeedbackQueueVM({
        requests: [
          createAddData({ id: 'fb-1', expiresAt: new Date(Date.now() - 1000) }),
          createAddData({ id: 'fb-2', expiresAt: new Date(Date.now() - 2000) }),
          createAddData({ id: 'fb-3', expiresAt: new Date(Date.now() + 60000) }),
        ],
      });
      expect(vm.expiredCount).toBe(2);
    });

    it('test_expired_requests: gets all expired requests', () => {
      const vm = new FeedbackQueueVM({
        requests: [
          createAddData({ id: 'fb-1', expiresAt: new Date(Date.now() - 1000) }),
          createAddData({ id: 'fb-2', expiresAt: new Date(Date.now() + 60000) }),
        ],
      });
      const expired = vm.expiredRequests;
      expect(expired).toHaveLength(1);
      expect(expired[0].id).toBe('fb-1');
    });

    it('test_remove_expired: removes all expired requests', () => {
      const vm = new FeedbackQueueVM({
        requests: [
          createAddData({ id: 'fb-1', expiresAt: new Date(Date.now() - 1000) }),
          createAddData({ id: 'fb-2', expiresAt: new Date(Date.now() - 2000) }),
          createAddData({ id: 'fb-3', expiresAt: new Date(Date.now() + 60000) }),
        ],
      });

      const removed = vm.removeExpired();

      expect(removed).toBe(2);
      expect(vm.totalCount).toBe(1);
      expect(vm.hasRequest('fb-3')).toBe(true);
    });
  });

  // ===========================================================================
  // Truncated Display Values Tests
  // ===========================================================================

  describe('Truncated Display Values', () => {
    it('test_truncated_question: truncates long question', () => {
      const vm = new FeedbackQueueVM({
        maxQuestionLength: 20,
        requests: [
          createAddData({ id: 'fb-1', question: 'This is a very long question that should be truncated' }),
        ],
      });

      const truncated = vm.getTruncatedQuestion('fb-1');
      expect(truncated?.length).toBeLessThanOrEqual(20);
      expect(truncated).toContain('...');
    });

    it('test_truncated_question_short: does not truncate short question', () => {
      const vm = new FeedbackQueueVM({
        maxQuestionLength: 100,
        requests: [
          createAddData({ id: 'fb-1', question: 'Short question' }),
        ],
      });

      const truncated = vm.getTruncatedQuestion('fb-1');
      expect(truncated).toBe('Short question');
    });

    it('test_truncated_question_not_found: returns undefined when not found', () => {
      const vm = new FeedbackQueueVM();
      expect(vm.getTruncatedQuestion('fb-99')).toBeUndefined();
    });

    it('test_truncated_task_name: truncates long task name', () => {
      const vm = new FeedbackQueueVM({
        maxTaskNameLength: 15,
        requests: [
          createAddData({ id: 'fb-1', taskName: 'A very long task name that needs truncation' }),
        ],
      });

      const truncated = vm.getTruncatedTaskName('fb-1');
      expect(truncated?.length).toBeLessThanOrEqual(15);
      expect(truncated).toContain('...');
    });

    it('test_formatted_time_remaining: formats time remaining', () => {
      const vm = new FeedbackQueueVM({
        requests: [
          createAddData({ id: 'fb-1', expiresAt: new Date(Date.now() + 3600000) }),
        ],
      });

      const formatted = vm.getFormattedTimeRemaining('fb-1');
      expect(formatted).toBe('1h');
    });

    it('test_formatted_time_no_expiry: returns empty for no expiry', () => {
      const vm = new FeedbackQueueVM({
        requests: [createAddData({ id: 'fb-1' })],
      });

      const formatted = vm.getFormattedTimeRemaining('fb-1');
      expect(formatted).toBe('');
    });
  });

  // ===========================================================================
  // Callback Management Tests
  // ===========================================================================

  describe('Callback Management', () => {
    it('test_set_on_open_request: sets open request callback', () => {
      const vm = new FeedbackQueueVM();
      vm.addRequest(createAddData({ id: 'fb-1' }));

      const newCallback = vi.fn();
      vm.setOnOpenRequest(newCallback);
      vm.openRequest('fb-1');

      expect(newCallback).toHaveBeenCalled();
    });

    it('test_set_on_toggle: sets toggle callback', () => {
      const vm = new FeedbackQueueVM();

      const newCallback = vi.fn();
      vm.setOnToggle(newCallback);
      vm.toggle();

      expect(newCallback).toHaveBeenCalledWith(true);
    });

    it('test_set_on_request_added: sets added callback', () => {
      const vm = new FeedbackQueueVM();

      const newCallback = vi.fn();
      vm.setOnRequestAdded(newCallback);
      vm.addRequest(createAddData({ id: 'fb-1' }));

      expect(newCallback).toHaveBeenCalled();
    });

    it('test_set_on_request_removed: sets removed callback', () => {
      const vm = new FeedbackQueueVM();
      vm.addRequest(createAddData({ id: 'fb-1' }));

      const newCallback = vi.fn();
      vm.setOnRequestRemoved(newCallback);
      vm.removeRequest('fb-1');

      expect(newCallback).toHaveBeenCalledWith('fb-1');
    });

    it('test_set_on_time_remaining_update: sets time update callback', () => {
      const now = Date.now();
      const vm = new FeedbackQueueVM({
        requests: [createAddData({ expiresAt: new Date(now + 60000) })],
      });

      const newCallback = vi.fn();
      vm.setOnTimeRemainingUpdate(newCallback);
      vm.updateTimeRemaining(now + 10000);

      expect(newCallback).toHaveBeenCalled();
    });

    it('test_clear_callbacks: clears all callbacks', () => {
      const config = createConfig();
      const vm = new FeedbackQueueVM(config);

      vm.setOnOpenRequest(undefined);
      vm.setOnToggle(undefined);
      vm.setOnRequestAdded(undefined);
      vm.setOnRequestRemoved(undefined);
      vm.setOnTimeRemainingUpdate(undefined);

      // Should not throw
      vm.addRequest(createAddData({ id: 'fb-1' }));
      vm.toggle();
      vm.openRequest('fb-1');
      vm.removeRequest('fb-1');

      expect(config.onOpenRequest).not.toHaveBeenCalled();
    });
  });

  // ===========================================================================
  // Reset Tests
  // ===========================================================================

  describe('Reset', () => {
    it('test_reset: resets to initial state', () => {
      const vm = new FeedbackQueueVM({
        requests: createMultipleRequests(),
        expanded: true,
      });

      vm.reset();

      expect(vm.totalCount).toBe(0);
      expect(vm.isExpanded).toBe(false);
      expect(vm.lastTimeUpdate).toBe(0);
    });
  });

  // ===========================================================================
  // Summary Tests
  // ===========================================================================

  describe('Summary', () => {
    it('test_summary_basic: includes basic info', () => {
      const vm = new FeedbackQueueVM({
        requests: createMultipleRequests(),
      });

      const summary = vm.summary;

      expect(summary).toContain('4 request(s)');
      expect(summary).toContain('2 task(s)');
    });

    it('test_summary_empty: handles empty queue', () => {
      const vm = new FeedbackQueueVM();
      const summary = vm.summary;

      expect(summary).toContain('0 request(s)');
    });

    it('test_summary_expanded: shows expanded state', () => {
      const vm = new FeedbackQueueVM({ expanded: true });
      expect(vm.summary).toContain('expanded');
    });

    it('test_summary_collapsed: shows collapsed state', () => {
      const vm = new FeedbackQueueVM({ expanded: false });
      expect(vm.summary).toContain('collapsed');
    });

    it('test_summary_expired: shows expired count', () => {
      const vm = new FeedbackQueueVM({
        requests: [
          createAddData({ expiresAt: new Date(Date.now() - 1000) }),
        ],
      });

      expect(vm.summary).toContain('1 expired');
    });

    it('test_summary_urgent: shows urgent count', () => {
      const now = Date.now();
      const vm = new FeedbackQueueVM({
        requests: [
          createAddData({ id: 'fb-1', expiresAt: new Date(now + 30 * 60 * 1000) }), // critical
          createAddData({ id: 'fb-2', expiresAt: new Date(now + 12 * 60 * 60 * 1000) }), // urgent
        ],
      });

      expect(vm.summary).toContain('2 urgent');
    });
  });

  // ===========================================================================
  // Edge Cases Tests
  // ===========================================================================

  describe('Edge Cases', () => {
    it('test_empty_queue_operations: handles operations on empty queue', () => {
      const vm = new FeedbackQueueVM();

      expect(vm.removeRequest('fb-1')).toBe(false);
      expect(vm.openRequest('fb-1')).toBe(false);
      expect(vm.getRequest('fb-1')).toBeUndefined();
      expect(vm.firstRequest).toBeUndefined();
      expect(vm.lastRequest).toBeUndefined();
      expect(vm.mostUrgent).toBeUndefined();
    });

    it('test_unicode_text: handles unicode in text', () => {
      const vm = new FeedbackQueueVM({
        requests: [
          createAddData({
            id: 'fb-1',
            question: 'Question with emoji \u{1F600} and \u{1F680}',
            taskName: 'Task \u{1F3C6}',
          }),
        ],
      });

      expect(vm.getRequest('fb-1')?.question).toContain('\u{1F600}');
    });

    it('test_special_characters_in_ids: handles special characters in IDs', () => {
      const vm = new FeedbackQueueVM({
        requests: [
          createAddData({ id: 'fb-special-!@#$%^&*()' }),
        ],
      });

      expect(vm.hasRequest('fb-special-!@#$%^&*()')).toBe(true);
    });

    it('test_large_number_of_requests: handles many requests', () => {
      const requests: FeedbackQueueAddData[] = [];
      for (let i = 0; i < 100; i++) {
        requests.push(createAddData({ id: `fb-${i}` }));
      }

      const vm = new FeedbackQueueVM({ requests });

      expect(vm.totalCount).toBe(100);
      expect(vm.getRequest('fb-50')).toBeDefined();
    });

    it('test_rapid_add_remove: handles rapid add/remove', () => {
      const vm = new FeedbackQueueVM();

      for (let i = 0; i < 10; i++) {
        vm.addRequest(createAddData({ id: `fb-${i}` }));
        if (i % 2 === 0) {
          vm.removeRequest(`fb-${i}`);
        }
      }

      expect(vm.totalCount).toBe(5);
    });

    it('test_add_after_clear: handles add after clear', () => {
      const vm = new FeedbackQueueVM({
        requests: [createAddData({ id: 'fb-1' })],
      });

      vm.clearAll();
      vm.addRequest(createAddData({ id: 'fb-2' }));

      expect(vm.totalCount).toBe(1);
      expect(vm.hasRequest('fb-2')).toBe(true);
    });

    it('test_callback_without_config: works without callbacks', () => {
      const vm = new FeedbackQueueVM({});

      // Should not throw
      vm.addRequest(createAddData({ id: 'fb-1' }));
      vm.toggle();
      vm.openRequest('fb-1');
      vm.removeRequest('fb-1');

      expect(vm.totalCount).toBe(0);
    });

    it('test_multiple_tasks_same_question: handles same question in different tasks', () => {
      const vm = new FeedbackQueueVM({
        requests: [
          createAddData({ id: 'fb-1', taskId: 'task-1', question: 'Same question' }),
          createAddData({ id: 'fb-2', taskId: 'task-2', question: 'Same question' }),
        ],
      });

      expect(vm.totalCount).toBe(2);
      expect(vm.taskCount).toBe(2);
    });

    it('test_zero_max_lengths: handles zero max lengths gracefully', () => {
      const vm = new FeedbackQueueVM({
        maxQuestionLength: 3,
        maxTaskNameLength: 3,
        requests: [createAddData({ id: 'fb-1' })],
      });

      const truncatedQuestion = vm.getTruncatedQuestion('fb-1');
      expect(truncatedQuestion).toBe('...');
    });
  });

  // ===========================================================================
  // Integration Tests
  // ===========================================================================

  describe('Integration Tests', () => {
    it('test_complete_workflow: complete feedback queue workflow', () => {
      const config = createConfig();
      const vm = new FeedbackQueueVM(config);

      // Start empty
      expect(vm.isEmpty).toBe(true);

      // Add some requests
      vm.addRequest(createAddData({
        id: 'fb-1',
        expiresAt: new Date(Date.now() + 60000),
      }));
      vm.addRequest(createAddData({
        id: 'fb-2',
        expiresAt: new Date(Date.now() + 30000),
      }));

      expect(vm.totalCount).toBe(2);
      expect(config.onRequestAdded).toHaveBeenCalledTimes(2);

      // Most urgent should be fb-2 (less time)
      expect(vm.mostUrgent?.id).toBe('fb-2');

      // Expand the queue
      vm.expand();
      expect(vm.isExpanded).toBe(true);
      expect(config.onToggle).toHaveBeenCalledWith(true);

      // Open a request
      vm.openRequest('fb-1');
      expect(config.onOpenRequest).toHaveBeenCalled();

      // User responds, remove from queue
      vm.removeRequest('fb-1');
      expect(vm.totalCount).toBe(1);
      expect(config.onRequestRemoved).toHaveBeenCalledWith('fb-1');

      // Collapse the queue
      vm.collapse();
      expect(vm.isExpanded).toBe(false);
    });

    it('test_expiry_workflow: expiry countdown workflow', () => {
      const now = Date.now();
      const config = createConfig();
      const vm = new FeedbackQueueVM({
        ...config,
        requests: [
          createAddData({ id: 'fb-1', expiresAt: new Date(now + 60000) }),
          createAddData({ id: 'fb-2', expiresAt: new Date(now + 120000) }),
        ],
      });

      // Initial state - no expired
      expect(vm.hasExpired).toBe(false);
      expect(vm.expiredCount).toBe(0);

      // Time passes, fb-1 expires
      vm.updateTimeRemaining(now + 70000);

      expect(vm.hasExpired).toBe(true);
      expect(vm.expiredCount).toBe(1);
      expect(config.onTimeRemainingUpdate).toHaveBeenCalled();

      // Remove expired
      const removed = vm.removeExpired();
      expect(removed).toBe(1);
      expect(vm.totalCount).toBe(1);
      expect(vm.hasRequest('fb-2')).toBe(true);
    });

    it('test_multi_task_workflow: multiple tasks workflow', () => {
      const vm = new FeedbackQueueVM({
        requests: createMultipleRequests(),
      });

      // Check task distribution
      expect(vm.taskCount).toBe(2);
      expect(vm.getCountForTask('task-1')).toBe(2);
      expect(vm.getCountForTask('task-2')).toBe(2);

      // Filter by task
      const task1Requests = vm.getRequestsForTask('task-1');
      expect(task1Requests).toHaveLength(2);
      expect(task1Requests.every((r) => r.taskId === 'task-1')).toBe(true);

      // Remove all for task-1
      for (const request of task1Requests) {
        vm.removeRequest(request.id);
      }

      expect(vm.taskCount).toBe(1);
      expect(vm.hasRequestsForTask('task-1')).toBe(false);
      expect(vm.hasRequestsForTask('task-2')).toBe(true);
    });

    it('test_sorting_maintained_after_updates: sorting is maintained after updates', () => {
      const now = Date.now();
      const vm = new FeedbackQueueVM({
        requests: [
          createAddData({ id: 'fb-1', expiresAt: new Date(now + 30000) }),
          createAddData({ id: 'fb-2', expiresAt: new Date(now + 20000) }),
          createAddData({ id: 'fb-3', expiresAt: new Date(now + 10000) }),
        ],
      });

      // Should be sorted: fb-3, fb-2, fb-1
      let requests = vm.requests;
      expect(requests[0].id).toBe('fb-3');
      expect(requests[1].id).toBe('fb-2');
      expect(requests[2].id).toBe('fb-1');

      // After time update, order should be maintained
      vm.updateTimeRemaining(now + 5000);

      requests = vm.requests;
      expect(requests[0].id).toBe('fb-3');
      expect(requests[1].id).toBe('fb-2');
      expect(requests[2].id).toBe('fb-1');

      // Add new request with higher urgency
      vm.addRequest(createAddData({ id: 'fb-4', expiresAt: new Date(now + 1000) }));

      requests = vm.requests;
      expect(requests[0].id).toBe('fb-4');
    });
  });

  // ===========================================================================
  // Constants Tests
  // ===========================================================================

  describe('Constants', () => {
    it('test_all_feedback_types: contains all types', () => {
      expect(ALL_FEEDBACK_TYPES).toContain('question');
      expect(ALL_FEEDBACK_TYPES).toContain('options');
      expect(ALL_FEEDBACK_TYPES).toContain('confirmation');
      expect(ALL_FEEDBACK_TYPES).toContain('information');
      expect(ALL_FEEDBACK_TYPES).toHaveLength(4);
    });

    it('test_all_urgency_levels: contains all urgencies', () => {
      expect(ALL_URGENCY_LEVELS).toContain('expired');
      expect(ALL_URGENCY_LEVELS).toContain('critical');
      expect(ALL_URGENCY_LEVELS).toContain('urgent');
      expect(ALL_URGENCY_LEVELS).toContain('normal');
      expect(ALL_URGENCY_LEVELS).toContain('none');
      expect(ALL_URGENCY_LEVELS).toHaveLength(5);
    });
  });

  // ===========================================================================
  // Badge Count (totalCount) Tests
  // ===========================================================================

  describe('Badge Count (totalCount)', () => {
    it('test_badge_starts_zero: badge starts at 0', () => {
      const vm = new FeedbackQueueVM();
      expect(vm.totalCount).toBe(0);
    });

    it('test_badge_increments_on_add: badge increments when adding', () => {
      const vm = new FeedbackQueueVM();

      vm.addRequest(createAddData({ id: 'fb-1' }));
      expect(vm.totalCount).toBe(1);

      vm.addRequest(createAddData({ id: 'fb-2' }));
      expect(vm.totalCount).toBe(2);
    });

    it('test_badge_decrements_on_remove: badge decrements when removing', () => {
      const vm = new FeedbackQueueVM({
        requests: [
          createAddData({ id: 'fb-1' }),
          createAddData({ id: 'fb-2' }),
        ],
      });

      expect(vm.totalCount).toBe(2);

      vm.removeRequest('fb-1');
      expect(vm.totalCount).toBe(1);

      vm.removeRequest('fb-2');
      expect(vm.totalCount).toBe(0);
    });

    it('test_badge_not_affected_by_duplicate: badge not affected by duplicate add', () => {
      const vm = new FeedbackQueueVM({
        requests: [createAddData({ id: 'fb-1' })],
      });

      vm.addRequest(createAddData({ id: 'fb-1' }));
      expect(vm.totalCount).toBe(1);
    });

    it('test_badge_clears_on_clear_all: badge clears on clearAll', () => {
      const vm = new FeedbackQueueVM({
        requests: createMultipleRequests(),
      });

      expect(vm.totalCount).toBe(4);

      vm.clearAll();
      expect(vm.totalCount).toBe(0);
    });

    it('test_badge_updates_on_set_requests: badge updates on setRequests', () => {
      const vm = new FeedbackQueueVM({
        requests: [createAddData({ id: 'fb-1' })],
      });

      expect(vm.totalCount).toBe(1);

      vm.setRequests([
        createAddData({ id: 'fb-2' }),
        createAddData({ id: 'fb-3' }),
        createAddData({ id: 'fb-4' }),
      ]);

      expect(vm.totalCount).toBe(3);
    });
  });
});
