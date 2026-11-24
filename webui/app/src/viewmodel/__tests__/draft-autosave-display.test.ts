/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Draft Auto-Save ViewModel State Transition Tests
 *
 * Unit tests verifying that state transitions described in the PRD are correctly
 * implemented. These tests verify the complete flow:
 *
 *   User Input → State Change → ViewModel → saveStatus enum
 *
 * PRD Requirements (WebUI-PRD.md - "Optimistic UI for Draft Auto-Save"):
 * - Visual Save Indicators: Draft textareas show real-time save status
 * - Status States: 'unsaved', 'saving', 'saved', 'error' (enums)
 * - Save Timing: Save requests sent only after 500ms of continuous inactivity
 * - Request Invalidation: Typing while save is pending invalidates that request
 * - Concurrent Typing Protection: Ongoing typing prevents text truncation
 *
 * **Architecture Note**: ViewModels expose state as ENUMS, not display values.
 * The View layer (SaveStatus.tsx) maps enums → colors/text/icons for i18n support.
 * These tests verify enum state transitions only.
 *
 * **Test Pattern**: Each test calls `createVM()` after state changes to verify
 * the ViewModel correctly maps the current store state to the saveStatus enum.
 * This simulates how a SolidJS component would re-render when store state changes.
 */

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { Effect } from 'effect';
import { createTestRuntime } from '~/test/TestRuntime';
import { advanceTimeAndFlush, resetTestTime } from '@agent-harbor/webui-shared/services/clock';
import { LiveStore } from '~/state/live-store';
import {
  createDraftCardVMFromState,
  type DraftCardVMFactoryOptions,
} from '@agent-harbor/webui-shared/viewmodel/draft-card-vm';
import type { DraftTask } from '~/lib/api';

// =============================================================================
// Test Fixtures
// =============================================================================

const hoisted = vi.hoisted(() => ({
  updateDraftMock: vi.fn(),
}));

/**
 * Creates a test draft fixture.
 */
function createTestDraft(id = 'draft-1', prompt = 'Initial prompt'): DraftTask {
  return {
    id,
    prompt,
    repo: { mode: 'git', url: 'https://github.com/test/repo', branch: 'main' },
    agents: [{ type: 'claude-code', version: 'latest', instances: 1 }],
    runtime: { type: 'local' },
    delivery: { mode: 'pr' },
    createdAt: '2025-01-01T00:00:00Z',
    updatedAt: '2025-01-01T00:00:00Z',
  } as DraftTask;
}

/** Default factory options with no-op callbacks for testing. */
const defaultFactoryOptions: DraftCardVMFactoryOptions = {
  isSelected: false,
  availableRepositories: [],
  availableBranches: [],
  availableModels: [],
  agentSelections: [{ model: 'Claude 3.5 Sonnet', instances: 1 }],
  canSubmit: true,
  isSubmitting: false,
  onPromptInput: () => {},
  onPromptKeyDown: () => {},
  onPromptFocus: () => {},
  registerPromptTextarea: () => {},
  onRepositoryChange: () => {},
  onBranchChange: () => {},
  onAgentSelectionsChange: () => {},
  onSubmit: () => {},
  onRemove: () => {},
  specSuggestions: {
    items: [],
    status: 'idle' as const,
    error: '',
    hasManualOverrides: false,
    isPanelVisible: false,
    isCollapsed: true,
    selectedCount: 0,
    totalCount: 0,
    onToggleCollapse: () => {},
    onCycleFileState: () => {},
    onClearOverrides: () => {},
  },
};

/**
 * Creates a ViewModel from the current store state.
 * This is the same factory function used in production code.
 */
function createVM(store: LiveStore, draftId: string) {
  const draft = store.getDraft(draftId)!;
  const saveState = store.getDraftSaveState(draftId)!;
  return createDraftCardVMFromState(draft, saveState, defaultFactoryOptions);
}

// =============================================================================
// Tests
// =============================================================================

