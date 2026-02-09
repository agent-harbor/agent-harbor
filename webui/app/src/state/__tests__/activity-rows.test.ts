/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import type { SessionEvent } from '~/lib/api';
import {
  applyEventSequence,
  reduceActivityRows,
  deriveToolKind,
  type ActivityRow,
} from '~/state/activity-rows';

// Helper to generate a timestamp for test events
const now = () => new Date().toISOString();

// Helper factory functions for creating test events
function createThinkingEvent(thought: string): SessionEvent {
  return { type: 'thinking', sessionId: 's1', thought, ts: now() };
}

function createToolStartEvent(toolName: string): SessionEvent {
  return {
    type: 'tool_execution',
    sessionId: 's1',
    tool_name: toolName,
    tool_args: {},
    ts: now(),
  };
}

function createLastLineEvent(toolName: string, lastLine: string): SessionEvent {
  return {
    type: 'tool_execution',
    sessionId: 's1',
    tool_name: toolName,
    tool_args: {},
    last_line: lastLine,
    ts: now(),
  } as SessionEvent;
}

function createToolOutputEvent(toolName: string, output: string): SessionEvent {
  return {
    type: 'tool_execution',
    sessionId: 's1',
    tool_name: toolName,
    tool_args: {},
    tool_output: output,
    tool_status: 'success',
    ts: now(),
  } as SessionEvent;
}

function createFileEditEvent(
  filePath: string,
  linesAdded?: number,
  linesRemoved?: number,
): SessionEvent {
  return {
    type: 'file_edit',
    sessionId: 's1',
    file_path: filePath,
    ...(linesAdded !== undefined ? { lines_added: linesAdded } : {}),
    ...(linesRemoved !== undefined ? { lines_removed: linesRemoved } : {}),
    ts: now(),
  } as SessionEvent;
}

function createLogEvent(message: string): SessionEvent {
  return { type: 'log', sessionId: 's1', level: 'info', message, ts: now() };
}

function createProgressEvent(progress: number, stage: string): SessionEvent {
  return { type: 'progress', sessionId: 's1', progress, stage, ts: now() };
}

function createStatusEvent(status: string): SessionEvent {
  return { type: 'status', sessionId: 's1', status, ts: now() };
}

describe('Activity rows reducer (PRD rules)', () => {
  it('handles thought → tool start → last_line → tool_output → new thought with correct scrolling', () => {
    const now = () => new Date().toISOString();
    const events: SessionEvent[] = [
      { type: 'thinking', sessionId: 's1', thought: 'Analyzing the codebase structure', ts: now() },
      {
        type: 'tool_execution',
        sessionId: 's1',
        tool_name: 'search_codebase',
        tool_args: {},
        ts: now(),
      },
      {
        type: 'tool_execution',
        sessionId: 's1',
        tool_name: 'search_codebase',
        tool_args: {},
        last_line: 'Found 42 matches in 12 files',
        ts: now(),
      } as SessionEvent,
      {
        type: 'tool_execution',
        sessionId: 's1',
        tool_name: 'search_codebase',
        tool_args: {},
        tool_output: 'Found 3 matches',
        tool_status: 'success',
        ts: now(),
      } as SessionEvent,
      {
        type: 'thinking',
        sessionId: 's1',
        thought: 'Now examining the authentication flow',
        ts: now(),
      },
    ];

    const rows = applyEventSequence(events);
    expect(rows).toEqual<ActivityRow[]>([
      { kind: 'thinking', text: 'Analyzing the codebase structure', toolKind: 'ToolInvocation' },
      {
        kind: 'tool-output',
        toolName: 'search_codebase',
        text: 'Found 3 matches',
        toolKind: 'ToolInvocation',
      },
      {
        kind: 'thinking',
        text: 'Now examining the authentication flow',
        toolKind: 'ToolInvocation',
      },
    ]);
  });

  it('keeps at most 3 rows and updates last_line in place without scrolling', () => {
    const seq: SessionEvent[] = [];
    const now = () => new Date().toISOString();
    seq.push({ type: 'thinking', sessionId: 's1', thought: 'A', ts: now() });
    seq.push({ type: 'thinking', sessionId: 's1', thought: 'B', ts: now() });
    seq.push({
      type: 'tool_execution',
      sessionId: 's1',
      tool_name: 'grep',
      tool_args: {},
      ts: now(),
    });
    seq.push({
      type: 'tool_execution',
      sessionId: 's1',
      tool_name: 'grep',
      tool_args: {},
      last_line: 'line 1',
      ts: now(),
    } as SessionEvent);
    let rows = applyEventSequence(seq);
    expect(rows.length).toBe(3);
    expect(rows[2]).toEqual({
      kind: 'last-line',
      toolName: 'grep',
      text: 'line 1',
      toolKind: 'ToolInvocation',
    });

    // Another last_line should update in place (no scroll)
    rows = reduceActivityRows(rows, {
      type: 'tool_execution',
      sessionId: 's1',
      tool_name: 'grep',
      tool_args: {},
      last_line: 'line 2',
      ts: now(),
    } as SessionEvent);
    expect(rows.length).toBe(3);
    expect(rows[2]).toEqual({
      kind: 'last-line',
      toolName: 'grep',
      text: 'line 2',
      toolKind: 'ToolInvocation',
    });

    // Completion replaces last_line
    rows = reduceActivityRows(rows, {
      type: 'tool_execution',
      sessionId: 's1',
      tool_name: 'grep',
      tool_args: {},
      tool_output: 'done',
      tool_status: 'success',
      ts: now(),
    } as SessionEvent);
    expect(rows[2]).toEqual({
      kind: 'tool-output',
      toolName: 'grep',
      text: 'done',
      toolKind: 'ToolInvocation',
    });
  });
});

