/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Task Header ViewModel Tests
 *
 * Comprehensive test suite for the task header ViewModel covering:
 * - Status-based button visibility (all status transitions)
 * - Session count display (0, 1, many)
 * - Elapsed time formatting (seconds, minutes, hours, days)
 * - Feedback badge count
 * - Action methods trigger appropriate callbacks
 * - Task name truncation
 * - Task ID and status setters
 * - Edge cases
 *
 * **Architecture Note**: ViewModels expose state as ENUMS, not display values.
 * Display mapping (colors, CSS classes, icons) is handled by the View layer.
 * These tests only verify semantic state.
 *
 * Pure unit tests -- no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect, vi } from 'vitest';
import {
  TaskHeaderVM,
  type TaskHeaderConfig,
  type TaskStatus,
  // Helper functions
  truncateTaskName,
  canPauseForStatus,
  canResumeForStatus,
  canCancelForStatus,
  isTerminalStatus,
  isActiveStatus,
  formatElapsedTime,
  formatSessionIndicator,
} from '../task-header-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

/**
 * Creates a basic task header config with optional overrides.
 */
function createConfig(overrides?: Partial<TaskHeaderConfig>): TaskHeaderConfig {
  return {
    taskId: 'task-1',
    taskName: 'Implement user authentication with JWT',
    taskStatus: 'running',
    sessionCount: 3,
    currentSessionIndex: 2,
    elapsedTime: 8100000, // 2h 15m
    pendingFeedbackCount: 1,
    onPause: vi.fn(),
    onResume: vi.fn(),
    onCancel: vi.fn(),
    ...overrides,
  };
}

/**
 * All possible task statuses for comprehensive testing.
 */
const ALL_STATUSES: TaskStatus[] = [
  'pending',
  'running',
  'paused',
  'completed',
  'failed',
  'cancelled',
];

// =============================================================================
// Tests
// =============================================================================

