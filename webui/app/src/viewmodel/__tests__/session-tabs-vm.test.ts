/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session Tabs ViewModel Tests
 *
 * Comprehensive test suite for the session tabs ViewModel covering:
 * - Session list management (add, remove, reorder)
 * - Selection state
 * - Status updates for each session
 * - Tab indicators (completed, active, failed, queued)
 * - Adding new sessions
 * - Selecting sessions by ID and index
 * - Multiple active sessions handling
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
  SessionTabsVM,
  type SessionTabsConfig,
  type SessionTab,
  type SessionTabStatus,
  // Helper functions
  ALL_SESSION_STATUSES,
  isTerminalSessionStatus,
  isActiveSessionStatus,
  isPendingSessionStatus,
  generateDefaultSessionLabel,
  validateSessionTab,
  cloneSessionTab,
  compareSessionsByIndex,
  getNextSessionIndex,
  countSessionsByStatus,
  findFirstSessionWithStatus,
  findActiveSession,
  sessionExists,
  findSessionById,
  findSessionByIndex,
  getPreviousSession,
  getNextSession,
} from '../session-tabs-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

/**
 * Creates a basic session tab for testing.
 */
function createSession(overrides?: Partial<SessionTab>): SessionTab {
  return {
    id: 'session-1',
    index: 1,
    status: 'queued',
    label: 'Session 1',
    ...overrides,
  };
}

/**
 * Creates a set of sessions for testing multi-session scenarios.
 */
function createMultipleSessions(): SessionTab[] {
  return [
    { id: 'session-1', index: 1, status: 'completed', label: 'Planning' },
    { id: 'session-2', index: 2, status: 'completed', label: 'Implementation' },
    { id: 'session-3', index: 3, status: 'active', label: 'Review' },
    { id: 'session-4', index: 4, status: 'queued', label: 'Deployment' },
  ];
}

/**
 * Creates a basic session tabs config with optional overrides.
 */
function createConfig(overrides?: Partial<SessionTabsConfig>): SessionTabsConfig {
  return {
    taskId: 'task-1',
    sessions: createMultipleSessions(),
    selectedSessionId: 'session-3',
    onSessionSelect: vi.fn(),
    onSessionStateChange: vi.fn(),
    onSessionAdded: vi.fn(),
    onSessionRemoved: vi.fn(),
    ...overrides,
  };
}

// =============================================================================
// Tests
// =============================================================================