describe('Activity rows scheduling with virtual timers', () => {
  beforeEach(() => vi.useFakeTimers());
  afterEach(() => vi.useRealTimers());

  it('processes a stream of SSE events under virtual time', () => {
    let rows: ActivityRow[] = [];
    const enqueue = (delayMs: number, evt: SessionEvent) => {
      setTimeout(() => {
        rows = reduceActivityRows(rows, evt);
      }, delayMs);
    };

    const now = () => new Date().toISOString();
    enqueue(100, { type: 'thinking', sessionId: 's1', thought: 'First', ts: now() });
    enqueue(200, {
      type: 'tool_execution',
      sessionId: 's1',
      tool_name: 'build',
      tool_args: {},
      ts: now(),
    });
    enqueue(250, {
      type: 'tool_execution',
      sessionId: 's1',
      tool_name: 'build',
      tool_args: {},
      last_line: 'Compiling...',
      ts: now(),
    } as SessionEvent);
    enqueue(400, {
      type: 'tool_execution',
      sessionId: 's1',
      tool_name: 'build',
      tool_args: {},
      tool_output: 'OK',
      tool_status: 'success',
      ts: now(),
    } as SessionEvent);

    // Initially nothing processed
    expect(rows).toEqual([]);

    vi.advanceTimersByTime(100);
    expect(rows).toEqual([{ kind: 'thinking', text: 'First', toolKind: 'ToolInvocation' }]);

    vi.advanceTimersByTime(100);
    expect(rows[rows.length - 1]).toEqual({
      kind: 'tool',
      toolName: 'build',
      text: 'Tool usage: build',
      toolKind: 'ToolInvocation',
    });

    vi.advanceTimersByTime(50);
    expect(rows[rows.length - 1]).toEqual({
      kind: 'last-line',
      toolName: 'build',
      text: 'Compiling...',
      toolKind: 'ToolInvocation',
    });

    vi.advanceTimersByTime(150);
    expect(rows[rows.length - 1]).toEqual({
      kind: 'tool-output',
      toolName: 'build',
      text: 'OK',
      toolKind: 'ToolInvocation',
    });
  });
});

// =============================================================================
// Fixed Three-Row Constraint Validation
// =============================================================================