describe('Task Header ViewModel Tests', () => {
  // ===========================================================================
  // Pure Helper Function Tests
  // ===========================================================================

  describe('truncateTaskName', () => {
    it('test_truncate_short_name: does not truncate short names', () => {
      expect(truncateTaskName('Short task')).toBe('Short task');
    });

    it('test_truncate_exact_length: does not truncate at exact max length', () => {
      const exactLength = 'A'.repeat(50);
      expect(truncateTaskName(exactLength)).toBe(exactLength);
    });

    it('test_truncate_one_over: truncates when one character over', () => {
      const oneOver = 'A'.repeat(51);
      expect(truncateTaskName(oneOver)).toBe('A'.repeat(50) + '...');
    });

    it('test_truncate_long_name: truncates long names', () => {
      const longName =
        'Implement user authentication with JWT tokens and OAuth2 integration for third-party services';
      const result = truncateTaskName(longName);
      expect(result).toBe(longName.slice(0, 50) + '...');
      expect(result.length).toBe(53); // 50 chars + "..."
    });

    it('test_truncate_custom_length: uses custom max length', () => {
      const name = 'This is a test name';
      expect(truncateTaskName(name, 10)).toBe('This is a ...');
    });

    it('test_truncate_empty_string: handles empty string', () => {
      expect(truncateTaskName('')).toBe('');
    });

    it('test_truncate_whitespace: handles whitespace-only string', () => {
      expect(truncateTaskName('   ')).toBe('   ');
    });

    it('test_truncate_unicode: handles unicode characters', () => {
      const unicodeName = '\u{1F600}'.repeat(60); // Emoji
      const result = truncateTaskName(unicodeName);
      expect(result.endsWith('...')).toBe(true);
    });

    it('test_truncate_very_short_max: handles very short max length', () => {
      expect(truncateTaskName('Hello World', 3)).toBe('Hel...');
    });

    it('test_truncate_zero_max: handles zero max length', () => {
      expect(truncateTaskName('Hello', 0)).toBe('...');
    });
  });

  describe('canPauseForStatus', () => {
    it('test_can_pause_running: can pause running tasks', () => {
      expect(canPauseForStatus('running')).toBe(true);
    });

    it('test_cannot_pause_pending: cannot pause pending tasks', () => {
      expect(canPauseForStatus('pending')).toBe(false);
    });

    it('test_cannot_pause_paused: cannot pause already paused tasks', () => {
      expect(canPauseForStatus('paused')).toBe(false);
    });

    it('test_cannot_pause_completed: cannot pause completed tasks', () => {
      expect(canPauseForStatus('completed')).toBe(false);
    });

    it('test_cannot_pause_failed: cannot pause failed tasks', () => {
      expect(canPauseForStatus('failed')).toBe(false);
    });

    it('test_cannot_pause_cancelled: cannot pause cancelled tasks', () => {
      expect(canPauseForStatus('cancelled')).toBe(false);
    });
  });

  describe('canResumeForStatus', () => {
    it('test_can_resume_paused: can resume paused tasks', () => {
      expect(canResumeForStatus('paused')).toBe(true);
    });

    it('test_cannot_resume_pending: cannot resume pending tasks', () => {
      expect(canResumeForStatus('pending')).toBe(false);
    });

    it('test_cannot_resume_running: cannot resume running tasks', () => {
      expect(canResumeForStatus('running')).toBe(false);
    });

    it('test_cannot_resume_completed: cannot resume completed tasks', () => {
      expect(canResumeForStatus('completed')).toBe(false);
    });

    it('test_cannot_resume_failed: cannot resume failed tasks', () => {
      expect(canResumeForStatus('failed')).toBe(false);
    });

    it('test_cannot_resume_cancelled: cannot resume cancelled tasks', () => {
      expect(canResumeForStatus('cancelled')).toBe(false);
    });
  });

  describe('canCancelForStatus', () => {
    it('test_can_cancel_pending: can cancel pending tasks', () => {
      expect(canCancelForStatus('pending')).toBe(true);
    });

    it('test_can_cancel_running: can cancel running tasks', () => {
      expect(canCancelForStatus('running')).toBe(true);
    });

    it('test_can_cancel_paused: can cancel paused tasks', () => {
      expect(canCancelForStatus('paused')).toBe(true);
    });

    it('test_cannot_cancel_completed: cannot cancel completed tasks', () => {
      expect(canCancelForStatus('completed')).toBe(false);
    });

    it('test_cannot_cancel_failed: cannot cancel failed tasks', () => {
      expect(canCancelForStatus('failed')).toBe(false);
    });

    it('test_cannot_cancel_cancelled: cannot cancel already cancelled tasks', () => {
      expect(canCancelForStatus('cancelled')).toBe(false);
    });
  });

  describe('isTerminalStatus', () => {
    it('test_terminal_completed: completed is terminal', () => {
      expect(isTerminalStatus('completed')).toBe(true);
    });

    it('test_terminal_failed: failed is terminal', () => {
      expect(isTerminalStatus('failed')).toBe(true);
    });

    it('test_terminal_cancelled: cancelled is terminal', () => {
      expect(isTerminalStatus('cancelled')).toBe(true);
    });

    it('test_not_terminal_pending: pending is not terminal', () => {
      expect(isTerminalStatus('pending')).toBe(false);
    });

    it('test_not_terminal_running: running is not terminal', () => {
      expect(isTerminalStatus('running')).toBe(false);
    });

    it('test_not_terminal_paused: paused is not terminal', () => {
      expect(isTerminalStatus('paused')).toBe(false);
    });
  });

  describe('isActiveStatus', () => {
    it('test_active_pending: pending is active', () => {
      expect(isActiveStatus('pending')).toBe(true);
    });

    it('test_active_running: running is active', () => {
      expect(isActiveStatus('running')).toBe(true);
    });

    it('test_active_paused: paused is active', () => {
      expect(isActiveStatus('paused')).toBe(true);
    });

    it('test_not_active_completed: completed is not active', () => {
      expect(isActiveStatus('completed')).toBe(false);
    });

    it('test_not_active_failed: failed is not active', () => {
      expect(isActiveStatus('failed')).toBe(false);
    });

    it('test_not_active_cancelled: cancelled is not active', () => {
      expect(isActiveStatus('cancelled')).toBe(false);
    });
  });

  describe('formatElapsedTime', () => {
    // Seconds only
    it('test_format_zero_seconds: formats 0ms as 0s', () => {
      expect(formatElapsedTime(0)).toBe('0s');
    });

    it('test_format_one_second: formats 1000ms as 1s', () => {
      expect(formatElapsedTime(1000)).toBe('1s');
    });

    it('test_format_thirty_seconds: formats 30000ms as 30s', () => {
      expect(formatElapsedTime(30000)).toBe('30s');
    });

    it('test_format_fifty_nine_seconds: formats 59000ms as 59s', () => {
      expect(formatElapsedTime(59000)).toBe('59s');
    });

    // Minutes and seconds
    it('test_format_one_minute: formats 60000ms as 1m 0s', () => {
      expect(formatElapsedTime(60000)).toBe('1m 0s');
    });

    it('test_format_one_minute_thirty: formats 90000ms as 1m 30s', () => {
      expect(formatElapsedTime(90000)).toBe('1m 30s');
    });

    it('test_format_five_minutes: formats 300000ms as 5m 0s', () => {
      expect(formatElapsedTime(300000)).toBe('5m 0s');
    });

    it('test_format_thirty_minutes: formats 1800000ms as 30m 0s', () => {
      expect(formatElapsedTime(1800000)).toBe('30m 0s');
    });

    it('test_format_fifty_nine_minutes: formats 3540000ms as 59m 0s', () => {
      expect(formatElapsedTime(3540000)).toBe('59m 0s');
    });

    it('test_format_fifty_nine_fifty_nine: formats 3599000ms as 59m 59s', () => {
      expect(formatElapsedTime(3599000)).toBe('59m 59s');
    });

    // Hours and minutes
    it('test_format_one_hour: formats 3600000ms as 1h 0m', () => {
      expect(formatElapsedTime(3600000)).toBe('1h 0m');
    });

    it('test_format_one_hour_fifteen: formats 4500000ms as 1h 15m', () => {
      expect(formatElapsedTime(4500000)).toBe('1h 15m');
    });

    it('test_format_two_hours_fifteen: formats 8100000ms as 2h 15m', () => {
      expect(formatElapsedTime(8100000)).toBe('2h 15m');
    });

    it('test_format_twelve_hours: formats 43200000ms as 12h 0m', () => {
      expect(formatElapsedTime(43200000)).toBe('12h 0m');
    });

    it('test_format_twenty_three_hours: formats 82800000ms as 23h 0m', () => {
      expect(formatElapsedTime(82800000)).toBe('23h 0m');
    });

    it('test_format_twenty_three_fifty_nine: formats 86340000ms as 23h 59m', () => {
      expect(formatElapsedTime(86340000)).toBe('23h 59m');
    });

    // Days and hours
    it('test_format_one_day: formats 86400000ms as 1d 0h', () => {
      expect(formatElapsedTime(86400000)).toBe('1d 0h');
    });

    it('test_format_one_day_five_hours: formats 104400000ms as 1d 5h', () => {
      expect(formatElapsedTime(104400000)).toBe('1d 5h');
    });

    it('test_format_three_days: formats 259200000ms as 3d 0h', () => {
      expect(formatElapsedTime(259200000)).toBe('3d 0h');
    });

    it('test_format_seven_days_twelve_hours: formats 648000000ms as 7d 12h', () => {
      expect(formatElapsedTime(648000000)).toBe('7d 12h');
    });

    it('test_format_thirty_days: formats 2592000000ms as 30d 0h', () => {
      expect(formatElapsedTime(2592000000)).toBe('30d 0h');
    });

    // Edge cases
    it('test_format_negative: treats negative values as 0', () => {
      expect(formatElapsedTime(-1000)).toBe('0s');
      expect(formatElapsedTime(-60000)).toBe('0s');
    });

    it('test_format_sub_second: sub-second values show 0s', () => {
      expect(formatElapsedTime(500)).toBe('0s');
      expect(formatElapsedTime(999)).toBe('0s');
    });

    it('test_format_partial_second: partial seconds are floored', () => {
      expect(formatElapsedTime(1500)).toBe('1s');
      expect(formatElapsedTime(1999)).toBe('1s');
    });

    it('test_format_very_large: handles very large values', () => {
      // 365 days
      expect(formatElapsedTime(31536000000)).toBe('365d 0h');
    });
  });

  describe('formatSessionIndicator', () => {
    it('test_session_zero: formats 0 sessions', () => {
      expect(formatSessionIndicator(1, 0)).toBe('No sessions');
    });

    it('test_session_one: formats 1 session', () => {
      expect(formatSessionIndicator(1, 1)).toBe('Session 1');
    });

    it('test_session_two_of_two: formats 2 of 2 sessions', () => {
      expect(formatSessionIndicator(2, 2)).toBe('Session 2 of 2');
    });

    it('test_session_two_of_three: formats 2 of 3 sessions', () => {
      expect(formatSessionIndicator(2, 3)).toBe('Session 2 of 3');
    });

    it('test_session_first_of_many: formats 1 of 10 sessions', () => {
      expect(formatSessionIndicator(1, 10)).toBe('Session 1 of 10');
    });

    it('test_session_last_of_many: formats 10 of 10 sessions', () => {
      expect(formatSessionIndicator(10, 10)).toBe('Session 10 of 10');
    });

    it('test_session_large_numbers: formats large session numbers', () => {
      expect(formatSessionIndicator(50, 100)).toBe('Session 50 of 100');
    });
  });

  // ===========================================================================
  // Basic Instantiation Tests
  // ===========================================================================

  describe('Instantiation', () => {
    it('test_create_with_config: creates with provided config', () => {
      const config = createConfig();
      const vm = new TaskHeaderVM(config);

      expect(vm.taskId).toBe('task-1');
      expect(vm.taskName).toBe('Implement user authentication with JWT');
      expect(vm.taskStatus).toBe('running');
      expect(vm.sessionCount).toBe(3);
      expect(vm.currentSessionIndex).toBe(2);
      expect(vm.elapsedTime).toBe(8100000);
      expect(vm.pendingFeedbackCount).toBe(1);
    });

    it('test_create_minimal: creates with minimal config', () => {
      const vm = new TaskHeaderVM({
        taskId: 'task-2',
        taskName: 'Test task',
        taskStatus: 'pending',
        sessionCount: 0,
        currentSessionIndex: 1,
        elapsedTime: 0,
        pendingFeedbackCount: 0,
      });

      expect(vm.taskId).toBe('task-2');
      expect(vm.taskStatus).toBe('pending');
    });

    it('test_create_all_statuses: creates with each status', () => {
      for (const status of ALL_STATUSES) {
        const vm = new TaskHeaderVM(createConfig({ taskStatus: status }));
        expect(vm.taskStatus).toBe(status);
      }
    });
  });

  // ===========================================================================
  // Identity Accessor Tests
  // ===========================================================================

  describe('Identity Accessors', () => {
    it('test_get_task_id: gets task ID', () => {
      const vm = new TaskHeaderVM(createConfig({ taskId: 'my-task-123' }));
      expect(vm.taskId).toBe('my-task-123');
    });

    it('test_set_task_id: sets task ID', () => {
      const vm = new TaskHeaderVM(createConfig());
      vm.setTaskId('new-task-456');
      expect(vm.taskId).toBe('new-task-456');
    });

    it('test_get_task_name: gets task name', () => {
      const vm = new TaskHeaderVM(createConfig({ taskName: 'My test task' }));
      expect(vm.taskName).toBe('My test task');
    });

    it('test_set_task_name: sets task name', () => {
      const vm = new TaskHeaderVM(createConfig());
      vm.setTaskName('Updated task name');
      expect(vm.taskName).toBe('Updated task name');
    });

    it('test_truncated_task_name_short: does not truncate short names', () => {
      const vm = new TaskHeaderVM(createConfig({ taskName: 'Short task' }));
      expect(vm.truncatedTaskName).toBe('Short task');
    });

    it('test_truncated_task_name_long: truncates long names', () => {
      const longName = 'A'.repeat(60);
      const vm = new TaskHeaderVM(createConfig({ taskName: longName }));
      expect(vm.truncatedTaskName).toBe('A'.repeat(50) + '...');
    });
  });

  // ===========================================================================
  // Status Accessor Tests
  // ===========================================================================

  describe('Status Accessors', () => {
    it('test_get_task_status: gets task status', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'paused' }));
      expect(vm.taskStatus).toBe('paused');
    });

    it('test_set_task_status: sets task status', () => {
      const vm = new TaskHeaderVM(createConfig());
      vm.setTaskStatus('failed');
      expect(vm.taskStatus).toBe('failed');
    });

    it('test_is_terminal_completed: isTerminal for completed', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'completed' }));
      expect(vm.isTerminal).toBe(true);
    });

    it('test_is_terminal_failed: isTerminal for failed', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'failed' }));
      expect(vm.isTerminal).toBe(true);
    });

    it('test_is_terminal_cancelled: isTerminal for cancelled', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'cancelled' }));
      expect(vm.isTerminal).toBe(true);
    });

    it('test_is_not_terminal_running: isTerminal false for running', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'running' }));
      expect(vm.isTerminal).toBe(false);
    });

    it('test_is_active_running: isActive for running', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'running' }));
      expect(vm.isActive).toBe(true);
    });

    it('test_is_active_pending: isActive for pending', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'pending' }));
      expect(vm.isActive).toBe(true);
    });

    it('test_is_active_paused: isActive for paused', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'paused' }));
      expect(vm.isActive).toBe(true);
    });

    it('test_is_not_active_completed: isActive false for completed', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'completed' }));
      expect(vm.isActive).toBe(false);
    });

    it('test_is_running: isRunning for running status', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'running' }));
      expect(vm.isRunning).toBe(true);
      expect(vm.isPaused).toBe(false);
    });

    it('test_is_paused: isPaused for paused status', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'paused' }));
      expect(vm.isPaused).toBe(true);
      expect(vm.isRunning).toBe(false);
    });

    it('test_is_pending: isPending for pending status', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'pending' }));
      expect(vm.isPending).toBe(true);
    });

    it('test_is_completed: isCompleted for completed status', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'completed' }));
      expect(vm.isCompleted).toBe(true);
    });

    it('test_is_failed: isFailed for failed status', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'failed' }));
      expect(vm.isFailed).toBe(true);
    });

    it('test_is_cancelled: isCancelled for cancelled status', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'cancelled' }));
      expect(vm.isCancelled).toBe(true);
    });
  });

  // ===========================================================================
  // Session Accessor Tests
  // ===========================================================================

  describe('Session Accessors', () => {
    it('test_get_session_count: gets session count', () => {
      const vm = new TaskHeaderVM(createConfig({ sessionCount: 5 }));
      expect(vm.sessionCount).toBe(5);
    });

    it('test_set_session_count: sets session count', () => {
      const vm = new TaskHeaderVM(createConfig());
      vm.setSessionCount(10);
      expect(vm.sessionCount).toBe(10);
    });

    it('test_set_session_count_negative: clamps negative to 0', () => {
      const vm = new TaskHeaderVM(createConfig());
      vm.setSessionCount(-5);
      expect(vm.sessionCount).toBe(0);
    });

    it('test_set_session_count_float: floors float values', () => {
      const vm = new TaskHeaderVM(createConfig());
      vm.setSessionCount(5.9);
      expect(vm.sessionCount).toBe(5);
    });

    it('test_get_current_session_index: gets current session index', () => {
      const vm = new TaskHeaderVM(createConfig({ currentSessionIndex: 3 }));
      expect(vm.currentSessionIndex).toBe(3);
    });

    it('test_set_current_session_index: sets current session index', () => {
      const vm = new TaskHeaderVM(createConfig());
      vm.setCurrentSessionIndex(5);
      expect(vm.currentSessionIndex).toBe(5);
    });

    it('test_set_current_session_index_zero: clamps zero to 1', () => {
      const vm = new TaskHeaderVM(createConfig());
      vm.setCurrentSessionIndex(0);
      expect(vm.currentSessionIndex).toBe(1);
    });

    it('test_set_current_session_index_negative: clamps negative to 1', () => {
      const vm = new TaskHeaderVM(createConfig());
      vm.setCurrentSessionIndex(-3);
      expect(vm.currentSessionIndex).toBe(1);
    });

    it('test_session_indicator_none: formats no sessions', () => {
      const vm = new TaskHeaderVM(createConfig({ sessionCount: 0 }));
      expect(vm.sessionIndicator).toBe('No sessions');
    });

    it('test_session_indicator_one: formats one session', () => {
      const vm = new TaskHeaderVM(createConfig({ sessionCount: 1, currentSessionIndex: 1 }));
      expect(vm.sessionIndicator).toBe('Session 1');
    });

    it('test_session_indicator_multiple: formats multiple sessions', () => {
      const vm = new TaskHeaderVM(createConfig({ sessionCount: 3, currentSessionIndex: 2 }));
      expect(vm.sessionIndicator).toBe('Session 2 of 3');
    });

    it('test_has_multiple_sessions_true: true for multiple sessions', () => {
      const vm = new TaskHeaderVM(createConfig({ sessionCount: 2 }));
      expect(vm.hasMultipleSessions).toBe(true);
    });

    it('test_has_multiple_sessions_false: false for one session', () => {
      const vm = new TaskHeaderVM(createConfig({ sessionCount: 1 }));
      expect(vm.hasMultipleSessions).toBe(false);
    });

    it('test_has_multiple_sessions_zero: false for zero sessions', () => {
      const vm = new TaskHeaderVM(createConfig({ sessionCount: 0 }));
      expect(vm.hasMultipleSessions).toBe(false);
    });

    it('test_has_sessions_true: true for any sessions', () => {
      const vm = new TaskHeaderVM(createConfig({ sessionCount: 1 }));
      expect(vm.hasSessions).toBe(true);
    });

    it('test_has_sessions_false: false for zero sessions', () => {
      const vm = new TaskHeaderVM(createConfig({ sessionCount: 0 }));
      expect(vm.hasSessions).toBe(false);
    });
  });

  // ===========================================================================
  // Elapsed Time Accessor Tests
  // ===========================================================================

  describe('Elapsed Time Accessors', () => {
    it('test_get_elapsed_time: gets elapsed time', () => {
      const vm = new TaskHeaderVM(createConfig({ elapsedTime: 5000 }));
      expect(vm.elapsedTime).toBe(5000);
    });

    it('test_set_elapsed_time: sets elapsed time', () => {
      const vm = new TaskHeaderVM(createConfig());
      vm.setElapsedTime(10000);
      expect(vm.elapsedTime).toBe(10000);
    });

    it('test_set_elapsed_time_negative: clamps negative to 0', () => {
      const vm = new TaskHeaderVM(createConfig());
      vm.setElapsedTime(-5000);
      expect(vm.elapsedTime).toBe(0);
    });

    it('test_increment_elapsed_time: increments elapsed time', () => {
      const vm = new TaskHeaderVM(createConfig({ elapsedTime: 5000 }));
      vm.incrementElapsedTime(1000);
      expect(vm.elapsedTime).toBe(6000);
    });

    it('test_increment_elapsed_time_negative: handles negative increment', () => {
      const vm = new TaskHeaderVM(createConfig({ elapsedTime: 5000 }));
      vm.incrementElapsedTime(-6000);
      expect(vm.elapsedTime).toBe(0);
    });

    it('test_format_elapsed: formats elapsed time', () => {
      const vm = new TaskHeaderVM(createConfig({ elapsedTime: 8100000 })); // 2h 15m
      expect(vm.formatElapsed()).toBe('2h 15m');
    });

    it('test_format_elapsed_seconds: formats seconds', () => {
      const vm = new TaskHeaderVM(createConfig({ elapsedTime: 45000 })); // 45s
      expect(vm.formatElapsed()).toBe('45s');
    });

    it('test_format_elapsed_minutes: formats minutes', () => {
      const vm = new TaskHeaderVM(createConfig({ elapsedTime: 300000 })); // 5m
      expect(vm.formatElapsed()).toBe('5m 0s');
    });

    it('test_format_elapsed_days: formats days', () => {
      const vm = new TaskHeaderVM(createConfig({ elapsedTime: 104400000 })); // 1d 5h
      expect(vm.formatElapsed()).toBe('1d 5h');
    });

    it('test_elapsed_seconds: gets elapsed seconds', () => {
      const vm = new TaskHeaderVM(createConfig({ elapsedTime: 5500 }));
      expect(vm.elapsedSeconds).toBe(5);
    });

    it('test_elapsed_minutes: gets elapsed minutes', () => {
      const vm = new TaskHeaderVM(createConfig({ elapsedTime: 150000 })); // 2.5 minutes
      expect(vm.elapsedMinutes).toBe(2);
    });

    it('test_elapsed_hours: gets elapsed hours', () => {
      const vm = new TaskHeaderVM(createConfig({ elapsedTime: 9000000 })); // 2.5 hours
      expect(vm.elapsedHours).toBe(2);
    });

    it('test_elapsed_days: gets elapsed days', () => {
      const vm = new TaskHeaderVM(createConfig({ elapsedTime: 216000000 })); // 2.5 days
      expect(vm.elapsedDays).toBe(2);
    });
  });

  // ===========================================================================
  // Feedback Accessor Tests
  // ===========================================================================

  describe('Feedback Accessors', () => {
    it('test_get_pending_feedback_count: gets pending feedback count', () => {
      const vm = new TaskHeaderVM(createConfig({ pendingFeedbackCount: 5 }));
      expect(vm.pendingFeedbackCount).toBe(5);
    });

    it('test_set_pending_feedback_count: sets pending feedback count', () => {
      const vm = new TaskHeaderVM(createConfig());
      vm.setPendingFeedbackCount(10);
      expect(vm.pendingFeedbackCount).toBe(10);
    });

    it('test_set_pending_feedback_count_negative: clamps negative to 0', () => {
      const vm = new TaskHeaderVM(createConfig());
      vm.setPendingFeedbackCount(-5);
      expect(vm.pendingFeedbackCount).toBe(0);
    });

    it('test_set_pending_feedback_count_float: floors float values', () => {
      const vm = new TaskHeaderVM(createConfig());
      vm.setPendingFeedbackCount(5.9);
      expect(vm.pendingFeedbackCount).toBe(5);
    });

    it('test_increment_pending_feedback: increments count', () => {
      const vm = new TaskHeaderVM(createConfig({ pendingFeedbackCount: 5 }));
      vm.incrementPendingFeedback();
      expect(vm.pendingFeedbackCount).toBe(6);
    });

    it('test_decrement_pending_feedback: decrements count', () => {
      const vm = new TaskHeaderVM(createConfig({ pendingFeedbackCount: 5 }));
      vm.decrementPendingFeedback();
      expect(vm.pendingFeedbackCount).toBe(4);
    });

    it('test_decrement_pending_feedback_zero: does not go below zero', () => {
      const vm = new TaskHeaderVM(createConfig({ pendingFeedbackCount: 0 }));
      vm.decrementPendingFeedback();
      expect(vm.pendingFeedbackCount).toBe(0);
    });

    it('test_has_pending_feedback_true: true when count > 0', () => {
      const vm = new TaskHeaderVM(createConfig({ pendingFeedbackCount: 1 }));
      expect(vm.hasPendingFeedback).toBe(true);
    });

    it('test_has_pending_feedback_false: false when count is 0', () => {
      const vm = new TaskHeaderVM(createConfig({ pendingFeedbackCount: 0 }));
      expect(vm.hasPendingFeedback).toBe(false);
    });
  });

  // ===========================================================================
  // Button Visibility Tests
  // ===========================================================================

  describe('Button Visibility', () => {
    it('test_can_pause_running: canPause true for running', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'running' }));
      expect(vm.canPause).toBe(true);
    });

    it('test_can_pause_pending: canPause false for pending', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'pending' }));
      expect(vm.canPause).toBe(false);
    });

    it('test_can_pause_paused: canPause false for paused', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'paused' }));
      expect(vm.canPause).toBe(false);
    });

    it('test_can_pause_completed: canPause false for completed', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'completed' }));
      expect(vm.canPause).toBe(false);
    });

    it('test_can_pause_failed: canPause false for failed', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'failed' }));
      expect(vm.canPause).toBe(false);
    });

    it('test_can_pause_cancelled: canPause false for cancelled', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'cancelled' }));
      expect(vm.canPause).toBe(false);
    });

    it('test_can_resume_paused: canResume true for paused', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'paused' }));
      expect(vm.canResume).toBe(true);
    });

    it('test_can_resume_running: canResume false for running', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'running' }));
      expect(vm.canResume).toBe(false);
    });

    it('test_can_resume_pending: canResume false for pending', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'pending' }));
      expect(vm.canResume).toBe(false);
    });

    it('test_can_resume_completed: canResume false for completed', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'completed' }));
      expect(vm.canResume).toBe(false);
    });

    it('test_can_resume_failed: canResume false for failed', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'failed' }));
      expect(vm.canResume).toBe(false);
    });

    it('test_can_resume_cancelled: canResume false for cancelled', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'cancelled' }));
      expect(vm.canResume).toBe(false);
    });

    it('test_can_cancel_pending: canCancel true for pending', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'pending' }));
      expect(vm.canCancel).toBe(true);
    });

    it('test_can_cancel_running: canCancel true for running', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'running' }));
      expect(vm.canCancel).toBe(true);
    });

    it('test_can_cancel_paused: canCancel true for paused', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'paused' }));
      expect(vm.canCancel).toBe(true);
    });

    it('test_can_cancel_completed: canCancel false for completed', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'completed' }));
      expect(vm.canCancel).toBe(false);
    });

    it('test_can_cancel_failed: canCancel false for failed', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'failed' }));
      expect(vm.canCancel).toBe(false);
    });

    it('test_can_cancel_cancelled: canCancel false for cancelled', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'cancelled' }));
      expect(vm.canCancel).toBe(false);
    });

    it('test_button_visibility_all_statuses: comprehensive status checks', () => {
      const expectations: Record<TaskStatus, { pause: boolean; resume: boolean; cancel: boolean }> =
        {
          pending: { pause: false, resume: false, cancel: true },
          running: { pause: true, resume: false, cancel: true },
          paused: { pause: false, resume: true, cancel: true },
          completed: { pause: false, resume: false, cancel: false },
          failed: { pause: false, resume: false, cancel: false },
          cancelled: { pause: false, resume: false, cancel: false },
        };

      for (const [status, expected] of Object.entries(expectations)) {
        const vm = new TaskHeaderVM(createConfig({ taskStatus: status as TaskStatus }));
        expect(vm.canPause).toBe(expected.pause);
        expect(vm.canResume).toBe(expected.resume);
        expect(vm.canCancel).toBe(expected.cancel);
      }
    });
  });

  // ===========================================================================
  // Action Method Tests
  // ===========================================================================

  describe('Action Methods', () => {
    it('test_pause_triggers_callback: pause triggers onPause callback', () => {
      const config = createConfig({ taskStatus: 'running' });
      const vm = new TaskHeaderVM(config);

      vm.pause();

      expect(config.onPause).toHaveBeenCalled();
    });

    it('test_pause_no_effect_when_paused: pause does nothing when paused', () => {
      const config = createConfig({ taskStatus: 'paused' });
      const vm = new TaskHeaderVM(config);

      vm.pause();

      expect(config.onPause).not.toHaveBeenCalled();
    });

    it('test_pause_no_effect_when_pending: pause does nothing when pending', () => {
      const config = createConfig({ taskStatus: 'pending' });
      const vm = new TaskHeaderVM(config);

      vm.pause();

      expect(config.onPause).not.toHaveBeenCalled();
    });

    it('test_pause_no_effect_when_completed: pause does nothing when completed', () => {
      const config = createConfig({ taskStatus: 'completed' });
      const vm = new TaskHeaderVM(config);

      vm.pause();

      expect(config.onPause).not.toHaveBeenCalled();
    });

    it('test_resume_triggers_callback: resume triggers onResume callback', () => {
      const config = createConfig({ taskStatus: 'paused' });
      const vm = new TaskHeaderVM(config);

      vm.resume();

      expect(config.onResume).toHaveBeenCalled();
    });

    it('test_resume_no_effect_when_running: resume does nothing when running', () => {
      const config = createConfig({ taskStatus: 'running' });
      const vm = new TaskHeaderVM(config);

      vm.resume();

      expect(config.onResume).not.toHaveBeenCalled();
    });

    it('test_resume_no_effect_when_pending: resume does nothing when pending', () => {
      const config = createConfig({ taskStatus: 'pending' });
      const vm = new TaskHeaderVM(config);

      vm.resume();

      expect(config.onResume).not.toHaveBeenCalled();
    });

    it('test_cancel_triggers_callback_running: cancel triggers onCancel when running', () => {
      const config = createConfig({ taskStatus: 'running' });
      const vm = new TaskHeaderVM(config);

      vm.cancel();

      expect(config.onCancel).toHaveBeenCalled();
    });

    it('test_cancel_triggers_callback_paused: cancel triggers onCancel when paused', () => {
      const config = createConfig({ taskStatus: 'paused' });
      const vm = new TaskHeaderVM(config);

      vm.cancel();

      expect(config.onCancel).toHaveBeenCalled();
    });

    it('test_cancel_triggers_callback_pending: cancel triggers onCancel when pending', () => {
      const config = createConfig({ taskStatus: 'pending' });
      const vm = new TaskHeaderVM(config);

      vm.cancel();

      expect(config.onCancel).toHaveBeenCalled();
    });

    it('test_cancel_no_effect_when_completed: cancel does nothing when completed', () => {
      const config = createConfig({ taskStatus: 'completed' });
      const vm = new TaskHeaderVM(config);

      vm.cancel();

      expect(config.onCancel).not.toHaveBeenCalled();
    });

    it('test_cancel_no_effect_when_failed: cancel does nothing when failed', () => {
      const config = createConfig({ taskStatus: 'failed' });
      const vm = new TaskHeaderVM(config);

      vm.cancel();

      expect(config.onCancel).not.toHaveBeenCalled();
    });

    it('test_cancel_no_effect_when_cancelled: cancel does nothing when already cancelled', () => {
      const config = createConfig({ taskStatus: 'cancelled' });
      const vm = new TaskHeaderVM(config);

      vm.cancel();

      expect(config.onCancel).not.toHaveBeenCalled();
    });

    it('test_pause_no_callback: pause works without callback', () => {
      const { onPause: _, ...configWithoutPause } = createConfig({ taskStatus: 'running' });
      const vm = new TaskHeaderVM(configWithoutPause);

      // Should not throw
      expect(() => vm.pause()).not.toThrow();
    });

    it('test_resume_no_callback: resume works without callback', () => {
      const { onResume: _, ...configWithoutResume } = createConfig({ taskStatus: 'paused' });
      const vm = new TaskHeaderVM(configWithoutResume);

      // Should not throw
      expect(() => vm.resume()).not.toThrow();
    });

    it('test_cancel_no_callback: cancel works without callback', () => {
      const { onCancel: _, ...configWithoutCancel } = createConfig({ taskStatus: 'running' });
      const vm = new TaskHeaderVM(configWithoutCancel);

      // Should not throw
      expect(() => vm.cancel()).not.toThrow();
    });
  });

  // ===========================================================================
  // Callback Management Tests
  // ===========================================================================

  describe('Callback Management', () => {
    it('test_set_on_pause: sets pause callback', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'running' }));
      const newCallback = vi.fn();

      vm.setOnPause(newCallback);
      vm.pause();

      expect(newCallback).toHaveBeenCalled();
    });

    it('test_set_on_resume: sets resume callback', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'paused' }));
      const newCallback = vi.fn();

      vm.setOnResume(newCallback);
      vm.resume();

      expect(newCallback).toHaveBeenCalled();
    });

    it('test_set_on_cancel: sets cancel callback', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'running' }));
      const newCallback = vi.fn();

      vm.setOnCancel(newCallback);
      vm.cancel();

      expect(newCallback).toHaveBeenCalled();
    });

    it('test_clear_callbacks: clears callbacks', () => {
      const config = createConfig({ taskStatus: 'running' });
      const vm = new TaskHeaderVM(config);

      vm.setOnPause(undefined);
      vm.setOnResume(undefined);
      vm.setOnCancel(undefined);

      // Should not throw
      vm.pause();
      expect(config.onPause).not.toHaveBeenCalled();
    });
  });

  // ===========================================================================
  // Update Method Tests
  // ===========================================================================

  describe('Update Method', () => {
    it('test_update_task_id: updates task ID', () => {
      const vm = new TaskHeaderVM(createConfig());
      vm.update({ taskId: 'new-id' });
      expect(vm.taskId).toBe('new-id');
    });

    it('test_update_task_name: updates task name', () => {
      const vm = new TaskHeaderVM(createConfig());
      vm.update({ taskName: 'New task name' });
      expect(vm.taskName).toBe('New task name');
    });

    it('test_update_task_status: updates task status', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'running' }));
      vm.update({ taskStatus: 'paused' });
      expect(vm.taskStatus).toBe('paused');
    });

    it('test_update_session_count: updates session count', () => {
      const vm = new TaskHeaderVM(createConfig());
      vm.update({ sessionCount: 10 });
      expect(vm.sessionCount).toBe(10);
    });

    it('test_update_session_count_clamps: clamps negative values', () => {
      const vm = new TaskHeaderVM(createConfig());
      vm.update({ sessionCount: -5 });
      expect(vm.sessionCount).toBe(0);
    });

    it('test_update_current_session_index: updates current session index', () => {
      const vm = new TaskHeaderVM(createConfig());
      vm.update({ currentSessionIndex: 5 });
      expect(vm.currentSessionIndex).toBe(5);
    });

    it('test_update_current_session_index_clamps: clamps to 1', () => {
      const vm = new TaskHeaderVM(createConfig());
      vm.update({ currentSessionIndex: 0 });
      expect(vm.currentSessionIndex).toBe(1);
    });

    it('test_update_elapsed_time: updates elapsed time', () => {
      const vm = new TaskHeaderVM(createConfig());
      vm.update({ elapsedTime: 50000 });
      expect(vm.elapsedTime).toBe(50000);
    });

    it('test_update_elapsed_time_clamps: clamps negative values', () => {
      const vm = new TaskHeaderVM(createConfig());
      vm.update({ elapsedTime: -1000 });
      expect(vm.elapsedTime).toBe(0);
    });

    it('test_update_pending_feedback_count: updates pending feedback count', () => {
      const vm = new TaskHeaderVM(createConfig());
      vm.update({ pendingFeedbackCount: 5 });
      expect(vm.pendingFeedbackCount).toBe(5);
    });

    it('test_update_pending_feedback_count_clamps: clamps negative values', () => {
      const vm = new TaskHeaderVM(createConfig());
      vm.update({ pendingFeedbackCount: -3 });
      expect(vm.pendingFeedbackCount).toBe(0);
    });

    it('test_update_multiple: updates multiple properties at once', () => {
      const vm = new TaskHeaderVM(createConfig());
      vm.update({
        taskId: 'new-id',
        taskName: 'New name',
        taskStatus: 'completed',
        sessionCount: 5,
        currentSessionIndex: 3,
        elapsedTime: 10000,
        pendingFeedbackCount: 2,
      });

      expect(vm.taskId).toBe('new-id');
      expect(vm.taskName).toBe('New name');
      expect(vm.taskStatus).toBe('completed');
      expect(vm.sessionCount).toBe(5);
      expect(vm.currentSessionIndex).toBe(3);
      expect(vm.elapsedTime).toBe(10000);
      expect(vm.pendingFeedbackCount).toBe(2);
    });

    it('test_update_partial: partial update leaves other values unchanged', () => {
      const vm = new TaskHeaderVM(
        createConfig({
          taskId: 'original-id',
          taskName: 'Original name',
        }),
      );

      vm.update({ taskId: 'new-id' });

      expect(vm.taskId).toBe('new-id');
      expect(vm.taskName).toBe('Original name');
    });

    it('test_update_empty: empty update is no-op', () => {
      const vm = new TaskHeaderVM(
        createConfig({
          taskId: 'original-id',
          taskName: 'Original name',
        }),
      );

      vm.update({});

      expect(vm.taskId).toBe('original-id');
      expect(vm.taskName).toBe('Original name');
    });
  });

  // ===========================================================================
  // Summary Tests
  // ===========================================================================

  describe('Summary', () => {
    it('test_summary_basic: includes basic info', () => {
      const vm = new TaskHeaderVM(
        createConfig({
          taskId: 'task-123',
          taskStatus: 'running',
          sessionCount: 3,
          currentSessionIndex: 2,
          elapsedTime: 8100000, // 2h 15m
          pendingFeedbackCount: 0,
        }),
      );

      const summary = vm.summary;
      expect(summary).toContain('Task task-123');
      expect(summary).toContain('running');
      expect(summary).toContain('Session 2 of 3');
      expect(summary).toContain('2h 15m');
    });

    it('test_summary_with_feedback: includes feedback count', () => {
      const vm = new TaskHeaderVM(
        createConfig({
          pendingFeedbackCount: 3,
        }),
      );

      expect(vm.summary).toContain('3 pending');
    });

    it('test_summary_no_feedback: excludes feedback when zero', () => {
      const vm = new TaskHeaderVM(
        createConfig({
          pendingFeedbackCount: 0,
        }),
      );

      expect(vm.summary).not.toContain('pending');
    });
  });

  // ===========================================================================
  // Edge Cases Tests
  // ===========================================================================

  describe('Edge Cases', () => {
    it('test_empty_task_id: handles empty task ID', () => {
      const vm = new TaskHeaderVM(createConfig({ taskId: '' }));
      expect(vm.taskId).toBe('');
    });

    it('test_empty_task_name: handles empty task name', () => {
      const vm = new TaskHeaderVM(createConfig({ taskName: '' }));
      expect(vm.taskName).toBe('');
      expect(vm.truncatedTaskName).toBe('');
    });

    it('test_whitespace_task_name: handles whitespace task name', () => {
      const vm = new TaskHeaderVM(createConfig({ taskName: '   ' }));
      expect(vm.taskName).toBe('   ');
    });

    it('test_zero_elapsed_time: handles zero elapsed time', () => {
      const vm = new TaskHeaderVM(createConfig({ elapsedTime: 0 }));
      expect(vm.elapsedTime).toBe(0);
      expect(vm.formatElapsed()).toBe('0s');
    });

    it('test_very_large_elapsed_time: handles very large elapsed time', () => {
      const vm = new TaskHeaderVM(createConfig({ elapsedTime: 31536000000 })); // 365 days
      expect(vm.formatElapsed()).toBe('365d 0h');
    });

    it('test_rapid_status_changes: handles rapid status changes', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'pending' }));

      for (const status of ALL_STATUSES) {
        vm.setTaskStatus(status);
        expect(vm.taskStatus).toBe(status);
      }
    });

    it('test_unicode_in_task_name: handles unicode in task name', () => {
      const unicodeName = 'Implement \u{1F680} feature with \u{2728} polish';
      const vm = new TaskHeaderVM(createConfig({ taskName: unicodeName }));
      expect(vm.taskName).toBe(unicodeName);
    });

    it('test_very_long_task_name: handles very long task name', () => {
      const longName = 'A'.repeat(1000);
      const vm = new TaskHeaderVM(createConfig({ taskName: longName }));
      expect(vm.taskName).toBe(longName);
      expect(vm.truncatedTaskName.length).toBe(53); // 50 + "..."
    });

    it('test_session_index_greater_than_count: allows index > count', () => {
      const vm = new TaskHeaderVM(
        createConfig({
          sessionCount: 3,
          currentSessionIndex: 5,
        }),
      );
      // This is allowed - the model doesn't validate consistency
      expect(vm.currentSessionIndex).toBe(5);
      expect(vm.sessionCount).toBe(3);
    });

    it('test_max_safe_integer: handles max safe integer values', () => {
      const vm = new TaskHeaderVM(
        createConfig({
          elapsedTime: Number.MAX_SAFE_INTEGER,
          sessionCount: Number.MAX_SAFE_INTEGER,
          pendingFeedbackCount: Number.MAX_SAFE_INTEGER,
        }),
      );

      expect(vm.elapsedTime).toBe(Number.MAX_SAFE_INTEGER);
      expect(typeof vm.formatElapsed()).toBe('string');
    });
  });

  // ===========================================================================
  // Status Transition Tests
  // ===========================================================================

  describe('Status Transitions', () => {
    it('test_pending_to_running: transitions from pending to running', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'pending' }));
      expect(vm.canPause).toBe(false);
      expect(vm.canResume).toBe(false);
      expect(vm.canCancel).toBe(true);

      vm.setTaskStatus('running');

      expect(vm.canPause).toBe(true);
      expect(vm.canResume).toBe(false);
      expect(vm.canCancel).toBe(true);
    });

    it('test_running_to_paused: transitions from running to paused', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'running' }));
      expect(vm.canPause).toBe(true);
      expect(vm.canResume).toBe(false);

      vm.setTaskStatus('paused');

      expect(vm.canPause).toBe(false);
      expect(vm.canResume).toBe(true);
      expect(vm.canCancel).toBe(true);
    });

    it('test_paused_to_running: transitions from paused to running', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'paused' }));

      vm.setTaskStatus('running');

      expect(vm.canPause).toBe(true);
      expect(vm.canResume).toBe(false);
    });

    it('test_running_to_completed: transitions from running to completed', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'running' }));
      expect(vm.isActive).toBe(true);
      expect(vm.isTerminal).toBe(false);

      vm.setTaskStatus('completed');

      expect(vm.isActive).toBe(false);
      expect(vm.isTerminal).toBe(true);
      expect(vm.canPause).toBe(false);
      expect(vm.canResume).toBe(false);
      expect(vm.canCancel).toBe(false);
    });

    it('test_running_to_failed: transitions from running to failed', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'running' }));

      vm.setTaskStatus('failed');

      expect(vm.isActive).toBe(false);
      expect(vm.isTerminal).toBe(true);
      expect(vm.isFailed).toBe(true);
    });

    it('test_running_to_cancelled: transitions from running to cancelled', () => {
      const vm = new TaskHeaderVM(createConfig({ taskStatus: 'running' }));

      vm.setTaskStatus('cancelled');

      expect(vm.isActive).toBe(false);
      expect(vm.isTerminal).toBe(true);
      expect(vm.isCancelled).toBe(true);
    });
  });

  // ===========================================================================
  // Integration Tests
  // ===========================================================================

  describe('Integration Tests', () => {
    it('test_typical_task_lifecycle: typical task lifecycle', () => {
      const config = createConfig({
        taskStatus: 'pending',
        sessionCount: 0,
        currentSessionIndex: 1,
        elapsedTime: 0,
        pendingFeedbackCount: 0,
      });
      const vm = new TaskHeaderVM(config);

      // Task starts pending
      expect(vm.isPending).toBe(true);
      expect(vm.canPause).toBe(false);
      expect(vm.canCancel).toBe(true);

      // Task starts running
      vm.setTaskStatus('running');
      vm.setSessionCount(1);
      expect(vm.isRunning).toBe(true);
      expect(vm.canPause).toBe(true);

      // Time passes
      vm.incrementElapsedTime(60000);
      expect(vm.formatElapsed()).toBe('1m 0s');

      // Second session starts
      vm.setSessionCount(2);
      vm.setCurrentSessionIndex(2);
      expect(vm.sessionIndicator).toBe('Session 2 of 2');

      // Feedback requested
      vm.incrementPendingFeedback();
      expect(vm.hasPendingFeedback).toBe(true);

      // User responds
      vm.decrementPendingFeedback();
      expect(vm.hasPendingFeedback).toBe(false);

      // Task paused
      vm.setTaskStatus('paused');
      expect(vm.canPause).toBe(false);
      expect(vm.canResume).toBe(true);

      // Task resumed
      vm.setTaskStatus('running');
      expect(vm.canPause).toBe(true);
      expect(vm.canResume).toBe(false);

      // More time passes
      vm.incrementElapsedTime(3600000);
      expect(vm.formatElapsed()).toBe('1h 1m');

      // Task completes
      vm.setTaskStatus('completed');
      expect(vm.isCompleted).toBe(true);
      expect(vm.isTerminal).toBe(true);
      expect(vm.canPause).toBe(false);
      expect(vm.canResume).toBe(false);
      expect(vm.canCancel).toBe(false);
    });

    it('test_pause_resume_workflow: pause and resume workflow', () => {
      const config = createConfig({ taskStatus: 'running' });
      const vm = new TaskHeaderVM(config);

      // Pause
      vm.pause();
      expect(config.onPause).toHaveBeenCalledTimes(1);

      // Simulate external status update
      vm.setTaskStatus('paused');
      expect(vm.isPaused).toBe(true);

      // Resume
      vm.resume();
      expect(config.onResume).toHaveBeenCalledTimes(1);

      // Simulate external status update
      vm.setTaskStatus('running');
      expect(vm.isRunning).toBe(true);
    });

    it('test_cancel_workflow: cancel workflow', () => {
      const config = createConfig({ taskStatus: 'running' });
      const vm = new TaskHeaderVM(config);

      // Cancel
      vm.cancel();
      expect(config.onCancel).toHaveBeenCalledTimes(1);

      // Simulate external status update
      vm.setTaskStatus('cancelled');
      expect(vm.isCancelled).toBe(true);
      expect(vm.canCancel).toBe(false);

      // Cannot cancel again
      vm.cancel();
      expect(config.onCancel).toHaveBeenCalledTimes(1);
    });

    it('test_multiple_feedback_requests: handles multiple feedback requests', () => {
      const vm = new TaskHeaderVM(createConfig({ pendingFeedbackCount: 0 }));

      // Multiple requests come in
      vm.incrementPendingFeedback();
      vm.incrementPendingFeedback();
      vm.incrementPendingFeedback();
      expect(vm.pendingFeedbackCount).toBe(3);

      // User responds to some
      vm.decrementPendingFeedback();
      vm.decrementPendingFeedback();
      expect(vm.pendingFeedbackCount).toBe(1);

      // More requests
      vm.incrementPendingFeedback();
      vm.incrementPendingFeedback();
      expect(vm.pendingFeedbackCount).toBe(3);

      // Clear all
      vm.setPendingFeedbackCount(0);
      expect(vm.hasPendingFeedback).toBe(false);
    });

    it('test_session_progression: session progression', () => {
      const vm = new TaskHeaderVM(
        createConfig({
          sessionCount: 1,
          currentSessionIndex: 1,
        }),
      );

      expect(vm.sessionIndicator).toBe('Session 1');

      // Planning session completes, implementation starts
      vm.setSessionCount(2);
      vm.setCurrentSessionIndex(2);
      expect(vm.sessionIndicator).toBe('Session 2 of 2');

      // Review session starts
      vm.setSessionCount(3);
      vm.setCurrentSessionIndex(3);
      expect(vm.sessionIndicator).toBe('Session 3 of 3');
    });
  });

  // ===========================================================================
  // Boundary Tests
  // ===========================================================================

  describe('Boundary Tests', () => {
    it('test_min_session_count: minimum session count is 0', () => {
      const vm = new TaskHeaderVM(createConfig({ sessionCount: 0 }));
      expect(vm.sessionCount).toBe(0);
      expect(vm.sessionIndicator).toBe('No sessions');
    });

    it('test_min_current_session_index: minimum current session index is 1', () => {
      const vm = new TaskHeaderVM(createConfig({ currentSessionIndex: 1 }));
      expect(vm.currentSessionIndex).toBe(1);
    });

    it('test_min_elapsed_time: minimum elapsed time is 0', () => {
      const vm = new TaskHeaderVM(createConfig({ elapsedTime: 0 }));
      expect(vm.elapsedTime).toBe(0);
      expect(vm.formatElapsed()).toBe('0s');
    });

    it('test_min_pending_feedback: minimum pending feedback is 0', () => {
      const vm = new TaskHeaderVM(createConfig({ pendingFeedbackCount: 0 }));
      expect(vm.pendingFeedbackCount).toBe(0);
      expect(vm.hasPendingFeedback).toBe(false);
    });

    it('test_large_session_numbers: handles large session numbers', () => {
      const vm = new TaskHeaderVM(
        createConfig({
          sessionCount: 1000,
          currentSessionIndex: 500,
        }),
      );

      expect(vm.sessionIndicator).toBe('Session 500 of 1000');
    });

    it('test_large_feedback_count: handles large feedback count', () => {
      const vm = new TaskHeaderVM(createConfig({ pendingFeedbackCount: 999 }));
      expect(vm.pendingFeedbackCount).toBe(999);
      expect(vm.hasPendingFeedback).toBe(true);
    });
  });
});
