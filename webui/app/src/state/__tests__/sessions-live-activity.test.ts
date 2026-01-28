/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { createTestRuntime } from '~/test/TestRuntime';

vi.mock('~/lib/sse-manager', () => {
  let cb: ((e: any) => void) | null = null;
  return {
    subscribeToSession: (_id: string, onEvent: (e: any) => void) => {
      cb = onEvent;
      return () => {
        cb = null;
      };
    },
    __emit: (e: any) => cb && cb(e),
  };
});

import { LiveStore } from '../live-store';

describe('LiveStore - Sessions live activity', () => {
  const baseSession = {
    id: 's1',
    status: 'running',
    createdAt: '2025-01-01T00:00:00Z',
    prompt: 'do work',
    vcs: { repo_url: 'x', branch: 'main' },
    runtime: { type: 'local' },
    agent: { type: 'claude-code', version: 'latest' },
    links: { self: '', events: '', logs: '' },
  } as any;

  beforeEach(() => {
    vi.resetModules();
  });

  it('initializes activity from recent_events and formats to 3 lines', async () => {
    const services = await createTestRuntime();
    const store = new LiveStore(services);
    store.initialize({
      sessions: [
        {
          ...baseSession,
          recent_events: [
            { thought: 'Analyzing code' },
            { tool_name: 'search_codebase' },
            { file_path: 'src/app.ts', lines_added: 2, lines_removed: 1 },
          ],
        } as any,
      ],
    });

    const lines = store.getLiveActivityLines('s1');
    expect(lines).toEqual([
      'Thoughts: Analyzing code',
      'Tool usage: search_codebase',
      'File edits: src/app.ts (+2 -1)',
    ]);
  });

  it('applies SSE events with last_line updates and tool_output replacement', async () => {
    const services = await createTestRuntime();
    const store = new LiveStore(services);
    store.initialize({ sessions: [{ ...baseSession, recent_events: [] } as any] });

    // Start SSE subscription
    const unsub = store.subscribeSessionLive('s1');
    expect(typeof unsub).toBe('function');

    const sse: any = await import('~/lib/sse-manager');

    // thinking event adds a line
    sse.__emit({ type: 'thinking', thought: 'Start' });
    expect(store.getLiveActivityLines('s1')).toEqual(['', '', 'Thoughts: Start']);

    // tool start adds a line and sets currentTool
    sse.__emit({ type: 'tool_execution', tool_name: 'grep' });
    expect(store.getLiveActivityLines('s1')).toEqual(['', 'Thoughts: Start', 'Tool usage: grep']);

    // last_line updates in place without adding rows
    sse.__emit({ type: 'tool_execution', tool_name: 'grep', last_line: 'Found 10' });
    expect(store.getLiveActivityLines('s1')).toEqual([
      'Thoughts: Start',
      'Tool usage: grep',
      '  Found 10',
    ]);

    // tool_output replaces the tool row and clears last_line
    sse.__emit({
      type: 'tool_execution',
      tool_name: 'grep',
      tool_output: 'Done',
      tool_status: 'success',
    });
    expect(store.getLiveActivityLines('s1')).toEqual([
      '',
      'Thoughts: Start',
      'Tool usage: grep: Done',
    ]);

    // file_edit scrolls while keeping only last 3 lines
    sse.__emit({ type: 'file_edit', file_path: 'src/x.ts', lines_added: 1, lines_removed: 0 });
    expect(store.getLiveActivityLines('s1')).toEqual([
      'Thoughts: Start',
      'Tool usage: grep: Done',
      'File edits: src/x.ts (+1 -0)',
    ]);
  });

  it('handles status events without affecting activity rows', async () => {
    const services = await createTestRuntime();
    const store = new LiveStore(services);
    store.initialize({
      sessions: [
        {
          ...baseSession,
          status: 'running',
          recent_events: [{ thought: 'Working' }],
        } as any,
      ],
    });

    const unsub = store.subscribeSessionLive('s1');
    const sse: any = await import('~/lib/sse-manager');

    // Verify initial activity
    expect(store.getLiveActivityLines('s1')).toEqual(['', '', 'Thoughts: Working']);

    // Status event should not affect activity rows
    // (Status is handled at the hook level via useSessionLiveActivity)
    sse.__emit({ type: 'status', status: 'completed' });

    // Activity rows should remain unchanged
    expect(store.getLiveActivityLines('s1')).toEqual(['', '', 'Thoughts: Working']);

    unsub();
  });

  it('handles rapid event sequence without losing events', async () => {
    const services = await createTestRuntime();
    const store = new LiveStore(services);
    store.initialize({ sessions: [{ ...baseSession, recent_events: [] } as any] });

    const unsub = store.subscribeSessionLive('s1');
    const sse: any = await import('~/lib/sse-manager');

    // Emit 5 events rapidly
    sse.__emit({ type: 'thinking', thought: 'Event 1' });
    sse.__emit({ type: 'thinking', thought: 'Event 2' });
    sse.__emit({ type: 'thinking', thought: 'Event 3' });
    sse.__emit({ type: 'thinking', thought: 'Event 4' });
    sse.__emit({ type: 'thinking', thought: 'Event 5' });

    // Should keep only last 3 (enforcing 3-row limit)
    expect(store.getLiveActivityLines('s1')).toEqual([
      'Thoughts: Event 3',
      'Thoughts: Event 4',
      'Thoughts: Event 5',
    ]);

    unsub();
  });

  it('handles unsubscribe correctly', async () => {
    const services = await createTestRuntime();
    const store = new LiveStore(services);
    store.initialize({ sessions: [{ ...baseSession, recent_events: [] } as any] });

    const unsub = store.subscribeSessionLive('s1');
    const sse: any = await import('~/lib/sse-manager');

    // Emit event while subscribed
    sse.__emit({ type: 'thinking', thought: 'Subscribed' });
    expect(store.getLiveActivityLines('s1')).toEqual(['', '', 'Thoughts: Subscribed']);

    // Unsubscribe
    unsub();

    // Emit event after unsubscribe - should not update
    sse.__emit({ type: 'thinking', thought: 'Unsubscribed' });
    // Should still show the old event since we unsubscribed
    expect(store.getLiveActivityLines('s1')).toEqual(['', '', 'Thoughts: Subscribed']);
  });

  it('handles session with no recent_events (empty initial state)', async () => {
    const services = await createTestRuntime();
    const store = new LiveStore(services);
    store.initialize({ sessions: [{ ...baseSession, recent_events: undefined } as any] });

    // Should return 3 empty lines
    expect(store.getLiveActivityLines('s1')).toEqual(['', '', '']);

    const unsub = store.subscribeSessionLive('s1');
    const sse: any = await import('~/lib/sse-manager');

    // Add first event
    sse.__emit({ type: 'thinking', thought: 'First event' });
    expect(store.getLiveActivityLines('s1')).toEqual(['', '', 'Thoughts: First event']);

    unsub();
  });

  it('handles session with more than 3 recent_events (should take last 3)', async () => {
    const services = await createTestRuntime();
    const store = new LiveStore(services);
    store.initialize({
      sessions: [
        {
          ...baseSession,
          recent_events: [
            { thought: 'Event 1' },
            { thought: 'Event 2' },
            { thought: 'Event 3' },
            { thought: 'Event 4' },
            { thought: 'Event 5' },
          ],
        } as any,
      ],
    });

    // Should only show last 3
    expect(store.getLiveActivityLines('s1')).toEqual([
      'Thoughts: Event 3',
      'Thoughts: Event 4',
      'Thoughts: Event 5',
    ]);
  });

  it('formats activity lines with proper padding to 3 lines', async () => {
    const services = await createTestRuntime();
    const store = new LiveStore(services);

    // Test with 0 recent events
    store.initialize({ sessions: [{ ...baseSession, recent_events: [] } as any] });
    expect(store.getLiveActivityLines('s1')).toEqual(['', '', '']);

    // Test with 1 recent event
    store.initialize({
      sessions: [{ ...baseSession, recent_events: [{ thought: 'One' }] } as any],
    });
    expect(store.getLiveActivityLines('s1')).toEqual(['', '', 'Thoughts: One']);

    // Test with 2 recent events
    store.initialize({
      sessions: [
        { ...baseSession, recent_events: [{ thought: 'One' }, { thought: 'Two' }] } as any,
      ],
    });
    expect(store.getLiveActivityLines('s1')).toEqual(['', 'Thoughts: One', 'Thoughts: Two']);

    // Test with 3 recent events (full)
    store.initialize({
      sessions: [
        {
          ...baseSession,
          recent_events: [{ thought: 'One' }, { thought: 'Two' }, { thought: 'Three' }],
        } as any,
      ],
    });
    expect(store.getLiveActivityLines('s1')).toEqual([
      'Thoughts: One',
      'Thoughts: Two',
      'Thoughts: Three',
    ]);
  });

  it('handles tool with last_line that spans multiple lines in formatting', async () => {
    const services = await createTestRuntime();
    const store = new LiveStore(services);
    store.initialize({ sessions: [{ ...baseSession, recent_events: [] } as any] });

    const unsub = store.subscribeSessionLive('s1');
    const sse: any = await import('~/lib/sse-manager');

    // Start tool
    sse.__emit({ type: 'tool_execution', tool_name: 'bash' });

    // Update with last_line - this produces 2 formatted lines from 1 row
    sse.__emit({ type: 'tool_execution', tool_name: 'bash', last_line: 'Output line' });

    const lines = store.getLiveActivityLines('s1');
    // Should be: ['', 'Tool usage: bash', '  Output line']
    expect(lines).toEqual(['', 'Tool usage: bash', '  Output line']);
    expect(lines).toHaveLength(3);

    unsub();
  });

  it('handles mixed event types in sequence', async () => {
    const services = await createTestRuntime();
    const store = new LiveStore(services);
    store.initialize({ sessions: [{ ...baseSession, recent_events: [] } as any] });

    const unsub = store.subscribeSessionLive('s1');
    const sse: any = await import('~/lib/sse-manager');

    // Thinking
    sse.__emit({ type: 'thinking', thought: 'Planning' });
    expect(store.getLiveActivityLines('s1')).toEqual(['', '', 'Thoughts: Planning']);

    // Tool
    sse.__emit({ type: 'tool_execution', tool_name: 'read' });
    expect(store.getLiveActivityLines('s1')).toEqual([
      '',
      'Thoughts: Planning',
      'Tool usage: read',
    ]);

    // File edit
    sse.__emit({ type: 'file_edit', file_path: 'src/app.ts', lines_added: 5, lines_removed: 2 });
    expect(store.getLiveActivityLines('s1')).toEqual([
      'Thoughts: Planning',
      'Tool usage: read',
      'File edits: src/app.ts (+5 -2)',
    ]);

    unsub();
  });

  // M3: Comprehensive SSE live update scenarios

  it('test_sse_thinking_event_updates_activity - Tests SSE thinking event adds activity row', async () => {
    const services = await createTestRuntime();
    const store = new LiveStore(services);
    store.initialize({ sessions: [{ ...baseSession, recent_events: [] } as any] });

    const unsub = store.subscribeSessionLive('s1');
    const sse: any = await import('~/lib/sse-manager');

    // Initial state: empty activity
    expect(store.getLiveActivityLines('s1')).toEqual(['', '', '']);

    // First thinking event
    sse.__emit({
      type: 'thinking',
      sessionId: 's1',
      thought: 'Analyzing the codebase structure',
      ts: '2025-01-27T10:00:00Z',
    });
    expect(store.getLiveActivityLines('s1')).toEqual([
      '',
      '',
      'Thoughts: Analyzing the codebase structure',
    ]);

    // Second thinking event
    sse.__emit({
      type: 'thinking',
      sessionId: 's1',
      thought: 'Identifying relevant files',
      ts: '2025-01-27T10:00:01Z',
    });
    expect(store.getLiveActivityLines('s1')).toEqual([
      '',
      'Thoughts: Analyzing the codebase structure',
      'Thoughts: Identifying relevant files',
    ]);

    // Third thinking event - fills all 3 rows
    sse.__emit({
      type: 'thinking',
      sessionId: 's1',
      thought: 'Planning implementation approach',
      ts: '2025-01-27T10:00:02Z',
    });
    expect(store.getLiveActivityLines('s1')).toEqual([
      'Thoughts: Analyzing the codebase structure',
      'Thoughts: Identifying relevant files',
      'Thoughts: Planning implementation approach',
    ]);

    unsub();
  });

  it('test_sse_tool_execution_updates_activity - Tests SSE tool events add tool usage rows', async () => {
    const services = await createTestRuntime();
    const store = new LiveStore(services);
    store.initialize({ sessions: [{ ...baseSession, recent_events: [] } as any] });

    const unsub = store.subscribeSessionLive('s1');
    const sse: any = await import('~/lib/sse-manager');

    // Tool execution start event
    sse.__emit({
      type: 'tool_execution',
      sessionId: 's1',
      tool_name: 'grep',
      tool_args: { pattern: 'function', path: 'src/' },
      ts: '2025-01-27T10:00:00Z',
    });
    expect(store.getLiveActivityLines('s1')).toEqual(['', '', 'Tool usage: grep']);

    // Tool execution with last_line (streaming output)
    sse.__emit({
      type: 'tool_execution',
      sessionId: 's1',
      tool_name: 'grep',
      tool_args: {},
      last_line: 'Found 42 matches',
      ts: '2025-01-27T10:00:01Z',
    });
    expect(store.getLiveActivityLines('s1')).toEqual([
      '',
      'Tool usage: grep',
      '  Found 42 matches',
    ]);

    // Tool execution completion with output
    sse.__emit({
      type: 'tool_execution',
      sessionId: 's1',
      tool_name: 'grep',
      tool_args: {},
      tool_output: 'Search completed',
      tool_status: 'success',
      ts: '2025-01-27T10:00:02Z',
    });
    expect(store.getLiveActivityLines('s1')).toEqual([
      '',
      '',
      'Tool usage: grep: Search completed',
    ]);

    // Another tool execution
    sse.__emit({
      type: 'tool_execution',
      sessionId: 's1',
      tool_name: 'read',
      tool_args: { file_path: 'src/main.ts' },
      ts: '2025-01-27T10:00:03Z',
    });
    expect(store.getLiveActivityLines('s1')).toEqual([
      '',
      'Tool usage: grep: Search completed',
      'Tool usage: read',
    ]);

    unsub();
  });

  it('test_sse_file_edit_updates_activity - Tests SSE file edit events add file edit rows', async () => {
    const services = await createTestRuntime();
    const store = new LiveStore(services);
    store.initialize({ sessions: [{ ...baseSession, recent_events: [] } as any] });

    const unsub = store.subscribeSessionLive('s1');
    const sse: any = await import('~/lib/sse-manager');

    // First file edit
    sse.__emit({
      type: 'file_edit',
      sessionId: 's1',
      file_path: 'src/components/Header.tsx',
      lines_added: 10,
      lines_removed: 3,
      ts: '2025-01-27T10:00:00Z',
    });
    expect(store.getLiveActivityLines('s1')).toEqual([
      '',
      '',
      'File edits: src/components/Header.tsx (+10 -3)',
    ]);

    // Second file edit
    sse.__emit({
      type: 'file_edit',
      sessionId: 's1',
      file_path: 'src/utils/helpers.ts',
      lines_added: 5,
      lines_removed: 0,
      ts: '2025-01-27T10:00:01Z',
    });
    expect(store.getLiveActivityLines('s1')).toEqual([
      '',
      'File edits: src/components/Header.tsx (+10 -3)',
      'File edits: src/utils/helpers.ts (+5 -0)',
    ]);

    // Third file edit with only removals
    sse.__emit({
      type: 'file_edit',
      sessionId: 's1',
      file_path: 'src/deprecated/old.ts',
      lines_added: 0,
      lines_removed: 25,
      ts: '2025-01-27T10:00:02Z',
    });
    expect(store.getLiveActivityLines('s1')).toEqual([
      'File edits: src/components/Header.tsx (+10 -3)',
      'File edits: src/utils/helpers.ts (+5 -0)',
      'File edits: src/deprecated/old.ts (+0 -25)',
    ]);

    unsub();
  });

  it('test_sse_activity_row_scrolling - Tests 3-row max with oldest eviction', async () => {
    const services = await createTestRuntime();
    const store = new LiveStore(services);
    store.initialize({ sessions: [{ ...baseSession, recent_events: [] } as any] });

    const unsub = store.subscribeSessionLive('s1');
    const sse: any = await import('~/lib/sse-manager');

    // Fill up 3 rows with thinking events
    sse.__emit({
      type: 'thinking',
      sessionId: 's1',
      thought: 'Event 1',
      ts: '2025-01-27T10:00:00Z',
    });
    sse.__emit({
      type: 'thinking',
      sessionId: 's1',
      thought: 'Event 2',
      ts: '2025-01-27T10:00:01Z',
    });
    sse.__emit({
      type: 'thinking',
      sessionId: 's1',
      thought: 'Event 3',
      ts: '2025-01-27T10:00:02Z',
    });
    expect(store.getLiveActivityLines('s1')).toEqual([
      'Thoughts: Event 1',
      'Thoughts: Event 2',
      'Thoughts: Event 3',
    ]);

    // 4th event should evict the oldest (Event 1)
    sse.__emit({
      type: 'thinking',
      sessionId: 's1',
      thought: 'Event 4',
      ts: '2025-01-27T10:00:03Z',
    });
    expect(store.getLiveActivityLines('s1')).toEqual([
      'Thoughts: Event 2',
      'Thoughts: Event 3',
      'Thoughts: Event 4',
    ]);

    // 5th event should evict Event 2
    sse.__emit({
      type: 'tool_execution',
      sessionId: 's1',
      tool_name: 'bash',
      tool_args: { command: 'ls' },
      ts: '2025-01-27T10:00:04Z',
    });
    expect(store.getLiveActivityLines('s1')).toEqual([
      'Thoughts: Event 3',
      'Thoughts: Event 4',
      'Tool usage: bash',
    ]);

    // 6th event (file edit) should evict Event 3
    sse.__emit({
      type: 'file_edit',
      sessionId: 's1',
      file_path: 'src/test.ts',
      lines_added: 1,
      lines_removed: 1,
      ts: '2025-01-27T10:00:05Z',
    });
    expect(store.getLiveActivityLines('s1')).toEqual([
      'Thoughts: Event 4',
      'Tool usage: bash',
      'File edits: src/test.ts (+1 -1)',
    ]);

    unsub();
  });

  it('test_sse_status_icon_updates - Tests status changes update session icon', async () => {
    const services = await createTestRuntime();
    const store = new LiveStore(services);
    store.initialize({
      sessions: [
        {
          ...baseSession,
          status: 'running',
          recent_events: [],
        } as any,
      ],
    });

    const unsub = store.subscribeSessionLive('s1');
    const sse: any = await import('~/lib/sse-manager');

    // Verify initial status
    const initialRecord = store.getSessionRecord('s1');
    expect(initialRecord?.session.status).toBe('running');

    // Status event: running -> stopping
    sse.__emit({
      type: 'status',
      sessionId: 's1',
      status: 'stopping',
      ts: '2025-01-27T10:00:00Z',
    });
    const stoppingRecord = store.getSessionRecord('s1');
    expect(stoppingRecord?.session.status).toBe('stopping');

    // Status event: stopping -> stopped
    sse.__emit({
      type: 'status',
      sessionId: 's1',
      status: 'stopped',
      ts: '2025-01-27T10:00:01Z',
    });
    const stoppedRecord = store.getSessionRecord('s1');
    expect(stoppedRecord?.session.status).toBe('stopped');

    // Verify activity rows are not affected by status events
    expect(store.getLiveActivityLines('s1')).toEqual(['', '', '']);

    unsub();
  });

  it('test_sse_completed_no_live_activity - Tests completed sessions do not process SSE', async () => {
    const services = await createTestRuntime();
    const store = new LiveStore(services);
    store.initialize({
      sessions: [
        {
          ...baseSession,
          status: 'completed',
          recent_events: [{ thought: 'Task completed successfully' }],
        } as any,
      ],
    });

    // Attempt to subscribe to a completed session
    // The subscription should return a no-op unsubscribe function
    const unsub = store.subscribeSessionLive('s1');
    const sse: any = await import('~/lib/sse-manager');

    // Get initial activity state
    const initialActivity = store.getLiveActivityLines('s1');
    expect(initialActivity).toEqual(['', '', 'Thoughts: Task completed successfully']);

    // Try to emit events - they should not affect the completed session
    sse.__emit({
      type: 'thinking',
      sessionId: 's1',
      thought: 'This should be ignored',
      ts: '2025-01-27T10:00:00Z',
    });
    sse.__emit({
      type: 'tool_execution',
      sessionId: 's1',
      tool_name: 'grep',
      tool_args: {},
      ts: '2025-01-27T10:00:01Z',
    });
    sse.__emit({
      type: 'file_edit',
      sessionId: 's1',
      file_path: 'src/test.ts',
      lines_added: 1,
      lines_removed: 0,
      ts: '2025-01-27T10:00:02Z',
    });

    // Activity should remain unchanged - subscribeSessionLive returns early
    // for non-active sessions, so no SSE events are actually subscribed
    expect(store.getLiveActivityLines('s1')).toEqual(initialActivity);

    unsub();
  });
});