describe('Activity rows - Fixed Three-Row Constraint Validation', () => {
  it('test_rows_max_three: Verify rows array never exceeds 3 elements', () => {
    // Adding 5 events should still result in exactly 3 rows
    const events: SessionEvent[] = [
      createThinkingEvent('Thought 1'),
      createThinkingEvent('Thought 2'),
      createThinkingEvent('Thought 3'),
      createThinkingEvent('Thought 4'),
      createThinkingEvent('Thought 5'),
    ];
    const rows = applyEventSequence(events);
    expect(rows.length).toBeLessThanOrEqual(3);
    expect(rows.length).toBe(3);
  });

  it('test_rows_empty_initial: Empty array on initial state', () => {
    const rows = applyEventSequence([]);
    expect(rows).toEqual([]);
    expect(rows.length).toBe(0);
  });

  it('test_rows_exactly_three: Three events produce exactly three rows', () => {
    const events: SessionEvent[] = [
      createThinkingEvent('First thought'),
      createToolStartEvent('read_file'),
      createThinkingEvent('Second thought'),
    ];
    const rows = applyEventSequence(events);
    expect(rows.length).toBe(3);
    expect(rows).toEqual<ActivityRow[]>([
      { kind: 'thinking', text: 'First thought', toolKind: 'ToolInvocation' },
      {
        kind: 'tool',
        toolName: 'read_file',
        text: 'Tool usage: read_file',
        toolKind: 'ToolInvocation',
      },
      { kind: 'thinking', text: 'Second thought', toolKind: 'ToolInvocation' },
    ]);
  });

  it('test_rows_overflow_discards_oldest: Adding 4th event discards oldest (index 0)', () => {
    const events: SessionEvent[] = [
      createThinkingEvent('First'),
      createThinkingEvent('Second'),
      createThinkingEvent('Third'),
      createThinkingEvent('Fourth'),
    ];
    const rows = applyEventSequence(events);
    expect(rows.length).toBe(3);
    // First event should have been discarded
    expect(rows[0]).toEqual({ kind: 'thinking', text: 'Second', toolKind: 'ToolInvocation' });
    expect(rows[1]).toEqual({ kind: 'thinking', text: 'Third', toolKind: 'ToolInvocation' });
    expect(rows[2]).toEqual({ kind: 'thinking', text: 'Fourth', toolKind: 'ToolInvocation' });
  });

  it('test_rows_cap_preserves_newest: After overflow, last 3 are the newest events', () => {
    const events: SessionEvent[] = [
      createThinkingEvent('Oldest'),
      createToolStartEvent('bash'),
      createThinkingEvent('Middle'),
      createFileEditEvent('/path/to/file.ts', 10, 5),
      createThinkingEvent('Newest'),
    ];
    const rows = applyEventSequence(events);
    expect(rows.length).toBe(3);
    // The last 3 events should be preserved (Middle thought, file edit, Newest thought)
    expect(rows[0]).toEqual({ kind: 'thinking', text: 'Middle', toolKind: 'ToolInvocation' });
    expect(rows[1]).toEqual({
      kind: 'file-edit',
      filePath: '/path/to/file.ts',
      added: 10,
      removed: 5,
      toolKind: 'ToolInvocation',
    });
    expect(rows[2]).toEqual({ kind: 'thinking', text: 'Newest', toolKind: 'ToolInvocation' });
  });

  it('test_rows_many_events_still_three: 100 events still produce exactly 3 rows', () => {
    const events: SessionEvent[] = [];
    for (let i = 0; i < 100; i++) {
      events.push(createThinkingEvent(`Thought ${i}`));
    }
    const rows = applyEventSequence(events);
    expect(rows.length).toBe(3);
    // Should have the last 3 thoughts
    expect(rows[0]).toEqual({ kind: 'thinking', text: 'Thought 97', toolKind: 'ToolInvocation' });
    expect(rows[1]).toEqual({ kind: 'thinking', text: 'Thought 98', toolKind: 'ToolInvocation' });
    expect(rows[2]).toEqual({ kind: 'thinking', text: 'Thought 99', toolKind: 'ToolInvocation' });
  });
});

// =============================================================================
// Scroll Direction (Newest at Bottom)
// =============================================================================

describe('Activity rows - Scroll Direction (Newest at Bottom)', () => {
  it('test_rows_newest_at_bottom: Most recent event is at index 2 (bottom)', () => {
    const events: SessionEvent[] = [
      createThinkingEvent('Earlier thought'),
      createToolStartEvent('grep'),
      createThinkingEvent('Latest thought'),
    ];
    const rows = applyEventSequence(events);
    // The newest event (latest thought) should be at the last index (bottom)
    expect(rows[2]).toEqual({
      kind: 'thinking',
      text: 'Latest thought',
      toolKind: 'ToolInvocation',
    });
  });

  it('test_rows_oldest_at_top: Oldest visible event is at index 0 (top)', () => {
    const events: SessionEvent[] = [
      createThinkingEvent('First'),
      createThinkingEvent('Second'),
      createThinkingEvent('Third'),
    ];
    const rows = applyEventSequence(events);
    // The oldest visible event should be at index 0 (top)
    expect(rows[0]).toEqual({ kind: 'thinking', text: 'First', toolKind: 'ToolInvocation' });
  });

  it('test_rows_order_preserved: Events maintain chronological order in array', () => {
    const events: SessionEvent[] = [
      createThinkingEvent('Analyzing code'),
      createToolStartEvent('read_file'),
      createFileEditEvent('/src/index.ts', 5, 2),
    ];
    const rows = applyEventSequence(events);
    // Events should be in the same chronological order they were added
    expect(rows).toEqual<ActivityRow[]>([
      { kind: 'thinking', text: 'Analyzing code', toolKind: 'ToolInvocation' },
      {
        kind: 'tool',
        toolName: 'read_file',
        text: 'Tool usage: read_file',
        toolKind: 'ToolInvocation',
      },
      {
        kind: 'file-edit',
        filePath: '/src/index.ts',
        added: 5,
        removed: 2,
        toolKind: 'ToolInvocation',
      },
    ]);
  });
});

// =============================================================================
// Tool Last Line In-Place Update
// =============================================================================

