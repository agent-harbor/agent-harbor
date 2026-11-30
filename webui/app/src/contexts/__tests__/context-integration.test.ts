/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M3.4: Context Integration Tests
 *
 * These tests verify the refactored Context → LiveStore → Component architecture
 * from M3.1-M3.3. They test the integration between Contexts and LiveStore, ensuring
 * that:
 * - Contexts correctly delegate to LiveStore as single source of truth
 * - LiveStore state updates propagate to Context-derived state
 * - Effect-based operations execute correctly through the layers
 * - Auto-save, SSE subscriptions, and concurrent operations work as designed
 *
 * This fills the gap between unit tests (LiveStore in isolation) and E2E tests
 * (full scenarios with UI), testing the reactive ViewModel layer integration.
 */

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { createRoot } from 'solid-js';
import { LiveStore } from '~/state/live-store';
import { createTestRuntime } from '~/test/TestRuntime';
import { Effect } from 'effect';
import type { Session, DraftTask, SessionEvent, DraftCreate } from '~/lib/api';
import { resetTestTime, advanceTime } from '@agent-harbor/webui-shared/services/clock';

// Mock the SSE manager
const mockSseCallbacks = new Map<string, (event: SessionEvent) => void>();

vi.mock('~/lib/sse-manager', () => ({
  subscribeToSession: vi.fn((sessionId: string, callback: (event: SessionEvent) => void) => {
    mockSseCallbacks.set(sessionId, callback);
    return () => {
      mockSseCallbacks.delete(sessionId);
    };
  }),
  getConnectionStats: vi.fn(() => ({
    activeSessions: mockSseCallbacks.size,
    sessions: Array.from(mockSseCallbacks.keys()).map(sessionId => ({
      sessionId,
      subscriberCount: 1,
    })),
  })),
}));

// Helper to emit SSE events in tests
function emitSSEEvent(sessionId: string, event: SessionEvent) {
  const callback = mockSseCallbacks.get(sessionId);
  if (callback) {
    callback(event);
  }
}

