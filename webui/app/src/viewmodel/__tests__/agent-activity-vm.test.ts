/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * AgentActivity ViewModel Tests
 *
 * Comprehensive test suite for agent activity display logic covering:
 * - Event-to-row conversion (icon mapping, field preservation)
 * - Row computation for all event types (thinking, tool, file_edit)
 * - Overflow handling (truncation, count computation)
 * - ViewModel getters (title, hasEvents, eventCount, rows, overflow)
 * - Edge cases (empty events, single event, large event lists)
 * - viewProps assembly
 * - update method
 *
 * Pure unit tests -- no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect } from 'vitest';
import {
  AgentActivityVM,
  type AgentActivityVMConfig,
  type AgentActivityViewProps,
  type AgentEvent,
  type ActivityRow,
  getEventIcon,
  eventToRow,
  eventsToRows,
  computeVisibleRows,
} from '../agent-activity-vm';

// =============================================================================
// Test fixtures
// =============================================================================

/** Creates a thinking event with sensible defaults. */
function createThinkingEvent(overrides?: Partial<AgentEvent>): AgentEvent {
  return {
    timestamp: '10:23:15',
    type: 'thinking',
    content: 'Analyzing the codebase structure',
    ...overrides,
  };
}

/** Creates a tool execution event with sensible defaults. */
function createToolEvent(overrides?: Partial<AgentEvent>): AgentEvent {
  return {
    timestamp: '10:23:45',
    type: 'tool',
    content: 'Running cargo check',
    lastLine: 'Finished dev target(s) in 2.34s',
    ...overrides,
  };
}

/** Creates a file edit event with sensible defaults. */
function createFileEditEvent(overrides?: Partial<AgentEvent>): AgentEvent {
  return {
    timestamp: '10:24:12',
    type: 'file_edit',
    content: 'Modified src/main.rs (+5 -2)',
    ...overrides,
  };
}

/** Creates a minimal AgentActivityVMConfig fixture. */
function createTestConfig(overrides?: Partial<AgentActivityVMConfig>): AgentActivityVMConfig {
  return {
    events: [],
    ...overrides,
  };
}

// =============================================================================
// Tests
// =============================================================================