describe('Activity rows - Tool Last Line In-Place Update', () => {
  it('test_rows_last_line_updates_in_place: last_line updates existing tool row without adding', () => {
    // Start with thinking + tool start
    const events: SessionEvent[] = [
      createThinkingEvent('Starting analysis'),
      createToolStartEvent('grep'),
    ];
    let rows = applyEventSequence(events);
    expect(rows.length).toBe(2);

    // Add last_line event - should update the tool row in place
    rows = reduceActivityRows(rows, createLastLineEvent('grep', 'Found 5 matches'));
    expect(rows.length).toBe(2);
    expect(rows[1]).toEqual({
      kind: 'last-line',
      toolName: 'grep',
      text: 'Found 5 matches',
      toolKind: 'ToolInvocation',
    });
  });

  it('test_rows_last_line_no_scroll: Updating last_line does not cause scroll (row count unchanged)', () => {
    const events: SessionEvent[] = [
      createThinkingEvent('A'),
      createThinkingEvent('B'),
      createToolStartEvent('build'),
    ];
    let rows = applyEventSequence(events);
    expect(rows.length).toBe(3);

    // Update with last_line - should not cause scrolling
    rows = reduceActivityRows(rows, createLastLineEvent('build', 'Compiling...'));
    expect(rows.length).toBe(3);
    // First two rows should remain unchanged
    expect(rows[0]).toEqual({ kind: 'thinking', text: 'A', toolKind: 'ToolInvocation' });
    expect(rows[1]).toEqual({ kind: 'thinking', text: 'B', toolKind: 'ToolInvocation' });
    expect(rows[2]).toEqual({
      kind: 'last-line',
      toolName: 'build',
      text: 'Compiling...',
      toolKind: 'ToolInvocation',
    });
  });

  it('test_rows_last_line_multiple_updates: Multiple last_line updates all in place', () => {
    const events: SessionEvent[] = [
      createThinkingEvent('Watching build'),
      createToolStartEvent('npm'),
    ];
    let rows = applyEventSequence(events);

    // Multiple last_line updates
    rows = reduceActivityRows(rows, createLastLineEvent('npm', 'Installing dependencies...'));
    expect(rows[1]).toEqual({
      kind: 'last-line',
      toolName: 'npm',
      text: 'Installing dependencies...',
      toolKind: 'ToolInvocation',
    });

    rows = reduceActivityRows(rows, createLastLineEvent('npm', 'Building...'));
    expect(rows[1]).toEqual({
      kind: 'last-line',
      toolName: 'npm',
      text: 'Building...',
      toolKind: 'ToolInvocation',
    });

    rows = reduceActivityRows(rows, createLastLineEvent('npm', 'Running tests...'));
    expect(rows[1]).toEqual({
      kind: 'last-line',
      toolName: 'npm',
      text: 'Running tests...',
      toolKind: 'ToolInvocation',
    });

    // Row count should never have changed
    expect(rows.length).toBe(2);
  });

  it('test_rows_last_line_different_tool: last_line for different tool creates new row', () => {
    const events: SessionEvent[] = [createThinkingEvent('Starting'), createToolStartEvent('grep')];
    let rows = applyEventSequence(events);
    expect(rows.length).toBe(2);

    // last_line for a different tool should replace the last row (no existing row for 'bash')
    rows = reduceActivityRows(rows, createLastLineEvent('bash', 'Running command'));
    expect(rows.length).toBe(2);
    // The last row should now be bash, not grep
    expect(rows[1]).toEqual({
      kind: 'last-line',
      toolName: 'bash',
      text: 'Running command',
      toolKind: 'ShellExecution',
    });
  });

  it('test_rows_last_line_no_existing_tool: last_line without prior tool uses last row', () => {
    // Start with just thinking events (no tool start)
    const events: SessionEvent[] = [
      createThinkingEvent('Analyzing'),
      createThinkingEvent('Processing'),
    ];
    let rows = applyEventSequence(events);
    expect(rows.length).toBe(2);

    // last_line without prior tool row should replace the last row
    rows = reduceActivityRows(rows, createLastLineEvent('grep', 'Searching...'));
    expect(rows.length).toBe(2);
    expect(rows[1]).toEqual({
      kind: 'last-line',
      toolName: 'grep',
      text: 'Searching...',
      toolKind: 'ToolInvocation',
    });
  });
});

// =============================================================================
// Tool Completion Replaces Last Line
// =============================================================================