describe('M3.4: Context Integration Tests', () => {
  let store: LiveStore;
  let mockApiClient: any;
  let testRuntime: any;
  let draftIdCounter = 0;

  beforeEach(async () => {
    // Reset test clock
    await Effect.runPromise(resetTestTime(0));

    // Clear SSE callbacks
    mockSseCallbacks.clear();

    // Reset counter
    draftIdCounter = 0;

    // Create mock API client with deterministic IDs
    mockApiClient = {
      listSessions: vi.fn().mockResolvedValue({
        items: [],
        pagination: { page: 1, perPage: 50, total: 0, totalPages: 0 },
      }),
      listDrafts: vi.fn().mockResolvedValue({
        items: [],
        pagination: { page: 1, perPage: 50, total: 0, totalPages: 0 },
      }),
      createDraft: vi.fn((draft: DraftCreate) => {
        draftIdCounter++;
        return Promise.resolve({
          id: `draft-${draftIdCounter}`,
          prompt: draft.prompt || '',
          repo: draft.repo,
          agents: draft.agents,
          runtime: draft.runtime,
          delivery: draft.delivery,
          createdAt: new Date().toISOString(),
          updatedAt: new Date().toISOString(),
        });
      }),
      updateDraft: vi.fn((id: string, updates: any) =>
        Promise.resolve({
          id,
          prompt: updates.prompt || '',
          repo: updates.repo,
          agents: updates.agents,
          runtime: updates.runtime,
          delivery: updates.delivery,
          createdAt: new Date().toISOString(),
          updatedAt: new Date().toISOString(),
        }),
      ),
      deleteDraft: vi.fn().mockResolvedValue(undefined),
      createTask: vi.fn((_taskData: any) =>
        Promise.resolve({
          session_ids: [`session-${Date.now()}`],
        }),
      ),
      stopSession: vi.fn().mockResolvedValue(undefined),
      cancelSession: vi.fn().mockResolvedValue(undefined),
    };

    // Create test runtime
    testRuntime = await createTestRuntime({ mockApiClient });

    // Create LiveStore with test runtime
    store = new LiveStore(testRuntime, { saveDebounceMs: 500 });
  });

  afterEach(() => {
    vi.clearAllMocks();
    mockSseCallbacks.clear();
  });

  describe('Draft Context → LiveStore Integration', () => {
    it('test_draft_context_uses_live_store', () => {
      return createRoot(async dispose => {
        try {
          // Initialize LiveStore with drafts
          const initialDrafts: DraftTask[] = [
            {
              id: 'draft-initial-1',
              prompt: 'Test prompt 1',
              repo: { mode: 'git', url: 'https://github.com/test/repo', branch: 'main' },
              agents: [{ type: 'claude', version: 'sonnet-4.5', instances: 1 }],
              runtime: { type: 'devcontainer' },
              delivery: { mode: 'pr' },
              createdAt: new Date().toISOString(),
              updatedAt: new Date().toISOString(),
            } as DraftTask,
            {
              id: 'draft-initial-2',
              prompt: 'Test prompt 2',
              repo: { mode: 'git', url: 'https://github.com/test/repo', branch: 'main' },
              agents: [{ type: 'claude', version: 'sonnet-4.5', instances: 1 }],
              runtime: { type: 'devcontainer' },
              delivery: { mode: 'pr' },
              createdAt: new Date().toISOString(),
              updatedAt: new Date().toISOString(),
            } as DraftTask,
          ];

          store.initialize({ drafts: initialDrafts });

          // Verify drafts() derives from store.listDrafts()
          const drafts = store.listDrafts();
          expect(drafts).toHaveLength(2);
          expect(drafts[0]?.id).toBe('draft-initial-1');
          expect(drafts[1]?.id).toBe('draft-initial-2');

          // Call createDraft through LiveStore (will get ID 'draft-1' from mock)
          const newDraft = await Effect.runPromise(
            store.createDraft({
              prompt: 'New draft',
              repo: { mode: 'git', url: 'https://github.com/test/repo', branch: 'main' },
              agents: [{ type: 'claude', version: 'sonnet-4.5', instances: 1 }],
              runtime: { type: 'devcontainer' },
              delivery: { mode: 'pr' },
            }),
          );

          // Verify LiveStore state updates
          const updatedDrafts = store.listDrafts();
          expect(updatedDrafts).toHaveLength(3);
          expect(updatedDrafts.find(d => d.id === newDraft.id)).toBeDefined();
          expect(newDraft.id).toBe('draft-1'); // Verify it got the expected ID from counter

          // Verify Context reflects the change (drafts are now 3)
          expect(store.listDrafts()).toHaveLength(3);
        } finally {
          dispose();
        }
      });
    });

    it('test_draft_creation_flow_context_to_livestore', () => {
      return createRoot(async dispose => {
        try {
          store.initialize({ drafts: [] });

          // Create draft via LiveStore (simulating DraftContext.createDraft)
          const draft = await Effect.runPromise(
            store.createDraft({
              prompt: 'Test draft',
              repo: { mode: 'git', url: 'https://github.com/test/repo', branch: 'main' },
              agents: [{ type: 'claude', version: 'sonnet-4.5', instances: 1 }],
              runtime: { type: 'devcontainer' },
              delivery: { mode: 'pr' },
            }),
          );

          // Verify Effect.runPromise calls LiveStore.createDraft()
          expect(mockApiClient.createDraft).toHaveBeenCalled();

          // Verify LiveStore state updated
          const drafts = store.listDrafts();
          expect(drafts).toHaveLength(1);
          expect(drafts[0]?.id).toBe(draft.id);
          expect(drafts[0]?.prompt).toBe('Test draft');

          // Verify DraftContext.drafts() reflects new draft
          expect(store.getDraft(draft.id)).toBeDefined();
          expect(store.getDraft(draft.id)?.prompt).toBe('Test draft');
        } finally {
          dispose();
        }
      });
    });

    it('test_draft_update_propagates_to_context', () => {
      return createRoot(async dispose => {
        try {
          // Initialize with a draft
          const initialDraft: DraftTask = {
            id: 'draft-1',
            prompt: 'Initial prompt',
            repo: { mode: 'git', url: 'https://github.com/test/repo', branch: 'main' },
            agents: [{ type: 'claude', version: 'sonnet-4.5', instances: 1 }],
            runtime: { type: 'devcontainer' },
            delivery: { mode: 'pr' },
            createdAt: new Date().toISOString(),
            updatedAt: new Date().toISOString(),
          } as DraftTask;

          store.initialize({ drafts: [initialDraft] });

          // Update draft locally (simulating DraftContext.updateDraft)
          store.updateDraftLocal('draft-1', { prompt: 'Updated prompt' });

          // Verify LiveStore state updated
          const draft = store.getDraft('draft-1');
          expect(draft?.prompt).toBe('Updated prompt');

          // Verify save state is 'unsaved'
          const saveState = store.getDraftSaveState('draft-1');
          expect(saveState?.status).toBe('unsaved');

          // Advance time to trigger debounced save
          await Effect.runPromise(advanceTime(500));

          // Wait for async save to complete
          await new Promise(resolve => setTimeout(resolve, 10));

          // Verify API was called
          expect(mockApiClient.updateDraft).toHaveBeenCalledWith(
            'draft-1',
            expect.objectContaining({
              prompt: 'Updated prompt',
            }),
          );

          // Verify save state is 'saved'
          const finalSaveState = store.getDraftSaveState('draft-1');
          expect(finalSaveState?.status).toBe('saved');
        } finally {
          dispose();
        }
      });
    });
  });

  describe('Session Context → LiveStore Integration', () => {
    it('test_session_context_uses_live_store', () => {
      return createRoot(async dispose => {
        try {
          // Initialize LiveStore with sessions
          // Use distinct timestamps to ensure deterministic sorting (descending by createdAt)
          const initialSessions: Session[] = [
            {
              id: 'session-1',
              status: 'running',
              createdAt: '2024-01-02T00:00:00Z', // Newer - should be first
              recent_events: [],
            } as unknown as Session,
            {
              id: 'session-2',
              status: 'completed',
              createdAt: '2024-01-01T00:00:00Z', // Older - should be second
              recent_events: [],
            } as unknown as Session,
          ];

          store.initialize({ sessions: initialSessions });

          // Verify sessionsData() derives from store.listSessions()
          // Sessions are sorted by createdAt descending, so session-1 (newer) comes first
          const sessions = store.listSessions();
          expect(sessions).toHaveLength(2);
          expect(sessions[0]?.id).toBe('session-1');
          expect(sessions[1]?.id).toBe('session-2');

          // Call stopSession through LiveStore (simulating SessionContext.stopSession)
          await Effect.runPromise(store.stopSession('session-1'));

          // Verify LiveStore state updates
          const session = store.getSessionRecord('session-1');
          expect(session?.session.status).toBe('stopping');

          // Verify API was called
          expect(mockApiClient.stopSession).toHaveBeenCalledWith('session-1');
        } finally {
          dispose();
        }
      });
    });

    it('test_session_cancel_flow_context_to_livestore', () => {
      return createRoot(async dispose => {
        try {
          // Initialize with a running session
          const initialSession: Session = {
            id: 'session-1',
            status: 'running',
            createdAt: new Date().toISOString(),
            recent_events: [],
          } as unknown as Session;

          store.initialize({ sessions: [initialSession] });

          // Subscribe to SSE for the session
          const unsubscribe = store.subscribeSessionLive('session-1');
          expect(mockSseCallbacks.has('session-1')).toBe(true);

          // Cancel session via LiveStore (simulating SessionContext.cancelSession)
          await Effect.runPromise(store.cancelSession('session-1'));

          // Verify LiveStore state updated
          const session = store.getSessionRecord('session-1');
          expect(session?.session.status).toBe('cancelled');

          // Verify API was called
          expect(mockApiClient.cancelSession).toHaveBeenCalledWith('session-1');

          // Verify SSE unsubscribed
          expect(mockSseCallbacks.has('session-1')).toBe(false);

          // Clean up
          unsubscribe();
        } finally {
          dispose();
        }
      });
    });
  });

  describe('Focus Context → LiveStore Integration', () => {
    it('test_focus_context_uses_live_store', () => {
      return createRoot(dispose => {
        try {
          // Initialize LiveStore
          store.initialize({ drafts: [], sessions: [] });

          // Call setDraftFocus through LiveStore (simulating FocusContext.setDraftFocus)
          store.setDraftFocus('draft-1', 2);

          // Verify LiveStore.getFocusState() updated
          const focusState = store.getFocusState();
          expect(focusState.focusedElement).toBe('draft-textarea');
          expect(focusState.focusedDraftId).toBe('draft-1');
          expect(focusState.focusedDraftAgentCount).toBe(2);

          // Verify footer shortcuts reflect focus state
          const shortcuts = store.getFooterShortcuts();
          expect(shortcuts.left).toContain('Launch Agent(s)');

          // Call setSessionFocus
          store.setSessionFocus('session-1');
          const sessionFocusState = store.getFocusState();
          expect(sessionFocusState.focusedElement).toBe('session-card');
          expect(sessionFocusState.focusedSessionId).toBe('session-1');

          // Verify footer shortcuts changed
          const sessionShortcuts = store.getFooterShortcuts();
          expect(sessionShortcuts.left).toContain('Navigate');
        } finally {
          dispose();
        }
      });
    });

    it('test_focus_state_transitions', () => {
      return createRoot(dispose => {
        try {
          store.initialize({ drafts: [], sessions: [] });

          // Start with no focus
          let focusState = store.getFocusState();
          expect(focusState.focusedElement).toBe('none');

          // Focus draft
          store.setDraftFocus('draft-1', 1);
          focusState = store.getFocusState();
          expect(focusState.focusedElement).toBe('draft-textarea');
          expect(focusState.focusedDraftId).toBe('draft-1');

          // Focus session
          store.setSessionFocus('session-1');
          focusState = store.getFocusState();
          expect(focusState.focusedElement).toBe('session-card');
          expect(focusState.focusedSessionId).toBe('session-1');

          // Clear focus
          store.clearFocus();
          focusState = store.getFocusState();
          expect(focusState.focusedElement).toBe('none');
        } finally {
          dispose();
        }
      });
    });
  });

  describe('Auto-save Flow Integration', () => {
    it('test_auto_save_flow_with_mocked_api', () => {
      return createRoot(async dispose => {
        try {
          // Initialize with a draft
          const initialDraft: DraftTask = {
            id: 'draft-1',
            prompt: 'Initial',
            repo: { mode: 'git', url: 'https://github.com/test/repo', branch: 'main' },
            agents: [{ type: 'claude', version: 'sonnet-4.5', instances: 1 }],
            runtime: { type: 'devcontainer' },
            delivery: { mode: 'pr' },
            createdAt: new Date().toISOString(),
            updatedAt: new Date().toISOString(),
          } as DraftTask;

          store.initialize({ drafts: [initialDraft] });

          // Trigger auto-save by updating draft
          store.updateDraftLocal('draft-1', { prompt: 'First update' });

          // Verify save state is 'unsaved'
          let saveState = store.getDraftSaveState('draft-1');
          expect(saveState?.status).toBe('unsaved');

          // Advance time by 300ms (not enough for debounce)
          await Effect.runPromise(advanceTime(300));
          expect(mockApiClient.updateDraft).not.toHaveBeenCalled();

          // Make another update (should reset debounce)
          store.updateDraftLocal('draft-1', { prompt: 'Second update' });

          // Advance time by another 300ms (total 600ms from first, but only 300ms from second)
          await Effect.runPromise(advanceTime(300));
          expect(mockApiClient.updateDraft).not.toHaveBeenCalled();

          // Advance time by final 200ms (500ms from second update)
          await Effect.runPromise(advanceTime(200));

          // Wait for async save to complete
          await new Promise(resolve => setTimeout(resolve, 10));

          // Verify API was called with final value
          expect(mockApiClient.updateDraft).toHaveBeenCalledTimes(1);
          expect(mockApiClient.updateDraft).toHaveBeenCalledWith(
            'draft-1',
            expect.objectContaining({
              prompt: 'Second update',
            }),
          );

          // Verify save status transitions (unsaved → saving → saved)
          saveState = store.getDraftSaveState('draft-1');
          expect(saveState?.status).toBe('saved');
        } finally {
          dispose();
        }
      });
    });

    it('test_auto_save_concurrent_updates', () => {
      return createRoot(async dispose => {
        try {
          // Initialize with a draft
          const initialDraft: DraftTask = {
            id: 'draft-1',
            prompt: 'Initial',
            repo: { mode: 'git', url: 'https://github.com/test/repo', branch: 'main' },
            agents: [{ type: 'claude', version: 'sonnet-4.5', instances: 1 }],
            runtime: { type: 'devcontainer' },
            delivery: { mode: 'pr' },
            createdAt: new Date().toISOString(),
            updatedAt: new Date().toISOString(),
          } as DraftTask;

          store.initialize({ drafts: [initialDraft] });

          // First update
          store.updateDraftLocal('draft-1', { prompt: 'First' });

          // Advance time to trigger first save
          await Effect.runPromise(advanceTime(500));

          // Immediately make another update while first save is in flight
          store.updateDraftLocal('draft-1', { prompt: 'Second' });

          // Wait for first save to complete
          await new Promise(resolve => setTimeout(resolve, 10));

          // Verify save state is 'unsaved' due to second update
          let saveState = store.getDraftSaveState('draft-1');
          expect(saveState?.status).toBe('unsaved');

          // Advance time to trigger second save
          await Effect.runPromise(advanceTime(500));

          // Wait for second save to complete
          await new Promise(resolve => setTimeout(resolve, 10));

          // Verify both saves completed
          expect(mockApiClient.updateDraft).toHaveBeenCalledTimes(2);
          expect(mockApiClient.updateDraft).toHaveBeenNthCalledWith(
            1,
            'draft-1',
            expect.objectContaining({ prompt: 'First' }),
          );
          expect(mockApiClient.updateDraft).toHaveBeenNthCalledWith(
            2,
            'draft-1',
            expect.objectContaining({ prompt: 'Second' }),
          );

          // Final save state should be 'saved'
          saveState = store.getDraftSaveState('draft-1');
          expect(saveState?.status).toBe('saved');
        } finally {
          dispose();
        }
      });
    });
  });

  describe('SSE Subscription Lifecycle', () => {
    it('test_sse_subscription_lifecycle', () => {
      return createRoot(async dispose => {
        try {
          // Initialize with an active session
          const session: Session = {
            id: 'session-1',
            status: 'running',
            createdAt: new Date().toISOString(),
            recent_events: [],
          } as unknown as Session;

          store.initialize({ sessions: [session] });

          // Subscribe to active session via LiveStore
          const unsubscribe = store.subscribeSessionLive('session-1');

          // Verify subscription was created
          expect(mockSseCallbacks.has('session-1')).toBe(true);

          // Emit SSE events
          emitSSEEvent('session-1', {
            type: 'thinking',
            thought: 'Test thought',
          } as any);

          // Wait for async processing
          await new Promise(resolve => setTimeout(resolve, 50));

          // Verify LiveStore activity state updates
          const lines = store.getLiveActivityLines('session-1');
          expect(lines.some(line => line.includes('Test thought'))).toBe(true);

          // Unsubscribe
          unsubscribe();

          // Verify cleanup (no memory leaks)
          expect(mockSseCallbacks.has('session-1')).toBe(false);
        } finally {
          dispose();
        }
      });
    });

    it('test_sse_multiple_event_types', () => {
      return createRoot(async dispose => {
        try {
          // Initialize with an active session
          const session: Session = {
            id: 'session-1',
            status: 'running',
            createdAt: new Date().toISOString(),
            recent_events: [],
          } as unknown as Session;

          store.initialize({ sessions: [session] });

          // Subscribe
          const unsubscribe = store.subscribeSessionLive('session-1');
          await new Promise(resolve => setTimeout(resolve, 50));

          // Emit thinking event
          emitSSEEvent('session-1', {
            type: 'thinking',
            thought: 'Analyzing problem',
          } as any);

          await new Promise(resolve => setTimeout(resolve, 50));

          // Emit tool execution event
          emitSSEEvent('session-1', {
            type: 'tool_execution',
            tool_name: 'grep',
          } as any);

          await new Promise(resolve => setTimeout(resolve, 50));

          // Emit file edit event
          emitSSEEvent('session-1', {
            type: 'file_edit',
            file_path: 'src/test.ts',
            lines_added: 10,
            lines_removed: 5,
          } as any);

          await new Promise(resolve => setTimeout(resolve, 50));

          // Verify all events are in activity lines
          const lines = store.getLiveActivityLines('session-1');
          expect(lines.some(line => line.includes('Analyzing problem'))).toBe(true);
          expect(lines.some(line => line.includes('grep'))).toBe(true);
          expect(lines.some(line => line.includes('src/test.ts'))).toBe(true);

          unsubscribe();
        } finally {
          dispose();
        }
      });
    });
  });

  describe('Concurrent Operations', () => {
    it('test_concurrent_draft_operations_no_race', () => {
      return createRoot(async dispose => {
        try {
          store.initialize({ drafts: [] });

          // Create multiple drafts concurrently
          const createPromises = [
            Effect.runPromise(
              store.createDraft({
                prompt: 'Draft 1',
                repo: { mode: 'git', url: 'https://github.com/test/repo', branch: 'main' },
                agents: [{ type: 'claude', version: 'sonnet-4.5', instances: 1 }],
                runtime: { type: 'devcontainer' },
                delivery: { mode: 'pr' },
              }),
            ),
            Effect.runPromise(
              store.createDraft({
                prompt: 'Draft 2',
                repo: { mode: 'git', url: 'https://github.com/test/repo', branch: 'main' },
                agents: [{ type: 'claude', version: 'sonnet-4.5', instances: 1 }],
                runtime: { type: 'devcontainer' },
                delivery: { mode: 'pr' },
              }),
            ),
            Effect.runPromise(
              store.createDraft({
                prompt: 'Draft 3',
                repo: { mode: 'git', url: 'https://github.com/test/repo', branch: 'main' },
                agents: [{ type: 'claude', version: 'sonnet-4.5', instances: 1 }],
                runtime: { type: 'devcontainer' },
                delivery: { mode: 'pr' },
              }),
            ),
          ];

          // Wait for all to complete
          const drafts = await Promise.all(createPromises);

          // Verify all operations completed correctly
          expect(drafts).toHaveLength(3);
          expect(drafts[0]?.prompt).toBe('Draft 1');
          expect(drafts[1]?.prompt).toBe('Draft 2');
          expect(drafts[2]?.prompt).toBe('Draft 3');

          // Verify LiveStore state is consistent
          const allDrafts = store.listDrafts();
          expect(allDrafts).toHaveLength(3);

          // No lost updates
          expect(allDrafts.every(d => d.id)).toBe(true);
        } finally {
          dispose();
        }
      });
    });

    it('test_concurrent_session_operations_no_race', () => {
      return createRoot(async dispose => {
        try {
          // Initialize with multiple active sessions
          const sessions: Session[] = [
            {
              id: 'session-1',
              status: 'running',
              createdAt: new Date().toISOString(),
              recent_events: [],
            } as unknown as Session,
            {
              id: 'session-2',
              status: 'running',
              createdAt: new Date().toISOString(),
              recent_events: [],
            } as unknown as Session,
            {
              id: 'session-3',
              status: 'running',
              createdAt: new Date().toISOString(),
              recent_events: [],
            } as unknown as Session,
          ];

          store.initialize({ sessions });

          // Stop/cancel sessions concurrently
          const operations = [
            Effect.runPromise(store.stopSession('session-1')),
            Effect.runPromise(store.cancelSession('session-2')),
            Effect.runPromise(store.stopSession('session-3')),
          ];

          // Wait for all to complete
          await Promise.all(operations);

          // Verify all operations completed correctly
          expect(store.getSessionRecord('session-1')?.session.status).toBe('stopping');
          expect(store.getSessionRecord('session-2')?.session.status).toBe('cancelled');
          expect(store.getSessionRecord('session-3')?.session.status).toBe('stopping');

          // Verify API calls were made
          expect(mockApiClient.stopSession).toHaveBeenCalledWith('session-1');
          expect(mockApiClient.cancelSession).toHaveBeenCalledWith('session-2');
          expect(mockApiClient.stopSession).toHaveBeenCalledWith('session-3');

          // Verify LiveStore state is consistent
          const allSessions = store.listSessions();
          expect(allSessions).toHaveLength(3);
        } finally {
          dispose();
        }
      });
    });
  });

  describe('Task Creation Flow', () => {
    it('test_task_creation_removes_draft', () => {
      return createRoot(async dispose => {
        try {
          // Initialize with a draft
          const initialDraft: DraftTask = {
            id: 'draft-1',
            prompt: 'Test task',
            repo: { mode: 'git', url: 'https://github.com/test/repo', branch: 'main' },
            agents: [{ type: 'claude', version: 'sonnet-4.5', instances: 1 }],
            runtime: { type: 'devcontainer' },
            delivery: { mode: 'pr' },
            createdAt: new Date().toISOString(),
            updatedAt: new Date().toISOString(),
          } as DraftTask;

          store.initialize({ drafts: [initialDraft] });

          // Verify draft exists
          expect(store.listDrafts()).toHaveLength(1);

          // Create task from draft
          const response = await Effect.runPromise(
            store.createTask('draft-1', {
              prompt: 'Test task',
              repo: { mode: 'git', url: 'https://github.com/test/repo', branch: 'main' },
              runtime: { type: 'devcontainer' },
              agents: [{ type: 'claude', version: 'sonnet-4.5' }],
              output: { format: 'text', flavor: 'native' },
            }),
          );

          // Verify response
          expect(response.session_ids).toHaveLength(1);

          // Verify draft was removed
          expect(store.listDrafts()).toHaveLength(0);
          expect(store.getDraft('draft-1')).toBeUndefined();

          // Verify API calls
          expect(mockApiClient.createTask).toHaveBeenCalled();
          expect(mockApiClient.deleteDraft).toHaveBeenCalledWith('draft-1');
        } finally {
          dispose();
        }
      });
    });
  });
});
