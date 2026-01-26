/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M3: Draft Autosave Logic Tests
 *
 * Comprehensive test suite for draft autosave functionality covering:
 * - Debouncing (500ms default, configurable)
 * - Save state transitions (unsaved → saving → saved → error)
 * - Error handling and retry logic
 * - Request invalidation on rapid edits
 * - Draft initialization and cleanup
 *
 * Uses Effect TestClock for deterministic time management instead of vi.useFakeTimers()
 * to avoid FiberRef conflicts.
 */

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { Effect } from 'effect';
import { createTestRuntime } from '~/test/TestRuntime';
import { advanceTime, resetTestTime } from '~/services/clock';
import { LiveStore } from '../live-store';

const hoisted = vi.hoisted(() => ({
  updateDraftMock: vi.fn(),
  createDraftMock: vi.fn(),
}));

/**
 * Helper to create a test draft fixture
 */
function createTestDraft(id = 'd1', prompt = 'Initial prompt') {
  return {
    id,
    prompt,
    repo: { mode: 'git', url: 'https://github.com/test/repo', branch: 'main' },
    agents: [{ type: 'claude-code', version: 'latest', instances: 1 }],
    runtime: { type: 'local' },
    delivery: { mode: 'pr' },
    createdAt: '2025-01-01T00:00:00Z',
    updatedAt: '2025-01-01T00:00:00Z',
  } as any;
}

/**
 * Helper to advance time and wait for async effects.
 *
 * CRITICAL: When advancing time triggers timeouts that call async functions
 * (like flushDraftSave), we need to wait for those async operations to complete.
 * This helper uses multiple setImmediate calls to ensure all microtasks and
 * macrotasks have finished executing.
 */
async function advanceTimeAndWait(ms: number): Promise<void> {
  await Effect.runPromise(advanceTime(ms));
  // Wait for async callbacks triggered by timeouts to complete
  // Multiple setImmediate calls ensure we wait for promise chains
  await new Promise(resolve => setImmediate(resolve));
  await new Promise(resolve => setImmediate(resolve));
  await new Promise(resolve => setImmediate(resolve));
}