describe('Activity rows - Tool Completion Replaces Last Line', () => {
  it('test_rows_tool_output_replaces_last_line: tool_output/tool_status replaces last-line row', () => {
    // Start with thinking + tool start
    const events: SessionEvent[] = [createThinkingEvent('Working'), createToolStartEvent('grep')];
    let rows = applyEventSequence(events);
    expect(rows.length).toBe(2);

    // Update tool row with last_line (in-place update)
    rows = reduceActivityRows(rows, createLastLineEvent('grep', 'Searching file 3/10'));
    expect(rows.length).toBe(2);
    expect(rows[1]).toEqual({
      kind: 'last-line',
      toolName: 'grep',
      text: 'Searching file 3/10',
      toolKind: 'ToolInvocation',
    });

    // tool_output should replace the last-line row
    rows = reduceActivityRows(rows, createToolOutputEvent('grep', 'Found 42 matches'));
    expect(rows[1]).toEqual({
      kind: 'tool-output',
      toolName: 'grep',
      text: 'Found 42 matches',
      toolKind: 'ToolInvocation',
    });
    expect(rows.length).toBe(2);
  });

  it('test_rows_tool_output_same_position: Completed tool stays in same row position', () => {
    // Create a scenario where tool row is in the middle
    const events: SessionEvent[] = [createThinkingEvent('First'), createToolStartEvent('read')];
    let rows = applyEventSequence(events);

    // Update to last-line
    rows = reduceActivityRows(rows, createLastLineEvent('read', 'Reading...'));
    expect(rows[1]).toEqual({
      kind: 'last-line',
      toolName: 'read',
      text: 'Reading...',
      toolKind: 'ToolInvocation',
    });

    // Add a new thought to push tool to middle
    rows = reduceActivityRows(rows, createThinkingEvent('Another thought'));
    expect(rows.length).toBe(3);

    // Tool completion should update the tool row in its current position (index 1)
    rows = reduceActivityRows(rows, createToolOutputEvent('read', 'File contents'));
    expect(rows[1]).toEqual({
      kind: 'tool-output',
      toolName: 'read',
      text: 'File contents',
      toolKind: 'ToolInvocation',
    });
    expect(rows.length).toBe(3);
  });

  it('test_rows_tool_output_preserves_other_rows: Other rows unchanged after completion', () => {
    const events: SessionEvent[] = [
      createThinkingEvent('Thought A'),
      createToolStartEvent('bash'),
      createThinkingEvent('Thought B'),
    ];
    let rows = applyEventSequence(events);

    // Complete the tool
    rows = reduceActivityRows(rows, createToolOutputEvent('bash', 'Success'));

    // Other rows should be unchanged
    expect(rows[0]).toEqual({ kind: 'thinking', text: 'Thought A', toolKind: 'ToolInvocation' });
    expect(rows[1]).toEqual({
      kind: 'tool-output',
      toolName: 'bash',
      text: 'Success',
      toolKind: 'ShellExecution',
    });
    expect(rows[2]).toEqual({ kind: 'thinking', text: 'Thought B', toolKind: 'ToolInvocation' });
  });
});

// =============================================================================
// Event Type Formatting
// =============================================================================

describe('Activity rows - Event Type Formatting', () => {
  it('test_rows_thinking_format: Thinking events produce correct kind and text', () => {
    const events: SessionEvent[] = [createThinkingEvent('Deep analysis of the problem')];
    const rows = applyEventSequence(events);
    expect(rows[0]).toEqual({
      kind: 'thinking',
      text: 'Deep analysis of the problem',
      toolKind: 'ToolInvocation',
    });
  });

  it('test_rows_tool_start_format: Tool start events have correct toolName and text', () => {
    const events: SessionEvent[] = [createToolStartEvent('search_codebase')];
    const rows = applyEventSequence(events);
    expect(rows[0]).toEqual({
      kind: 'tool',
      toolName: 'search_codebase',
      text: 'Tool usage: search_codebase',
      toolKind: 'ToolInvocation',
    });
  });

  it('test_rows_file_edit_format: File edit events include filePath, added, removed', () => {
    const events: SessionEvent[] = [createFileEditEvent('/src/components/Button.tsx', 25, 10)];
    const rows = applyEventSequence(events);
    expect(rows[0]).toEqual({
      kind: 'file-edit',
      filePath: '/src/components/Button.tsx',
      added: 25,
      removed: 10,
      toolKind: 'ToolInvocation',
    });
  });

  it('test_rows_file_edit_optional_counts: File edit works without added/removed counts', () => {
    // File edit with only path (no line counts)
    const events: SessionEvent[] = [createFileEditEvent('/src/utils.ts')];
    const rows = applyEventSequence(events);
    expect(rows[0]).toEqual({
      kind: 'file-edit',
      filePath: '/src/utils.ts',
      toolKind: 'ToolInvocation',
    });
    // Ensure added and removed are not present
    expect((rows[0] as { added?: number }).added).toBeUndefined();
    expect((rows[0] as { removed?: number }).removed).toBeUndefined();
  });

  it('test_rows_log_ignored: Log events do not create rows', () => {
    const events: SessionEvent[] = [
      createThinkingEvent('Start'),
      createLogEvent('Some log message'),
      createLogEvent('Another log'),
    ];
    const rows = applyEventSequence(events);
    expect(rows.length).toBe(1);
    expect(rows[0]).toEqual({ kind: 'thinking', text: 'Start', toolKind: 'ToolInvocation' });
  });

  it('test_rows_progress_ignored: Progress events do not create rows', () => {
    const events: SessionEvent[] = [
      createThinkingEvent('Working'),
      createProgressEvent(50, 'Halfway done'),
      createProgressEvent(100, 'Complete'),
    ];
    const rows = applyEventSequence(events);
    expect(rows.length).toBe(1);
    expect(rows[0]).toEqual({ kind: 'thinking', text: 'Working', toolKind: 'ToolInvocation' });
  });

  it('test_rows_status_ignored: Status events do not create rows', () => {
    const events: SessionEvent[] = [
      createThinkingEvent('Processing'),
      createStatusEvent('running'),
      createStatusEvent('completed'),
    ];
    const rows = applyEventSequence(events);
    expect(rows.length).toBe(1);
    expect(rows[0]).toEqual({ kind: 'thinking', text: 'Processing', toolKind: 'ToolInvocation' });
  });
});

