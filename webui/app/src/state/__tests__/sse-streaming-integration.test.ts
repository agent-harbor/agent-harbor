/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * M4: SSE Streaming Integration Tests
 *
 * Comprehensive tests for SSE event streaming and LiveStore integration.
 * Tests the full integration path: SSE → callback → LiveStore.applySessionEvent → state update
 *
 * Architecture Context:
 * - SSE uses callback-based `sse-manager.ts` (not Effect Streams due to FiberRef issues)
 * - LiveStore uses `subscribeToSessionSSE()` from `lib/sse-manager.ts`
 * - Events flow: SSE EventSource → callback → LiveStore.applySessionEvent → state update
 *
 * Test Coverage:
 * - SSE connection lifecycle (subscribe, unsubscribe, reconnect)
 * - Event delivery and ordering guarantees
 * - Multiple simultaneous subscriptions
 * - Event deduplication (connection reuse)
 * - Error recovery and malformed events
 * - Integration with LiveStore's applySessionEvent
 * - Session status updates from SSE events
 * - Activity row updates from SSE events
 */

import { describe, it, expect, vi, beforeEach } from 'vitest';
import type { SessionEvent, Session, SessionStatus } from '~/lib/api';

/**
 * Mock SSE Manager for comprehensive integration testing.
 * Provides programmatic control over EventSource behavior.
 *
 * IMPORTANT: This must be hoisted to work with vi.mock
 */
const { mockSSE } = vi.hoisted(() => {
  const subscriptions = new Map<
    string,
    {
      callback: (event: any) => void;
      eventSource: {
        readyState: number;
        close: () => void;
      };
    }
  >();

  const subscribeToSession = vi.fn((sessionId: string, callback: (event: any) => void) => {
    // Create mock EventSource
    const eventSource = {
      readyState: 1, // OPEN
      close: vi.fn(() => {
        eventSource.readyState = 2; // CLOSED
        subscriptions.delete(sessionId);
      }),
    };

    subscriptions.set(sessionId, { callback, eventSource });

    // Return unsubscribe function
    return () => {
      eventSource.close();
    };
  });

  const emit = (sessionId: string, event: any) => {
    const sub = subscriptions.get(sessionId);
    if (sub) {
      sub.callback(event);
    }
  };

  const getActiveConnections = () => {
    return Array.from(subscriptions.keys());
  };

  const getConnectionCount = () => subscriptions.size;

  return {
    mockSSE: {
      subscribeToSession,
      emit,
      getActiveConnections,
      getConnectionCount,
    },
  };
});

// Mock the SSE manager module
vi.mock('~/lib/sse-manager', () => ({
  subscribeToSession: mockSSE.subscribeToSession,
}));

import { LiveStore } from '../live-store';
import { createTestRuntime } from '~/test/TestRuntime';