describe('M3: Draft Autosave Logic Tests', () => {
  beforeEach(async () => {
    // Reset TestClock time before each test
    await Effect.runPromise(resetTestTime());
    hoisted.updateDraftMock.mockReset();
    hoisted.createDraftMock.mockReset();
  });

  describe('Debouncing', () => {
    it('test_draft_autosave_debounce_500ms: verifies save request sent after 500ms of inactivity', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      hoisted.updateDraftMock.mockResolvedValue({ ...draft, prompt: 'Updated' });

      // Make local edit
      store.updateDraftLocal('d1', { prompt: 'Updated' });
      expect(store.getDraftSaveState('d1')?.status).toBe('unsaved');

      // Before 500ms - should not save yet
      await advanceTimeAndWait(400);
      expect(hoisted.updateDraftMock).not.toHaveBeenCalled();
      expect(store.getDraftSaveState('d1')?.status).toBe('unsaved');

      // After 500ms - should trigger save
      await advanceTimeAndWait(100);
      expect(hoisted.updateDraftMock).toHaveBeenCalledTimes(1);
      expect(store.getDraftSaveState('d1')?.status).toBe('saved');
    });

    it('test_draft_autosave_multiple_edits_single_save: verifies multiple rapid edits result in single save after debounce', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      hoisted.updateDraftMock.mockResolvedValue({ ...draft, prompt: 'Final' });

      // Multiple rapid edits within debounce window
      store.updateDraftLocal('d1', { prompt: 'Edit1' });
      await advanceTimeAndWait(100);
      store.updateDraftLocal('d1', { prompt: 'Edit2' });
      await advanceTimeAndWait(100);
      store.updateDraftLocal('d1', { prompt: 'Edit3' });
      await advanceTimeAndWait(100);
      store.updateDraftLocal('d1', { prompt: 'Final' });

      // Should still be unsaved
      expect(hoisted.updateDraftMock).not.toHaveBeenCalled();

      // After final debounce completes
      await advanceTimeAndWait(500);
      expect(hoisted.updateDraftMock).toHaveBeenCalledTimes(1);
      expect(hoisted.updateDraftMock).toHaveBeenCalledWith(
        'd1',
        expect.objectContaining({ prompt: 'Final' }),
      );
    });

    it('test_draft_autosave_debounce_custom_timing: verifies custom debounce timing via options', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services, { saveDebounceMs: 1000 });
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      hoisted.updateDraftMock.mockResolvedValue({ ...draft, prompt: 'Updated' });

      store.updateDraftLocal('d1', { prompt: 'Updated' });

      // Should not save at 500ms with custom 1000ms debounce
      await advanceTimeAndWait(500);
      expect(hoisted.updateDraftMock).not.toHaveBeenCalled();

      // Should save at 1000ms
      await advanceTimeAndWait(500);
      expect(hoisted.updateDraftMock).toHaveBeenCalledTimes(1);
      expect(store.getDraftSaveState('d1')?.status).toBe('saved');
    });

    it('test_draft_autosave_clear_timer_on_save: verifies debounce timer cleared after save triggered', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      hoisted.updateDraftMock.mockResolvedValue({ ...draft, prompt: 'First' });

      // First edit and save
      store.updateDraftLocal('d1', { prompt: 'First' });
      await advanceTimeAndWait(500);
      expect(hoisted.updateDraftMock).toHaveBeenCalledTimes(1);
      hoisted.updateDraftMock.mockClear();

      // Advance time further - should not trigger another save
      await advanceTimeAndWait(1000);
      expect(hoisted.updateDraftMock).not.toHaveBeenCalled();

      // New edit should schedule new timer
      hoisted.updateDraftMock.mockResolvedValue({ ...draft, prompt: 'Second' });
      store.updateDraftLocal('d1', { prompt: 'Second' });
      await advanceTimeAndWait(500);
      expect(hoisted.updateDraftMock).toHaveBeenCalledTimes(1);
    });
  });

  describe('State Machine Transitions', () => {
    it('test_draft_autosave_state_unsaved_on_edit: verifies state transitions to "unsaved" on local edit', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      // Initial state after initialization
      expect(store.getDraftSaveState('d1')?.status).toBe('saved');

      // After local edit
      store.updateDraftLocal('d1', { prompt: 'New text' });
      expect(store.getDraftSaveState('d1')?.status).toBe('unsaved');
      expect(store.getDraftSaveState('d1')?.lastError).toBeNull();
    });

    it('test_draft_autosave_state_saving_on_flush: verifies state transitions to "saving" when request sent', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      // Mock API call that we'll check timing on
      let resolveUpdateDraft: any;
      hoisted.updateDraftMock.mockReturnValue(
        new Promise(resolve => {
          resolveUpdateDraft = resolve;
        }),
      );

      store.updateDraftLocal('d1', { prompt: 'Updating' });
      await advanceTimeAndWait(500);

      // During the API call, status should be 'saving'
      expect(store.getDraftSaveState('d1')?.status).toBe('saving');

      // Complete the API call
      resolveUpdateDraft({ ...draft, prompt: 'Updating' });
      await new Promise(resolve => setImmediate(resolve));

      expect(store.getDraftSaveState('d1')?.status).toBe('saved');
    });

    it('test_draft_autosave_state_saved_on_success: verifies state transitions to "saved" on successful response', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      hoisted.updateDraftMock.mockResolvedValue({
        ...draft,
        prompt: 'Saved text',
        updatedAt: '2025-01-01T00:01:00Z',
      });

      store.updateDraftLocal('d1', { prompt: 'Saved text' });
      await advanceTimeAndWait(500);

      expect(store.getDraftSaveState('d1')?.status).toBe('saved');
      expect(store.getDraftSaveState('d1')?.lastError).toBeNull();
      expect(store.getDraftSaveState('d1')?.inFlightRequestId).toBeUndefined();
    });

    it('test_draft_autosave_state_error_on_failure: verifies state transitions to "error" on failed response', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      hoisted.updateDraftMock.mockRejectedValue(new Error('Network timeout'));

      store.updateDraftLocal('d1', { prompt: 'Will fail' });
      await advanceTimeAndWait(500);

      expect(store.getDraftSaveState('d1')?.status).toBe('error');
      expect(store.getDraftSaveState('d1')?.lastError).toBe('Network timeout');
      expect(store.getDraftSaveState('d1')?.inFlightRequestId).toBeUndefined();
    });

    it('test_draft_autosave_optimistic_ui_indicator: verifies UI indicator shows correct state during save', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      // Initial state
      expect(store.getDraftSaveState('d1')?.status).toBe('saved');

      // During edit - unsaved
      store.updateDraftLocal('d1', { prompt: 'Typing...' });
      expect(store.getDraftSaveState('d1')?.status).toBe('unsaved');

      // During debounce - still unsaved
      await advanceTimeAndWait(400);
      expect(store.getDraftSaveState('d1')?.status).toBe('unsaved');

      // During API call - saving
      let resolveUpdateDraft: any;
      hoisted.updateDraftMock.mockReturnValue(
        new Promise(resolve => {
          resolveUpdateDraft = resolve;
        }),
      );
      await advanceTimeAndWait(100);
      expect(store.getDraftSaveState('d1')?.status).toBe('saving');

      // After success - saved
      resolveUpdateDraft({ ...draft, prompt: 'Typing...' });
      await new Promise(resolve => setImmediate(resolve));
      expect(store.getDraftSaveState('d1')?.status).toBe('saved');
    });
  });

  describe('Request Invalidation', () => {
    it('test_draft_autosave_request_invalidation_on_new_edit: verifies in-flight request invalidated when user types during save', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      // First edit
      store.updateDraftLocal('d1', { prompt: 'First' });

      // Set up first API call - use a pending promise we control
      let resolveFirstRequest: any;
      hoisted.updateDraftMock.mockReturnValueOnce(
        new Promise(resolve => {
          resolveFirstRequest = resolve;
        }),
      );

      await advanceTimeAndWait(500);
      expect(store.getDraftSaveState('d1')?.status).toBe('saving');

      // While first request is in-flight, make another edit
      store.updateDraftLocal('d1', { prompt: 'Second' });
      expect(store.getDraftSaveState('d1')?.status).toBe('unsaved');
      expect(store.getDraftSaveState('d1')?.inFlightRequestId).toBeUndefined();

      // Resolve first request - should be ignored
      resolveFirstRequest({ ...draft, prompt: 'First', updatedAt: '2025-01-01T00:00:01Z' });
      await new Promise(resolve => setImmediate(resolve));
      expect(store.getDraftSaveState('d1')?.status).toBe('unsaved');

      // Now send second request
      hoisted.updateDraftMock.mockResolvedValueOnce({
        ...draft,
        prompt: 'Second',
        updatedAt: '2025-01-01T00:00:02Z',
      });
      await advanceTimeAndWait(500);
      expect(store.getDraftSaveState('d1')?.status).toBe('saved');
      expect(store.getDraft('d1')?.prompt).toBe('Second');
    });

    it('test_draft_autosave_ignore_invalidated_response: verifies invalidated request responses are ignored', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      // Set up slow first request
      let resolveFirst: any;
      hoisted.updateDraftMock.mockReturnValueOnce(
        new Promise(resolve => {
          resolveFirst = resolve;
        }),
      );

      // First edit and trigger save
      store.updateDraftLocal('d1', { prompt: 'First' });
      await advanceTimeAndWait(500);
      expect(store.getDraftSaveState('d1')?.status).toBe('saving');

      // Second edit invalidates first request
      store.updateDraftLocal('d1', { prompt: 'Second' });
      expect(store.getDraftSaveState('d1')?.status).toBe('unsaved');

      // Set up second request
      hoisted.updateDraftMock.mockResolvedValueOnce({
        ...draft,
        prompt: 'Second',
        updatedAt: '2025-01-01T00:00:02Z',
      });
      await advanceTimeAndWait(500);
      expect(store.getDraftSaveState('d1')?.status).toBe('saved');
      expect(store.getDraft('d1')?.prompt).toBe('Second');

      // Now resolve the first (invalidated) request
      resolveFirst({ ...draft, prompt: 'First', updatedAt: '2025-01-01T00:00:01Z' });
      await new Promise(resolve => setImmediate(resolve));

      // Should still be saved with second prompt, not first
      expect(store.getDraftSaveState('d1')?.status).toBe('saved');
      expect(store.getDraft('d1')?.prompt).toBe('Second');
    });

    it('test_draft_autosave_concurrent_typing_no_truncation: verifies user typing during save does not truncate text', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      // Start typing and trigger save
      store.updateDraftLocal('d1', { prompt: 'Hello' });
      hoisted.updateDraftMock.mockResolvedValueOnce({
        ...draft,
        prompt: 'Hello',
        updatedAt: '2025-01-01T00:00:01Z',
      });
      await advanceTimeAndWait(500);

      // While saving, continue typing
      store.updateDraftLocal('d1', { prompt: 'Hello world' });
      await new Promise(resolve => setImmediate(resolve));

      // Draft should have the latest text, not the saved text
      expect(store.getDraft('d1')?.prompt).toBe('Hello world');

      // Trigger save of new text
      hoisted.updateDraftMock.mockResolvedValueOnce({
        ...draft,
        prompt: 'Hello world',
        updatedAt: '2025-01-01T00:00:02Z',
      });
      await advanceTimeAndWait(500);
      expect(store.getDraft('d1')?.prompt).toBe('Hello world');
      expect(store.getDraftSaveState('d1')?.status).toBe('saved');
    });
  });

  describe('Error Handling and Retry', () => {
    it('test_draft_autosave_network_error_retry: verifies network errors can be retried by editing again', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      // First attempt fails
      hoisted.updateDraftMock.mockRejectedValueOnce(new Error('Network error'));
      store.updateDraftLocal('d1', { prompt: 'Retry me' });
      await advanceTimeAndWait(500);
      expect(store.getDraftSaveState('d1')?.status).toBe('error');
      expect(store.getDraftSaveState('d1')?.lastError).toBe('Network error');

      // Edit again to retry
      hoisted.updateDraftMock.mockResolvedValueOnce({
        ...draft,
        prompt: 'Retry me',
        updatedAt: '2025-01-01T00:00:01Z',
      });
      store.updateDraftLocal('d1', { prompt: 'Retry me' });
      expect(store.getDraftSaveState('d1')?.status).toBe('unsaved');
      expect(store.getDraftSaveState('d1')?.lastError).toBeNull();

      await advanceTimeAndWait(500);
      expect(store.getDraftSaveState('d1')?.status).toBe('saved');
      expect(store.getDraftSaveState('d1')?.lastError).toBeNull();
    });

    it('test_draft_autosave_last_error_on_failure: verifies lastError field populated on save failure', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      hoisted.updateDraftMock.mockRejectedValue(new Error('Server returned 500'));

      store.updateDraftLocal('d1', { prompt: 'Fail' });
      await advanceTimeAndWait(500);

      const state = store.getDraftSaveState('d1');
      expect(state?.status).toBe('error');
      expect(state?.lastError).toBe('Server returned 500');
      expect(state?.inFlightRequestId).toBeUndefined();
    });

    it('test_draft_autosave_indicator_position_overlay: verifies save indicator overlays textarea corner without affecting layout', async () => {
      // This test primarily documents the UI requirement
      // The actual CSS implementation will be tested in component tests
      // Here we verify that save state is available for the UI to render
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      // All save states should be accessible for UI rendering
      expect(store.getDraftSaveState('d1')?.status).toBe('saved');

      store.updateDraftLocal('d1', { prompt: 'Test' });
      expect(store.getDraftSaveState('d1')?.status).toBe('unsaved');

      hoisted.updateDraftMock.mockResolvedValue({ ...draft, prompt: 'Test' });
      await advanceTimeAndWait(500);
      expect(store.getDraftSaveState('d1')?.status).toBe('saved');

      // Error state also available
      hoisted.updateDraftMock.mockRejectedValue(new Error('Test error'));
      store.updateDraftLocal('d1', { prompt: 'Error' });
      await advanceTimeAndWait(500);
      expect(store.getDraftSaveState('d1')?.status).toBe('error');
    });
  });

  describe('Draft Management', () => {
    it('test_draft_autosave_multiple_drafts_independent: verifies multiple drafts save independently', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft1 = createTestDraft('d1', 'Draft 1');
      const draft2 = createTestDraft('d2', 'Draft 2');
      store.initialize({ drafts: [draft1, draft2] });

      // Edit both drafts at different times
      store.updateDraftLocal('d1', { prompt: 'Updated 1' });
      await advanceTimeAndWait(200);
      store.updateDraftLocal('d2', { prompt: 'Updated 2' });

      // d1 should save first
      hoisted.updateDraftMock.mockResolvedValueOnce({
        ...draft1,
        prompt: 'Updated 1',
        updatedAt: '2025-01-01T00:00:01Z',
      });
      await advanceTimeAndWait(300);
      expect(hoisted.updateDraftMock).toHaveBeenCalledWith(
        'd1',
        expect.objectContaining({ prompt: 'Updated 1' }),
      );
      expect(store.getDraftSaveState('d1')?.status).toBe('saved');
      expect(store.getDraftSaveState('d2')?.status).toBe('unsaved');

      // d2 should save next
      hoisted.updateDraftMock.mockResolvedValueOnce({
        ...draft2,
        prompt: 'Updated 2',
        updatedAt: '2025-01-01T00:00:02Z',
      });
      await advanceTimeAndWait(200);
      expect(hoisted.updateDraftMock).toHaveBeenCalledWith(
        'd2',
        expect.objectContaining({ prompt: 'Updated 2' }),
      );
      expect(store.getDraftSaveState('d2')?.status).toBe('saved');
    });

    it('test_draft_autosave_updated_at_timestamp: verifies updatedAt timestamp updated on local edit', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      const originalUpdatedAt = draft.updatedAt;

      // Advance time before edit
      await advanceTimeAndWait(1000);

      // Make local edit
      store.updateDraftLocal('d1', { prompt: 'New text' });

      const updated = store.getDraft('d1');
      expect(updated?.updatedAt).not.toBe(originalUpdatedAt);
      // Should have been updated to current time (1000ms)
      expect(new Date(updated!.updatedAt).getTime()).toBe(1000);
    });

    it('test_draft_autosave_server_merge_on_success: verifies server response merged into local draft', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      // Server might update additional fields
      hoisted.updateDraftMock.mockResolvedValue({
        ...draft,
        prompt: 'Updated',
        updatedAt: '2025-01-01T00:05:00Z',
        // Server might add computed fields
        someServerField: 'server-value',
      } as any);

      store.updateDraftLocal('d1', { prompt: 'Updated' });
      await advanceTimeAndWait(500);

      const saved = store.getDraft('d1');
      expect(saved?.prompt).toBe('Updated');
      expect(saved?.updatedAt).toBe('2025-01-01T00:05:00Z');
      expect((saved as any).someServerField).toBe('server-value');
    });
  });

  describe('Migrated from vi.useFakeTimers()', () => {
    it('debounces saves and marks status transitions correctly', async () => {
      const services = await createTestRuntime({
        mockApiClient: {
          updateDraft: hoisted.updateDraftMock,
          createDraft: hoisted.createDraftMock,
        },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      // Stage local edit
      store.updateDraftLocal('d1', { prompt: 'A' });
      expect(store.getDraftSaveState('d1')?.status).toBe('unsaved');

      // Not yet flushed
      await advanceTimeAndWait(400);
      expect(store.getDraftSaveState('d1')?.status).toBe('unsaved');

      // When debounce elapses, save triggers
      hoisted.updateDraftMock.mockResolvedValueOnce({
        ...draft,
        prompt: 'A',
        updatedAt: '2025-01-01T00:00:01Z',
      });
      await advanceTimeAndWait(100);
      expect(store.getDraftSaveState('d1')?.status).toBe('saved');
    });

    it('invalidates in-flight save when new edits occur', async () => {
      const services = await createTestRuntime({
        mockApiClient: {
          updateDraft: hoisted.updateDraftMock,
          createDraft: hoisted.createDraftMock,
        },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      // First edit -> triggers save after 500ms
      store.updateDraftLocal('d1', { prompt: 'First' });
      hoisted.updateDraftMock.mockResolvedValueOnce({
        ...draft,
        prompt: 'First',
        updatedAt: '2025-01-01T00:00:01Z',
      });
      await advanceTimeAndWait(500);

      // While that request is in-flight, make another local edit which should invalidate previous
      store.updateDraftLocal('d1', { prompt: 'Second' });
      expect(store.getDraftSaveState('d1')?.status).toBe('unsaved');

      // Resolve first request - should be ignored (state stays unsaved because of new edit)
      await new Promise(resolve => setImmediate(resolve));
      expect(store.getDraftSaveState('d1')?.status).toBe('unsaved');

      // Now debounce and send second request
      hoisted.updateDraftMock.mockResolvedValueOnce({
        ...draft,
        prompt: 'Second',
        updatedAt: '2025-01-01T00:00:02Z',
      });
      await advanceTimeAndWait(500);
      expect(store.getDraftSaveState('d1')?.status).toBe('saved');
    });

    it('marks error on failed save for latest request only', async () => {
      const services = await createTestRuntime({
        mockApiClient: {
          updateDraft: hoisted.updateDraftMock,
          createDraft: hoisted.createDraftMock,
        },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      // First edit -> schedule save
      store.updateDraftLocal('d1', { prompt: 'Err' });
      hoisted.updateDraftMock.mockRejectedValueOnce(new Error('network'));
      await advanceTimeAndWait(500);
      expect(store.getDraftSaveState('d1')?.status).toBe('error');
      expect(store.getDraftSaveState('d1')?.lastError).toBe('network');
    });
  });
});