// =============================================================================
// Edge Cases
// =============================================================================

describe('Activity rows - Edge Cases', () => {
  it('test_rows_empty_thought: Empty thought string produces row with empty text', () => {
    const events: SessionEvent[] = [createThinkingEvent('')];
    const rows = applyEventSequence(events);
    expect(rows.length).toBe(1);
    expect(rows[0]).toEqual({ kind: 'thinking', text: '', toolKind: 'ToolInvocation' });
  });

  it('test_rows_empty_tool_name: Missing tool_name defaults to "tool"', () => {
    // Create a tool execution event with undefined tool_name
    const event: SessionEvent = {
      type: 'tool_execution',
      sessionId: 's1',
      tool_name: undefined as unknown as string,
      tool_args: {},
      ts: now(),
    };
    const rows = applyEventSequence([event]);
    expect(rows[0]).toEqual({
      kind: 'tool',
      toolName: 'tool',
      text: 'Tool usage: tool',
      toolKind: 'ToolInvocation',
    });
  });

  it('test_rows_empty_tool_output: Empty tool_output produces row with empty text', () => {
    const events: SessionEvent[] = [
      createToolStartEvent('bash'),
      createToolOutputEvent('bash', ''),
    ];
    const rows = applyEventSequence(events);
    expect(rows[0]).toEqual({
      kind: 'tool-output',
      toolName: 'bash',
      text: '',
      toolKind: 'ShellExecution',
    });
  });

  it('test_rows_sequential_same_type: Multiple thinking events in sequence', () => {
    const events: SessionEvent[] = [
      createThinkingEvent('Thought 1'),
      createThinkingEvent('Thought 2'),
      createThinkingEvent('Thought 3'),
      createThinkingEvent('Thought 4'),
    ];
    const rows = applyEventSequence(events);
    expect(rows.length).toBe(3);
    expect(rows).toEqual<ActivityRow[]>([
      { kind: 'thinking', text: 'Thought 2', toolKind: 'ToolInvocation' },
      { kind: 'thinking', text: 'Thought 3', toolKind: 'ToolInvocation' },
      { kind: 'thinking', text: 'Thought 4', toolKind: 'ToolInvocation' },
    ]);
  });

  it('test_rows_alternating_types: Alternating thinking/tool events', () => {
    const events: SessionEvent[] = [
      createThinkingEvent('Think 1'),
      createToolStartEvent('tool1'),
      createThinkingEvent('Think 2'),
      createToolStartEvent('tool2'),
      createThinkingEvent('Think 3'),
      createToolStartEvent('tool3'),
    ];
    const rows = applyEventSequence(events);
    expect(rows.length).toBe(3);
    // Last 3 events should be visible
    expect(rows).toEqual<ActivityRow[]>([
      { kind: 'tool', toolName: 'tool2', text: 'Tool usage: tool2', toolKind: 'ToolInvocation' },
      { kind: 'thinking', text: 'Think 3', toolKind: 'ToolInvocation' },
      { kind: 'tool', toolName: 'tool3', text: 'Tool usage: tool3', toolKind: 'ToolInvocation' },
    ]);
  });

  it('test_rows_rapid_events: Many events in quick succession still cap at 3', () => {
    // Simulate rapid burst of events
    const events: SessionEvent[] = [];
    for (let i = 0; i < 50; i++) {
      if (i % 2 === 0) {
        events.push(createThinkingEvent(`Rapid thought ${i}`));
      } else {
        events.push(createToolStartEvent(`tool_${i}`));
      }
    }
    const rows = applyEventSequence(events);
    expect(rows.length).toBe(3);
    // Should have the last 3 events (indices 47, 48, 49)
    expect(rows[0]).toEqual({
      kind: 'tool',
      toolName: 'tool_47',
      text: 'Tool usage: tool_47',
      toolKind: 'ToolInvocation',
    });
    expect(rows[1]).toEqual({
      kind: 'thinking',
      text: 'Rapid thought 48',
      toolKind: 'ToolInvocation',
    });
    expect(rows[2]).toEqual({
      kind: 'tool',
      toolName: 'tool_49',
      text: 'Tool usage: tool_49',
      toolKind: 'ToolInvocation',
    });
  });

  it('test_rows_unknown_event_type: Unknown event type does not modify rows', () => {
    const events: SessionEvent[] = [createThinkingEvent('Initial thought')];
    let rows = applyEventSequence(events);
    expect(rows.length).toBe(1);

    // Create an event with an unknown type
    const unknownEvent = {
      type: 'unknown_type',
      sessionId: 's1',
      ts: now(),
    } as unknown as SessionEvent;

    rows = reduceActivityRows(rows, unknownEvent);
    // Rows should remain unchanged
    expect(rows.length).toBe(1);
    expect(rows[0]).toEqual({
      kind: 'thinking',
      text: 'Initial thought',
      toolKind: 'ToolInvocation',
    });
  });
});