describe('AgentActivity ViewModel Tests', () => {
  // ---------------------------------------------------------------------------
  // getEventIcon
  // ---------------------------------------------------------------------------
  describe('getEventIcon', () => {
    it('test_icon_thinking: returns thought bubble emoji for thinking events', () => {
      expect(getEventIcon('thinking')).toBe('\u{1F4AD}');
    });

    it('test_icon_tool: returns wrench emoji for tool events', () => {
      expect(getEventIcon('tool')).toBe('\u{1F527}');
    });

    it('test_icon_file_edit: returns notepad emoji for file_edit events', () => {
      expect(getEventIcon('file_edit')).toBe('\u{1F4DD}');
    });
  });

  // ---------------------------------------------------------------------------
  // eventToRow
  // ---------------------------------------------------------------------------
  describe('eventToRow', () => {
    it('test_thinking_row: converts thinking event to row with correct fields', () => {
      const event = createThinkingEvent();
      const row = eventToRow(event);

      expect(row.type).toBe('thinking');
      expect(row.icon).toBe('\u{1F4AD}');
      expect(row.timestamp).toBe('10:23:15');
      expect(row.content).toBe('Analyzing the codebase structure');
      expect(row.lastLine).toBeUndefined();
    });

    it('test_tool_row: converts tool event to row preserving lastLine', () => {
      const event = createToolEvent();
      const row = eventToRow(event);

      expect(row.type).toBe('tool');
      expect(row.icon).toBe('\u{1F527}');
      expect(row.timestamp).toBe('10:23:45');
      expect(row.content).toBe('Running cargo check');
      expect(row.lastLine).toBe('Finished dev target(s) in 2.34s');
    });

    it('test_tool_row_no_lastline: converts tool event without lastLine', () => {
      const { lastLine: _, ...eventWithoutLastLine } = createToolEvent();
      const event = { ...eventWithoutLastLine } as Parameters<typeof eventToRow>[0];
      const row = eventToRow(event);

      expect(row.type).toBe('tool');
      expect(row.lastLine).toBeUndefined();
    });

    it('test_file_edit_row: converts file_edit event to row without lastLine', () => {
      const event = createFileEditEvent();
      const row = eventToRow(event);

      expect(row.type).toBe('file_edit');
      expect(row.icon).toBe('\u{1F4DD}');
      expect(row.timestamp).toBe('10:24:12');
      expect(row.content).toBe('Modified src/main.rs (+5 -2)');
      expect(row.lastLine).toBeUndefined();
    });

    it('test_file_edit_ignores_lastline: file_edit event lastLine field is ignored', () => {
      // Even if the raw event has lastLine, file_edit rows should not include it
      const event: AgentEvent = {
        timestamp: '10:24:12',
        type: 'file_edit',
        content: 'Modified src/main.rs (+5 -2)',
        lastLine: 'should be ignored',
      };
      const row = eventToRow(event);
      expect(row.lastLine).toBeUndefined();
    });
  });

  // ---------------------------------------------------------------------------
  // eventsToRows
  // ---------------------------------------------------------------------------
  describe('eventsToRows', () => {
    it('test_empty_events: returns empty array for no events', () => {
      expect(eventsToRows([])).toEqual([]);
    });

    it('test_single_event: returns single row', () => {
      const events = [createThinkingEvent()];
      const rows = eventsToRows(events);
      expect(rows).toHaveLength(1);
      expect(rows[0]!.type).toBe('thinking');
    });

    it('test_multiple_events: preserves order and maps all types', () => {
      const events = [createThinkingEvent(), createToolEvent(), createFileEditEvent()];
      const rows = eventsToRows(events);

      expect(rows).toHaveLength(3);
      expect(rows[0]!.type).toBe('thinking');
      expect(rows[1]!.type).toBe('tool');
      expect(rows[2]!.type).toBe('file_edit');
    });

    it('test_preserves_timestamps: each row keeps its original timestamp', () => {
      const events = [
        createThinkingEvent({ timestamp: '09:00:00' }),
        createToolEvent({ timestamp: '09:01:00' }),
        createFileEditEvent({ timestamp: '09:02:00' }),
      ];
      const rows = eventsToRows(events);

      expect(rows[0]!.timestamp).toBe('09:00:00');
      expect(rows[1]!.timestamp).toBe('09:01:00');
      expect(rows[2]!.timestamp).toBe('09:02:00');
    });
  });

  // ---------------------------------------------------------------------------
  // computeVisibleRows
  // ---------------------------------------------------------------------------
  describe('computeVisibleRows', () => {
    it('test_no_overflow_empty: empty rows produce no overflow', () => {
      const result = computeVisibleRows([], 10);
      expect(result.visibleRows).toEqual([]);
      expect(result.overflowCount).toBe(0);
    });

    it('test_no_overflow_under_limit: rows under limit are all visible', () => {
      const rows: ActivityRow[] = [
        eventToRow(createThinkingEvent()),
        eventToRow(createToolEvent()),
      ];
      const result = computeVisibleRows(rows, 10);
      expect(result.visibleRows).toHaveLength(2);
      expect(result.overflowCount).toBe(0);
    });

    it('test_no_overflow_at_limit: rows exactly at limit are all visible', () => {
      const rows: ActivityRow[] = [
        eventToRow(createThinkingEvent()),
        eventToRow(createToolEvent()),
        eventToRow(createFileEditEvent()),
      ];
      const result = computeVisibleRows(rows, 3);
      expect(result.visibleRows).toHaveLength(3);
      expect(result.overflowCount).toBe(0);
    });

    it('test_overflow_above_limit: truncates to last N rows', () => {
      const rows: ActivityRow[] = [
        eventToRow(createThinkingEvent({ timestamp: '10:00:00' })),
        eventToRow(createToolEvent({ timestamp: '10:01:00' })),
        eventToRow(createFileEditEvent({ timestamp: '10:02:00' })),
        eventToRow(createThinkingEvent({ timestamp: '10:03:00' })),
        eventToRow(createToolEvent({ timestamp: '10:04:00' })),
      ];
      const result = computeVisibleRows(rows, 3);

      expect(result.visibleRows).toHaveLength(3);
      expect(result.overflowCount).toBe(2);
      // Should keep the last 3 rows (most recent)
      expect(result.visibleRows[0]!.timestamp).toBe('10:02:00');
      expect(result.visibleRows[1]!.timestamp).toBe('10:03:00');
      expect(result.visibleRows[2]!.timestamp).toBe('10:04:00');
    });

    it('test_overflow_count_accuracy: overflowCount equals total minus visible', () => {
      const rows: ActivityRow[] = Array.from({ length: 20 }, (_, i) =>
        eventToRow(createThinkingEvent({ timestamp: `10:${String(i).padStart(2, '0')}:00` })),
      );
      const result = computeVisibleRows(rows, 5);

      expect(result.visibleRows).toHaveLength(5);
      expect(result.overflowCount).toBe(15);
    });

    it('test_overflow_maxvisible_one: limit of 1 shows only the last row', () => {
      const rows: ActivityRow[] = [
        eventToRow(createThinkingEvent({ timestamp: '10:00:00' })),
        eventToRow(createToolEvent({ timestamp: '10:01:00' })),
        eventToRow(createFileEditEvent({ timestamp: '10:02:00' })),
      ];
      const result = computeVisibleRows(rows, 1);

      expect(result.visibleRows).toHaveLength(1);
      expect(result.overflowCount).toBe(2);
      expect(result.visibleRows[0]!.timestamp).toBe('10:02:00');
    });
  });

  // ---------------------------------------------------------------------------
  // AgentActivityVM: basic getters
  // ---------------------------------------------------------------------------
  describe('AgentActivityVM Basic Getters', () => {
    it('test_vm_title: returns "Agent Activity"', () => {
      const vm = new AgentActivityVM(createTestConfig());
      expect(vm.title).toBe('Agent Activity');
    });

    it('test_vm_has_events_empty: returns false when no events', () => {
      const vm = new AgentActivityVM(createTestConfig({ events: [] }));
      expect(vm.hasEvents).toBe(false);
    });

    it('test_vm_has_events_nonempty: returns true when events exist', () => {
      const vm = new AgentActivityVM(createTestConfig({ events: [createThinkingEvent()] }));
      expect(vm.hasEvents).toBe(true);
    });

    it('test_vm_event_count_empty: returns 0 for no events', () => {
      const vm = new AgentActivityVM(createTestConfig({ events: [] }));
      expect(vm.eventCount).toBe(0);
    });

    it('test_vm_event_count_multiple: returns correct count', () => {
      const events = [createThinkingEvent(), createToolEvent(), createFileEditEvent()];
      const vm = new AgentActivityVM(createTestConfig({ events }));
      expect(vm.eventCount).toBe(3);
    });
  });

  // ---------------------------------------------------------------------------
  // AgentActivityVM: row computation
  // ---------------------------------------------------------------------------
  describe('AgentActivityVM Row Computation', () => {
    it('test_vm_rows_empty: returns empty rows for no events', () => {
      const vm = new AgentActivityVM(createTestConfig({ events: [] }));
      expect(vm.rows).toEqual([]);
    });

    it('test_vm_rows_single_thinking: produces one thinking row', () => {
      const vm = new AgentActivityVM(createTestConfig({ events: [createThinkingEvent()] }));
      const rows = vm.rows;
      expect(rows).toHaveLength(1);
      expect(rows[0]!.type).toBe('thinking');
      expect(rows[0]!.icon).toBe('\u{1F4AD}');
    });

    it('test_vm_rows_single_tool: produces one tool row with lastLine', () => {
      const vm = new AgentActivityVM(createTestConfig({ events: [createToolEvent()] }));
      const rows = vm.rows;
      expect(rows).toHaveLength(1);
      expect(rows[0]!.type).toBe('tool');
      expect(rows[0]!.lastLine).toBe('Finished dev target(s) in 2.34s');
    });

    it('test_vm_rows_single_file_edit: produces one file_edit row', () => {
      const vm = new AgentActivityVM(createTestConfig({ events: [createFileEditEvent()] }));
      const rows = vm.rows;
      expect(rows).toHaveLength(1);
      expect(rows[0]!.type).toBe('file_edit');
      expect(rows[0]!.lastLine).toBeUndefined();
    });

    it('test_vm_rows_mixed: produces correct rows for mixed event types', () => {
      const events = [createThinkingEvent(), createToolEvent(), createFileEditEvent()];
      const vm = new AgentActivityVM(createTestConfig({ events }));
      const rows = vm.rows;

      expect(rows).toHaveLength(3);
      expect(rows.map(r => r.type)).toEqual(['thinking', 'tool', 'file_edit']);
    });

    it('test_vm_all_rows_before_overflow: allRows returns all computed rows', () => {
      const events = Array.from({ length: 10 }, (_, i) =>
        createThinkingEvent({ timestamp: `10:${String(i).padStart(2, '0')}:00` }),
      );
      const vm = new AgentActivityVM(createTestConfig({ events, maxVisibleRows: 3 }));

      expect(vm.allRows).toHaveLength(10);
      // But rows (visible) should be truncated
      expect(vm.rows).toHaveLength(3);
    });
  });

  // ---------------------------------------------------------------------------
  // AgentActivityVM: overflow handling
  // ---------------------------------------------------------------------------
  describe('AgentActivityVM Overflow Handling', () => {
    it('test_vm_no_overflow_default: no overflow with few events and default limit', () => {
      const events = [createThinkingEvent(), createToolEvent()];
      const vm = new AgentActivityVM(createTestConfig({ events }));

      expect(vm.hasOverflow).toBe(false);
      expect(vm.overflowCount).toBe(0);
      expect(vm.rows).toHaveLength(2);
    });

    it('test_vm_overflow_custom_limit: overflow when events exceed custom limit', () => {
      const events = [
        createThinkingEvent({ timestamp: '10:00:00' }),
        createToolEvent({ timestamp: '10:01:00' }),
        createFileEditEvent({ timestamp: '10:02:00' }),
        createThinkingEvent({ timestamp: '10:03:00' }),
        createToolEvent({ timestamp: '10:04:00' }),
      ];
      const vm = new AgentActivityVM(createTestConfig({ events, maxVisibleRows: 2 }));

      expect(vm.hasOverflow).toBe(true);
      expect(vm.overflowCount).toBe(3);
      expect(vm.rows).toHaveLength(2);
      // Should show the last 2 events
      expect(vm.rows[0]!.timestamp).toBe('10:03:00');
      expect(vm.rows[1]!.timestamp).toBe('10:04:00');
    });

    it('test_vm_overflow_exactly_at_limit: no overflow when count equals limit', () => {
      const events = [createThinkingEvent(), createToolEvent(), createFileEditEvent()];
      const vm = new AgentActivityVM(createTestConfig({ events, maxVisibleRows: 3 }));

      expect(vm.hasOverflow).toBe(false);
      expect(vm.overflowCount).toBe(0);
      expect(vm.rows).toHaveLength(3);
    });
  });

  // ---------------------------------------------------------------------------
  // AgentActivityVM: viewProps assembly
  // ---------------------------------------------------------------------------
  describe('AgentActivityVM viewProps', () => {
    it('test_vm_view_props_empty: produces correct props for empty state', () => {
      const vm = new AgentActivityVM(createTestConfig({ events: [] }));
      const props: AgentActivityViewProps = vm.viewProps;

      expect(props.title).toBe('Agent Activity');
      expect(props.hasEvents).toBe(false);
      expect(props.eventCount).toBe(0);
      expect(props.rows).toEqual([]);
      expect(props.hasOverflow).toBe(false);
      expect(props.overflowCount).toBe(0);
    });

    it('test_vm_view_props_with_events: produces correct props with events', () => {
      const events = [
        createThinkingEvent({ timestamp: '10:00:00', content: 'Thinking...' }),
        createToolEvent({ timestamp: '10:01:00', content: 'Running test', lastLine: 'passed' }),
        createFileEditEvent({ timestamp: '10:02:00', content: 'Edited file.rs (+3 -1)' }),
      ];
      const vm = new AgentActivityVM(createTestConfig({ events }));
      const props = vm.viewProps;

      expect(props.title).toBe('Agent Activity');
      expect(props.hasEvents).toBe(true);
      expect(props.eventCount).toBe(3);
      expect(props.rows).toHaveLength(3);
      expect(props.hasOverflow).toBe(false);
      expect(props.overflowCount).toBe(0);

      // Verify row details
      expect(props.rows[0]!.type).toBe('thinking');
      expect(props.rows[0]!.content).toBe('Thinking...');
      expect(props.rows[1]!.type).toBe('tool');
      expect(props.rows[1]!.lastLine).toBe('passed');
      expect(props.rows[2]!.type).toBe('file_edit');
      expect(props.rows[2]!.content).toBe('Edited file.rs (+3 -1)');
    });

    it('test_vm_view_props_with_overflow: includes overflow info', () => {
      const events = Array.from({ length: 10 }, (_, i) =>
        createThinkingEvent({ timestamp: `10:${String(i).padStart(2, '0')}:00` }),
      );
      const vm = new AgentActivityVM(createTestConfig({ events, maxVisibleRows: 4 }));
      const props = vm.viewProps;

      expect(props.hasEvents).toBe(true);
      expect(props.eventCount).toBe(10);
      expect(props.rows).toHaveLength(4);
      expect(props.hasOverflow).toBe(true);
      expect(props.overflowCount).toBe(6);
    });
  });

  // ---------------------------------------------------------------------------
  // AgentActivityVM: update method
  // ---------------------------------------------------------------------------
  describe('AgentActivityVM Update', () => {
    it('test_vm_update_events: updates event list and recomputes', () => {
      const vm = new AgentActivityVM(createTestConfig({ events: [] }));
      expect(vm.hasEvents).toBe(false);
      expect(vm.eventCount).toBe(0);

      vm.update({ events: [createThinkingEvent(), createToolEvent()] });
      expect(vm.hasEvents).toBe(true);
      expect(vm.eventCount).toBe(2);
      expect(vm.rows).toHaveLength(2);
    });

    it('test_vm_update_max_visible: changing maxVisibleRows updates overflow', () => {
      const events = [
        createThinkingEvent(),
        createToolEvent(),
        createFileEditEvent(),
        createThinkingEvent({ timestamp: '10:30:00' }),
        createToolEvent({ timestamp: '10:31:00' }),
      ];
      const vm = new AgentActivityVM(createTestConfig({ events, maxVisibleRows: 5 }));
      expect(vm.hasOverflow).toBe(false);

      vm.update({ maxVisibleRows: 2 });
      expect(vm.hasOverflow).toBe(true);
      expect(vm.overflowCount).toBe(3);
      expect(vm.rows).toHaveLength(2);
    });

    it('test_vm_update_preserves_unmodified: partial update keeps other config', () => {
      const events = [createThinkingEvent()];
      const vm = new AgentActivityVM(createTestConfig({ events, maxVisibleRows: 10 }));

      vm.update({ maxVisibleRows: 5 });
      // Events should still be there
      expect(vm.hasEvents).toBe(true);
      expect(vm.eventCount).toBe(1);
    });
  });

  // ---------------------------------------------------------------------------
  // Edge cases
  // ---------------------------------------------------------------------------
  describe('Edge Cases', () => {
    it('test_edge_empty_content: handles event with empty content string', () => {
      const event = createThinkingEvent({ content: '' });
      const row = eventToRow(event);
      expect(row.content).toBe('');
    });

    it('test_edge_empty_timestamp: handles event with empty timestamp', () => {
      const event = createThinkingEvent({ timestamp: '' });
      const row = eventToRow(event);
      expect(row.timestamp).toBe('');
    });

    it('test_edge_tool_empty_lastline: handles tool event with empty lastLine', () => {
      const event = createToolEvent({ lastLine: '' });
      const row = eventToRow(event);
      // Empty string is falsy, but still a string value
      expect(row.lastLine).toBe('');
    });

    it('test_edge_very_long_content: handles event with very long content', () => {
      const longContent = 'x'.repeat(10000);
      const event = createThinkingEvent({ content: longContent });
      const row = eventToRow(event);
      expect(row.content).toBe(longContent);
      expect(row.content.length).toBe(10000);
    });

    it('test_edge_large_event_list: handles many events efficiently', () => {
      const events = Array.from({ length: 1000 }, (_, i) =>
        createThinkingEvent({
          timestamp: `${String(Math.floor(i / 60)).padStart(2, '0')}:${String(i % 60).padStart(2, '0')}:00`,
          content: `Event ${i}`,
        }),
      );
      const vm = new AgentActivityVM(createTestConfig({ events }));

      expect(vm.eventCount).toBe(1000);
      expect(vm.hasEvents).toBe(true);
      // Default maxVisibleRows = 50
      expect(vm.rows).toHaveLength(50);
      expect(vm.hasOverflow).toBe(true);
      expect(vm.overflowCount).toBe(950);
    });

    it('test_edge_single_event_no_overflow: single event never overflows', () => {
      const vm = new AgentActivityVM(
        createTestConfig({ events: [createThinkingEvent()], maxVisibleRows: 1 }),
      );

      expect(vm.rows).toHaveLength(1);
      expect(vm.hasOverflow).toBe(false);
      expect(vm.overflowCount).toBe(0);
    });

    it('test_edge_all_same_type: handles array of identical event types', () => {
      const events = Array.from({ length: 5 }, () => createFileEditEvent());
      const vm = new AgentActivityVM(createTestConfig({ events }));

      expect(vm.rows).toHaveLength(5);
      expect(vm.rows.every(r => r.type === 'file_edit')).toBe(true);
      expect(vm.rows.every(r => r.icon === '\u{1F4DD}')).toBe(true);
    });

    it('test_edge_icon_consistency: all row icons match their type', () => {
      const events = [createThinkingEvent(), createToolEvent(), createFileEditEvent()];
      const vm = new AgentActivityVM(createTestConfig({ events }));
      const rows = vm.rows;

      expect(rows[0]!.icon).toBe(getEventIcon('thinking'));
      expect(rows[1]!.icon).toBe(getEventIcon('tool'));
      expect(rows[2]!.icon).toBe(getEventIcon('file_edit'));
    });
  });

  // ---------------------------------------------------------------------------
  // Time-Travel and Branching
  // ---------------------------------------------------------------------------
  describe('Time-Travel and Branching', () => {
    it('test_vm_autoscroll_default: Auto-scroll is not paused by default', () => {
      const vm = new AgentActivityVM(createTestConfig({ events: [] }));
      expect(vm.isAutoScrollPaused).toBe(false);
    });

    it('test_vm_autoscroll_pause: pauseAutoScroll() sets isAutoScrollPaused to true', () => {
      const vm = new AgentActivityVM(createTestConfig({ events: [] }));
      vm.pauseAutoScroll();
      expect(vm.isAutoScrollPaused).toBe(true);
    });

    it('test_vm_autoscroll_resume: resumeAutoScroll() sets isAutoScrollPaused to false', () => {
      const vm = new AgentActivityVM(createTestConfig({ events: [] }));
      vm.pauseAutoScroll();
      expect(vm.isAutoScrollPaused).toBe(true);
      vm.resumeAutoScroll();
      expect(vm.isAutoScrollPaused).toBe(false);
    });

    it('test_vm_autoscroll_resume_clears_selection: Resuming auto-scroll clears event selection', () => {
      const events = [createThinkingEvent(), createToolEvent()];
      const vm = new AgentActivityVM(createTestConfig({ events }));
      vm.selectEventForBranch(0);
      expect(vm.selectedEventIndex).toBe(0);
      vm.resumeAutoScroll();
      expect(vm.selectedEventIndex).toBeNull();
    });

    it('test_vm_select_event_for_branch: selectEventForBranch() sets selectedEventIndex', () => {
      const events = [createThinkingEvent(), createToolEvent(), createFileEditEvent()];
      const vm = new AgentActivityVM(createTestConfig({ events }));
      vm.selectEventForBranch(1);
      expect(vm.selectedEventIndex).toBe(1);
    });

    it('test_vm_select_event_pauses_autoscroll: Selecting an event pauses auto-scroll', () => {
      const events = [createThinkingEvent(), createToolEvent()];
      const vm = new AgentActivityVM(createTestConfig({ events }));
      expect(vm.isAutoScrollPaused).toBe(false);
      vm.selectEventForBranch(0);
      expect(vm.isAutoScrollPaused).toBe(true);
    });

    it('test_vm_branch_point_calculation: branchPoint is selectedEventIndex when valid', () => {
      const events = [createThinkingEvent(), createToolEvent(), createFileEditEvent()];
      const vm = new AgentActivityVM(createTestConfig({ events }));
      vm.selectEventForBranch(2);
      expect(vm.branchPoint).toBe(2);
    });

    it('test_vm_branch_point_null_no_selection: branchPoint is null when no selection', () => {
      const events = [createThinkingEvent(), createToolEvent()];
      const vm = new AgentActivityVM(createTestConfig({ events }));
      expect(vm.branchPoint).toBeNull();
    });

    it('test_vm_can_branch_true: canBranch is true when valid selection exists', () => {
      const events = [createThinkingEvent(), createToolEvent()];
      const vm = new AgentActivityVM(createTestConfig({ events }));
      vm.selectEventForBranch(1);
      expect(vm.canBranch).toBe(true);
    });

    it('test_vm_can_branch_false_empty: canBranch is false when no events', () => {
      const vm = new AgentActivityVM(createTestConfig({ events: [] }));
      expect(vm.canBranch).toBe(false);
    });

    it('test_vm_can_branch_false_no_selection: canBranch is false when no selection', () => {
      const events = [createThinkingEvent(), createToolEvent()];
      const vm = new AgentActivityVM(createTestConfig({ events }));
      expect(vm.canBranch).toBe(false);
    });

    it('test_vm_clear_selection: clearSelection() resets selectedEventIndex to null', () => {
      const events = [createThinkingEvent(), createToolEvent()];
      const vm = new AgentActivityVM(createTestConfig({ events }));
      vm.selectEventForBranch(1);
      expect(vm.selectedEventIndex).toBe(1);
      vm.clearSelection();
      expect(vm.selectedEventIndex).toBeNull();
    });

    it('test_vm_navigate_to_event: navigateToEvent() updates navigation state', () => {
      const events = [
        createThinkingEvent({ timestamp: '10:00:00' }),
        createToolEvent({ timestamp: '10:01:00' }),
        createFileEditEvent({ timestamp: '10:02:00' }),
      ];
      const vm = new AgentActivityVM(createTestConfig({ events }));

      // Navigate to middle event - should change scroll position
      vm.navigateToEvent(1);
      expect(vm.scrollPosition).toBe('middle');
    });

    it('test_vm_navigate_pauses_autoscroll: navigateToEvent() pauses auto-scroll', () => {
      const events = [createThinkingEvent(), createToolEvent()];
      const vm = new AgentActivityVM(createTestConfig({ events }));
      expect(vm.isAutoScrollPaused).toBe(false);
      vm.navigateToEvent(0);
      expect(vm.isAutoScrollPaused).toBe(true);
    });

    it('test_vm_branchable_events: getBranchableEvents() returns indices of all non-thinking events', () => {
      const events = [
        createThinkingEvent(), // 0 - not branchable
        createToolEvent(), // 1 - branchable
        createThinkingEvent(), // 2 - not branchable
        createFileEditEvent(), // 3 - branchable
        createToolEvent(), // 4 - branchable
      ];
      const vm = new AgentActivityVM(createTestConfig({ events }));
      const branchable = vm.getBranchableEvents();
      expect(branchable).toEqual([1, 3, 4]);
    });

    it('test_vm_select_out_of_range: Selecting index out of range is ignored', () => {
      const events = [createThinkingEvent(), createToolEvent()];
      const vm = new AgentActivityVM(createTestConfig({ events }));

      // Select out of range - should be ignored
      vm.selectEventForBranch(10);
      expect(vm.selectedEventIndex).toBeNull();

      // Negative index - should be ignored
      vm.selectEventForBranch(-1);
      expect(vm.selectedEventIndex).toBeNull();

      // Auto-scroll should not be paused for invalid selections
      expect(vm.isAutoScrollPaused).toBe(false);
    });

    it('test_vm_navigate_out_of_range: Navigating to index out of range is ignored', () => {
      const events = [createThinkingEvent(), createToolEvent()];
      const vm = new AgentActivityVM(createTestConfig({ events }));

      // Navigate out of range - should be ignored
      vm.navigateToEvent(10);
      expect(vm.scrollPosition).toBe('bottom'); // Default position unchanged

      // Negative index - should be ignored
      vm.navigateToEvent(-1);
      expect(vm.scrollPosition).toBe('bottom');

      // Auto-scroll should not be paused for invalid navigation
      expect(vm.isAutoScrollPaused).toBe(false);
    });

    it('test_vm_scroll_position_default: scrollPosition is "bottom" by default (newest at bottom)', () => {
      const events = [createThinkingEvent(), createToolEvent()];
      const vm = new AgentActivityVM(createTestConfig({ events }));
      expect(vm.scrollPosition).toBe('bottom');
    });

    it('test_vm_scroll_position_top: scrollPosition is "top" when at first event', () => {
      const events = [
        createThinkingEvent({ timestamp: '10:00:00' }),
        createToolEvent({ timestamp: '10:01:00' }),
        createFileEditEvent({ timestamp: '10:02:00' }),
      ];
      const vm = new AgentActivityVM(createTestConfig({ events }));
      vm.navigateToEvent(0);
      expect(vm.scrollPosition).toBe('top');
    });

    it('test_vm_scroll_position_custom: scrollPosition is "custom" when paused at arbitrary position', () => {
      const events = [createThinkingEvent(), createToolEvent()];
      const vm = new AgentActivityVM(createTestConfig({ events }));

      // Just pause without navigating to a specific event
      vm.pauseAutoScroll();
      expect(vm.scrollPosition).toBe('custom');
    });
  });

  // ---------------------------------------------------------------------------
  // Time-Travel and Branching Edge Cases
  // ---------------------------------------------------------------------------
  describe('Time-Travel and Branching Edge Cases', () => {
    it('test_vm_branch_empty_events: Branching operations safe with no events', () => {
      const vm = new AgentActivityVM(createTestConfig({ events: [] }));

      // All branching operations should be safe with empty events
      vm.selectEventForBranch(0);
      expect(vm.selectedEventIndex).toBeNull();
      expect(vm.branchPoint).toBeNull();
      expect(vm.canBranch).toBe(false);

      vm.navigateToEvent(0);
      expect(vm.scrollPosition).toBe('bottom'); // No navigation happened

      const branchable = vm.getBranchableEvents();
      expect(branchable).toEqual([]);
    });

    it('test_vm_branch_single_event: Branching from single event timeline', () => {
      const vm = new AgentActivityVM(createTestConfig({ events: [createToolEvent()] }));

      // Can select the only event
      vm.selectEventForBranch(0);
      expect(vm.selectedEventIndex).toBe(0);
      expect(vm.branchPoint).toBe(0);
      expect(vm.canBranch).toBe(true);

      // Navigate to the only event should set position to both top and bottom (edge case)
      vm.navigateToEvent(0);
      // With single event at index 0, it's both first and last
      // Our implementation: index 0 = 'top' takes precedence
      expect(vm.scrollPosition).toBe('top');

      // Branchable events for tool event
      const branchable = vm.getBranchableEvents();
      expect(branchable).toEqual([0]);
    });

    it('test_vm_select_last_event: Selecting the most recent event', () => {
      const events = [
        createThinkingEvent({ timestamp: '10:00:00' }),
        createToolEvent({ timestamp: '10:01:00' }),
        createFileEditEvent({ timestamp: '10:02:00' }),
      ];
      const vm = new AgentActivityVM(createTestConfig({ events }));

      // Select last event
      vm.selectEventForBranch(2);
      expect(vm.selectedEventIndex).toBe(2);
      expect(vm.branchPoint).toBe(2);
      expect(vm.canBranch).toBe(true);
    });

    it('test_vm_select_first_event: Selecting the oldest event', () => {
      const events = [
        createThinkingEvent({ timestamp: '10:00:00' }),
        createToolEvent({ timestamp: '10:01:00' }),
        createFileEditEvent({ timestamp: '10:02:00' }),
      ];
      const vm = new AgentActivityVM(createTestConfig({ events }));

      // Select first event
      vm.selectEventForBranch(0);
      expect(vm.selectedEventIndex).toBe(0);
      expect(vm.branchPoint).toBe(0);
      expect(vm.canBranch).toBe(true);
    });

    it('test_vm_consecutive_selections: Multiple selection changes tracked correctly', () => {
      const events = [
        createThinkingEvent({ timestamp: '10:00:00' }),
        createToolEvent({ timestamp: '10:01:00' }),
        createFileEditEvent({ timestamp: '10:02:00' }),
        createToolEvent({ timestamp: '10:03:00' }),
        createFileEditEvent({ timestamp: '10:04:00' }),
      ];
      const vm = new AgentActivityVM(createTestConfig({ events }));

      // Make multiple consecutive selections
      vm.selectEventForBranch(0);
      expect(vm.selectedEventIndex).toBe(0);

      vm.selectEventForBranch(2);
      expect(vm.selectedEventIndex).toBe(2);

      vm.selectEventForBranch(4);
      expect(vm.selectedEventIndex).toBe(4);

      // Clear and select again
      vm.clearSelection();
      expect(vm.selectedEventIndex).toBeNull();

      vm.selectEventForBranch(1);
      expect(vm.selectedEventIndex).toBe(1);
    });

    it('test_vm_pause_resume_cycle: Multiple pause/resume cycles work correctly', () => {
      const events = [createThinkingEvent(), createToolEvent()];
      const vm = new AgentActivityVM(createTestConfig({ events }));

      // First cycle
      expect(vm.isAutoScrollPaused).toBe(false);
      vm.pauseAutoScroll();
      expect(vm.isAutoScrollPaused).toBe(true);
      vm.resumeAutoScroll();
      expect(vm.isAutoScrollPaused).toBe(false);

      // Second cycle with selection
      vm.selectEventForBranch(0);
      expect(vm.isAutoScrollPaused).toBe(true);
      expect(vm.selectedEventIndex).toBe(0);
      vm.resumeAutoScroll();
      expect(vm.isAutoScrollPaused).toBe(false);
      expect(vm.selectedEventIndex).toBeNull();

      // Third cycle
      vm.pauseAutoScroll();
      expect(vm.isAutoScrollPaused).toBe(true);
      vm.pauseAutoScroll(); // Double pause is idempotent
      expect(vm.isAutoScrollPaused).toBe(true);
      vm.resumeAutoScroll();
      expect(vm.isAutoScrollPaused).toBe(false);
      vm.resumeAutoScroll(); // Double resume is idempotent
      expect(vm.isAutoScrollPaused).toBe(false);
    });

    it('test_vm_scroll_position_middle: scrollPosition is "middle" when navigated to middle event', () => {
      const events = [
        createThinkingEvent({ timestamp: '10:00:00' }),
        createToolEvent({ timestamp: '10:01:00' }),
        createFileEditEvent({ timestamp: '10:02:00' }),
        createToolEvent({ timestamp: '10:03:00' }),
        createFileEditEvent({ timestamp: '10:04:00' }),
      ];
      const vm = new AgentActivityVM(createTestConfig({ events }));

      vm.navigateToEvent(2);
      expect(vm.scrollPosition).toBe('middle');
    });

    it('test_vm_navigate_to_last_event: navigating to last event sets position to bottom', () => {
      const events = [
        createThinkingEvent({ timestamp: '10:00:00' }),
        createToolEvent({ timestamp: '10:01:00' }),
        createFileEditEvent({ timestamp: '10:02:00' }),
      ];
      const vm = new AgentActivityVM(createTestConfig({ events }));

      vm.navigateToEvent(2); // Last event
      expect(vm.scrollPosition).toBe('bottom');
      // But auto-scroll should still be paused
      expect(vm.isAutoScrollPaused).toBe(true);
    });

    it('test_vm_branchable_events_all_thinking: returns empty when all events are thinking', () => {
      const events = [
        createThinkingEvent({ timestamp: '10:00:00' }),
        createThinkingEvent({ timestamp: '10:01:00' }),
        createThinkingEvent({ timestamp: '10:02:00' }),
      ];
      const vm = new AgentActivityVM(createTestConfig({ events }));
      const branchable = vm.getBranchableEvents();
      expect(branchable).toEqual([]);
    });

    it('test_vm_branchable_events_no_thinking: returns all indices when no thinking events', () => {
      const events = [
        createToolEvent({ timestamp: '10:00:00' }),
        createFileEditEvent({ timestamp: '10:01:00' }),
        createToolEvent({ timestamp: '10:02:00' }),
      ];
      const vm = new AgentActivityVM(createTestConfig({ events }));
      const branchable = vm.getBranchableEvents();
      expect(branchable).toEqual([0, 1, 2]);
    });

    it('test_vm_selection_persistence_through_update: selection persists after config update', () => {
      const events = [createThinkingEvent(), createToolEvent(), createFileEditEvent()];
      const vm = new AgentActivityVM(createTestConfig({ events }));

      vm.selectEventForBranch(1);
      expect(vm.selectedEventIndex).toBe(1);

      // Update config with new events
      vm.update({
        events: [...events, createToolEvent({ timestamp: '10:05:00' })],
      });

      // Selection should persist
      expect(vm.selectedEventIndex).toBe(1);
      expect(vm.branchPoint).toBe(1);
      expect(vm.canBranch).toBe(true);
    });

    it('test_vm_clear_selection_preserves_pause: clearing selection does not resume auto-scroll', () => {
      const events = [createThinkingEvent(), createToolEvent()];
      const vm = new AgentActivityVM(createTestConfig({ events }));

      vm.selectEventForBranch(0);
      expect(vm.isAutoScrollPaused).toBe(true);
      expect(vm.selectedEventIndex).toBe(0);

      vm.clearSelection();
      expect(vm.selectedEventIndex).toBeNull();
      // Auto-scroll should still be paused
      expect(vm.isAutoScrollPaused).toBe(true);
    });
  });
});