describe('Session Tabs ViewModel Tests', () => {
  // ===========================================================================
  // Pure Helper Function Tests
  // ===========================================================================

  describe('isTerminalSessionStatus', () => {
    it('test_terminal_completed: completed is terminal', () => {
      expect(isTerminalSessionStatus('completed')).toBe(true);
    });

    it('test_terminal_failed: failed is terminal', () => {
      expect(isTerminalSessionStatus('failed')).toBe(true);
    });

    it('test_not_terminal_active: active is not terminal', () => {
      expect(isTerminalSessionStatus('active')).toBe(false);
    });

    it('test_not_terminal_queued: queued is not terminal', () => {
      expect(isTerminalSessionStatus('queued')).toBe(false);
    });
  });

  describe('isActiveSessionStatus', () => {
    it('test_active_status: active returns true', () => {
      expect(isActiveSessionStatus('active')).toBe(true);
    });

    it('test_not_active_completed: completed is not active', () => {
      expect(isActiveSessionStatus('completed')).toBe(false);
    });

    it('test_not_active_failed: failed is not active', () => {
      expect(isActiveSessionStatus('failed')).toBe(false);
    });

    it('test_not_active_queued: queued is not active', () => {
      expect(isActiveSessionStatus('queued')).toBe(false);
    });
  });

  describe('isPendingSessionStatus', () => {
    it('test_pending_queued: queued is pending', () => {
      expect(isPendingSessionStatus('queued')).toBe(true);
    });

    it('test_not_pending_active: active is not pending', () => {
      expect(isPendingSessionStatus('active')).toBe(false);
    });

    it('test_not_pending_completed: completed is not pending', () => {
      expect(isPendingSessionStatus('completed')).toBe(false);
    });

    it('test_not_pending_failed: failed is not pending', () => {
      expect(isPendingSessionStatus('failed')).toBe(false);
    });
  });

  describe('generateDefaultSessionLabel', () => {
    it('test_label_session_1: generates Session 1', () => {
      expect(generateDefaultSessionLabel(1)).toBe('Session 1');
    });

    it('test_label_session_5: generates Session 5', () => {
      expect(generateDefaultSessionLabel(5)).toBe('Session 5');
    });

    it('test_label_session_100: generates Session 100', () => {
      expect(generateDefaultSessionLabel(100)).toBe('Session 100');
    });

    it('test_label_session_0: generates Session 0', () => {
      expect(generateDefaultSessionLabel(0)).toBe('Session 0');
    });
  });

  describe('validateSessionTab', () => {
    it('test_valid_session: valid session has no errors', () => {
      const session = createSession();
      expect(validateSessionTab(session)).toEqual([]);
    });

    it('test_empty_id: empty ID is invalid', () => {
      const session = createSession({ id: '' });
      const errors = validateSessionTab(session);
      expect(errors).toContain('Session ID is required');
    });

    it('test_whitespace_id: whitespace ID is invalid', () => {
      const session = createSession({ id: '   ' });
      const errors = validateSessionTab(session);
      expect(errors).toContain('Session ID is required');
    });

    it('test_zero_index: zero index is invalid', () => {
      const session = createSession({ index: 0 });
      const errors = validateSessionTab(session);
      expect(errors).toContain('Session index must be a positive integer');
    });

    it('test_negative_index: negative index is invalid', () => {
      const session = createSession({ index: -1 });
      const errors = validateSessionTab(session);
      expect(errors).toContain('Session index must be a positive integer');
    });

    it('test_float_index: float index is invalid', () => {
      const session = createSession({ index: 1.5 });
      const errors = validateSessionTab(session);
      expect(errors).toContain('Session index must be a positive integer');
    });

    it('test_empty_label: empty label is invalid', () => {
      const session = createSession({ label: '' });
      const errors = validateSessionTab(session);
      expect(errors).toContain('Session label is required');
    });

    it('test_invalid_status: invalid status is rejected', () => {
      const session = createSession({ status: 'invalid' as SessionTabStatus });
      const errors = validateSessionTab(session);
      expect(errors.some(e => e.includes('Invalid session status'))).toBe(true);
    });

    it('test_multiple_errors: multiple errors are collected', () => {
      const session = { id: '', index: -1, status: 'queued' as SessionTabStatus, label: '' };
      const errors = validateSessionTab(session);
      expect(errors.length).toBeGreaterThan(1);
    });
  });

  describe('cloneSessionTab', () => {
    it('test_clone_creates_copy: creates a copy with same values', () => {
      const original = createSession({ id: 'test-1', index: 5, status: 'active', label: 'Test' });
      const clone = cloneSessionTab(original);

      expect(clone.id).toBe(original.id);
      expect(clone.index).toBe(original.index);
      expect(clone.status).toBe(original.status);
      expect(clone.label).toBe(original.label);
    });

    it('test_clone_is_independent: clone is independent of original', () => {
      const original = createSession();
      const clone = cloneSessionTab(original);

      clone.status = 'failed';
      clone.label = 'Modified';

      expect(original.status).toBe('queued');
      expect(original.label).toBe('Session 1');
    });
  });

  describe('compareSessionsByIndex', () => {
    it('test_compare_ascending: lower index comes first', () => {
      const a = createSession({ index: 1 });
      const b = createSession({ index: 2 });
      expect(compareSessionsByIndex(a, b)).toBeLessThan(0);
    });

    it('test_compare_descending: higher index comes second', () => {
      const a = createSession({ index: 3 });
      const b = createSession({ index: 1 });
      expect(compareSessionsByIndex(a, b)).toBeGreaterThan(0);
    });

    it('test_compare_equal: same index returns 0', () => {
      const a = createSession({ index: 2 });
      const b = createSession({ index: 2 });
      expect(compareSessionsByIndex(a, b)).toBe(0);
    });
  });

  describe('getNextSessionIndex', () => {
    it('test_empty_list: returns 1 for empty list', () => {
      expect(getNextSessionIndex([])).toBe(1);
    });

    it('test_single_session: returns 2 for single session', () => {
      const sessions = [createSession({ index: 1 })];
      expect(getNextSessionIndex(sessions)).toBe(2);
    });

    it('test_multiple_sessions: returns max + 1', () => {
      const sessions = [
        createSession({ index: 1 }),
        createSession({ index: 3 }),
        createSession({ index: 2 }),
      ];
      expect(getNextSessionIndex(sessions)).toBe(4);
    });

    it('test_gap_in_indices: handles gap in indices', () => {
      const sessions = [createSession({ index: 1 }), createSession({ index: 10 })];
      expect(getNextSessionIndex(sessions)).toBe(11);
    });
  });

  describe('countSessionsByStatus', () => {
    it('test_empty_list: returns zeros for empty list', () => {
      const counts = countSessionsByStatus([]);
      expect(counts.get('completed')).toBe(0);
      expect(counts.get('active')).toBe(0);
      expect(counts.get('failed')).toBe(0);
      expect(counts.get('queued')).toBe(0);
    });

    it('test_single_status: counts single status', () => {
      const sessions = [
        createSession({ status: 'completed' }),
        createSession({ status: 'completed' }),
      ];
      const counts = countSessionsByStatus(sessions);
      expect(counts.get('completed')).toBe(2);
      expect(counts.get('active')).toBe(0);
    });

    it('test_mixed_statuses: counts mixed statuses', () => {
      const sessions = createMultipleSessions();
      const counts = countSessionsByStatus(sessions);
      expect(counts.get('completed')).toBe(2);
      expect(counts.get('active')).toBe(1);
      expect(counts.get('queued')).toBe(1);
      expect(counts.get('failed')).toBe(0);
    });
  });

  describe('findFirstSessionWithStatus', () => {
    it('test_find_existing: finds first session with status', () => {
      const sessions = createMultipleSessions();
      const found = findFirstSessionWithStatus(sessions, 'completed');
      expect(found?.id).toBe('session-1');
    });

    it('test_find_nonexistent: returns undefined when not found', () => {
      const sessions = createMultipleSessions();
      const found = findFirstSessionWithStatus(sessions, 'failed');
      expect(found).toBeUndefined();
    });

    it('test_empty_list: returns undefined for empty list', () => {
      const found = findFirstSessionWithStatus([], 'active');
      expect(found).toBeUndefined();
    });
  });

  describe('findActiveSession', () => {
    it('test_find_active: finds active session', () => {
      const sessions = createMultipleSessions();
      const active = findActiveSession(sessions);
      expect(active?.id).toBe('session-3');
    });

    it('test_no_active: returns undefined when no active', () => {
      const sessions = [
        createSession({ status: 'completed' }),
        createSession({ status: 'queued' }),
      ];
      const active = findActiveSession(sessions);
      expect(active).toBeUndefined();
    });
  });

  describe('sessionExists', () => {
    it('test_exists: returns true for existing session', () => {
      const sessions = createMultipleSessions();
      expect(sessionExists(sessions, 'session-2')).toBe(true);
    });

    it('test_not_exists: returns false for nonexistent session', () => {
      const sessions = createMultipleSessions();
      expect(sessionExists(sessions, 'session-99')).toBe(false);
    });

    it('test_empty_list: returns false for empty list', () => {
      expect(sessionExists([], 'session-1')).toBe(false);
    });
  });

  describe('findSessionById', () => {
    it('test_find_by_id: finds session by ID', () => {
      const sessions = createMultipleSessions();
      const found = findSessionById(sessions, 'session-2');
      expect(found?.label).toBe('Implementation');
    });

    it('test_not_found: returns undefined when not found', () => {
      const sessions = createMultipleSessions();
      const found = findSessionById(sessions, 'session-99');
      expect(found).toBeUndefined();
    });
  });

  describe('findSessionByIndex', () => {
    it('test_find_by_index: finds session by index', () => {
      const sessions = createMultipleSessions();
      const found = findSessionByIndex(sessions, 2);
      expect(found?.id).toBe('session-2');
    });

    it('test_not_found: returns undefined when not found', () => {
      const sessions = createMultipleSessions();
      const found = findSessionByIndex(sessions, 99);
      expect(found).toBeUndefined();
    });
  });

  describe('getPreviousSession', () => {
    it('test_get_previous: gets previous session', () => {
      const sessions = createMultipleSessions();
      const previous = getPreviousSession(sessions, 'session-2');
      expect(previous?.id).toBe('session-1');
    });

    it('test_at_start: returns undefined at start', () => {
      const sessions = createMultipleSessions();
      const previous = getPreviousSession(sessions, 'session-1');
      expect(previous).toBeUndefined();
    });

    it('test_not_found: returns undefined when current not found', () => {
      const sessions = createMultipleSessions();
      const previous = getPreviousSession(sessions, 'session-99');
      expect(previous).toBeUndefined();
    });
  });

  describe('getNextSession', () => {
    it('test_get_next: gets next session', () => {
      const sessions = createMultipleSessions();
      const next = getNextSession(sessions, 'session-2');
      expect(next?.id).toBe('session-3');
    });

    it('test_at_end: returns undefined at end', () => {
      const sessions = createMultipleSessions();
      const next = getNextSession(sessions, 'session-4');
      expect(next).toBeUndefined();
    });

    it('test_not_found: returns undefined when current not found', () => {
      const sessions = createMultipleSessions();
      const next = getNextSession(sessions, 'session-99');
      expect(next).toBeUndefined();
    });
  });

  // ===========================================================================
  // Basic Instantiation Tests
  // ===========================================================================

  describe('Instantiation', () => {
    it('test_create_with_config: creates with provided config', () => {
      const config = createConfig();
      const vm = new SessionTabsVM(config);

      expect(vm.taskId).toBe('task-1');
      expect(vm.sessionCount).toBe(4);
      expect(vm.selectedSessionId).toBe('session-3');
    });

    it('test_create_minimal: creates with minimal config', () => {
      const vm = new SessionTabsVM({ taskId: 'task-1' });

      expect(vm.taskId).toBe('task-1');
      expect(vm.sessionCount).toBe(0);
      expect(vm.selectedSessionId).toBeNull();
    });

    it('test_create_empty_sessions: creates with empty sessions array', () => {
      const vm = new SessionTabsVM({ taskId: 'task-1', sessions: [] });

      expect(vm.sessionCount).toBe(0);
      expect(vm.hasSessions).toBe(false);
    });

    it('test_auto_select_active: auto-selects active session', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: createMultipleSessions(),
        // No selectedSessionId provided
      });

      expect(vm.selectedSessionId).toBe('session-3'); // The active session
    });

    it('test_auto_select_first: auto-selects first when no active', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: [
          createSession({ id: 's1', index: 1, status: 'completed' }),
          createSession({ id: 's2', index: 2, status: 'queued' }),
        ],
      });

      expect(vm.selectedSessionId).toBe('s1');
    });

    it('test_invalid_selection_corrected: corrects invalid selection', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: createMultipleSessions(),
        selectedSessionId: 'nonexistent',
      });

      // Should auto-select the first session
      expect(vm.selectedSessionId).toBe('session-1');
    });

    it('test_sessions_sorted: sessions are sorted by index', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: [
          createSession({ id: 's3', index: 3 }),
          createSession({ id: 's1', index: 1 }),
          createSession({ id: 's2', index: 2 }),
        ],
      });

      const sessions = vm.sessions;
      expect(sessions[0]!.id).toBe('s1');
      expect(sessions[1]!.id).toBe('s2');
      expect(sessions[2]!.id).toBe('s3');
    });
  });

  // ===========================================================================
  // Identity Accessor Tests
  // ===========================================================================

  describe('Identity Accessors', () => {
    it('test_get_task_id: gets task ID', () => {
      const vm = new SessionTabsVM(createConfig({ taskId: 'my-task-123' }));
      expect(vm.taskId).toBe('my-task-123');
    });

    it('test_set_task_id: sets task ID', () => {
      const vm = new SessionTabsVM(createConfig());
      vm.setTaskId('new-task-456');
      expect(vm.taskId).toBe('new-task-456');
    });
  });

  // ===========================================================================
  // Session List Accessor Tests
  // ===========================================================================

  describe('Session List Accessors', () => {
    it('test_get_sessions: returns copy of sessions', () => {
      const vm = new SessionTabsVM(createConfig());
      const sessions = vm.sessions;

      expect(sessions.length).toBe(4);
      // Verify it's a copy
      sessions[0]!.label = 'Modified';
      expect(vm.sessions[0]!.label).toBe('Planning');
    });

    it('test_session_count: returns correct count', () => {
      const vm = new SessionTabsVM(createConfig());
      expect(vm.sessionCount).toBe(4);
    });

    it('test_has_sessions_true: returns true when sessions exist', () => {
      const vm = new SessionTabsVM(createConfig());
      expect(vm.hasSessions).toBe(true);
    });

    it('test_has_sessions_false: returns false when empty', () => {
      const vm = new SessionTabsVM({ taskId: 'task-1' });
      expect(vm.hasSessions).toBe(false);
    });

    it('test_has_multiple_sessions_true: returns true for multiple', () => {
      const vm = new SessionTabsVM(createConfig());
      expect(vm.hasMultipleSessions).toBe(true);
    });

    it('test_has_multiple_sessions_false: returns false for one', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: [createSession()],
      });
      expect(vm.hasMultipleSessions).toBe(false);
    });

    it('test_first_session: gets first session', () => {
      const vm = new SessionTabsVM(createConfig());
      expect(vm.firstSession?.id).toBe('session-1');
    });

    it('test_first_session_empty: returns undefined when empty', () => {
      const vm = new SessionTabsVM({ taskId: 'task-1' });
      expect(vm.firstSession).toBeUndefined();
    });

    it('test_last_session: gets last session', () => {
      const vm = new SessionTabsVM(createConfig());
      expect(vm.lastSession?.id).toBe('session-4');
    });

    it('test_last_session_empty: returns undefined when empty', () => {
      const vm = new SessionTabsVM({ taskId: 'task-1' });
      expect(vm.lastSession).toBeUndefined();
    });
  });

  // ===========================================================================
  // Session States Tests
  // ===========================================================================

  describe('Session States', () => {
    it('test_get_session_states: returns map of states', () => {
      const vm = new SessionTabsVM(createConfig());
      const states = vm.sessionStates;

      expect(states.get('session-1')).toBe('completed');
      expect(states.get('session-2')).toBe('completed');
      expect(states.get('session-3')).toBe('active');
      expect(states.get('session-4')).toBe('queued');
    });

    it('test_get_session_state: gets state by ID', () => {
      const vm = new SessionTabsVM(createConfig());
      expect(vm.getSessionState('session-3')).toBe('active');
    });

    it('test_get_session_state_not_found: returns undefined', () => {
      const vm = new SessionTabsVM(createConfig());
      expect(vm.getSessionState('nonexistent')).toBeUndefined();
    });
  });

  // ===========================================================================
  // Selection Accessor Tests
  // ===========================================================================

  describe('Selection Accessors', () => {
    it('test_get_selected_session_id: gets selected ID', () => {
      const vm = new SessionTabsVM(createConfig({ selectedSessionId: 'session-2' }));
      expect(vm.selectedSessionId).toBe('session-2');
    });

    it('test_get_selected_session: gets selected session', () => {
      const vm = new SessionTabsVM(createConfig({ selectedSessionId: 'session-2' }));
      expect(vm.selectedSession?.label).toBe('Implementation');
    });

    it('test_get_selected_session_null: returns undefined when none selected', () => {
      const vm = new SessionTabsVM({ taskId: 'task-1' });
      expect(vm.selectedSession).toBeUndefined();
    });

    it('test_selected_session_index: gets selected index', () => {
      const vm = new SessionTabsVM(createConfig({ selectedSessionId: 'session-3' }));
      expect(vm.selectedSessionIndex).toBe(3);
    });

    it('test_selected_session_index_null: returns null when none selected', () => {
      const vm = new SessionTabsVM({ taskId: 'task-1' });
      expect(vm.selectedSessionIndex).toBeNull();
    });

    it('test_has_selection_true: returns true when selected', () => {
      const vm = new SessionTabsVM(createConfig());
      expect(vm.hasSelection).toBe(true);
    });

    it('test_has_selection_false: returns false when none selected', () => {
      const vm = new SessionTabsVM({ taskId: 'task-1' });
      expect(vm.hasSelection).toBe(false);
    });

    it('test_is_selected_true: returns true for selected session', () => {
      const vm = new SessionTabsVM(createConfig({ selectedSessionId: 'session-2' }));
      expect(vm.isSelected('session-2')).toBe(true);
    });

    it('test_is_selected_false: returns false for unselected session', () => {
      const vm = new SessionTabsVM(createConfig({ selectedSessionId: 'session-2' }));
      expect(vm.isSelected('session-1')).toBe(false);
    });

    it('test_is_first_selected: checks if first is selected', () => {
      const vm = new SessionTabsVM(createConfig({ selectedSessionId: 'session-1' }));
      expect(vm.isFirstSelected).toBe(true);
      expect(vm.isLastSelected).toBe(false);
    });

    it('test_is_last_selected: checks if last is selected', () => {
      const vm = new SessionTabsVM(createConfig({ selectedSessionId: 'session-4' }));
      expect(vm.isLastSelected).toBe(true);
      expect(vm.isFirstSelected).toBe(false);
    });
  });

  // ===========================================================================
  // Status Counts Tests
  // ===========================================================================

  describe('Status Counts', () => {
    it('test_status_counts: gets correct counts', () => {
      const vm = new SessionTabsVM(createConfig());
      const counts = vm.statusCounts;

      expect(counts.get('completed')).toBe(2);
      expect(counts.get('active')).toBe(1);
      expect(counts.get('failed')).toBe(0);
      expect(counts.get('queued')).toBe(1);
    });

    it('test_completed_count: gets completed count', () => {
      const vm = new SessionTabsVM(createConfig());
      expect(vm.completedCount).toBe(2);
    });

    it('test_active_count: gets active count', () => {
      const vm = new SessionTabsVM(createConfig());
      expect(vm.activeCount).toBe(1);
    });

    it('test_failed_count: gets failed count', () => {
      const vm = new SessionTabsVM(createConfig());
      expect(vm.failedCount).toBe(0);
    });

    it('test_queued_count: gets queued count', () => {
      const vm = new SessionTabsVM(createConfig());
      expect(vm.queuedCount).toBe(1);
    });

    it('test_has_active_session_true: returns true when active exists', () => {
      const vm = new SessionTabsVM(createConfig());
      expect(vm.hasActiveSession).toBe(true);
    });

    it('test_has_active_session_false: returns false when no active', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: [createSession({ status: 'completed' })],
      });
      expect(vm.hasActiveSession).toBe(false);
    });

    it('test_active_session: gets active session', () => {
      const vm = new SessionTabsVM(createConfig());
      expect(vm.activeSession?.id).toBe('session-3');
    });

    it('test_active_session_none: returns undefined when no active', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: [createSession({ status: 'queued' })],
      });
      expect(vm.activeSession).toBeUndefined();
    });

    it('test_has_failed_session_true: returns true when failed exists', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: [createSession({ status: 'failed' })],
      });
      expect(vm.hasFailedSession).toBe(true);
    });

    it('test_has_failed_session_false: returns false when no failed', () => {
      const vm = new SessionTabsVM(createConfig());
      expect(vm.hasFailedSession).toBe(false);
    });

    it('test_all_completed_true: returns true when all completed', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: [
          createSession({ id: 's1', status: 'completed' }),
          createSession({ id: 's2', status: 'completed' }),
        ],
      });
      expect(vm.allCompleted).toBe(true);
    });

    it('test_all_completed_false: returns false when not all completed', () => {
      const vm = new SessionTabsVM(createConfig());
      expect(vm.allCompleted).toBe(false);
    });

    it('test_all_completed_empty: returns false for empty list', () => {
      const vm = new SessionTabsVM({ taskId: 'task-1' });
      expect(vm.allCompleted).toBe(false);
    });

    it('test_all_terminal_true: returns true when all terminal', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: [
          createSession({ id: 's1', status: 'completed' }),
          createSession({ id: 's2', status: 'failed' }),
        ],
      });
      expect(vm.allTerminal).toBe(true);
    });

    it('test_all_terminal_false: returns false when not all terminal', () => {
      const vm = new SessionTabsVM(createConfig());
      expect(vm.allTerminal).toBe(false);
    });
  });

  // ===========================================================================
  // Session Selection Methods Tests
  // ===========================================================================

  describe('Session Selection Methods', () => {
    it('test_select_session: selects session by ID', () => {
      const config = createConfig({ selectedSessionId: 'session-1' });
      const vm = new SessionTabsVM(config);

      const result = vm.selectSession('session-2');

      expect(result).toBe(true);
      expect(vm.selectedSessionId).toBe('session-2');
      expect(config.onSessionSelect).toHaveBeenCalledWith('session-2');
    });

    it('test_select_session_already_selected: returns false when already selected', () => {
      const config = createConfig({ selectedSessionId: 'session-2' });
      const vm = new SessionTabsVM(config);

      const result = vm.selectSession('session-2');

      expect(result).toBe(false);
      expect(config.onSessionSelect).not.toHaveBeenCalled();
    });

    it('test_select_session_not_found: returns false when not found', () => {
      const config = createConfig();
      const vm = new SessionTabsVM(config);

      const result = vm.selectSession('nonexistent');

      expect(result).toBe(false);
      expect(config.onSessionSelect).not.toHaveBeenCalled();
    });

    it('test_select_session_by_index: selects by index', () => {
      const vm = new SessionTabsVM(createConfig({ selectedSessionId: 'session-1' }));

      const result = vm.selectSessionByIndex(3);

      expect(result).toBe(true);
      expect(vm.selectedSessionId).toBe('session-3');
    });

    it('test_select_session_by_index_not_found: returns false', () => {
      const vm = new SessionTabsVM(createConfig());

      const result = vm.selectSessionByIndex(99);

      expect(result).toBe(false);
    });

    it('test_select_first: selects first session', () => {
      const vm = new SessionTabsVM(createConfig({ selectedSessionId: 'session-3' }));

      const result = vm.selectFirst();

      expect(result).toBe(true);
      expect(vm.selectedSessionId).toBe('session-1');
    });

    it('test_select_first_empty: returns false when empty', () => {
      const vm = new SessionTabsVM({ taskId: 'task-1' });

      const result = vm.selectFirst();

      expect(result).toBe(false);
    });

    it('test_select_last: selects last session', () => {
      const vm = new SessionTabsVM(createConfig({ selectedSessionId: 'session-1' }));

      const result = vm.selectLast();

      expect(result).toBe(true);
      expect(vm.selectedSessionId).toBe('session-4');
    });

    it('test_select_last_empty: returns false when empty', () => {
      const vm = new SessionTabsVM({ taskId: 'task-1' });

      const result = vm.selectLast();

      expect(result).toBe(false);
    });

    it('test_select_previous: selects previous session', () => {
      const vm = new SessionTabsVM(createConfig({ selectedSessionId: 'session-3' }));

      const result = vm.selectPrevious();

      expect(result).toBe(true);
      expect(vm.selectedSessionId).toBe('session-2');
    });

    it('test_select_previous_at_start: returns false at start', () => {
      const vm = new SessionTabsVM(createConfig({ selectedSessionId: 'session-1' }));

      const result = vm.selectPrevious();

      expect(result).toBe(false);
      expect(vm.selectedSessionId).toBe('session-1');
    });

    it('test_select_previous_no_selection: returns false', () => {
      const vm = new SessionTabsVM({ taskId: 'task-1' });

      const result = vm.selectPrevious();

      expect(result).toBe(false);
    });

    it('test_select_next: selects next session', () => {
      const vm = new SessionTabsVM(createConfig({ selectedSessionId: 'session-2' }));

      const result = vm.selectNext();

      expect(result).toBe(true);
      expect(vm.selectedSessionId).toBe('session-3');
    });

    it('test_select_next_at_end: returns false at end', () => {
      const vm = new SessionTabsVM(createConfig({ selectedSessionId: 'session-4' }));

      const result = vm.selectNext();

      expect(result).toBe(false);
      expect(vm.selectedSessionId).toBe('session-4');
    });

    it('test_select_next_no_selection: returns false', () => {
      const vm = new SessionTabsVM({ taskId: 'task-1' });

      const result = vm.selectNext();

      expect(result).toBe(false);
    });

    it('test_select_active: selects active session', () => {
      const vm = new SessionTabsVM(createConfig({ selectedSessionId: 'session-1' }));

      const result = vm.selectActive();

      expect(result).toBe(true);
      expect(vm.selectedSessionId).toBe('session-3');
    });

    it('test_select_active_no_active: returns false', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: [createSession({ status: 'completed' })],
        selectedSessionId: 'session-1',
      });

      const result = vm.selectActive();

      expect(result).toBe(false);
    });

    it('test_clear_selection: clears selection', () => {
      const vm = new SessionTabsVM(createConfig());

      vm.clearSelection();

      expect(vm.selectedSessionId).toBeNull();
      expect(vm.hasSelection).toBe(false);
    });
  });

  // ===========================================================================
  // Session Management Methods Tests
  // ===========================================================================

  describe('Session Management Methods', () => {
    it('test_add_session: adds a new session', () => {
      const config = createConfig();
      const vm = new SessionTabsVM(config);

      const session = vm.addSession({ id: 'session-5', label: 'Testing' });

      expect(session).not.toBeNull();
      expect(session?.id).toBe('session-5');
      expect(session?.label).toBe('Testing');
      expect(session?.status).toBe('queued');
      expect(session?.index).toBe(5);
      expect(vm.sessionCount).toBe(5);
      expect(config.onSessionAdded).toHaveBeenCalled();
    });

    it('test_add_session_default_label: uses default label', () => {
      const vm = new SessionTabsVM({ taskId: 'task-1' });

      const session = vm.addSession({ id: 'session-1' });

      expect(session?.label).toBe('Session 1');
    });

    it('test_add_session_default_status: uses queued status', () => {
      const vm = new SessionTabsVM({ taskId: 'task-1' });

      const session = vm.addSession({ id: 'session-1' });

      expect(session?.status).toBe('queued');
    });

    it('test_add_session_custom_status: uses provided status', () => {
      const vm = new SessionTabsVM({ taskId: 'task-1' });

      const session = vm.addSession({ id: 'session-1', status: 'active' });

      expect(session?.status).toBe('active');
    });

    it('test_add_session_custom_index: uses provided index', () => {
      const vm = new SessionTabsVM({ taskId: 'task-1' });

      const session = vm.addSession({ id: 'session-1', index: 10 });

      expect(session?.index).toBe(10);
    });

    it('test_add_session_duplicate_id: returns null for duplicate', () => {
      const vm = new SessionTabsVM(createConfig());

      const session = vm.addSession({ id: 'session-1' });

      expect(session).toBeNull();
    });

    it('test_add_first_session_auto_selects: auto-selects first added session', () => {
      const vm = new SessionTabsVM({ taskId: 'task-1' });

      vm.addSession({ id: 'session-1' });

      expect(vm.selectedSessionId).toBe('session-1');
    });

    it('test_remove_session: removes session', () => {
      const config = createConfig();
      const vm = new SessionTabsVM(config);

      const result = vm.removeSession('session-2');

      expect(result).toBe(true);
      expect(vm.sessionCount).toBe(3);
      expect(vm.hasSession('session-2')).toBe(false);
      expect(config.onSessionRemoved).toHaveBeenCalledWith('session-2');
    });

    it('test_remove_session_not_found: returns false', () => {
      const vm = new SessionTabsVM(createConfig());

      const result = vm.removeSession('nonexistent');

      expect(result).toBe(false);
    });

    it('test_remove_selected_session: updates selection', () => {
      const vm = new SessionTabsVM(createConfig({ selectedSessionId: 'session-2' }));

      vm.removeSession('session-2');

      // Should select the next session in the same position
      expect(vm.selectedSessionId).toBe('session-3');
    });

    it('test_remove_last_session: clears selection', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: [createSession()],
        selectedSessionId: 'session-1',
      });

      vm.removeSession('session-1');

      expect(vm.selectedSessionId).toBeNull();
      expect(vm.sessionCount).toBe(0);
    });

    it('test_update_session_state: updates state', () => {
      const config = createConfig();
      const vm = new SessionTabsVM(config);

      const result = vm.updateSessionState('session-3', 'completed');

      expect(result).toBe(true);
      expect(vm.getSessionState('session-3')).toBe('completed');
      expect(config.onSessionStateChange).toHaveBeenCalledWith('session-3', 'completed');
    });

    it('test_update_session_state_same: returns false when unchanged', () => {
      const config = createConfig();
      const vm = new SessionTabsVM(config);

      const result = vm.updateSessionState('session-3', 'active');

      expect(result).toBe(false);
      expect(config.onSessionStateChange).not.toHaveBeenCalled();
    });

    it('test_update_session_state_not_found: returns false', () => {
      const vm = new SessionTabsVM(createConfig());

      const result = vm.updateSessionState('nonexistent', 'completed');

      expect(result).toBe(false);
    });

    it('test_update_session_label: updates label', () => {
      const vm = new SessionTabsVM(createConfig());

      const result = vm.updateSessionLabel('session-1', 'New Label');

      expect(result).toBe(true);
      expect(vm.getSession('session-1')?.label).toBe('New Label');
    });

    it('test_update_session_label_not_found: returns false', () => {
      const vm = new SessionTabsVM(createConfig());

      const result = vm.updateSessionLabel('nonexistent', 'New Label');

      expect(result).toBe(false);
    });

    it('test_reorder_sessions: reorders sessions', () => {
      const vm = new SessionTabsVM(createConfig());

      vm.reorderSessions([
        { id: 'session-1', index: 3 },
        { id: 'session-3', index: 1 },
      ]);

      const sessions = vm.sessions;
      expect(sessions[0]!.id).toBe('session-3');
      expect(sessions[2]!.id).toBe('session-1');
    });

    it('test_clear_sessions: clears all sessions', () => {
      const vm = new SessionTabsVM(createConfig());

      vm.clearSessions();

      expect(vm.sessionCount).toBe(0);
      expect(vm.selectedSessionId).toBeNull();
    });

    it('test_set_sessions: replaces all sessions', () => {
      const vm = new SessionTabsVM(createConfig());
      const newSessions = [
        createSession({ id: 'new-1', index: 1 }),
        createSession({ id: 'new-2', index: 2 }),
      ];

      vm.setSessions(newSessions);

      expect(vm.sessionCount).toBe(2);
      expect(vm.hasSession('new-1')).toBe(true);
      expect(vm.hasSession('session-1')).toBe(false);
    });

    it('test_set_sessions_preserve_selection: preserves selection if possible', () => {
      const vm = new SessionTabsVM(createConfig({ selectedSessionId: 'session-2' }));
      const newSessions = [
        createSession({ id: 'session-2', index: 1, status: 'active' }),
        createSession({ id: 'new-1', index: 2 }),
      ];

      vm.setSessions(newSessions, true);

      expect(vm.selectedSessionId).toBe('session-2');
    });

    it('test_set_sessions_no_preserve: does not preserve selection', () => {
      const vm = new SessionTabsVM(createConfig({ selectedSessionId: 'session-2' }));
      const newSessions = [
        createSession({ id: 'new-1', index: 1 }),
        createSession({ id: 'new-2', index: 2, status: 'active' }),
      ];

      vm.setSessions(newSessions, false);

      // Should select active session
      expect(vm.selectedSessionId).toBe('new-2');
    });
  });

  // ===========================================================================
  // Lookup Methods Tests
  // ===========================================================================

  describe('Lookup Methods', () => {
    it('test_get_session: gets session by ID', () => {
      const vm = new SessionTabsVM(createConfig());

      const session = vm.getSession('session-2');

      expect(session?.label).toBe('Implementation');
    });

    it('test_get_session_not_found: returns undefined', () => {
      const vm = new SessionTabsVM(createConfig());

      const session = vm.getSession('nonexistent');

      expect(session).toBeUndefined();
    });

    it('test_get_session_by_index: gets session by index', () => {
      const vm = new SessionTabsVM(createConfig());

      const session = vm.getSessionByIndex(3);

      expect(session?.id).toBe('session-3');
    });

    it('test_get_session_by_index_not_found: returns undefined', () => {
      const vm = new SessionTabsVM(createConfig());

      const session = vm.getSessionByIndex(99);

      expect(session).toBeUndefined();
    });

    it('test_has_session_true: returns true for existing', () => {
      const vm = new SessionTabsVM(createConfig());
      expect(vm.hasSession('session-2')).toBe(true);
    });

    it('test_has_session_false: returns false for nonexistent', () => {
      const vm = new SessionTabsVM(createConfig());
      expect(vm.hasSession('nonexistent')).toBe(false);
    });

    it('test_get_index_of: gets index of session', () => {
      const vm = new SessionTabsVM(createConfig());
      expect(vm.getIndexOf('session-3')).toBe(3);
    });

    it('test_get_index_of_not_found: returns undefined', () => {
      const vm = new SessionTabsVM(createConfig());
      expect(vm.getIndexOf('nonexistent')).toBeUndefined();
    });
  });

  // ===========================================================================
  // Callback Management Tests
  // ===========================================================================

  describe('Callback Management', () => {
    it('test_set_on_session_select: sets select callback', () => {
      const vm = new SessionTabsVM(createConfig({ selectedSessionId: 'session-1' }));
      const newCallback = vi.fn();

      vm.setOnSessionSelect(newCallback);
      vm.selectSession('session-2');

      expect(newCallback).toHaveBeenCalledWith('session-2');
    });

    it('test_set_on_session_state_change: sets state change callback', () => {
      const vm = new SessionTabsVM(createConfig());
      const newCallback = vi.fn();

      vm.setOnSessionStateChange(newCallback);
      vm.updateSessionState('session-3', 'completed');

      expect(newCallback).toHaveBeenCalledWith('session-3', 'completed');
    });

    it('test_set_on_session_added: sets added callback', () => {
      const vm = new SessionTabsVM(createConfig());
      const newCallback = vi.fn();

      vm.setOnSessionAdded(newCallback);
      vm.addSession({ id: 'new-session' });

      expect(newCallback).toHaveBeenCalled();
    });

    it('test_set_on_session_removed: sets removed callback', () => {
      const vm = new SessionTabsVM(createConfig());
      const newCallback = vi.fn();

      vm.setOnSessionRemoved(newCallback);
      vm.removeSession('session-1');

      expect(newCallback).toHaveBeenCalledWith('session-1');
    });

    it('test_clear_callbacks: clears all callbacks', () => {
      const config = createConfig({ selectedSessionId: 'session-1' });
      const vm = new SessionTabsVM(config);

      vm.setOnSessionSelect(undefined);
      vm.setOnSessionStateChange(undefined);
      vm.setOnSessionAdded(undefined);
      vm.setOnSessionRemoved(undefined);

      // Should not throw
      vm.selectSession('session-2');
      vm.updateSessionState('session-2', 'completed');
      vm.addSession({ id: 'new' });
      vm.removeSession('new');

      expect(config.onSessionSelect).not.toHaveBeenCalled();
    });
  });

  // ===========================================================================
  // Summary Tests
  // ===========================================================================

  describe('Summary', () => {
    it('test_summary_basic: includes basic info', () => {
      const vm = new SessionTabsVM(createConfig());
      const summary = vm.summary;

      expect(summary).toContain('Task task-1');
      expect(summary).toContain('4 session(s)');
      expect(summary).toContain('Review');
      expect(summary).toContain('active');
    });

    it('test_summary_status_counts: includes status counts', () => {
      const vm = new SessionTabsVM(createConfig());
      const summary = vm.summary;

      expect(summary).toContain('2 completed');
      expect(summary).toContain('1 active');
      expect(summary).toContain('1 queued');
    });

    it('test_summary_empty: handles empty sessions', () => {
      const vm = new SessionTabsVM({ taskId: 'task-1' });
      const summary = vm.summary;

      expect(summary).toContain('Task task-1');
      expect(summary).toContain('0 session(s)');
    });
  });

  // ===========================================================================
  // Edge Cases Tests
  // ===========================================================================

  describe('Edge Cases', () => {
    it('test_empty_task_id: handles empty task ID', () => {
      const vm = new SessionTabsVM({ taskId: '' });
      expect(vm.taskId).toBe('');
    });

    it('test_special_characters_in_ids: handles special characters', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-with-special-chars!@#',
        sessions: [createSession({ id: 'session-with-special-chars!@#' })],
      });

      expect(vm.hasSession('session-with-special-chars!@#')).toBe(true);
    });

    it('test_unicode_in_labels: handles unicode in labels', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: [createSession({ label: 'Session \u{1F680} Rocket' })],
      });

      expect(vm.sessions[0]!.label).toBe('Session \u{1F680} Rocket');
    });

    it('test_multiple_active_sessions: handles multiple active sessions', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: [
          createSession({ id: 's1', index: 1, status: 'active' }),
          createSession({ id: 's2', index: 2, status: 'active' }),
        ],
      });

      // activeCount should return 2
      expect(vm.activeCount).toBe(2);
      // activeSession returns the first one
      expect(vm.activeSession?.id).toBe('s1');
    });

    it('test_large_number_of_sessions: handles many sessions', () => {
      const sessions: SessionTab[] = [];
      for (let i = 1; i <= 100; i++) {
        sessions.push(createSession({ id: `session-${i}`, index: i }));
      }

      const vm = new SessionTabsVM({ taskId: 'task-1', sessions });

      expect(vm.sessionCount).toBe(100);
      expect(vm.getSessionByIndex(50)?.id).toBe('session-50');
    });

    it('test_rapid_selection_changes: handles rapid selection changes', () => {
      const vm = new SessionTabsVM(createConfig({ selectedSessionId: 'session-1' }));

      for (let i = 0; i < 10; i++) {
        vm.selectSession('session-1');
        vm.selectSession('session-2');
        vm.selectSession('session-3');
        vm.selectSession('session-4');
      }

      expect(vm.selectedSessionId).toBe('session-4');
    });

    it('test_rapid_state_changes: handles rapid state changes', () => {
      const vm = new SessionTabsVM(createConfig());

      for (const status of ALL_SESSION_STATUSES) {
        vm.updateSessionState('session-1', status);
        expect(vm.getSessionState('session-1')).toBe(status);
      }
    });

    it('test_remove_while_iterating: handles remove during iteration', () => {
      const vm = new SessionTabsVM(createConfig());

      // Get session IDs before removal
      const idsToRemove = vm.sessions.filter(s => s.status === 'completed').map(s => s.id);

      // Remove completed sessions
      for (const id of idsToRemove) {
        vm.removeSession(id);
      }

      expect(vm.completedCount).toBe(0);
      expect(vm.sessionCount).toBe(2);
    });

    it('test_add_remove_same_id: handles add after remove', () => {
      const vm = new SessionTabsVM(createConfig());

      vm.removeSession('session-1');
      const session = vm.addSession({ id: 'session-1', label: 'New Session 1' });

      expect(session).not.toBeNull();
      expect(vm.getSession('session-1')?.label).toBe('New Session 1');
    });
  });

  // ===========================================================================
  // Status Indicator Tests
  // ===========================================================================

  describe('Tab Indicators (Status-based)', () => {
    it('test_completed_indicator: completed sessions return completed status', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: [createSession({ status: 'completed' })],
      });

      expect(vm.sessions[0]!.status).toBe('completed');
    });

    it('test_active_indicator: active sessions return active status', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: [createSession({ status: 'active' })],
      });

      expect(vm.sessions[0]!.status).toBe('active');
    });

    it('test_failed_indicator: failed sessions return failed status', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: [createSession({ status: 'failed' })],
      });

      expect(vm.sessions[0]!.status).toBe('failed');
    });

    it('test_queued_indicator: queued sessions return queued status', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: [createSession({ status: 'queued' })],
      });

      expect(vm.sessions[0]!.status).toBe('queued');
    });

    it('test_all_indicators_in_task: task with all status types', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: [
          createSession({ id: 's1', index: 1, status: 'completed' }),
          createSession({ id: 's2', index: 2, status: 'active' }),
          createSession({ id: 's3', index: 3, status: 'failed' }),
          createSession({ id: 's4', index: 4, status: 'queued' }),
        ],
      });

      expect(vm.getSessionState('s1')).toBe('completed');
      expect(vm.getSessionState('s2')).toBe('active');
      expect(vm.getSessionState('s3')).toBe('failed');
      expect(vm.getSessionState('s4')).toBe('queued');
    });

    it('test_indicator_transition: status transition from queued to active to completed', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: [createSession({ status: 'queued' })],
      });

      expect(vm.sessions[0]!.status).toBe('queued');

      vm.updateSessionState('session-1', 'active');
      expect(vm.getSessionState('session-1')).toBe('active');

      vm.updateSessionState('session-1', 'completed');
      expect(vm.getSessionState('session-1')).toBe('completed');
    });

    it('test_indicator_transition_to_failed: status transition to failed', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: [createSession({ status: 'active' })],
      });

      vm.updateSessionState('session-1', 'failed');
      expect(vm.getSessionState('session-1')).toBe('failed');
    });
  });

  // ===========================================================================
  // Integration Tests
  // ===========================================================================

  describe('Integration Tests', () => {
    it('test_typical_session_lifecycle: typical session lifecycle', () => {
      const config = createConfig({
        sessions: [],
      });
      const vm = new SessionTabsVM(config);

      // Start empty
      expect(vm.sessionCount).toBe(0);

      // Add planning session
      vm.addSession({ id: 's1', label: 'Planning' });
      expect(vm.sessionCount).toBe(1);
      expect(vm.selectedSessionId).toBe('s1');

      // Planning starts
      vm.updateSessionState('s1', 'active');
      expect(vm.hasActiveSession).toBe(true);

      // Planning completes, implementation starts
      vm.updateSessionState('s1', 'completed');
      vm.addSession({ id: 's2', label: 'Implementation', status: 'active' });
      expect(vm.completedCount).toBe(1);
      expect(vm.activeCount).toBe(1);

      // Switch to view planning
      vm.selectSession('s1');
      expect(vm.selectedSessionId).toBe('s1');
      expect(vm.selectedSession?.status).toBe('completed');

      // Switch back to active
      vm.selectActive();
      expect(vm.selectedSessionId).toBe('s2');

      // Implementation completes
      vm.updateSessionState('s2', 'completed');
      expect(vm.allCompleted).toBe(true);
    });

    it('test_session_failure_handling: handles session failure', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: [
          createSession({ id: 's1', index: 1, status: 'completed' }),
          createSession({ id: 's2', index: 2, status: 'active' }),
        ],
        selectedSessionId: 's2',
      });

      // Session fails
      vm.updateSessionState('s2', 'failed');

      expect(vm.hasFailedSession).toBe(true);
      expect(vm.allCompleted).toBe(false);
      expect(vm.allTerminal).toBe(true);
    });

    it('test_navigation_workflow: navigation through sessions', () => {
      const vm = new SessionTabsVM(createConfig({ selectedSessionId: 'session-1' }));

      // Navigate forward
      vm.selectNext();
      expect(vm.selectedSessionId).toBe('session-2');

      vm.selectNext();
      expect(vm.selectedSessionId).toBe('session-3');

      // Navigate backward
      vm.selectPrevious();
      expect(vm.selectedSessionId).toBe('session-2');

      // Jump to first/last
      vm.selectLast();
      expect(vm.selectedSessionId).toBe('session-4');

      vm.selectFirst();
      expect(vm.selectedSessionId).toBe('session-1');

      // Select by index
      vm.selectSessionByIndex(3);
      expect(vm.selectedSessionId).toBe('session-3');
    });

    it('test_bulk_operations: bulk session operations', () => {
      const vm = new SessionTabsVM({ taskId: 'task-1' });

      // Add multiple sessions
      for (let i = 1; i <= 5; i++) {
        vm.addSession({ id: `s${i}` });
      }
      expect(vm.sessionCount).toBe(5);

      // Update all to active
      for (let i = 1; i <= 5; i++) {
        vm.updateSessionState(`s${i}`, 'active');
      }
      expect(vm.activeCount).toBe(5);

      // Complete all
      for (let i = 1; i <= 5; i++) {
        vm.updateSessionState(`s${i}`, 'completed');
      }
      expect(vm.allCompleted).toBe(true);

      // Remove odd-indexed sessions
      vm.removeSession('s1');
      vm.removeSession('s3');
      vm.removeSession('s5');
      expect(vm.sessionCount).toBe(2);
    });

    it('test_replace_sessions: replacing session list', () => {
      const vm = new SessionTabsVM(createConfig());

      // Keep reference to old count
      const oldCount = vm.sessionCount;
      expect(oldCount).toBe(4);

      // Replace with new sessions
      vm.setSessions([
        createSession({ id: 'new-1', index: 1, status: 'active', label: 'New Session 1' }),
        createSession({ id: 'new-2', index: 2, status: 'queued', label: 'New Session 2' }),
      ]);

      expect(vm.sessionCount).toBe(2);
      expect(vm.hasSession('session-1')).toBe(false);
      expect(vm.hasSession('new-1')).toBe(true);
      // Active session should be selected
      expect(vm.selectedSessionId).toBe('new-1');
    });
  });

  // ===========================================================================
  // Sub-Session Management Tests
  // ===========================================================================

  describe('Sub-Session Management', () => {
    /**
     * Creates a session hierarchy for sub-session testing.
     */
    function createSessionHierarchy(): SessionTab[] {
      return [
        {
          id: 'root',
          index: 1,
          status: 'completed',
          label: 'Main Session',
          parentId: null,
          depth: 0,
        },
        {
          id: 'child-1',
          index: 2,
          status: 'active',
          label: 'Fix auth',
          parentId: 'root',
          depth: 1,
          createdAt: '2026-01-01T10:00:00Z',
        },
        {
          id: 'child-2',
          index: 3,
          status: 'queued',
          label: 'Add tests',
          parentId: 'root',
          depth: 1,
          createdAt: '2026-01-01T11:00:00Z',
        },
        {
          id: 'grandchild-1',
          index: 4,
          status: 'queued',
          label: 'Add validation',
          parentId: 'child-1',
          depth: 2,
          createdAt: '2026-01-01T12:00:00Z',
        },
      ];
    }

    it('test_parent_session: gets parent session of selected', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: createSessionHierarchy(),
        selectedSessionId: 'child-1',
      });

      expect(vm.parentSession?.id).toBe('root');
    });

    it('test_parent_session_null_for_root: returns undefined for root session', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: createSessionHierarchy(),
        selectedSessionId: 'root',
      });

      expect(vm.parentSession).toBeUndefined();
    });

    it('test_child_sessions: gets child sessions of selected', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: createSessionHierarchy(),
        selectedSessionId: 'root',
      });

      expect(vm.childSessions.length).toBe(2);
      expect(vm.childSessions.map(s => s.id).sort()).toEqual(['child-1', 'child-2']);
    });

    it('test_child_sessions_empty: returns empty for leaf', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: createSessionHierarchy(),
        selectedSessionId: 'grandchild-1',
      });

      expect(vm.childSessions.length).toBe(0);
    });

    it('test_siblings: gets sibling sessions', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: createSessionHierarchy(),
        selectedSessionId: 'child-1',
      });

      expect(vm.siblings.length).toBe(2);
      expect(vm.siblings.map(s => s.id)).toEqual(['child-1', 'child-2']);
    });

    it('test_breadcrumb_path: gets path from root to selected', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: createSessionHierarchy(),
        selectedSessionId: 'grandchild-1',
      });

      const path = vm.breadcrumbPath;
      expect(path.length).toBe(3);
      expect(path.map(s => s.id)).toEqual(['root', 'child-1', 'grandchild-1']);
    });

    it('test_selected_session_depth: calculates correct depth', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: createSessionHierarchy(),
        selectedSessionId: 'grandchild-1',
      });

      expect(vm.selectedSessionDepth).toBe(2);
    });

    it('test_is_sub_session: returns true for non-root', () => {
      const vmChild = new SessionTabsVM({
        taskId: 'task-1',
        sessions: createSessionHierarchy(),
        selectedSessionId: 'child-1',
      });
      expect(vmChild.isSubSession).toBe(true);

      const vmRoot = new SessionTabsVM({
        taskId: 'task-1',
        sessions: createSessionHierarchy(),
        selectedSessionId: 'root',
      });
      expect(vmRoot.isSubSession).toBe(false);
    });

    it('test_selected_has_children: checks if selected has children', () => {
      const vmWithChildren = new SessionTabsVM({
        taskId: 'task-1',
        sessions: createSessionHierarchy(),
        selectedSessionId: 'root',
      });
      expect(vmWithChildren.selectedHasChildren).toBe(true);

      const vmWithoutChildren = new SessionTabsVM({
        taskId: 'task-1',
        sessions: createSessionHierarchy(),
        selectedSessionId: 'grandchild-1',
      });
      expect(vmWithoutChildren.selectedHasChildren).toBe(false);
    });

    it('test_create_sub_session: creates a new sub-session', () => {
      const onSubSessionCreated = vi.fn();
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: createSessionHierarchy(),
        selectedSessionId: 'root',
        onSubSessionCreated,
      });

      const initialCount = vm.sessionCount;
      const newSession = vm.createSubSession({
        parentId: 'root',
        forkPoint: 5,
        instructions: 'Fix the authentication bug',
      });

      expect(newSession).not.toBeNull();
      expect(newSession?.parentId).toBe('root');
      expect(newSession?.depth).toBe(1);
      expect(newSession?.label).toBe('Fix the authentication bug');
      expect(newSession?.forkPoint).toBe(5);
      expect(vm.sessionCount).toBe(initialCount + 1);
      expect(onSubSessionCreated).toHaveBeenCalledWith(
        expect.objectContaining({ parentId: 'root' }),
        'root',
      );
    });

    it('test_create_sub_session_truncates_long_name: truncates long instructions', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: createSessionHierarchy(),
        selectedSessionId: 'root',
      });

      const longInstructions =
        'This is a very long instruction that should be truncated when used as a session name because it exceeds the maximum length';
      const newSession = vm.createSubSession({
        parentId: 'root',
        forkPoint: 5,
        instructions: longInstructions,
      });

      expect(newSession?.label.length).toBeLessThanOrEqual(43); // 40 + 3 for ellipsis
      expect(newSession?.label.endsWith('...')).toBe(true);
    });

    it('test_create_sub_session_invalid_parent: returns null for invalid parent', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: createSessionHierarchy(),
        selectedSessionId: 'root',
      });

      const newSession = vm.createSubSession({
        parentId: 'non-existent',
        forkPoint: 5,
        instructions: 'Test',
      });

      expect(newSession).toBeNull();
    });

    it('test_get_parent_of: gets parent by session ID', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: createSessionHierarchy(),
      });

      expect(vm.getParentOf('child-1')?.id).toBe('root');
      expect(vm.getParentOf('root')).toBeUndefined();
    });

    it('test_get_children_of: gets children by parent ID', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: createSessionHierarchy(),
      });

      const children = vm.getChildrenOf('root');
      expect(children.length).toBe(2);
    });

    it('test_get_siblings_of: gets siblings by session ID', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: createSessionHierarchy(),
      });

      const siblings = vm.getSiblingsOf('child-1');
      expect(siblings.length).toBe(2);
    });

    it('test_get_path_to: gets breadcrumb path to session', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: createSessionHierarchy(),
      });

      const path = vm.getPathTo('grandchild-1');
      expect(path.map(s => s.id)).toEqual(['root', 'child-1', 'grandchild-1']);
    });

    it('test_get_depth_of: gets depth of any session', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: createSessionHierarchy(),
      });

      expect(vm.getDepthOf('root')).toBe(0);
      expect(vm.getDepthOf('child-1')).toBe(1);
      expect(vm.getDepthOf('grandchild-1')).toBe(2);
    });

    it('test_get_descendants_of: gets all descendants', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: createSessionHierarchy(),
      });

      const descendants = vm.getDescendantsOf('root');
      expect(descendants.length).toBe(3);
      expect(descendants.map(s => s.id).sort()).toEqual(['child-1', 'child-2', 'grandchild-1']);
    });

    it('test_navigate_to_parent: navigates to parent session', () => {
      const onSessionSelect = vi.fn();
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: createSessionHierarchy(),
        selectedSessionId: 'child-1',
        onSessionSelect,
      });

      const result = vm.navigateToParent();

      expect(result).toBe(true);
      expect(vm.selectedSessionId).toBe('root');
      expect(onSessionSelect).toHaveBeenCalledWith('root');
    });

    it('test_navigate_to_parent_from_root: returns false from root', () => {
      const onSessionSelect = vi.fn();
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: createSessionHierarchy(),
        selectedSessionId: 'root',
        onSessionSelect,
      });

      const result = vm.navigateToParent();

      expect(result).toBe(false);
      expect(vm.selectedSessionId).toBe('root');
    });

    it('test_root_session: gets root session', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: createSessionHierarchy(),
      });

      expect(vm.rootSession?.id).toBe('root');
    });

    it('test_navigate_to_root: navigates to root session', () => {
      const onSessionSelect = vi.fn();
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: createSessionHierarchy(),
        selectedSessionId: 'grandchild-1',
        onSessionSelect,
      });

      const result = vm.navigateToRoot();

      expect(result).toBe(true);
      expect(vm.selectedSessionId).toBe('root');
      expect(onSessionSelect).toHaveBeenCalledWith('root');
    });
  });

  // ===========================================================================
  // Boundary Tests
  // ===========================================================================

  describe('Boundary Tests', () => {
    it('test_min_session_index: minimum index is 1', () => {
      const vm = new SessionTabsVM({ taskId: 'task-1' });
      const session = vm.addSession({ id: 's1' });
      expect(session?.index).toBe(1);
    });

    it('test_single_session: handles single session correctly', () => {
      const vm = new SessionTabsVM({
        taskId: 'task-1',
        sessions: [createSession()],
      });

      expect(vm.hasMultipleSessions).toBe(false);
      expect(vm.isFirstSelected).toBe(true);
      expect(vm.isLastSelected).toBe(true);
      expect(vm.selectPrevious()).toBe(false);
      expect(vm.selectNext()).toBe(false);
    });

    it('test_selection_at_boundaries: selection at boundaries', () => {
      const vm = new SessionTabsVM(createConfig());

      // At start
      vm.selectFirst();
      expect(vm.selectPrevious()).toBe(false);
      expect(vm.isFirstSelected).toBe(true);

      // At end
      vm.selectLast();
      expect(vm.selectNext()).toBe(false);
      expect(vm.isLastSelected).toBe(true);
    });

    it('test_status_count_zero: all status counts can be zero', () => {
      const vm = new SessionTabsVM({ taskId: 'task-1' });

      expect(vm.completedCount).toBe(0);
      expect(vm.activeCount).toBe(0);
      expect(vm.failedCount).toBe(0);
      expect(vm.queuedCount).toBe(0);
    });
  });
});