// =============================================================================
// ToolKind Mapping Tests (M0.1: Terminology Alignment)
// =============================================================================

describe('ToolKind mapping (deriveToolKind)', () => {
  /**
   * test_activity_row_tool_kind_mapping
   *
   * Verifies ToolKind is correctly assigned for different event types
   * according to canonical terminology in specs/Public/Glossary.md:
   *
   * - ToolInvocation: LLM tool calls (thinking, file_edit, file_read, plan, diff, non-shell tool_execution)
   * - ShellExecution: ACP terminal/create commands (bash, shell, terminal tool_execution)
   * - ProcessExecution: Command-trace shim processes (future - not currently emitted)
   */
  describe('test_activity_row_tool_kind_mapping', () => {
    it('returns ToolInvocation for thinking events', () => {
      const event = createThinkingEvent('Analyzing code');
      expect(deriveToolKind(event)).toBe('ToolInvocation');
    });

    it('returns ToolInvocation for file_edit events', () => {
      const event = createFileEditEvent('/src/app.ts', 10, 5);
      expect(deriveToolKind(event)).toBe('ToolInvocation');
    });

    it('returns ToolInvocation for file_read events', () => {
      const event: SessionEvent = {
        type: 'file_read',
        sessionId: 's1',
        file_path: '/src/config.ts',
        ts: now(),
      };
      expect(deriveToolKind(event)).toBe('ToolInvocation');
    });

    it('returns ToolInvocation for plan events', () => {
      const event: SessionEvent = {
        type: 'plan',
        sessionId: 's1',
        entries: [{ content: 'Step 1', priority: 'high', status: 'pending' }],
        is_update: false,
        ts: now(),
      };
      expect(deriveToolKind(event)).toBe('ToolInvocation');
    });

    it('returns ToolInvocation for diff events', () => {
      const event: SessionEvent = {
        type: 'diff',
        sessionId: 's1',
        path: '/src/file.ts',
        old_text: 'before',
        new_text: 'after',
        ts: now(),
      };
      expect(deriveToolKind(event)).toBe('ToolInvocation');
    });

    it('returns ToolInvocation for non-shell tool_execution events', () => {
      const readEvent = createToolStartEvent('read_file');
      expect(deriveToolKind(readEvent)).toBe('ToolInvocation');

      const grepEvent = createToolStartEvent('grep');
      expect(deriveToolKind(grepEvent)).toBe('ToolInvocation');

      const searchEvent = createToolStartEvent('search_codebase');
      expect(deriveToolKind(searchEvent)).toBe('ToolInvocation');
    });

    it('returns ShellExecution for bash tool_execution events', () => {
      const event = createToolStartEvent('bash');
      expect(deriveToolKind(event)).toBe('ShellExecution');
    });

    it('returns ShellExecution for Bash (capitalized) tool_execution events', () => {
      const event = createToolStartEvent('Bash');
      expect(deriveToolKind(event)).toBe('ShellExecution');
    });

    it('returns ShellExecution for shell tool_execution events', () => {
      const event = createToolStartEvent('shell');
      expect(deriveToolKind(event)).toBe('ShellExecution');
    });

    it('returns ShellExecution for terminal tool_execution events', () => {
      const event = createToolStartEvent('terminal');
      expect(deriveToolKind(event)).toBe('ShellExecution');
    });

    it('returns ShellExecution for execute tool_execution events', () => {
      const event = createToolStartEvent('execute');
      expect(deriveToolKind(event)).toBe('ShellExecution');
    });

    it('returns ShellExecution for run tool_execution events', () => {
      const event = createToolStartEvent('run');
      expect(deriveToolKind(event)).toBe('ShellExecution');
    });

    it('returns ShellExecution for command tool_execution events', () => {
      const event = createToolStartEvent('command');
      expect(deriveToolKind(event)).toBe('ShellExecution');
    });

    it('returns undefined for status events', () => {
      const event = createStatusEvent('running');
      expect(deriveToolKind(event)).toBeUndefined();
    });

    it('returns undefined for log events', () => {
      const event = createLogEvent('Some log message');
      expect(deriveToolKind(event)).toBeUndefined();
    });

    it('returns undefined for progress events', () => {
      const event = createProgressEvent(50, 'Processing');
      expect(deriveToolKind(event)).toBeUndefined();
    });

    it('returns undefined for user_input events', () => {
      const event: SessionEvent = {
        type: 'user_input',
        sessionId: 's1',
        content: 'User message',
        input_type: 'text',
        ts: now(),
      };
      expect(deriveToolKind(event)).toBeUndefined();
    });

    it('returns undefined for turn_complete events', () => {
      const event: SessionEvent = {
        type: 'turn_complete',
        sessionId: 's1',
        stop_reason: 'end_turn',
        input_tokens: 100,
        output_tokens: 50,
        ts: now(),
      };
      expect(deriveToolKind(event)).toBeUndefined();
    });

    it('returns undefined for error events', () => {
      const event: SessionEvent = {
        type: 'error',
        sessionId: 's1',
        message: 'Something went wrong',
        ts: now(),
      };
      expect(deriveToolKind(event)).toBeUndefined();
    });

    it('returns undefined for unknown event types', () => {
      const event = {
        type: 'unknown_type',
        sessionId: 's1',
        ts: now(),
      } as unknown as SessionEvent;
      expect(deriveToolKind(event)).toBeUndefined();
    });
  });
});