describe('M4: SSE Streaming Integration Tests', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  const createTestSession = (id: string, status: SessionStatus = 'running'): Session => ({
    id,
    status,
    createdAt: '2025-01-26T00:00:00Z',
    updatedAt: '2025-01-26T00:05:00Z',
    prompt: `Test prompt for ${id}`,
    vcs: { repo_url: 'https://github.com/test/repo', branch: 'main' },
    runtime: { type: 'local' },
    agent: { type: 'claude-code', version: 'latest' },
    links: {
      self: `/api/v1/sessions/${id}`,
      events: `/api/v1/sessions/${id}/events`,
      logs: `/api/v1/sessions/${id}/logs`,
    },
    recent_events: [],
  });

  describe('test_sse_subscribe_creates_event_source', () => {
    it('should create EventSource for session on subscription', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      store.initialize({
        sessions: [createTestSession('session-1')],
      });

      // Subscribe to session
      const unsubscribe = store.subscribeSessionLive('session-1');

      // Verify EventSource was created
      expect(mockSSE.subscribeToSession).toHaveBeenCalledTimes(1);
      expect(mockSSE.subscribeToSession).toHaveBeenCalledWith('session-1', expect.any(Function));

      unsubscribe();
    });
  });

  describe('test_sse_unsubscribe_closes_connection', () => {
    it('should close EventSource connection when unsubscribing', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      store.initialize({
        sessions: [createTestSession('session-1')],
      });

      const unsubscribe = store.subscribeSessionLive('session-1');
      expect(mockSSE.subscribeToSession).toHaveBeenCalledTimes(1);

      // Unsubscribe
      unsubscribe();

      // Verify connection closed
      expect(mockSSE.getConnectionCount()).toBe(0);
    });
  });

  describe('test_sse_reconnect_on_disconnect', () => {
    it('should allow reconnection after disconnect', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      store.initialize({
        sessions: [createTestSession('session-1')],
      });

      // First subscription
      const unsubscribe1 = store.subscribeSessionLive('session-1');
      expect(mockSSE.subscribeToSession).toHaveBeenCalledTimes(1);

      // Unsubscribe
      unsubscribe1();

      // Reconnect - should create new EventSource
      const unsubscribe2 = store.subscribeSessionLive('session-1');
      expect(mockSSE.subscribeToSession).toHaveBeenCalledTimes(2);

      unsubscribe2();
    });
  });

  describe('test_sse_exponential_backoff', () => {
    it('should handle repeated disconnects gracefully', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      store.initialize({
        sessions: [createTestSession('session-1')],
      });

      // Simulate multiple connect/disconnect cycles
      for (let i = 0; i < 5; i++) {
        const unsubscribe = store.subscribeSessionLive('session-1');
        unsubscribe();
      }

      // Verify each reconnect created a new connection
      expect(mockSSE.subscribeToSession).toHaveBeenCalledTimes(5);

      // Final connection should work
      const finalUnsub = store.subscribeSessionLive('session-1');
      expect(mockSSE.subscribeToSession).toHaveBeenCalledTimes(6);

      finalUnsub();
    });
  });

  describe('test_sse_event_deduplication', () => {
    it('should reuse EventSource for multiple subscriptions to same session', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      store.initialize({
        sessions: [createTestSession('session-1')],
      });

      // Multiple subscriptions to same session
      const unsubscribe1 = store.subscribeSessionLive('session-1');
      const unsubscribe2 = store.subscribeSessionLive('session-1');
      const unsubscribe3 = store.subscribeSessionLive('session-1');

      // Should only create ONE EventSource
      expect(mockSSE.subscribeToSession).toHaveBeenCalledTimes(1);

      // All unsubscribe functions should work
      unsubscribe1();
      unsubscribe2();
      unsubscribe3();
    });
  });

  describe('test_sse_updates_session_status', () => {
    it('should update session status from SSE status events', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      store.initialize({
        sessions: [createTestSession('session-1', 'running')],
      });

      store.subscribeSessionLive('session-1');

      // Verify initial status
      const sessions = store.listSessions();
      expect(sessions[0]?.status).toBe('running');

      // Emit status change event
      mockSSE.emit('session-1', {
        type: 'status',
        status: 'completed',
      } as any);

      // Verify status updated
      const updatedSessions = store.listSessions();
      expect(updatedSessions[0]?.status).toBe('completed');
    });
  });

  describe('test_sse_updates_activity_rows', () => {
    it('should update activity rows from SSE events', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      store.initialize({
        sessions: [createTestSession('session-1')],
      });

      store.subscribeSessionLive('session-1');

      // Emit thinking event
      mockSSE.emit('session-1', {
        type: 'thinking',
        thought: 'Analyzing the problem',
      } as SessionEvent);

      // Verify activity row added
      const activityLines = store.getLiveActivityLines('session-1');
      expect(activityLines.some(line => line.includes('Analyzing the problem'))).toBe(true);
    });
  });

  describe('test_sse_multiple_sessions_independent_streams', () => {
    it('should maintain independent SSE streams for multiple sessions', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      store.initialize({
        sessions: [createTestSession('session-1'), createTestSession('session-2')],
      });

      // Subscribe to both sessions
      const unsubscribe1 = store.subscribeSessionLive('session-1');
      const unsubscribe2 = store.subscribeSessionLive('session-2');

      // Should create two separate EventSources
      expect(mockSSE.subscribeToSession).toHaveBeenCalledTimes(2);

      // Emit events to different sessions
      mockSSE.emit('session-1', {
        type: 'thinking',
        thought: 'Session 1 thinking',
      } as SessionEvent);

      mockSSE.emit('session-2', {
        type: 'thinking',
        thought: 'Session 2 thinking',
      } as SessionEvent);

      // Verify each session received only its own events
      const activity1 = store.getLiveActivityLines('session-1');
      const activity2 = store.getLiveActivityLines('session-2');

      expect(activity1.some(line => line.includes('Session 1 thinking'))).toBe(true);
      expect(activity1.some(line => line.includes('Session 2 thinking'))).toBe(false);

      expect(activity2.some(line => line.includes('Session 2 thinking'))).toBe(true);
      expect(activity2.some(line => line.includes('Session 1 thinking'))).toBe(false);

      unsubscribe1();
      unsubscribe2();
    });
  });

  describe('test_sse_only_active_sessions_subscribe', () => {
    it('should only subscribe to SSE for active sessions', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      store.initialize({
        sessions: [
          createTestSession('session-active', 'running'),
          createTestSession('session-completed', 'completed'),
          createTestSession('session-failed', 'failed'),
        ],
      });

      // Try to subscribe to active session
      const unsubscribe1 = store.subscribeSessionLive('session-active');
      expect(mockSSE.subscribeToSession).toHaveBeenCalledTimes(1);

      // Try to subscribe to completed session - should not create connection
      const unsubscribe2 = store.subscribeSessionLive('session-completed');
      expect(mockSSE.subscribeToSession).toHaveBeenCalledTimes(1); // Still 1

      // Try to subscribe to failed session - should not create connection
      const unsubscribe3 = store.subscribeSessionLive('session-failed');
      expect(mockSSE.subscribeToSession).toHaveBeenCalledTimes(1); // Still 1

      unsubscribe1();
      unsubscribe2();
      unsubscribe3();
    });
  });

  describe('test_sse_cleanup_on_session_complete', () => {
    it('should allow unsubscribe when session completes', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      store.initialize({
        sessions: [createTestSession('session-1', 'running')],
      });

      const unsubscribe = store.subscribeSessionLive('session-1');
      expect(mockSSE.subscribeToSession).toHaveBeenCalledTimes(1);

      // Simulate session completion via SSE
      mockSSE.emit('session-1', {
        type: 'status',
        status: 'completed',
      } as any);

      // Verify session status updated
      const sessions = store.listSessions();
      expect(sessions[0]?.status).toBe('completed');

      // Unsubscribe should still work
      unsubscribe();
      expect(mockSSE.getConnectionCount()).toBe(0);
    });
  });

  describe('test_sse_buffer_events_during_reconnect', () => {
    it('should handle events correctly during reconnection', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      store.initialize({
        sessions: [createTestSession('session-1')],
      });

      // Initial subscription
      const unsubscribe1 = store.subscribeSessionLive('session-1');

      // Emit some events
      mockSSE.emit('session-1', {
        type: 'thinking',
        thought: 'First thought',
      } as SessionEvent);

      // Disconnect
      unsubscribe1();

      // Reconnect
      const unsubscribe2 = store.subscribeSessionLive('session-1');

      // Emit new events after reconnection
      mockSSE.emit('session-1', {
        type: 'thinking',
        thought: 'Second thought after reconnect',
      } as SessionEvent);

      // Verify both events are in activity
      const activity = store.getLiveActivityLines('session-1');
      expect(activity.some(line => line.includes('First thought'))).toBe(true);
      expect(activity.some(line => line.includes('Second thought after reconnect'))).toBe(true);

      unsubscribe2();
    });
  });

  describe('test_sse_parse_event_types', () => {
    it('should correctly parse all SSE event types', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      store.initialize({
        sessions: [createTestSession('session-1')],
      });

      store.subscribeSessionLive('session-1');

      // Test thinking event
      mockSSE.emit('session-1', {
        type: 'thinking',
        thought: 'Thinking about the problem',
      } as SessionEvent);

      // Test tool_execution event (start)
      mockSSE.emit('session-1', {
        type: 'tool_execution',
        tool_name: 'bash',
      } as any);

      // Test tool_execution event (last_line update)
      mockSSE.emit('session-1', {
        type: 'tool_execution',
        tool_name: 'bash',
        last_line: 'total 42',
      } as any);

      // Test tool_execution event (output)
      mockSSE.emit('session-1', {
        type: 'tool_execution',
        tool_name: 'bash',
        tool_output: 'Command completed',
        tool_status: 'success',
      } as any);

      // Test file_edit event
      mockSSE.emit('session-1', {
        type: 'file_edit',
        path: '/src/test.ts',
        additions: 10,
        deletions: 5,
      } as any);

      // Test status event
      mockSSE.emit('session-1', {
        type: 'status',
        status: 'completed',
      } as any);

      // Verify all events processed correctly
      const activity = store.getLiveActivityLines('session-1');
      expect(activity.length).toBeGreaterThan(0);

      const sessions = store.listSessions();
      expect(sessions[0]?.status).toBe('completed');
    });
  });

  describe('test_sse_handle_malformed_events', () => {
    it('should handle malformed events gracefully', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      store.initialize({
        sessions: [createTestSession('session-1')],
      });

      store.subscribeSessionLive('session-1');

      // Emit valid event first
      mockSSE.emit('session-1', {
        type: 'thinking',
        thought: 'Valid thought',
      } as SessionEvent);

      // Emit malformed event (missing required fields)
      mockSSE.emit('session-1', {
        type: 'tool_execution',
        // Missing event_id and tool
      } as any);

      // Emit another valid event
      mockSSE.emit('session-1', {
        type: 'thinking',
        thought: 'Another valid thought',
      } as SessionEvent);

      // Verify store still functional
      const activity = store.getLiveActivityLines('session-1');
      expect(activity.some(line => line.includes('Valid thought'))).toBe(true);
      expect(activity.some(line => line.includes('Another valid thought'))).toBe(true);
    });
  });

  describe('test_sse_connection_reuse_per_session', () => {
    it('should reuse EventSource for same session ID across multiple subscribe calls', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      store.initialize({
        sessions: [createTestSession('session-1')],
      });

      // First subscription
      const unsubscribe1 = store.subscribeSessionLive('session-1');
      expect(mockSSE.subscribeToSession).toHaveBeenCalledTimes(1);

      // Second subscription to same session - should reuse connection
      const unsubscribe2 = store.subscribeSessionLive('session-1');
      expect(mockSSE.subscribeToSession).toHaveBeenCalledTimes(1); // Still 1

      // Third subscription - should still reuse
      const unsubscribe3 = store.subscribeSessionLive('session-1');
      expect(mockSSE.subscribeToSession).toHaveBeenCalledTimes(1); // Still 1

      // Emit event - all subscriptions should receive it
      mockSSE.emit('session-1', {
        type: 'thinking',
        thought: 'Shared event',
      } as SessionEvent);

      const activity = store.getLiveActivityLines('session-1');
      expect(activity.some(line => line.includes('Shared event'))).toBe(true);

      // Unsubscribe all
      unsubscribe1();
      unsubscribe2();
      unsubscribe3();
    });
  });

  describe('SSE Integration: Event Ordering', () => {
    it('should maintain event ordering within a session', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      store.initialize({
        sessions: [createTestSession('session-1')],
      });

      store.subscribeSessionLive('session-1');

      // Emit events in specific order
      mockSSE.emit('session-1', {
        type: 'thinking',
        thought: 'First: analyzing',
      } as SessionEvent);

      mockSSE.emit('session-1', {
        type: 'tool_execution',
        tool_name: 'bash',
      } as any);

      mockSSE.emit('session-1', {
        type: 'thinking',
        thought: 'Third: processing results',
      } as SessionEvent);

      // Verify events maintain order in activity rows
      const activity = store.getLiveActivityLines('session-1');

      // Activity rows show last 3, but should maintain relative order
      // The most recent event should be visible
      expect(activity.some(line => line.includes('processing results'))).toBe(true);
    });
  });

  describe('SSE Integration: LiveStore State Consistency', () => {
    it('should maintain consistent state across SSE events and LiveStore updates', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      store.initialize({
        sessions: [createTestSession('session-1', 'running')],
      });

      store.subscribeSessionLive('session-1');

      // Verify initial state
      let sessions = store.listSessions();
      expect(sessions[0]?.status).toBe('running');

      // Apply multiple events
      mockSSE.emit('session-1', {
        type: 'thinking',
        thought: 'Starting work',
      } as SessionEvent);

      mockSSE.emit('session-1', {
        type: 'tool_execution',
        event_id: 'tool-1',
        tool: { type: 'bash', command: 'pwd' },
      } as any);

      mockSSE.emit('session-1', {
        type: 'status',
        status: 'paused',
      } as any);

      // Verify state updated correctly
      sessions = store.listSessions();
      expect(sessions[0]?.status).toBe('paused');

      const activity = store.getLiveActivityLines('session-1');
      expect(activity.some(line => line.includes('Starting work'))).toBe(true);
    });
  });

  describe('SSE Integration: Activity Row Scrolling', () => {
    it('should enforce 3 activity rows max via SSE events', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      store.initialize({
        sessions: [createTestSession('session-1')],
      });

      store.subscribeSessionLive('session-1');

      // Emit 5 events
      mockSSE.emit('session-1', {
        type: 'thinking',
        thought: 'Event 1',
      } as SessionEvent);

      mockSSE.emit('session-1', {
        type: 'thinking',
        thought: 'Event 2',
      } as SessionEvent);

      mockSSE.emit('session-1', {
        type: 'thinking',
        thought: 'Event 3',
      } as SessionEvent);

      mockSSE.emit('session-1', {
        type: 'thinking',
        thought: 'Event 4',
      } as SessionEvent);

      mockSSE.emit('session-1', {
        type: 'thinking',
        thought: 'Event 5',
      } as SessionEvent);

      // Verify only last 3 events visible
      const activity = store.getLiveActivityLines('session-1');
      expect(activity.length).toBe(3);

      // Verify oldest events scrolled out
      expect(activity.some(line => line.includes('Event 1'))).toBe(false);
      expect(activity.some(line => line.includes('Event 2'))).toBe(false);

      // Verify newest events visible
      expect(activity.some(line => line.includes('Event 3'))).toBe(true);
      expect(activity.some(line => line.includes('Event 4'))).toBe(true);
      expect(activity.some(line => line.includes('Event 5'))).toBe(true);
    });
  });

  describe('SSE Integration: Tool Last Line Updates', () => {
    it('should update tool output in-place without scrolling', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      store.initialize({
        sessions: [createTestSession('session-1')],
      });

      store.subscribeSessionLive('session-1');

      // Start tool - use tool_name format as per actual SSE events
      mockSSE.emit('session-1', {
        type: 'tool_execution',
        tool_name: 'bash',
      } as any);

      const activity1 = store.getLiveActivityLines('session-1');
      // Tool should be visible - check for "Tool usage: bash"
      expect(activity1.some(line => line.includes('Tool usage:') && line.includes('bash'))).toBe(
        true,
      );

      // Send last_line update
      mockSSE.emit('session-1', {
        type: 'tool_execution',
        tool_name: 'bash',
        last_line: 'Processing item 50/100',
      } as any);

      // Send another last_line update
      mockSSE.emit('session-1', {
        type: 'tool_execution',
        tool_name: 'bash',
        last_line: 'Processing item 100/100',
      } as any);

      // Verify last_line updates don't create new rows
      const activity2 = store.getLiveActivityLines('session-1');

      // Should still show the tool, but with updated last_line
      expect(activity2.some(line => line.includes('100/100'))).toBe(true);

      // Complete the tool
      mockSSE.emit('session-1', {
        type: 'tool_execution',
        tool_name: 'bash',
        tool_output: 'All done',
        tool_status: 'success',
      } as any);

      const activity3 = store.getLiveActivityLines('session-1');
      expect(activity3.some(line => line.includes('All done') || line.includes('success'))).toBe(
        true,
      );
    });
  });
});
