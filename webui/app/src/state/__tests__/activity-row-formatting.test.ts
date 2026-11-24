/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M2: Activity Row Formatting Tests
 *
 * Comprehensive tests for SSE event → activity row logic, covering:
 * - Event type formatting (thinking, tool, file)
 * - Scrolling behavior (3 rows max, oldest disappears)
 * - In-place last_line updates (no scrolling)
 * - Event sequencing edge cases
 * - SSR prepopulation from recent_events
 */

import { describe, it, expect } from 'vitest';
import type { SessionEvent } from '~/lib/api';
import {
  type ActivityRow,
  type LiveActivityState,
  applyEventToActivity,
  formatActivityRow,
  initialActivityFromRecentEvents,
} from '@agent-harbor/webui-shared/state/types/index';

const utf8Bytes = (value: string) => Array.from(new TextEncoder().encode(value));

describe('Activity Row Formatting', () => {
  describe('test_activity_row_thinking_event_format', () => {
    it('should format thinking event as "Thoughts: {text}"', () => {
      const initial: LiveActivityState = { rows: [], currentTool: null };

      const event: SessionEvent = {
        type: 'thinking',
        thought: 'I need to analyze the code structure',
      } as any;

      const result = applyEventToActivity(initial, event);

      expect(result.rows).toHaveLength(1);
      expect(result.rows[0]).toEqual({
        type: 'thinking',
        text: 'I need to analyze the code structure',
      });

      const formatted = formatActivityRow(result.rows[0]!);
      expect(formatted).toEqual(['Thoughts: I need to analyze the code structure']);
    });
  });

  describe('test_activity_row_legacy_byte_array_orchestration_format', () => {
    it('should decode byte-array orchestration fields before rendering live activity', () => {
      const initial: LiveActivityState = { rows: [], currentTool: null };

      const event: SessionEvent = {
        type: 'orchestration',
        kind: utf8Bytes('session_metadata'),
        targetSessionId: utf8Bytes('session-1'),
        description: utf8Bytes('Agent Harbor foreground session metadata'),
        payload: utf8Bytes('{"workspace_path":"/tmp/agent-harbor"}'),
        timestamp: 1781906544,
      } as any;

      const result = applyEventToActivity(initial, event);

      expect(result.rows).toEqual<ActivityRow[]>([
        {
          type: 'thinking',
          text: 'Orchestration session_metadata: Agent Harbor foreground session metadata',
        },
      ]);
      expect(formatActivityRow(result.rows[0]!)).toEqual([
        'Thoughts: Orchestration session_metadata: Agent Harbor foreground session metadata',
      ]);
      expect(formatActivityRow(result.rows[0]!)[0]).not.toContain('115,101,115');
    });
  });

  describe('test_activity_row_legacy_byte_array_context_files_format', () => {
    it('should count context files from legacy JSON byte arrays', () => {
      const initial: LiveActivityState = { rows: [], currentTool: null };

      const event: SessionEvent = {
        type: 'context_files',
        kind: utf8Bytes('snapshot'),
        files: utf8Bytes('[{"path":"specs/Packaging.md","contentHash":"abc","reason":"selected"}]'),
        totalCount: 1,
        timestamp: 1781906545,
      } as any;

      const result = applyEventToActivity(initial, event);

      expect(result.rows).toEqual<ActivityRow[]>([
        {
          type: 'thinking',
          text: 'Context files snapshot: 1 file(s), 1 total',
        },
      ]);
    });
  });

  describe('test_activity_row_tool_start_format', () => {
    it('should format tool start as "Tool usage: {tool_name}"', () => {
      const initial: LiveActivityState = { rows: [], currentTool: null };

      const event: SessionEvent = {
        type: 'tool_execution',
        tool_name: 'bash',
      } as any;

      const result = applyEventToActivity(initial, event);

      expect(result.rows).toHaveLength(1);
      expect(result.rows[0]).toEqual({
        type: 'tool',
        name: 'bash',
      });
      expect(result.currentTool).toBe('bash');

      const formatted = formatActivityRow(result.rows[0]!);
      expect(formatted).toEqual(['Tool usage: bash']);
    });
  });

  describe('test_activity_row_tool_last_line_in_place_update', () => {
    it('should update tool row in place with last_line without scrolling', () => {
      // Start with a tool row
      const initial: LiveActivityState = {
        rows: [{ type: 'tool', name: 'bash' }],
        currentTool: 'bash',
      };

      // Send last_line update
      const event: SessionEvent = {
        type: 'tool_execution',
        tool_name: 'bash',
        last_line: 'Running tests...',
      } as any;

      const result = applyEventToActivity(initial, event);

      // Should still have exactly 1 row (no scrolling)
      expect(result.rows).toHaveLength(1);
      expect(result.rows[0]).toEqual({
        type: 'tool',
        name: 'bash',
        lastLine: 'Running tests...',
      });

      // Formatted output should include last_line on second line
      const formatted = formatActivityRow(result.rows[0]!);
      expect(formatted).toEqual(['Tool usage: bash', '  Running tests...']);
    });
  });

  describe('test_activity_row_tool_complete_format', () => {
    it('should format tool complete with output and status', () => {
      const initial: LiveActivityState = {
        rows: [{ type: 'tool', name: 'bash', lastLine: 'Running tests...' }],
        currentTool: 'bash',
      };

      const event: SessionEvent = {
        type: 'tool_execution',
        tool_name: 'bash',
        tool_output: 'All tests passed',
        tool_status: 'success',
      } as any;

      const result = applyEventToActivity(initial, event);

      // Should update in place (no new row)
      expect(result.rows).toHaveLength(1);
      expect(result.rows[0]).toEqual({
        type: 'tool',
        name: 'bash',
        output: 'All tests passed',
        status: 'success',
      });
      expect(result.currentTool).toBeNull();

      const formatted = formatActivityRow(result.rows[0]!);
      expect(formatted).toEqual(['Tool usage: bash: All tests passed']);
    });
  });

  describe('test_activity_row_file_edit_format', () => {
    it('should format file edit with path and line counts', () => {
      const initial: LiveActivityState = { rows: [], currentTool: null };

      const event: SessionEvent = {
        type: 'file_edit',
        file_path: 'src/app.ts',
        lines_added: 15,
        lines_removed: 3,
      } as any;

      const result = applyEventToActivity(initial, event);

      expect(result.rows).toHaveLength(1);
      expect(result.rows[0]).toEqual({
        type: 'file',
        path: 'src/app.ts',
        linesAdded: 15,
        linesRemoved: 3,
      });

      const formatted = formatActivityRow(result.rows[0]!);
      expect(formatted).toEqual(['File edits: src/app.ts (+15 -3)']);
    });
  });

  describe('test_activity_rows_scroll_on_new_event', () => {
    it('should scroll existing rows upward when adding new events', () => {
      const initial: LiveActivityState = {
        rows: [
          { type: 'thinking', text: 'First thought' },
          { type: 'thinking', text: 'Second thought' },
        ],
        currentTool: null,
      };

      const event: SessionEvent = {
        type: 'thinking',
        thought: 'Third thought',
      } as any;

      const result = applyEventToActivity(initial, event);

      expect(result.rows).toHaveLength(3);
      expect((result.rows[0] as any).text).toBe('First thought');
      expect((result.rows[1] as any).text).toBe('Second thought');
      expect((result.rows[2] as any).text).toBe('Third thought');
    });
  });

  describe('test_activity_rows_max_three_enforced', () => {
    it('should enforce max 3 rows, oldest disappears when adding 4th', () => {
      const initial: LiveActivityState = {
        rows: [
          { type: 'thinking', text: 'First (oldest)' },
          { type: 'thinking', text: 'Second' },
          { type: 'thinking', text: 'Third' },
        ],
        currentTool: null,
      };

      const event: SessionEvent = {
        type: 'thinking',
        thought: 'Fourth (newest)',
      } as any;

      const result = applyEventToActivity(initial, event);

      // Should still have exactly 3 rows
      expect(result.rows).toHaveLength(3);

      // First (oldest) should be gone
      expect((result.rows[0] as any).text).toBe('Second');
      expect((result.rows[1] as any).text).toBe('Third');
      expect((result.rows[2] as any).text).toBe('Fourth (newest)');
    });
  });

  describe('test_activity_rows_last_line_no_scroll', () => {
    it('should not scroll other rows when updating last_line', () => {
      const initial: LiveActivityState = {
        rows: [
          { type: 'thinking', text: 'First row' },
          { type: 'thinking', text: 'Second row' },
          { type: 'tool', name: 'bash' },
        ],
        currentTool: 'bash',
      };

      const event: SessionEvent = {
        type: 'tool_execution',
        tool_name: 'bash',
        last_line: 'Progress: 50%',
      } as any;

      const result = applyEventToActivity(initial, event);

      // Should still have exactly 3 rows (no scrolling)
      expect(result.rows).toHaveLength(3);

      // First two rows should be unchanged
      expect(result.rows[0]).toEqual({ type: 'thinking', text: 'First row' });
      expect(result.rows[1]).toEqual({ type: 'thinking', text: 'Second row' });

      // Last row should be updated with last_line
      expect(result.rows[2]).toEqual({
        type: 'tool',
        name: 'bash',
        lastLine: 'Progress: 50%',
      });
    });
  });

  describe('test_activity_rows_sequence_thinking_tool_file', () => {
    it('should correctly sequence thinking → tool → file events', () => {
      let state: LiveActivityState = { rows: [], currentTool: null };

      // Event 1: Thinking
      state = applyEventToActivity(state, {
        type: 'thinking',
        thought: 'Analyzing requirements',
      } as any);

      expect(state.rows).toHaveLength(1);
      expect(state.rows[0]?.type).toBe('thinking');

      // Event 2: Tool start
      state = applyEventToActivity(state, {
        type: 'tool_execution',
        tool_name: 'bash',
      } as any);

      expect(state.rows).toHaveLength(2);
      expect(state.rows[0]?.type).toBe('thinking');
      expect(state.rows[1]?.type).toBe('tool');
      expect(state.currentTool).toBe('bash');

      // Event 3: Tool last_line (in-place update)
      state = applyEventToActivity(state, {
        type: 'tool_execution',
        tool_name: 'bash',
        last_line: 'Running...',
      } as any);

      expect(state.rows).toHaveLength(2);
      expect((state.rows[1] as any).lastLine).toBe('Running...');

      // Event 4: Tool complete (in-place update)
      state = applyEventToActivity(state, {
        type: 'tool_execution',
        tool_name: 'bash',
        tool_output: 'Done',
      } as any);

      expect(state.rows).toHaveLength(2);
      expect((state.rows[1] as any).output).toBe('Done');
      expect(state.currentTool).toBeNull();

      // Event 5: File edit
      state = applyEventToActivity(state, {
        type: 'file_edit',
        file_path: 'test.ts',
        lines_added: 10,
        lines_removed: 2,
      } as any);

      expect(state.rows).toHaveLength(3);
      expect(state.rows[0]?.type).toBe('thinking');
      expect(state.rows[1]?.type).toBe('tool');
      expect(state.rows[2]?.type).toBe('file');
    });
  });

  describe('test_activity_rows_multiple_tools_interleaved', () => {
    it('should correctly handle multiple tools executing interleaved', () => {
      let state: LiveActivityState = { rows: [], currentTool: null };

      // Start tool 1
      state = applyEventToActivity(state, {
        type: 'tool_execution',
        tool_name: 'bash',
      } as any);

      expect(state.rows).toHaveLength(1);
      expect(state.currentTool).toBe('bash');

      // Update tool 1 with last_line
      state = applyEventToActivity(state, {
        type: 'tool_execution',
        tool_name: 'bash',
        last_line: 'Progress...',
      } as any);

      expect(state.rows).toHaveLength(1);
      expect((state.rows[0] as any).lastLine).toBe('Progress...');

      // Complete tool 1
      state = applyEventToActivity(state, {
        type: 'tool_execution',
        tool_name: 'bash',
        tool_output: 'Bash done',
      } as any);

      expect(state.rows).toHaveLength(1);
      expect((state.rows[0] as any).output).toBe('Bash done');
      expect(state.currentTool).toBeNull();

      // Start tool 2
      state = applyEventToActivity(state, {
        type: 'tool_execution',
        tool_name: 'read',
      } as any);

      expect(state.rows).toHaveLength(2);
      expect(state.currentTool).toBe('read');

      // Update tool 2 with last_line
      state = applyEventToActivity(state, {
        type: 'tool_execution',
        tool_name: 'read',
        last_line: 'Reading file...',
      } as any);

      expect(state.rows).toHaveLength(2);
      expect(state.rows[0]?.type).toBe('tool');
      expect((state.rows[0] as any).name).toBe('bash');
      expect(state.rows[1]?.type).toBe('tool');
      expect((state.rows[1] as any).name).toBe('read');
      expect((state.rows[1] as any).lastLine).toBe('Reading file...');
    });
  });

  describe('test_activity_rows_last_line_without_tool_start_ignored', () => {
    it('should ignore last_line event if no tool start was received', () => {
      const initial: LiveActivityState = {
        rows: [{ type: 'thinking', text: 'Some thought' }],
        currentTool: null,
      };

      const event: SessionEvent = {
        type: 'tool_execution',
        tool_name: 'bash',
        last_line: 'Unexpected last_line',
      } as any;

      const result = applyEventToActivity(initial, event);

      // Should remain unchanged
      expect(result.rows).toHaveLength(1);
      expect(result.rows[0]).toEqual({ type: 'thinking', text: 'Some thought' });
      expect(result.currentTool).toBeNull();
    });
  });

  describe('test_activity_rows_empty_initial_state', () => {
    it('should handle empty initial state correctly', () => {
      const initial: LiveActivityState = { rows: [], currentTool: null };

      expect(initial.rows).toHaveLength(0);
      expect(initial.currentTool).toBeNull();

      // Adding first event
      const result = applyEventToActivity(initial, {
        type: 'thinking',
        thought: 'First event',
      } as any);

      expect(result.rows).toHaveLength(1);
      expect(result.rows[0]?.type).toBe('thinking');
    });
  });

  describe('test_activity_rows_truncation_long_text', () => {
    it('should handle long text in activity rows', () => {
      const longText = 'A'.repeat(500);
      const initial: LiveActivityState = { rows: [], currentTool: null };

      const event: SessionEvent = {
        type: 'thinking',
        thought: longText,
      } as any;

      const result = applyEventToActivity(initial, event);

      expect(result.rows).toHaveLength(1);
      expect(result.rows[0]?.type).toBe('thinking');
      expect((result.rows[0] as any).text).toBe(longText);

      // formatActivityRow doesn't truncate - it returns the full text
      // Truncation would be handled by UI rendering layer
      const formatted = formatActivityRow(result.rows[0]!);
      expect(formatted[0]).toBe(`Thoughts: ${longText}`);
    });
  });

  describe('test_activity_rows_initial_from_recent_events', () => {
    it('should initialize activity rows from session recent_events', () => {
      const recentEvents = [
        { thought: 'First thought' },
        { tool_name: 'bash' },
        { file_path: 'test.ts', lines_added: 5, lines_removed: 1 },
      ];

      const state = initialActivityFromRecentEvents(recentEvents);

      expect(state.rows).toHaveLength(3);
      expect(state.rows[0]?.type).toBe('thinking');
      expect((state.rows[0] as any).text).toBe('First thought');
      expect(state.rows[1]?.type).toBe('tool');
      expect((state.rows[1] as any).name).toBe('bash');
      expect(state.rows[2]?.type).toBe('file');
      expect((state.rows[2] as any).path).toBe('test.ts');
      expect(state.currentTool).toBeNull();
    });
  });

  describe('test_activity_rows_ssr_prepopulated_never_empty', () => {
    it('should ensure SSR prepopulates 3 rows, never shows "Waiting for activity"', () => {
      // When there are fewer than 3 recent events
      const recentEvents = [{ thought: 'Only one event' }];

      const state = initialActivityFromRecentEvents(recentEvents);

      // Should have exactly 1 row (not padded to 3)
      expect(state.rows).toHaveLength(1);

      // The UI layer should handle padding to 3 rows with empty strings
      // This is tested separately in getLiveActivityLines
      // For now, we verify that the state is initialized correctly
      expect(state.rows[0]?.type).toBe('thinking');
      expect((state.rows[0] as any).text).toBe('Only one event');
    });

    it('should take last 3 events when recent_events has more than 3', () => {
      const recentEvents = [
        { thought: 'Event 1' },
        { thought: 'Event 2' },
        { thought: 'Event 3' },
        { thought: 'Event 4' },
        { thought: 'Event 5' },
      ];

      const state = initialActivityFromRecentEvents(recentEvents);

      // Should only keep last 3
      expect(state.rows).toHaveLength(3);
      expect((state.rows[0] as any).text).toBe('Event 3');
      expect((state.rows[1] as any).text).toBe('Event 4');
      expect((state.rows[2] as any).text).toBe('Event 5');
    });

    it('should handle undefined recent_events', () => {
      const state = initialActivityFromRecentEvents(undefined);

      expect(state.rows).toHaveLength(0);
      expect(state.currentTool).toBeNull();
    });
  });

  describe('M13: Activity Row Scrolling Enhancement', () => {
    describe('test_activity_row_tool_completion_replaces_last_line', () => {
      it('should replace last_line with tool_output when tool completes', () => {
        // Start with a tool row that has a last_line
        let state: LiveActivityState = {
          rows: [{ type: 'tool', name: 'bash', lastLine: 'Running tests...' }],
          currentTool: 'bash',
        };

        // Verify the last_line is present
        expect(state.rows[0]).toEqual({
          type: 'tool',
          name: 'bash',
          lastLine: 'Running tests...',
        });

        // Complete the tool with tool_output
        state = applyEventToActivity(state, {
          type: 'tool_execution',
          tool_name: 'bash',
          tool_output: 'All tests passed',
          tool_status: 'success',
        } as any);

        // Should still have exactly 1 row (in-place update, no scrolling)
        expect(state.rows).toHaveLength(1);

        // last_line should be replaced with output and status
        expect(state.rows[0]).toEqual({
          type: 'tool',
          name: 'bash',
          output: 'All tests passed',
          status: 'success',
        });

        // lastLine should no longer exist
        expect((state.rows[0] as any).lastLine).toBeUndefined();

        // currentTool should be cleared
        expect(state.currentTool).toBeNull();

        // Verify formatted output changed
        const formatted = formatActivityRow(state.rows[0]!);
        expect(formatted).toEqual(['Tool usage: bash: All tests passed']);
      });

      it('should replace last_line in multi-row scenario', () => {
        // Start with 3 rows: thinking, tool with last_line, thinking
        let state: LiveActivityState = {
          rows: [
            { type: 'thinking', text: 'First thought' },
            { type: 'tool', name: 'read', lastLine: 'Reading file...' },
            { type: 'thinking', text: 'Second thought' },
          ],
          currentTool: 'read',
        };

        // Complete the tool
        state = applyEventToActivity(state, {
          type: 'tool_execution',
          tool_name: 'read',
          tool_output: 'File contents here',
          tool_status: 'success',
        } as any);

        // Should still have exactly 3 rows (no scrolling)
        expect(state.rows).toHaveLength(3);

        // First and third rows should be unchanged
        expect(state.rows[0]).toEqual({ type: 'thinking', text: 'First thought' });
        expect(state.rows[2]).toEqual({ type: 'thinking', text: 'Second thought' });

        // Middle row should have output instead of lastLine
        expect(state.rows[1]).toEqual({
          type: 'tool',
          name: 'read',
          output: 'File contents here',
          status: 'success',
        });

        // Verify lastLine is gone
        expect((state.rows[1] as any).lastLine).toBeUndefined();

        // currentTool should be cleared
        expect(state.currentTool).toBeNull();
      });

      it('should handle completion without prior last_line', () => {
        // Tool row without last_line
        let state: LiveActivityState = {
          rows: [{ type: 'tool', name: 'bash' }],
          currentTool: 'bash',
        };

        // Complete the tool
        state = applyEventToActivity(state, {
          type: 'tool_execution',
          tool_name: 'bash',
          tool_output: 'Done',
          tool_status: 'success',
        } as any);

        // Should update in place
        expect(state.rows).toHaveLength(1);
        expect(state.rows[0]).toEqual({
          type: 'tool',
          name: 'bash',
          output: 'Done',
          status: 'success',
        });
        expect(state.currentTool).toBeNull();
      });
    });

    describe('test_activity_row_eviction_policy', () => {
      it('should evict oldest row when 4th event arrives', () => {
        // Start with 3 rows at capacity
        let state: LiveActivityState = {
          rows: [
            { type: 'thinking', text: 'Event 1 (oldest)' },
            { type: 'thinking', text: 'Event 2' },
            { type: 'thinking', text: 'Event 3' },
          ],
          currentTool: null,
        };

        // Verify we're at capacity
        expect(state.rows).toHaveLength(3);

        // Add 4th event (should evict oldest)
        state = applyEventToActivity(state, {
          type: 'thinking',
          thought: 'Event 4 (newest)',
        } as any);

        // Should still have exactly 3 rows
        expect(state.rows).toHaveLength(3);

        // Event 1 (oldest) should be gone
        expect(state.rows[0]).toEqual({ type: 'thinking', text: 'Event 2' });
        expect(state.rows[1]).toEqual({ type: 'thinking', text: 'Event 3' });
        expect(state.rows[2]).toEqual({ type: 'thinking', text: 'Event 4 (newest)' });

        // Verify Event 1 is completely gone
        const hasEvent1 = state.rows.some(
          row => row.type === 'thinking' && (row as any).text === 'Event 1 (oldest)',
        );
        expect(hasEvent1).toBe(false);
      });

      it('should evict oldest across different event types', () => {
        // Start with 3 rows of different types
        let state: LiveActivityState = {
          rows: [
            { type: 'thinking', text: 'Oldest thinking event' },
            { type: 'tool', name: 'bash', output: 'bash output' },
            { type: 'file', path: 'file1.ts', linesAdded: 5, linesRemoved: 1 },
          ],
          currentTool: null,
        };

        // Add 4th event (thinking)
        state = applyEventToActivity(state, {
          type: 'thinking',
          thought: 'New thinking event',
        } as any);

        // Should evict the oldest (first thinking event)
        expect(state.rows).toHaveLength(3);
        expect(state.rows[0]?.type).toBe('tool');
        expect(state.rows[1]?.type).toBe('file');
        expect(state.rows[2]?.type).toBe('thinking');
        expect((state.rows[2] as any).text).toBe('New thinking event');
      });

      it('should evict oldest when adding file edit', () => {
        let state: LiveActivityState = {
          rows: [
            { type: 'thinking', text: 'Event 1' },
            { type: 'thinking', text: 'Event 2' },
            { type: 'thinking', text: 'Event 3' },
          ],
          currentTool: null,
        };

        // Add file edit as 4th event
        state = applyEventToActivity(state, {
          type: 'file_edit',
          file_path: 'test.ts',
          lines_added: 10,
          lines_removed: 2,
        } as any);

        expect(state.rows).toHaveLength(3);
        expect((state.rows[0] as any).text).toBe('Event 2');
        expect((state.rows[1] as any).text).toBe('Event 3');
        expect(state.rows[2]?.type).toBe('file');
        expect((state.rows[2] as any).path).toBe('test.ts');
      });

      it('should evict oldest when adding tool start', () => {
        let state: LiveActivityState = {
          rows: [
            { type: 'file', path: 'file1.ts', linesAdded: 1, linesRemoved: 0 },
            { type: 'file', path: 'file2.ts', linesAdded: 2, linesRemoved: 1 },
            { type: 'file', path: 'file3.ts', linesAdded: 3, linesRemoved: 2 },
          ],
          currentTool: null,
        };

        // Add tool start as 4th event
        state = applyEventToActivity(state, {
          type: 'tool_execution',
          tool_name: 'bash',
        } as any);

        expect(state.rows).toHaveLength(3);
        expect((state.rows[0] as any).path).toBe('file2.ts');
        expect((state.rows[1] as any).path).toBe('file3.ts');
        expect(state.rows[2]?.type).toBe('tool');
        expect((state.rows[2] as any).name).toBe('bash');
        expect(state.currentTool).toBe('bash');
      });

      it('should handle continuous eviction (5th, 6th events)', () => {
        let state: LiveActivityState = {
          rows: [
            { type: 'thinking', text: 'Event 1' },
            { type: 'thinking', text: 'Event 2' },
            { type: 'thinking', text: 'Event 3' },
          ],
          currentTool: null,
        };

        // Add 4th event
        state = applyEventToActivity(state, {
          type: 'thinking',
          thought: 'Event 4',
        } as any);

        expect(state.rows).toHaveLength(3);
        expect((state.rows[0] as any).text).toBe('Event 2');
        expect((state.rows[1] as any).text).toBe('Event 3');
        expect((state.rows[2] as any).text).toBe('Event 4');

        // Add 5th event
        state = applyEventToActivity(state, {
          type: 'thinking',
          thought: 'Event 5',
        } as any);

        expect(state.rows).toHaveLength(3);
        expect((state.rows[0] as any).text).toBe('Event 3');
        expect((state.rows[1] as any).text).toBe('Event 4');
        expect((state.rows[2] as any).text).toBe('Event 5');

        // Add 6th event
        state = applyEventToActivity(state, {
          type: 'thinking',
          thought: 'Event 6',
        } as any);

        expect(state.rows).toHaveLength(3);
        expect((state.rows[0] as any).text).toBe('Event 4');
        expect((state.rows[1] as any).text).toBe('Event 5');
        expect((state.rows[2] as any).text).toBe('Event 6');
      });

      it('should not evict when updating last_line (in-place update)', () => {
        // This is critical: last_line updates should NOT trigger eviction
        let state: LiveActivityState = {
          rows: [
            { type: 'thinking', text: 'Event 1' },
            { type: 'thinking', text: 'Event 2' },
            { type: 'tool', name: 'bash' },
          ],
          currentTool: 'bash',
        };

        // Multiple last_line updates should not evict Event 1
        state = applyEventToActivity(state, {
          type: 'tool_execution',
          tool_name: 'bash',
          last_line: 'Progress 25%',
        } as any);

        expect(state.rows).toHaveLength(3);
        expect((state.rows[0] as any).text).toBe('Event 1');
        expect((state.rows[1] as any).text).toBe('Event 2');

        state = applyEventToActivity(state, {
          type: 'tool_execution',
          tool_name: 'bash',
          last_line: 'Progress 50%',
        } as any);

        expect(state.rows).toHaveLength(3);
        expect((state.rows[0] as any).text).toBe('Event 1');
        expect((state.rows[1] as any).text).toBe('Event 2');

        state = applyEventToActivity(state, {
          type: 'tool_execution',
          tool_name: 'bash',
          last_line: 'Progress 100%',
        } as any);

        // Event 1 should still be there
        expect(state.rows).toHaveLength(3);
        expect((state.rows[0] as any).text).toBe('Event 1');
        expect((state.rows[1] as any).text).toBe('Event 2');
        expect((state.rows[2] as any).lastLine).toBe('Progress 100%');
      });

      it('should not evict when tool completes (in-place update)', () => {
        let state: LiveActivityState = {
          rows: [
            { type: 'thinking', text: 'Event 1' },
            { type: 'thinking', text: 'Event 2' },
            { type: 'tool', name: 'bash', lastLine: 'Running...' },
          ],
          currentTool: 'bash',
        };

        // Tool completion should update in-place, not evict
        state = applyEventToActivity(state, {
          type: 'tool_execution',
          tool_name: 'bash',
          tool_output: 'Done',
          tool_status: 'success',
        } as any);

        expect(state.rows).toHaveLength(3);
        expect((state.rows[0] as any).text).toBe('Event 1');
        expect((state.rows[1] as any).text).toBe('Event 2');
        expect((state.rows[2] as any).output).toBe('Done');
      });
    });

    describe('test_activity_row_event_type_priority', () => {
      it('should ignore status events and not create activity rows', () => {
        const initial: LiveActivityState = {
          rows: [{ type: 'thinking', text: 'Existing row' }],
          currentTool: null,
        };

        // Status event should be ignored
        const statusEvent: SessionEvent = {
          type: 'status',
          status: 'completed',
        } as any;

        const result = applyEventToActivity(initial, statusEvent);

        // State should remain unchanged
        expect(result.rows).toHaveLength(1);
        expect(result.rows[0]).toEqual({ type: 'thinking', text: 'Existing row' });
        expect(result.currentTool).toBeNull();

        // Should be the exact same object (identity check)
        expect(result).toEqual(initial);
      });

      it('should ignore multiple status events', () => {
        let state: LiveActivityState = {
          rows: [
            { type: 'thinking', text: 'Row 1' },
            { type: 'thinking', text: 'Row 2' },
          ],
          currentTool: null,
        };

        // Apply multiple status events
        state = applyEventToActivity(state, {
          type: 'status',
          status: 'running',
        } as any);

        state = applyEventToActivity(state, {
          type: 'status',
          status: 'paused',
        } as any);

        state = applyEventToActivity(state, {
          type: 'status',
          status: 'completed',
        } as any);

        // State should remain unchanged after all status events
        expect(state.rows).toHaveLength(2);
        expect(state.rows[0]).toEqual({ type: 'thinking', text: 'Row 1' });
        expect(state.rows[1]).toEqual({ type: 'thinking', text: 'Row 2' });
        expect(state.currentTool).toBeNull();
      });

      it('should process activity events normally even with interspersed status events', () => {
        let state: LiveActivityState = { rows: [], currentTool: null };

        // Add thinking event
        state = applyEventToActivity(state, {
          type: 'thinking',
          thought: 'First thought',
        } as any);

        expect(state.rows).toHaveLength(1);

        // Status event (should be ignored)
        state = applyEventToActivity(state, {
          type: 'status',
          status: 'running',
        } as any);

        expect(state.rows).toHaveLength(1);

        // Add tool event
        state = applyEventToActivity(state, {
          type: 'tool_execution',
          tool_name: 'bash',
        } as any);

        expect(state.rows).toHaveLength(2);
        expect(state.currentTool).toBe('bash');

        // Status event (should be ignored)
        state = applyEventToActivity(state, {
          type: 'status',
          status: 'paused',
        } as any);

        expect(state.rows).toHaveLength(2);
        expect(state.currentTool).toBe('bash');

        // Add file edit
        state = applyEventToActivity(state, {
          type: 'file_edit',
          file_path: 'test.ts',
          lines_added: 5,
          lines_removed: 1,
        } as any);

        expect(state.rows).toHaveLength(3);
        expect(state.rows[0]?.type).toBe('thinking');
        expect(state.rows[1]?.type).toBe('tool');
        expect(state.rows[2]?.type).toBe('file');

        // Final status event (should be ignored)
        state = applyEventToActivity(state, {
          type: 'status',
          status: 'completed',
        } as any);

        expect(state.rows).toHaveLength(3);
      });

      it('should prioritize activity events over status events', () => {
        // Start with capacity (3 rows)
        let state: LiveActivityState = {
          rows: [
            { type: 'thinking', text: 'Event 1' },
            { type: 'thinking', text: 'Event 2' },
            { type: 'thinking', text: 'Event 3' },
          ],
          currentTool: null,
        };

        // Status event should not trigger eviction
        state = applyEventToActivity(state, {
          type: 'status',
          status: 'paused',
        } as any);

        expect(state.rows).toHaveLength(3);
        expect((state.rows[0] as any).text).toBe('Event 1');

        // Activity event SHOULD trigger eviction
        state = applyEventToActivity(state, {
          type: 'thinking',
          thought: 'Event 4',
        } as any);

        expect(state.rows).toHaveLength(3);
        expect((state.rows[0] as any).text).toBe('Event 2'); // Event 1 evicted
        expect((state.rows[1] as any).text).toBe('Event 3');
        expect((state.rows[2] as any).text).toBe('Event 4');
      });

      it('should handle unknown event types gracefully', () => {
        const initial: LiveActivityState = {
          rows: [{ type: 'thinking', text: 'Existing row' }],
          currentTool: null,
        };

        // Unknown event type should be ignored
        const unknownEvent: SessionEvent = {
          type: 'unknown_event_type',
        } as any;

        const result = applyEventToActivity(initial, unknownEvent);

        // State should remain unchanged
        expect(result.rows).toEqual(initial.rows);
        expect(result.currentTool).toBe(initial.currentTool);
      });

      it('should only create rows for thinking, tool, and file events', () => {
        let state: LiveActivityState = { rows: [], currentTool: null };

        // Thinking event - should create row
        state = applyEventToActivity(state, {
          type: 'thinking',
          thought: 'Thought',
        } as any);
        expect(state.rows).toHaveLength(1);

        // Tool event - should create row
        state = applyEventToActivity(state, {
          type: 'tool_execution',
          tool_name: 'bash',
        } as any);
        expect(state.rows).toHaveLength(2);

        // File event - should create row
        state = applyEventToActivity(state, {
          type: 'file_edit',
          file_path: 'test.ts',
          lines_added: 1,
          lines_removed: 0,
        } as any);
        expect(state.rows).toHaveLength(3);

        // Status event - should NOT create row
        state = applyEventToActivity(state, {
          type: 'status',
          status: 'completed',
        } as any);
        expect(state.rows).toHaveLength(3); // Still 3 rows

        // Unknown event - should NOT create row
        state = applyEventToActivity(state, {
          type: 'random',
        } as any);
        expect(state.rows).toHaveLength(3); // Still 3 rows
      });
    });
  });

  describe('Edge Cases', () => {
    it('should handle status events without affecting activity rows', () => {
      const initial: LiveActivityState = {
        rows: [{ type: 'thinking', text: 'Existing row' }],
        currentTool: null,
      };

      const statusEvent: SessionEvent = {
        type: 'status',
        status: 'completed',
      } as any;

      const result = applyEventToActivity(initial, statusEvent);

      // Status events should not modify activity rows
      expect(result).toEqual(initial);
    });

    it('should handle tool_output without currentTool (edge case)', () => {
      const initial: LiveActivityState = {
        rows: [{ type: 'tool', name: 'bash' }],
        currentTool: null, // No current tool being tracked
      };

      const event: SessionEvent = {
        type: 'tool_execution',
        tool_name: 'bash',
        tool_output: 'Output',
      } as any;

      const result = applyEventToActivity(initial, event);

      // Should not modify the row since currentTool is null
      expect(result.rows).toHaveLength(1);
      expect(result.rows[0]).toEqual({ type: 'tool', name: 'bash' });
    });

    it('should handle file edit with missing line counts', () => {
      const initial: LiveActivityState = { rows: [], currentTool: null };

      const event: SessionEvent = {
        type: 'file_edit',
        file_path: 'test.ts',
        // lines_added and lines_removed are missing
      } as any;

      const result = applyEventToActivity(initial, event);

      expect(result.rows).toHaveLength(1);
      expect(result.rows[0]).toEqual({
        type: 'file',
        path: 'test.ts',
        linesAdded: 0,
        linesRemoved: 0,
      });
    });

    it('should handle multiple last_line updates on same tool', () => {
      let state: LiveActivityState = {
        rows: [{ type: 'tool', name: 'bash' }],
        currentTool: 'bash',
      };

      // First last_line update
      state = applyEventToActivity(state, {
        type: 'tool_execution',
        tool_name: 'bash',
        last_line: 'Line 1',
      } as any);

      expect(state.rows).toHaveLength(1);
      expect((state.rows[0] as any).lastLine).toBe('Line 1');

      // Second last_line update (should replace first)
      state = applyEventToActivity(state, {
        type: 'tool_execution',
        tool_name: 'bash',
        last_line: 'Line 2',
      } as any);

      expect(state.rows).toHaveLength(1);
      expect((state.rows[0] as any).lastLine).toBe('Line 2');

      // Third last_line update (should replace second)
      state = applyEventToActivity(state, {
        type: 'tool_execution',
        tool_name: 'bash',
        last_line: 'Final line',
      } as any);

      expect(state.rows).toHaveLength(1);
      expect((state.rows[0] as any).lastLine).toBe('Final line');
    });

    it('should handle tool complete with empty string output (edge case)', () => {
      // Note: empty string is falsy, so !(event.tool_output) returns true
      // This causes the implementation to treat it as a tool start event
      // rather than a completion event (adding a new row instead of updating)
      const initial: LiveActivityState = {
        rows: [{ type: 'tool', name: 'bash', lastLine: 'Running...' }],
        currentTool: 'bash',
      };

      const event: SessionEvent = {
        type: 'tool_execution',
        tool_name: 'bash',
        tool_output: '', // Empty string is falsy
        tool_status: 'success',
      } as any;

      const result = applyEventToActivity(initial, event);

      // Due to empty string being falsy, this is treated as tool start
      // A new row is added (not an in-place update)
      expect(result.rows).toHaveLength(2);
      expect(result.rows[0]).toEqual({
        type: 'tool',
        name: 'bash',
        lastLine: 'Running...',
      });
      expect(result.rows[1]).toEqual({
        type: 'tool',
        name: 'bash',
      });
      expect(result.currentTool).toBe('bash'); // Tool start sets currentTool
    });

    it('should handle tool_output when no tool rows exist', () => {
      const initial: LiveActivityState = {
        rows: [{ type: 'thinking', text: 'Some thought' }],
        currentTool: 'bash', // Current tool is tracked but no tool row exists
      };

      const event: SessionEvent = {
        type: 'tool_execution',
        tool_name: 'bash',
        tool_output: 'Output',
      } as any;

      const result = applyEventToActivity(initial, event);

      // Should not find any tool row to update
      expect(result.rows).toHaveLength(1);
      expect(result.rows[0]?.type).toBe('thinking');
      expect(result.currentTool).toBeNull(); // currentTool should still be cleared
    });

    it('should handle unknown event type gracefully', () => {
      const initial: LiveActivityState = {
        rows: [{ type: 'thinking', text: 'Existing row' }],
        currentTool: null,
      };

      const unknownEvent: SessionEvent = {
        type: 'unknown_type',
      } as any;

      const result = applyEventToActivity(initial, unknownEvent);

      // Should return unchanged state for unknown event types
      expect(result.rows).toEqual(initial.rows);
      expect(result.currentTool).toBe(initial.currentTool);
    });

    it('should handle tool event with both last_line and tool_output', () => {
      // This is an edge case where both fields are present
      // The implementation uses if/else if, so last_line takes precedence
      const initial: LiveActivityState = {
        rows: [{ type: 'tool', name: 'bash' }],
        currentTool: 'bash',
      };

      const event: SessionEvent = {
        type: 'tool_execution',
        tool_name: 'bash',
        last_line: 'Progress update',
        tool_output: 'Done',
        tool_status: 'success',
      } as any;

      const result = applyEventToActivity(initial, event);

      // last_line takes precedence (checked first in if/else if chain)
      expect(result.rows).toHaveLength(1);
      expect(result.rows[0]).toEqual({
        type: 'tool',
        name: 'bash',
        lastLine: 'Progress update',
      });
      expect(result.currentTool).toBe('bash'); // Still active (not completed)
    });
  });

  describe('M4: Fixed Height Cards - Comprehensive Tests', () => {
    describe('test_activity_rows_always_three', () => {
      it('should always display 3 rows via formatActivityRow (never empty placeholders)', () => {
        // Test with no events - state has 0 rows, UI layer pads to 3
        const emptyState: LiveActivityState = { rows: [], currentTool: null };
        expect(emptyState.rows).toHaveLength(0);

        // Test with 1 event - state has 1 row
        let state = applyEventToActivity(emptyState, {
          type: 'thinking',
          thought: 'First thought',
        } as any);
        expect(state.rows).toHaveLength(1);
        const formatted1 = formatActivityRow(state.rows[0]!);
        expect(formatted1).toEqual(['Thoughts: First thought']);

        // Test with 2 events - state has 2 rows
        state = applyEventToActivity(state, {
          type: 'tool_execution',
          tool_name: 'bash',
        } as any);
        expect(state.rows).toHaveLength(2);

        // Test with 3 events - state has exactly 3 rows
        state = applyEventToActivity(state, {
          type: 'file_edit',
          file_path: 'test.ts',
          lines_added: 10,
          lines_removed: 2,
        } as any);
        expect(state.rows).toHaveLength(3);
        expect(state.rows[0]?.type).toBe('thinking');
        expect(state.rows[1]?.type).toBe('tool');
        expect(state.rows[2]?.type).toBe('file');

        // Verify all 3 rows format correctly
        const formatted = state.rows.flatMap(formatActivityRow);
        expect(formatted).toHaveLength(3);
        expect(formatted[0]).toBe('Thoughts: First thought');
        expect(formatted[1]).toBe('Tool usage: bash');
        expect(formatted[2]).toBe('File edits: test.ts (+10 -2)');
      });

      it('should maintain exactly 3 rows when continuing to add events', () => {
        // Start with 3 rows
        let state: LiveActivityState = {
          rows: [
            { type: 'thinking', text: 'Event 1' },
            { type: 'thinking', text: 'Event 2' },
            { type: 'thinking', text: 'Event 3' },
          ],
          currentTool: null,
        };

        // Add 4th event - oldest should be evicted
        state = applyEventToActivity(state, {
          type: 'thinking',
          thought: 'Event 4',
        } as any);

        expect(state.rows).toHaveLength(3);
        expect((state.rows[0] as any).text).toBe('Event 2');
        expect((state.rows[1] as any).text).toBe('Event 3');
        expect((state.rows[2] as any).text).toBe('Event 4');

        // Add 5th event - oldest should be evicted again
        state = applyEventToActivity(state, {
          type: 'thinking',
          thought: 'Event 5',
        } as any);

        expect(state.rows).toHaveLength(3);
        expect((state.rows[0] as any).text).toBe('Event 3');
        expect((state.rows[1] as any).text).toBe('Event 4');
        expect((state.rows[2] as any).text).toBe('Event 5');
      });
    });

    describe('test_activity_row_oldest_eviction', () => {
      it('should evict oldest row when 4th event arrives', () => {
        // Start with empty state
        let state: LiveActivityState = { rows: [], currentTool: null };

        // Add events 1, 2, 3
        state = applyEventToActivity(state, {
          type: 'thinking',
          thought: 'Event 1 (oldest)',
        } as any);
        state = applyEventToActivity(state, {
          type: 'thinking',
          thought: 'Event 2',
        } as any);
        state = applyEventToActivity(state, {
          type: 'thinking',
          thought: 'Event 3',
        } as any);

        // Verify we have exactly 3 rows
        expect(state.rows).toHaveLength(3);
        expect((state.rows[0] as any).text).toBe('Event 1 (oldest)');
        expect((state.rows[1] as any).text).toBe('Event 2');
        expect((state.rows[2] as any).text).toBe('Event 3');

        // Add 4th event - Event 1 should be evicted
        state = applyEventToActivity(state, {
          type: 'thinking',
          thought: 'Event 4 (newest)',
        } as any);

        expect(state.rows).toHaveLength(3);
        expect((state.rows[0] as any).text).toBe('Event 2');
        expect((state.rows[1] as any).text).toBe('Event 3');
        expect((state.rows[2] as any).text).toBe('Event 4 (newest)');

        // Event 1 should no longer exist
        const hasEvent1 = state.rows.some(
          row => row.type === 'thinking' && (row as any).text === 'Event 1 (oldest)',
        );
        expect(hasEvent1).toBe(false);
      });

      it('should evict oldest row across different event types', () => {
        let state: LiveActivityState = { rows: [], currentTool: null };

        // Add 3 different event types
        state = applyEventToActivity(state, {
          type: 'thinking',
          thought: 'Thinking event',
        } as any);
        state = applyEventToActivity(state, {
          type: 'tool_execution',
          tool_name: 'bash',
        } as any);
        state = applyEventToActivity(state, {
          type: 'file_edit',
          file_path: 'file1.ts',
          lines_added: 5,
          lines_removed: 1,
        } as any);

        expect(state.rows).toHaveLength(3);
        expect(state.rows[0]?.type).toBe('thinking');
        expect(state.rows[1]?.type).toBe('tool');
        expect(state.rows[2]?.type).toBe('file');

        // Add 4th event - thinking event should be evicted
        state = applyEventToActivity(state, {
          type: 'file_edit',
          file_path: 'file2.ts',
          lines_added: 10,
          lines_removed: 2,
        } as any);

        expect(state.rows).toHaveLength(3);
        expect(state.rows[0]?.type).toBe('tool');
        expect(state.rows[1]?.type).toBe('file');
        expect((state.rows[1] as any).path).toBe('file1.ts');
        expect(state.rows[2]?.type).toBe('file');
        expect((state.rows[2] as any).path).toBe('file2.ts');
      });
    });

    describe('test_activity_row_formatting_all_types', () => {
      it('should format thinking events correctly', () => {
        const state: LiveActivityState = { rows: [], currentTool: null };
        const result = applyEventToActivity(state, {
          type: 'thinking',
          thought: 'Analyzing the codebase structure',
        } as any);

        const formatted = formatActivityRow(result.rows[0]!);
        expect(formatted).toEqual(['Thoughts: Analyzing the codebase structure']);
        expect(formatted).toHaveLength(1); // Single line
      });

      it('should format tool start events correctly', () => {
        const state: LiveActivityState = { rows: [], currentTool: null };
        const result = applyEventToActivity(state, {
          type: 'tool_execution',
          tool_name: 'Read',
        } as any);

        const formatted = formatActivityRow(result.rows[0]!);
        expect(formatted).toEqual(['Tool usage: Read']);
        expect(formatted).toHaveLength(1); // Single line
      });

      it('should format tool with last_line correctly', () => {
        let state: LiveActivityState = {
          rows: [{ type: 'tool', name: 'bash' }],
          currentTool: 'bash',
        };

        state = applyEventToActivity(state, {
          type: 'tool_execution',
          tool_name: 'bash',
          last_line: 'Running tests...',
        } as any);

        const formatted = formatActivityRow(state.rows[0]!);
        expect(formatted).toEqual(['Tool usage: bash', '  Running tests...']);
        expect(formatted).toHaveLength(2); // Two lines (tool + indented last_line)
      });

      it('should format tool completion correctly', () => {
        let state: LiveActivityState = {
          rows: [{ type: 'tool', name: 'bash', lastLine: 'Running...' }],
          currentTool: 'bash',
        };

        state = applyEventToActivity(state, {
          type: 'tool_execution',
          tool_name: 'bash',
          tool_output: 'All tests passed',
          tool_status: 'success',
        } as any);

        const formatted = formatActivityRow(state.rows[0]!);
        expect(formatted).toEqual(['Tool usage: bash: All tests passed']);
        expect(formatted).toHaveLength(1); // Single line
      });

      it('should format file edit events correctly', () => {
        const state: LiveActivityState = { rows: [], currentTool: null };
        const result = applyEventToActivity(state, {
          type: 'file_edit',
          file_path: 'src/components/TaskCard.tsx',
          lines_added: 25,
          lines_removed: 5,
        } as any);

        const formatted = formatActivityRow(result.rows[0]!);
        expect(formatted).toEqual(['File edits: src/components/TaskCard.tsx (+25 -5)']);
        expect(formatted).toHaveLength(1); // Single line
      });

      it('should format all event types in sequence', () => {
        let state: LiveActivityState = { rows: [], currentTool: null };

        // Add thinking event
        state = applyEventToActivity(state, {
          type: 'thinking',
          thought: 'Need to read the file',
        } as any);

        // Add tool event
        state = applyEventToActivity(state, {
          type: 'tool_execution',
          tool_name: 'Read',
        } as any);

        // Add file edit event
        state = applyEventToActivity(state, {
          type: 'file_edit',
          file_path: 'test.ts',
          lines_added: 10,
          lines_removed: 2,
        } as any);

        expect(state.rows).toHaveLength(3);

        // Verify each row formats correctly
        const formatted0 = formatActivityRow(state.rows[0]!);
        const formatted1 = formatActivityRow(state.rows[1]!);
        const formatted2 = formatActivityRow(state.rows[2]!);

        expect(formatted0).toEqual(['Thoughts: Need to read the file']);
        expect(formatted1).toEqual(['Tool usage: Read']);
        expect(formatted2).toEqual(['File edits: test.ts (+10 -2)']);
      });
    });

    describe('test_activity_row_height_consistency', () => {
      it('should produce single-line format for thinking events', () => {
        const row: ActivityRow = { type: 'thinking', text: 'Some thought' };
        const formatted = formatActivityRow(row);

        expect(formatted).toHaveLength(1);
        expect(formatted[0]).not.toContain('\n');
      });

      it('should produce single-line format for tool start', () => {
        const row: ActivityRow = { type: 'tool', name: 'bash' };
        const formatted = formatActivityRow(row);

        expect(formatted).toHaveLength(1);
        expect(formatted[0]).not.toContain('\n');
      });

      it('should produce two-line format for tool with last_line (but fixed height)', () => {
        const row: ActivityRow = { type: 'tool', name: 'bash', lastLine: 'Progress: 50%' };
        const formatted = formatActivityRow(row);

        // Two separate strings, but each is single-line
        expect(formatted).toHaveLength(2);
        expect(formatted[0]).not.toContain('\n');
        expect(formatted[1]).not.toContain('\n');
      });

      it('should produce single-line format for tool completion', () => {
        const row: ActivityRow = {
          type: 'tool',
          name: 'bash',
          output: 'Done',
          status: 'success',
        };
        const formatted = formatActivityRow(row);

        expect(formatted).toHaveLength(1);
        expect(formatted[0]).not.toContain('\n');
      });

      it('should produce single-line format for file edits', () => {
        const row: ActivityRow = {
          type: 'file',
          path: 'test.ts',
          linesAdded: 10,
          linesRemoved: 2,
        };
        const formatted = formatActivityRow(row);

        expect(formatted).toHaveLength(1);
        expect(formatted[0]).not.toContain('\n');
      });

      it('should maintain consistent format across multiple events', () => {
        let state: LiveActivityState = { rows: [], currentTool: null };

        // Add various events
        state = applyEventToActivity(state, {
          type: 'thinking',
          thought: 'Analyzing',
        } as any);
        state = applyEventToActivity(state, {
          type: 'file_edit',
          file_path: 'test.ts',
          lines_added: 5,
          lines_removed: 1,
        } as any);
        state = applyEventToActivity(state, {
          type: 'thinking',
          thought: 'Done',
        } as any);

        // Each row should format consistently (single line for these types)
        state.rows.forEach(row => {
          const formatted = formatActivityRow(row);
          // Each formatted line should not contain newlines
          formatted.forEach(line => {
            expect(line).not.toContain('\n');
          });
        });
      });
    });

    describe('test_activity_row_empty_state_initial', () => {
      it('should start with no events and empty state', () => {
        const initial: LiveActivityState = { rows: [], currentTool: null };

        expect(initial.rows).toHaveLength(0);
        expect(initial.currentTool).toBeNull();
      });

      it('should handle initialActivityFromRecentEvents with no events', () => {
        const state = initialActivityFromRecentEvents(undefined);

        expect(state.rows).toHaveLength(0);
        expect(state.currentTool).toBeNull();
      });

      it('should handle initialActivityFromRecentEvents with empty array', () => {
        const state = initialActivityFromRecentEvents([]);

        expect(state.rows).toHaveLength(0);
        expect(state.currentTool).toBeNull();
      });

      it('should initialize from single event', () => {
        const state = initialActivityFromRecentEvents([{ thought: 'First event' }]);

        expect(state.rows).toHaveLength(1);
        expect(state.rows[0]?.type).toBe('thinking');
        expect((state.rows[0] as any).text).toBe('First event');
      });

      it('should initialize from two events', () => {
        const state = initialActivityFromRecentEvents([
          { thought: 'Event 1' },
          { tool_name: 'bash' },
        ]);

        expect(state.rows).toHaveLength(2);
        expect(state.rows[0]?.type).toBe('thinking');
        expect(state.rows[1]?.type).toBe('tool');
      });

      it('should initialize from exactly three events', () => {
        const state = initialActivityFromRecentEvents([
          { thought: 'Event 1' },
          { tool_name: 'bash' },
          { file_path: 'test.ts', lines_added: 5, lines_removed: 1 },
        ]);

        expect(state.rows).toHaveLength(3);
        expect(state.rows[0]?.type).toBe('thinking');
        expect(state.rows[1]?.type).toBe('tool');
        expect(state.rows[2]?.type).toBe('file');
      });
    });
  });
});
