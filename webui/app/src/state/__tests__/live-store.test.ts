/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, it, expect, vi } from 'vitest';
import { Effect } from 'effect';
import { createLiveStoreProvider, LiveStore } from '../live-store';
import { createTestRuntime } from '~/test/TestRuntime';
import type { Session, DraftTask, SessionEvent } from '~/lib/api';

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

const utf8Bytes = (value: string) => Array.from(new TextEncoder().encode(value));

describe('LiveStore', () => {
  describe('test_live_store_singleton_initialization', () => {
    it('coalesces concurrent callers onto exactly one in-flight initialization', async () => {
      const initializedStore = {} as LiveStore;
      let resolveInitialization!: (store: LiveStore) => void;
      const initialize = vi.fn(
        () =>
          new Promise<LiveStore>(resolve => {
            resolveInitialization = resolve;
          }),
      );
      const getStore = createLiveStoreProvider(initialize);

      const pendingStores = Array.from({ length: 8 }, () => getStore());

      expect(initialize).toHaveBeenCalledTimes(1);
      resolveInitialization(initializedStore);
      const stores = await Promise.all(pendingStores);

      expect(new Set(stores)).toEqual(new Set([initializedStore]));
      expect(await getStore()).toBe(initializedStore);
      expect(initialize).toHaveBeenCalledTimes(1);
    });

    it('clears only a failed attempt and permits a later initialization to recover', async () => {
      const initializationError = new Error('runtime unavailable during first mount');
      const recoveredStore = {} as LiveStore;
      const initialize = vi
        .fn()
        .mockRejectedValueOnce(initializationError)
        .mockResolvedValue(recoveredStore);
      const getStore = createLiveStoreProvider(initialize);

      await expect(getStore()).rejects.toBe(initializationError);
      expect(await getStore()).toBe(recoveredStore);
      expect(await getStore()).toBe(recoveredStore);
      expect(initialize).toHaveBeenCalledTimes(2);
    });
  });

  describe('test_live_store_initialization', () => {
    it('should initialize with sessions and drafts', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      const sessions: Session[] = [
        {
          id: 'session-1',
          status: 'running',
          createdAt: '2024-01-01T00:00:00Z',
          recent_events: [],
        } as unknown as Session,
      ];

      const drafts: DraftTask[] = [
        {
          id: 'draft-1',
          prompt: 'Test prompt',
          createdAt: '2024-01-01T00:00:00Z',
          updatedAt: '2024-01-01T00:00:00Z',
        } as DraftTask,
      ];

      store.initialize({ sessions, drafts });

      const listedSessions = store.listSessions();
      const listedDrafts = store.listDrafts();

      expect(listedSessions).toHaveLength(1);
      expect(listedSessions[0]?.id).toBe('session-1');
      expect(listedDrafts).toHaveLength(1);
      expect(listedDrafts[0]?.id).toBe('draft-1');
    });
  });

  describe('test_live_store_list_sessions_sorted', () => {
    it('should return sessions sorted by createdAt descending', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      const sessions: Session[] = [
        {
          id: 'session-1',
          status: 'completed',
          createdAt: '2024-01-01T00:00:00Z',
          recent_events: [],
        } as unknown as Session,
        {
          id: 'session-2',
          status: 'running',
          createdAt: '2024-01-03T00:00:00Z',
          recent_events: [],
        } as unknown as Session,
        {
          id: 'session-3',
          status: 'completed',
          createdAt: '2024-01-02T00:00:00Z',
          recent_events: [],
        } as unknown as Session,
      ];

      store.initialize({ sessions });

      const sorted = store.listSessions();

      expect(sorted).toHaveLength(3);
      expect(sorted[0]?.id).toBe('session-2'); // newest
      expect(sorted[1]?.id).toBe('session-3');
      expect(sorted[2]?.id).toBe('session-1'); // oldest
    });
  });

  describe('test_live_store_subscribe_sse_for_active_session', () => {
    it('should subscribe to SSE only for active sessions', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      const activeSessions: Session[] = [
        {
          id: 'active-1',
          status: 'running',
          createdAt: '2024-01-01T00:00:00Z',
          recent_events: [],
        } as unknown as Session,
      ];

      const inactiveSessions: Session[] = [
        {
          id: 'inactive-1',
          status: 'completed',
          createdAt: '2024-01-01T00:00:00Z',
          recent_events: [],
        } as unknown as Session,
      ];

      store.initialize({ sessions: [...activeSessions, ...inactiveSessions] });

      // Subscribe to active session - should succeed
      const unsubscribe1 = store.subscribeSessionLive('active-1');
      expect(typeof unsubscribe1).toBe('function');

      // Subscribe to inactive session - should return no-op
      const unsubscribe2 = store.subscribeSessionLive('inactive-1');
      expect(typeof unsubscribe2).toBe('function');

      // Clean up
      unsubscribe1();
      unsubscribe2();
    });
  });

  describe('test_live_store_apply_thinking_event', () => {
    it('should add thinking event to activity rows', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      const session: Session = {
        id: 'session-1',
        status: 'running',
        createdAt: '2024-01-01T00:00:00Z',
        recent_events: [],
      } as unknown as Session;

      store.initialize({ sessions: [session] });

      // Subscribe to SSE
      const unsubscribe = store.subscribeSessionLive('session-1');

      // Wait for subscription to be ready
      await new Promise(resolve => setTimeout(resolve, 50));

      // Emit thinking event
      const thinkingEvent: SessionEvent = {
        type: 'thinking',
        thought: 'Analyzing the problem',
      } as any;

      emitSSEEvent('session-1', thinkingEvent);

      // Give time for async processing
      await new Promise(resolve => setTimeout(resolve, 50));

      const lines = store.getLiveActivityLines('session-1');
      expect(lines.some(line => line.includes('Thoughts: Analyzing the problem'))).toBe(true);

      unsubscribe();
    });
  });

  describe('test_live_store_apply_legacy_byte_array_orchestration_event', () => {
    it('should show decoded orchestration text for legacy byte-array SSE events', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      const session: Session = {
        id: 'session-1',
        status: 'running',
        createdAt: '2024-01-01T00:00:00Z',
        recent_events: [],
      } as unknown as Session;

      store.initialize({ sessions: [session] });

      const unsubscribe = store.subscribeSessionLive('session-1');
      await new Promise(resolve => setTimeout(resolve, 50));

      emitSSEEvent('session-1', {
        type: 'orchestration',
        kind: utf8Bytes('session_metadata'),
        targetSessionId: utf8Bytes('session-1'),
        description: utf8Bytes('Agent Harbor foreground session metadata'),
        payload: utf8Bytes('{"workspace_path":"/tmp/agent-harbor"}'),
        timestamp: 1781906544,
      } as any);

      await new Promise(resolve => setTimeout(resolve, 50));

      const lines = store.getLiveActivityLines('session-1');
      expect(lines).toContain(
        'Thoughts: Orchestration session_metadata: Agent Harbor foreground session metadata',
      );
      expect(lines.join('\n')).not.toContain('115,101,115');

      unsubscribe();
    });
  });

  describe('test_live_store_apply_tool_event', () => {
    it('should add tool execution event to activity rows', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      const session: Session = {
        id: 'session-1',
        status: 'running',
        createdAt: '2024-01-01T00:00:00Z',
        recent_events: [],
      } as unknown as Session;

      store.initialize({ sessions: [session] });

      const unsubscribe = store.subscribeSessionLive('session-1');
      await new Promise(resolve => setTimeout(resolve, 50));

      // Emit tool start event
      const toolEvent: SessionEvent = {
        type: 'tool_execution',
        tool_name: 'grep',
      } as any;

      emitSSEEvent('session-1', toolEvent);

      await new Promise(resolve => setTimeout(resolve, 50));

      const lines = store.getLiveActivityLines('session-1');
      expect(lines.some(line => line.includes('Tool usage: grep'))).toBe(true);

      unsubscribe();
    });
  });

  describe('test_live_store_apply_last_line_updates_in_place', () => {
    it('should update tool row in place without scrolling', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      const session: Session = {
        id: 'session-1',
        status: 'running',
        createdAt: '2024-01-01T00:00:00Z',
        recent_events: [],
      } as unknown as Session;

      store.initialize({ sessions: [session] });
      const unsubscribe = store.subscribeSessionLive('session-1');
      await new Promise(resolve => setTimeout(resolve, 50));

      // Emit tool start
      emitSSEEvent('session-1', { type: 'tool_execution', tool_name: 'grep' } as any);
      await new Promise(resolve => setTimeout(resolve, 50));

      const recordBefore = store.getSessionRecord('session-1');
      const rowCountBefore = recordBefore?.activity.rows.length || 0;

      // Emit last_line update
      emitSSEEvent('session-1', {
        type: 'tool_execution',
        tool_name: 'grep',
        last_line: 'Searching files...',
      } as any);
      await new Promise(resolve => setTimeout(resolve, 50));

      const recordAfter = store.getSessionRecord('session-1');
      const rowCountAfter = recordAfter?.activity.rows.length || 0;

      // Row count should not increase (in-place update)
      expect(rowCountAfter).toBe(rowCountBefore);

      const lines = store.getLiveActivityLines('session-1');
      expect(lines.some(line => line.includes('Searching files...'))).toBe(true);

      unsubscribe();
    });
  });

  describe('test_live_store_apply_tool_complete_event', () => {
    it('should replace tool row with output on completion', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      const session: Session = {
        id: 'session-1',
        status: 'running',
        createdAt: '2024-01-01T00:00:00Z',
        recent_events: [],
      } as unknown as Session;

      store.initialize({ sessions: [session] });
      const unsubscribe = store.subscribeSessionLive('session-1');

      await new Promise(resolve => setTimeout(resolve, 50));

      // Start tool
      emitSSEEvent('session-1', { type: 'tool_execution', tool_name: 'grep' } as any);
      await new Promise(resolve => setTimeout(resolve, 50));

      // Complete tool
      emitSSEEvent('session-1', {
        type: 'tool_execution',
        tool_name: 'grep',
        tool_output: 'Found 5 matches',
        tool_status: 'success',
      } as any);
      await new Promise(resolve => setTimeout(resolve, 50));

      const lines = store.getLiveActivityLines('session-1');
      expect(lines.some(line => line.includes('Found 5 matches'))).toBe(true);

      unsubscribe();
    });
  });

  describe('test_live_store_apply_file_edit_event', () => {
    it('should add file edit event to activity rows', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      const session: Session = {
        id: 'session-1',
        status: 'running',
        createdAt: '2024-01-01T00:00:00Z',
        recent_events: [],
      } as unknown as Session;

      store.initialize({ sessions: [session] });
      const unsubscribe = store.subscribeSessionLive('session-1');
      await new Promise(resolve => setTimeout(resolve, 50));

      // Emit file edit event
      emitSSEEvent('session-1', {
        type: 'file_edit',
        file_path: 'src/index.ts',
        lines_added: 10,
        lines_removed: 5,
      } as any);
      await new Promise(resolve => setTimeout(resolve, 50));

      const lines = store.getLiveActivityLines('session-1');
      expect(lines.some(line => line.includes('src/index.ts'))).toBe(true);
      expect(lines.some(line => line.includes('+10 -5'))).toBe(true);

      unsubscribe();
    });
  });

  describe('test_live_store_activity_rows_max_three', () => {
    it('should never exceed 3 activity rows', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      const session: Session = {
        id: 'session-1',
        status: 'running',
        createdAt: '2024-01-01T00:00:00Z',
        recent_events: [],
      } as unknown as Session;

      store.initialize({ sessions: [session] });
      const unsubscribe = store.subscribeSessionLive('session-1');
      await new Promise(resolve => setTimeout(resolve, 50));

      // Emit 5 events
      for (let i = 1; i <= 5; i++) {
        emitSSEEvent('session-1', {
          type: 'thinking',
          thought: `Thought ${i}`,
        } as any);
        await new Promise(resolve => setTimeout(resolve, 20));
      }

      const record = store.getSessionRecord('session-1');
      expect(record?.activity.rows.length).toBe(3);

      const lines = store.getLiveActivityLines('session-1');
      expect(lines).toHaveLength(3);

      unsubscribe();
    });
  });

  describe('test_live_store_draft_local_update_marks_unsaved', () => {
    it('should mark draft as unsaved on local edit', async () => {
      const mockApiClient = {
        createDraft: vi.fn().mockResolvedValue({
          id: 'draft-1',
          prompt: 'Test',
          createdAt: '2024-01-01T00:00:00Z',
          updatedAt: '2024-01-01T00:00:00Z',
        }),
        updateDraft: vi.fn().mockResolvedValue({
          id: 'draft-1',
          prompt: 'Updated test',
          createdAt: '2024-01-01T00:00:00Z',
          updatedAt: '2024-01-01T00:01:00Z',
        }),
      };

      const services = await createTestRuntime({ mockApiClient });
      const store = new LiveStore(services);

      const draft: DraftTask = {
        id: 'draft-1',
        prompt: 'Test',
        createdAt: '2024-01-01T00:00:00Z',
        updatedAt: '2024-01-01T00:00:00Z',
      } as DraftTask;

      store.initialize({ drafts: [draft] });

      const stateBefore = store.getDraftSaveState('draft-1');
      expect(stateBefore?.status).toBe('saved');

      // Update draft locally
      store.updateDraftLocal('draft-1', { prompt: 'Updated test' });

      const stateAfter = store.getDraftSaveState('draft-1');
      expect(stateAfter?.status).toBe('unsaved');
    });
  });

  describe('test_live_store_repo_free_draft_create_and_reload', () => {
    it('consumes the complete server DraftTask object and reloads it from listDrafts', async () => {
      const createdDraft: DraftTask = {
        id: 'draft-repo-free',
        prompt: '',
        repo: { mode: 'none' },
        agents: [],
        runtime: { type: 'local' },
        delivery: { mode: 'patch' },
        createdAt: '2026-08-25T09:00:00.000000Z',
        updatedAt: '2026-08-25T09:00:00.000000Z',
      };
      const createDraft = vi.fn().mockResolvedValue(createdDraft);
      const listDrafts = vi.fn().mockResolvedValue({ items: [createdDraft] });
      const services = await createTestRuntime({
        mockApiClient: { createDraft, listDrafts },
      });
      const store = new LiveStore(services);

      const created = await Effect.runPromise(
        store.createDraft({
          prompt: '',
          repo: { mode: 'none' },
          agents: [],
          runtime: { type: 'local' },
          delivery: { mode: 'patch' },
        }),
      );

      expect(createDraft).toHaveBeenCalledWith({
        prompt: '',
        repo: { mode: 'none' },
        agents: [],
        runtime: { type: 'local' },
        delivery: { mode: 'patch' },
      });
      expect(created).toEqual(createdDraft);
      expect(store.getDraft('draft-repo-free')).toEqual(createdDraft);

      const reloadedStore = new LiveStore(services);
      await Effect.runPromise(reloadedStore.refreshDrafts());
      expect(listDrafts).toHaveBeenCalledTimes(1);
      expect(reloadedStore.listDrafts()).toEqual([createdDraft]);
    });
  });

  describe('test_live_store_draft_change_subscription', () => {
    it('notifies each draft collection mutation exactly once until unsubscribed', async () => {
      const upstreamDraft: DraftTask = {
        id: 'draft-1',
        prompt: 'Upstream replacement',
        repo: { mode: 'git', url: 'https://github.com/example/upstream.git', branch: 'release' },
        agents: [{ type: 'codex', version: 'latest', instances: 1 }],
        runtime: { type: 'devcontainer' },
        delivery: { mode: 'pr' },
        createdAt: '2026-08-24T00:00:00Z',
        updatedAt: '2026-08-24T00:00:02Z',
      };
      const createdDraft: DraftTask = {
        ...upstreamDraft,
        id: 'draft-created',
        prompt: 'Created draft',
        updatedAt: '2026-08-24T00:00:03Z',
      };
      const savedDraft: DraftTask = {
        ...createdDraft,
        prompt: 'Server-confirmed edit',
        updatedAt: '2026-08-24T00:00:04Z',
      };
      const services = await createTestRuntime({
        mockApiClient: {
          createDraft: vi.fn().mockResolvedValue(createdDraft),
          updateDraft: vi.fn().mockResolvedValue(savedDraft),
          listDrafts: vi.fn().mockResolvedValue({ items: [upstreamDraft] }),
          deleteDraft: vi.fn().mockResolvedValue(undefined),
        },
      });
      const store = new LiveStore(services);
      const listener = vi.fn();
      const unsubscribe = store.subscribeDraftChanges(listener);

      store.initialize({
        drafts: [
          {
            ...upstreamDraft,
            prompt: 'Initial prompt',
            repo: { mode: 'none' },
            updatedAt: '2026-08-24T00:00:00Z',
          },
        ],
      });
      expect(listener).toHaveBeenCalledTimes(1);

      await Effect.runPromise(
        store.createDraft({
          prompt: createdDraft.prompt,
          repo: createdDraft.repo,
          agents: createdDraft.agents,
          runtime: createdDraft.runtime,
          delivery: createdDraft.delivery,
        }),
      );
      expect(listener).toHaveBeenCalledTimes(2);

      store.updateDraftLocal(createdDraft.id, { prompt: 'Local edit' });
      expect(listener).toHaveBeenCalledTimes(3);

      await Effect.runPromise(store.getDraftSaveEffect(createdDraft.id));
      expect(listener).toHaveBeenCalledTimes(4);
      expect(store.getDraft(createdDraft.id)).toEqual(savedDraft);

      await Effect.runPromise(store.refreshDrafts());
      expect(listener).toHaveBeenCalledTimes(5);
      expect(store.getDraft('draft-1')).toEqual(upstreamDraft);

      await Effect.runPromise(store.removeDraft('draft-1'));
      expect(listener).toHaveBeenCalledTimes(6);

      unsubscribe();
      store.initialize({ drafts: [upstreamDraft] });
      store.updateDraftLocal('draft-1', { prompt: 'No observer remains' });
      expect(listener).toHaveBeenCalledTimes(6);
    });
  });

  describe('test_live_store_create_task_declares_the_webui_origin', () => {
    // A task started here arrived on the WebUI channel, so its feedback
    // requests return to the WebUI (specs/Communication-Channels.md
    // § "Channel Symmetry"). Without the declaration the server would record
    // the REST API as the origin.
    it('sends origin webui unless the caller already named one', async () => {
      const createTask = vi.fn().mockResolvedValue({
        task_id: 'task-1',
        session_ids: ['session-1'],
        status: 'queued',
        links: {},
      });
      const deleteDraft = vi.fn().mockResolvedValue(undefined);
      const services = await createTestRuntime({
        mockApiClient: { createTask, deleteDraft } as never,
      });
      const store = new LiveStore(services);
      store.initialize({ sessions: [], drafts: [] });

      const request = { prompt: 'design the checkout' } as never;
      await Effect.runPromise(store.createTask('draft-1', request));
      expect(createTask.mock.calls[0]![0]).toMatchObject({
        prompt: 'design the checkout',
        origin: { channel: 'webui' },
      });

      const declared = {
        prompt: 'from the launcher',
        origin: { channel: 'launcher' },
      } as never;
      await Effect.runPromise(store.createTask('draft-2', declared));
      expect(createTask.mock.calls[1]![0]).toMatchObject({ origin: { channel: 'launcher' } });
    });
  });

  describe('test_live_store_footer_shortcuts_draft_focused', () => {
    it('should show correct shortcuts when draft textarea focused', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      // Test with single agent
      store.setDraftFocus('draft-1', 1);
      let shortcuts = store.getFooterShortcuts();
      expect(shortcuts.left).toContain('Launch Agent');
      expect(shortcuts.left).not.toContain('Launch Agent(s)');

      // Test with multiple agents
      store.setDraftFocus('draft-1', 3);
      shortcuts = store.getFooterShortcuts();
      expect(shortcuts.left).toContain('Launch Agent(s)');
      expect(shortcuts.left).toContain('Shift+Enter New Line');
      expect(shortcuts.left).toContain('Tab Next Field');
    });
  });

  describe('test_live_store_footer_shortcuts_session_focused', () => {
    it('should show correct shortcuts when session card focused', async () => {
      const services = await createTestRuntime();
      const store = new LiveStore(services);

      store.setSessionFocus('session-1');
      const shortcuts = store.getFooterShortcuts();

      expect(shortcuts.left).toContain('Navigate');
      expect(shortcuts.left).toContain('Review Session Details');
      expect(shortcuts.right).toBe('New Task');
    });
  });
});