describe('Draft Auto-Save ViewModel Display Tests', () => {
  beforeEach(async () => {
    await Effect.runPromise(resetTestTime());
    hoisted.updateDraftMock.mockReset();
  });

  describe('PRD: Save Status State Transitions', () => {
    it('test_state_unsaved: user types → saveStatus becomes "unsaved"', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      store.initialize({ drafts: [createTestDraft()] });

      // Initial state: saved
      expect(createVM(store, 'draft-1').saveStatus).toBe('saved');

      // User types → unsaved
      store.updateDraftLocal('draft-1', { prompt: 'User is typing...' });

      const vm = createVM(store, 'draft-1');
      expect(vm.saveStatus).toBe('unsaved');
    });

    it('test_state_saving: after 500ms debounce → saveStatus becomes "saving"', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      store.initialize({ drafts: [createTestDraft()] });

      // Set up slow API call to observe Saving state
      let resolveSave: (value: any) => void;
      hoisted.updateDraftMock.mockReturnValue(
        new Promise(resolve => {
          resolveSave = resolve;
        }),
      );

      store.updateDraftLocal('draft-1', { prompt: 'New content' });

      // Before 500ms - still unsaved
      await advanceTimeAndFlush(400);
      expect(createVM(store, 'draft-1').saveStatus).toBe('unsaved');

      // After 500ms - saving
      await advanceTimeAndFlush(100);
      expect(createVM(store, 'draft-1').saveStatus).toBe('saving');

      // Cleanup
      resolveSave!({ ...createTestDraft(), prompt: 'New content' });
      await new Promise(resolve => setImmediate(resolve));
    });

    it('test_state_saved: server responds successfully → saveStatus becomes "saved"', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      hoisted.updateDraftMock.mockResolvedValue({
        ...draft,
        prompt: 'Saved content',
        updatedAt: '2025-01-01T00:01:00Z',
      });

      store.updateDraftLocal('draft-1', { prompt: 'Saved content' });
      await advanceTimeAndFlush(500);

      expect(createVM(store, 'draft-1').saveStatus).toBe('saved');
    });

    it('test_state_error: server fails → saveStatus becomes "error"', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      store.initialize({ drafts: [createTestDraft()] });

      hoisted.updateDraftMock.mockRejectedValue(new Error('Network timeout'));

      store.updateDraftLocal('draft-1', { prompt: 'Will fail' });
      await advanceTimeAndFlush(500);

      expect(createVM(store, 'draft-1').saveStatus).toBe('error');
    });
  });

  describe('PRD: 500ms Debounce Timing', () => {
    it('test_debounce_exact_timing: saveStatus stays "unsaved" until exactly 500ms passes', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      let resolveSave: (value: any) => void;
      hoisted.updateDraftMock.mockReturnValue(
        new Promise(resolve => {
          resolveSave = resolve;
        }),
      );

      store.updateDraftLocal('draft-1', { prompt: 'Testing timing' });

      // At 499ms - still unsaved
      await advanceTimeAndFlush(499);
      expect(createVM(store, 'draft-1').saveStatus).toBe('unsaved');

      // At 500ms - transitions to saving
      await advanceTimeAndFlush(1);
      expect(createVM(store, 'draft-1').saveStatus).toBe('saving');

      // Cleanup
      resolveSave!({ ...draft, prompt: 'Testing timing' });
      await new Promise(resolve => setImmediate(resolve));
    });

    it('test_debounce_resets_on_typing: continued typing resets the 500ms timer', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      hoisted.updateDraftMock.mockResolvedValue({
        ...draft,
        prompt: 'Final text',
        updatedAt: '2025-01-01T00:01:00Z',
      });

      // First keystroke
      store.updateDraftLocal('draft-1', { prompt: 'A' });

      // Wait 400ms (less than debounce)
      await advanceTimeAndFlush(400);
      expect(createVM(store, 'draft-1').saveStatus).toBe('unsaved');

      // Another keystroke resets the timer
      store.updateDraftLocal('draft-1', { prompt: 'AB' });

      // Wait another 400ms (800ms total, but timer was reset)
      await advanceTimeAndFlush(400);
      expect(createVM(store, 'draft-1').saveStatus).toBe('unsaved');
      expect(hoisted.updateDraftMock).not.toHaveBeenCalled();

      // Wait the remaining 100ms for full debounce from last keystroke
      await advanceTimeAndFlush(100);
      expect(createVM(store, 'draft-1').saveStatus).toBe('saved');
      expect(hoisted.updateDraftMock).toHaveBeenCalledTimes(1);
    });
  });

  describe('PRD: Request Invalidation', () => {
    it('test_invalidation_shows_unsaved: typing during save → saveStatus becomes "unsaved"', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      // Set up slow first request
      let resolveFirst: (value: any) => void;
      hoisted.updateDraftMock.mockReturnValueOnce(
        new Promise(resolve => {
          resolveFirst = resolve;
        }),
      );

      // First edit triggers save after 500ms
      store.updateDraftLocal('draft-1', { prompt: 'First' });
      await advanceTimeAndFlush(500);

      expect(createVM(store, 'draft-1').saveStatus).toBe('saving');

      // User types while save is in-flight → invalidates request → unsaved
      store.updateDraftLocal('draft-1', { prompt: 'Second' });

      expect(createVM(store, 'draft-1').saveStatus).toBe('unsaved');

      // First request completes but is ignored
      resolveFirst!({ ...draft, prompt: 'First' });
      await new Promise(resolve => setImmediate(resolve));

      // Should still be unsaved because there's newer content
      expect(createVM(store, 'draft-1').saveStatus).toBe('unsaved');

      // Cleanup: wait for second save
      hoisted.updateDraftMock.mockResolvedValueOnce({ ...draft, prompt: 'Second' });
      await advanceTimeAndFlush(500);
    });

    it('test_invalidated_response_ignored: old save response does not change saveStatus', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      // Set up slow first request
      let resolveFirst: (value: any) => void;
      hoisted.updateDraftMock.mockReturnValueOnce(
        new Promise(resolve => {
          resolveFirst = resolve;
        }),
      );

      // First edit
      store.updateDraftLocal('draft-1', { prompt: 'First' });
      await advanceTimeAndFlush(500);

      // Second edit (invalidates first request)
      store.updateDraftLocal('draft-1', { prompt: 'Second' });

      // Second request setup
      hoisted.updateDraftMock.mockResolvedValueOnce({
        ...draft,
        prompt: 'Second',
        updatedAt: '2025-01-01T00:00:02Z',
      });
      await advanceTimeAndFlush(500);

      expect(createVM(store, 'draft-1').saveStatus).toBe('saved');
      expect(store.getDraft('draft-1')?.prompt).toBe('Second');

      // Now resolve the first (invalidated) request
      resolveFirst!({ ...draft, prompt: 'First', updatedAt: '2025-01-01T00:00:01Z' });
      await new Promise(resolve => setImmediate(resolve));

      // Should still be saved with the second prompt
      expect(createVM(store, 'draft-1').saveStatus).toBe('saved');
      expect(store.getDraft('draft-1')?.prompt).toBe('Second');
    });
  });

  describe('PRD: Complete Status Cycle', () => {
    it('test_complete_cycle: saved → unsaved → saving → saved', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      // Step 1: Initial state is saved
      expect(createVM(store, 'draft-1').saveStatus).toBe('saved');

      // Step 2: User starts typing → unsaved
      store.updateDraftLocal('draft-1', { prompt: 'User typing...' });
      expect(createVM(store, 'draft-1').saveStatus).toBe('unsaved');

      // Step 3: During debounce window (400ms) → still unsaved
      let resolveSave: (value: any) => void;
      hoisted.updateDraftMock.mockReturnValue(
        new Promise(resolve => {
          resolveSave = resolve;
        }),
      );

      await advanceTimeAndFlush(400);
      expect(createVM(store, 'draft-1').saveStatus).toBe('unsaved');

      // Step 4: After 500ms total → saving
      await advanceTimeAndFlush(100);
      expect(createVM(store, 'draft-1').saveStatus).toBe('saving');

      // Step 5: Server responds → saved
      resolveSave!({
        ...draft,
        prompt: 'User typing...',
        updatedAt: '2025-01-01T00:01:00Z',
      });
      await new Promise(resolve => setImmediate(resolve));

      expect(createVM(store, 'draft-1').saveStatus).toBe('saved');
    });

    it('test_error_then_recovery: saved → unsaved → saving → error → unsaved → saved', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      // Initial: saved
      expect(createVM(store, 'draft-1').saveStatus).toBe('saved');

      // User types → unsaved
      store.updateDraftLocal('draft-1', { prompt: 'Will fail' });
      expect(createVM(store, 'draft-1').saveStatus).toBe('unsaved');

      // Server fails → error
      hoisted.updateDraftMock.mockRejectedValueOnce(new Error('Server error'));
      await advanceTimeAndFlush(500);

      expect(createVM(store, 'draft-1').saveStatus).toBe('error');

      // User types again (retry) → clears error, back to unsaved
      store.updateDraftLocal('draft-1', { prompt: 'Retry' });
      expect(createVM(store, 'draft-1').saveStatus).toBe('unsaved');

      // Successful save → saved
      hoisted.updateDraftMock.mockResolvedValueOnce({
        ...draft,
        prompt: 'Retry',
        updatedAt: '2025-01-01T00:02:00Z',
      });
      await advanceTimeAndFlush(500);

      expect(createVM(store, 'draft-1').saveStatus).toBe('saved');
    });
  });

  describe('PRD: Server Response Timing', () => {
    it('test_fast_server_response: server responds immediately → saveStatus is "saved"', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      // Fast server response (resolves immediately)
      hoisted.updateDraftMock.mockResolvedValue({
        ...draft,
        prompt: 'Quick save',
        updatedAt: '2025-01-01T00:01:00Z',
      });

      store.updateDraftLocal('draft-1', { prompt: 'Quick save' });

      // Before debounce
      expect(createVM(store, 'draft-1').saveStatus).toBe('unsaved');

      // After debounce - fast response means we go straight to saved
      await advanceTimeAndFlush(500);

      expect(createVM(store, 'draft-1').saveStatus).toBe('saved');
    });

    it('test_slow_server_response: server takes 2s → saveStatus stays "saving" for duration', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      // Slow server response
      let resolveSave: (value: any) => void;
      hoisted.updateDraftMock.mockReturnValue(
        new Promise(resolve => {
          resolveSave = resolve;
        }),
      );

      store.updateDraftLocal('draft-1', { prompt: 'Slow save' });
      await advanceTimeAndFlush(500);

      // Should be saving
      expect(createVM(store, 'draft-1').saveStatus).toBe('saving');

      // Still saving after 1 second
      await advanceTimeAndFlush(1000);
      expect(createVM(store, 'draft-1').saveStatus).toBe('saving');

      // Still saving after 2 seconds total
      await advanceTimeAndFlush(1000);
      expect(createVM(store, 'draft-1').saveStatus).toBe('saving');

      // Server finally responds
      resolveSave!({
        ...draft,
        prompt: 'Slow save',
        updatedAt: '2025-01-01T00:03:00Z',
      });
      await new Promise(resolve => setImmediate(resolve));

      expect(createVM(store, 'draft-1').saveStatus).toBe('saved');
    });

    it('test_server_timeout: server never responds → saveStatus stays "saving"', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      store.initialize({ drafts: [createTestDraft()] });

      // Server never responds (promise never resolves)
      hoisted.updateDraftMock.mockReturnValue(new Promise(() => {}));

      store.updateDraftLocal('draft-1', { prompt: 'Timeout test' });
      await advanceTimeAndFlush(500);

      // Should be saving indefinitely
      expect(createVM(store, 'draft-1').saveStatus).toBe('saving');

      // Even after 10 seconds
      await advanceTimeAndFlush(10000);
      expect(createVM(store, 'draft-1').saveStatus).toBe('saving');
    });
  });

  describe('PRD: Concurrent Typing Protection', () => {
    it('test_rapid_typing_no_truncation: burst typing preserves all text', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      const fullText =
        'The quick brown fox jumps over the lazy dog. Pack my box with five dozen liquor jugs.';

      hoisted.updateDraftMock.mockResolvedValue({
        ...draft,
        prompt: fullText,
        updatedAt: '2025-01-01T00:01:00Z',
      });

      // Simulate rapid typing: add characters quickly
      for (let i = 1; i <= fullText.length; i++) {
        store.updateDraftLocal('draft-1', { prompt: fullText.substring(0, i) });
        // 10ms between keystrokes (100 chars/sec)
        await advanceTimeAndFlush(10);
      }

      // During typing, should be unsaved
      expect(createVM(store, 'draft-1').saveStatus).toBe('unsaved');

      // Text should be complete (no truncation)
      expect(store.getDraft('draft-1')?.prompt).toBe(fullText);

      // Wait for debounce and save
      await advanceTimeAndFlush(500);

      expect(createVM(store, 'draft-1').saveStatus).toBe('saved');
      expect(store.getDraft('draft-1')?.prompt).toBe(fullText);
    });
  });

  // NOTE: Display mapping (status → colors/text/icons) is now tested via Storybook
  // stories for the SaveStatus component in components/task-feed/draft/SaveStatus.tsx.
  // ViewModel tests only verify enum state transitions.
});