// =============================================================================
// ActivityRow toolKind Field Tests
// =============================================================================

describe('ActivityRow toolKind field', () => {
  it('thinking rows have toolKind set to ToolInvocation', () => {
    const events: SessionEvent[] = [createThinkingEvent('Analyzing')];
    const rows = applyEventSequence(events);
    expect(rows[0]?.toolKind).toBe('ToolInvocation');
  });

  it('tool rows for non-shell tools have toolKind set to ToolInvocation', () => {
    const events: SessionEvent[] = [createToolStartEvent('grep')];
    const rows = applyEventSequence(events);
    expect(rows[0]?.toolKind).toBe('ToolInvocation');
  });

  it('tool rows for shell tools have toolKind set to ShellExecution', () => {
    const events: SessionEvent[] = [createToolStartEvent('bash')];
    const rows = applyEventSequence(events);
    expect(rows[0]?.toolKind).toBe('ShellExecution');
  });

  it('last-line rows preserve toolKind from the tool', () => {
    const events: SessionEvent[] = [
      createToolStartEvent('bash'),
      createLastLineEvent('bash', 'Running...'),
    ];
    const rows = applyEventSequence(events);
    expect(rows[0]?.toolKind).toBe('ShellExecution');
  });

  it('tool-output rows preserve toolKind from the tool', () => {
    const events: SessionEvent[] = [
      createToolStartEvent('bash'),
      createToolOutputEvent('bash', 'Done'),
    ];
    const rows = applyEventSequence(events);
    expect(rows[0]?.toolKind).toBe('ShellExecution');
  });

  it('file-edit rows have toolKind set to ToolInvocation', () => {
    const events: SessionEvent[] = [createFileEditEvent('/src/file.ts', 5, 2)];
    const rows = applyEventSequence(events);
    expect(rows[0]?.toolKind).toBe('ToolInvocation');
  });

  it('mixed events have correct toolKind for each row', () => {
    const events: SessionEvent[] = [
      createThinkingEvent('Planning'),
      createToolStartEvent('bash'),
      createFileEditEvent('/src/app.ts', 10, 0),
    ];
    const rows = applyEventSequence(events);

    expect(rows[0]?.kind).toBe('thinking');
    expect(rows[0]?.toolKind).toBe('ToolInvocation');

    expect(rows[1]?.kind).toBe('tool');
    expect(rows[1]?.toolKind).toBe('ShellExecution');

    expect(rows[2]?.kind).toBe('file-edit');
    expect(rows[2]?.toolKind).toBe('ToolInvocation');
  });
});
