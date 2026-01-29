/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Draft Auto-Save ViewModel Display Tests
 *
 * Integration tests verifying that the on-screen behavior described in the PRD
 * is correctly implemented. These tests verify the complete flow:
 *
 *   User Input → State Change → ViewModel → Display Properties
 *
 * PRD Requirements (WebUI-PRD.md - "Optimistic UI for Draft Auto-Save"):
 * - Visual Save Indicators: Draft textareas show real-time save status
 * - Status States: "Unsaved" (gray), "Saving..." (orange), "Saved" (green), "Error" (red)
 * - Save Timing: Save requests sent only after 500ms of continuous inactivity
 * - Request Invalidation: Typing while save is pending invalidates that request
 * - Concurrent Typing Protection: Ongoing typing prevents text truncation
 *
 * These tests ensure the ViewModel correctly reflects the state machine transitions
 * with proper display text, colors, and timing.
 *
 * **Test Pattern**: Each test calls `createVM()` after state changes to verify
 * the ViewModel correctly maps the current store state to display properties.
 * This simulates how a SolidJS component would re-render when store state changes.
 */

import { describe, it, expect, vi, beforeEach } from 'vitest';
import { Effect } from 'effect';
import { createTestRuntime } from '~/test/TestRuntime';
import { advanceTimeAndFlush, resetTestTime } from '~/services/clock';
import { LiveStore } from '~/state/live-store';
import {
  createDraftCardVMFromState,
  getSaveStatusDisplayInfo,
  type DraftCardVMFactoryOptions,
} from '../draft-card-vm';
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

  describe('PRD: Save Status Display Properties', () => {
    it('test_display_unsaved_gray: user types → ViewModel shows "Unsaved" in gray', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      store.initialize({ drafts: [createTestDraft()] });

      // Initial state: Saved
      expect(createVM(store, 'draft-1').saveStatusText).toBe('Saved');
      expect(createVM(store, 'draft-1').saveStatusColor).toBe('text-green-600');

      // User types → Unsaved (gray)
      store.updateDraftLocal('draft-1', { prompt: 'User is typing...' });

      const vm = createVM(store, 'draft-1');
      expect(vm.saveStatus).toBe('unsaved');
      expect(vm.saveStatusText).toBe('Unsaved');
      expect(vm.saveStatusColor).toBe('text-gray-500');
      expect(vm.saveStatusBgColor).toBe('bg-gray-50');
      expect(vm.saveStatusIcon).toBe('\u25CB'); // ○ circle
    });

    it('test_display_saving_orange: after 500ms → ViewModel shows "Saving..." in orange', async () => {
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

      // Before 500ms - still Unsaved
      await advanceTimeAndFlush(400);
      expect(createVM(store, 'draft-1').saveStatus).toBe('unsaved');

      // After 500ms - Saving (orange)
      await advanceTimeAndFlush(100);
      const vm = createVM(store, 'draft-1');
      expect(vm.saveStatus).toBe('saving');
      expect(vm.saveStatusText).toBe('Saving...');
      expect(vm.saveStatusColor).toBe('text-orange-600');
      expect(vm.saveStatusBgColor).toBe('bg-orange-50');
      expect(vm.saveStatusIcon).toBe('\u27F3'); // ⟳ spinner

      // Cleanup
      resolveSave!({ ...createTestDraft(), prompt: 'New content' });
      await new Promise(resolve => setImmediate(resolve));
    });

    it('test_display_saved_green: server responds successfully → ViewModel shows "Saved" in green', async () => {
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

      const vm = createVM(store, 'draft-1');
      expect(vm.saveStatus).toBe('saved');
      expect(vm.saveStatusText).toBe('Saved');
      expect(vm.saveStatusColor).toBe('text-green-600');
      expect(vm.saveStatusBgColor).toBe('bg-green-50');
      expect(vm.saveStatusIcon).toBe('\u2713'); // ✓ check
    });

    it('test_display_error_red: server fails → ViewModel shows "Save failed" in red', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      store.initialize({ drafts: [createTestDraft()] });

      hoisted.updateDraftMock.mockRejectedValue(new Error('Network timeout'));

      store.updateDraftLocal('draft-1', { prompt: 'Will fail' });
      await advanceTimeAndFlush(500);

      const vm = createVM(store, 'draft-1');
      expect(vm.saveStatus).toBe('error');
      expect(vm.saveStatusText).toBe('Save failed');
      expect(vm.saveStatusColor).toBe('text-red-600');
      expect(vm.saveStatusBgColor).toBe('bg-red-50');
      expect(vm.saveStatusIcon).toBe('\u2717'); // ✗ cross
    });
  });

  describe('PRD: 500ms Debounce Timing', () => {
    it('test_display_debounce_exact_timing: status stays "Unsaved" until exactly 500ms passes', async () => {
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

      // At 499ms - still Unsaved
      await advanceTimeAndFlush(499);
      expect(createVM(store, 'draft-1').saveStatus).toBe('unsaved');
      expect(createVM(store, 'draft-1').saveStatusText).toBe('Unsaved');

      // At 500ms - transitions to Saving
      await advanceTimeAndFlush(1);
      expect(createVM(store, 'draft-1').saveStatus).toBe('saving');
      expect(createVM(store, 'draft-1').saveStatusText).toBe('Saving...');

      // Cleanup
      resolveSave!({ ...draft, prompt: 'Testing timing' });
      await new Promise(resolve => setImmediate(resolve));
    });

    it('test_display_debounce_resets_on_typing: continued typing resets the 500ms timer', async () => {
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
    it('test_display_invalidation_shows_unsaved: typing during save shows "Unsaved" not "Saving"', async () => {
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
      expect(createVM(store, 'draft-1').saveStatusText).toBe('Saving...');

      // User types while save is in-flight → invalidates request → shows Unsaved
      store.updateDraftLocal('draft-1', { prompt: 'Second' });

      expect(createVM(store, 'draft-1').saveStatus).toBe('unsaved');
      expect(createVM(store, 'draft-1').saveStatusText).toBe('Unsaved');

      // First request completes but is ignored
      resolveFirst!({ ...draft, prompt: 'First' });
      await new Promise(resolve => setImmediate(resolve));

      // Should still show Unsaved (not Saved) because there's newer content
      expect(createVM(store, 'draft-1').saveStatus).toBe('unsaved');

      // Cleanup: wait for second save
      hoisted.updateDraftMock.mockResolvedValueOnce({ ...draft, prompt: 'Second' });
      await advanceTimeAndFlush(500);
    });

    it('test_display_invalidated_response_ignored: old save response does not change display to "Saved"', async () => {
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

      // Display should still show "Saved" with the second prompt
      expect(createVM(store, 'draft-1').saveStatus).toBe('saved');
      expect(store.getDraft('draft-1')?.prompt).toBe('Second');
    });
  });

  describe('PRD: Complete Status Cycle', () => {
    it('test_display_complete_cycle: verifies full Saved → Unsaved → Saving → Saved cycle', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      // Step 1: Initial state is "Saved" (green)
      expect(createVM(store, 'draft-1').saveStatusText).toBe('Saved');
      expect(createVM(store, 'draft-1').saveStatusColor).toBe('text-green-600');

      // Step 2: User starts typing → "Unsaved" (gray)
      store.updateDraftLocal('draft-1', { prompt: 'User typing...' });
      expect(createVM(store, 'draft-1').saveStatusText).toBe('Unsaved');
      expect(createVM(store, 'draft-1').saveStatusColor).toBe('text-gray-500');

      // Step 3: During debounce window (400ms) → still "Unsaved"
      let resolveSave: (value: any) => void;
      hoisted.updateDraftMock.mockReturnValue(
        new Promise(resolve => {
          resolveSave = resolve;
        }),
      );

      await advanceTimeAndFlush(400);
      expect(createVM(store, 'draft-1').saveStatusText).toBe('Unsaved');

      // Step 4: After 500ms total → "Saving..." (orange)
      await advanceTimeAndFlush(100);
      expect(createVM(store, 'draft-1').saveStatusText).toBe('Saving...');
      expect(createVM(store, 'draft-1').saveStatusColor).toBe('text-orange-600');

      // Step 5: Server responds → "Saved" (green)
      resolveSave!({
        ...draft,
        prompt: 'User typing...',
        updatedAt: '2025-01-01T00:01:00Z',
      });
      await new Promise(resolve => setImmediate(resolve));

      expect(createVM(store, 'draft-1').saveStatusText).toBe('Saved');
      expect(createVM(store, 'draft-1').saveStatusColor).toBe('text-green-600');
    });

    it('test_display_error_then_recovery: Saved → Unsaved → Saving → Error → Unsaved → Saved', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      const draft = createTestDraft();
      store.initialize({ drafts: [draft] });

      // Initial: Saved
      expect(createVM(store, 'draft-1').saveStatusText).toBe('Saved');

      // User types → Unsaved
      store.updateDraftLocal('draft-1', { prompt: 'Will fail' });
      expect(createVM(store, 'draft-1').saveStatusText).toBe('Unsaved');

      // Server fails → Error (red)
      hoisted.updateDraftMock.mockRejectedValueOnce(new Error('Server error'));
      await advanceTimeAndFlush(500);

      expect(createVM(store, 'draft-1').saveStatusText).toBe('Save failed');
      expect(createVM(store, 'draft-1').saveStatusColor).toBe('text-red-600');

      // User types again (retry) → clears error, back to Unsaved
      store.updateDraftLocal('draft-1', { prompt: 'Retry' });
      expect(createVM(store, 'draft-1').saveStatusText).toBe('Unsaved');
      expect(createVM(store, 'draft-1').saveStatusColor).toBe('text-gray-500');

      // Successful save → Saved
      hoisted.updateDraftMock.mockResolvedValueOnce({
        ...draft,
        prompt: 'Retry',
        updatedAt: '2025-01-01T00:02:00Z',
      });
      await advanceTimeAndFlush(500);

      expect(createVM(store, 'draft-1').saveStatusText).toBe('Saved');
      expect(createVM(store, 'draft-1').saveStatusColor).toBe('text-green-600');
    });
  });

  describe('PRD: Server Response Timing', () => {
    it('test_display_fast_server_response: server responds immediately shows "Saved"', async () => {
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
      expect(createVM(store, 'draft-1').saveStatusText).toBe('Unsaved');

      // After debounce - fast response means we go straight to Saved
      await advanceTimeAndFlush(500);

      expect(createVM(store, 'draft-1').saveStatusText).toBe('Saved');
    });

    it('test_display_slow_server_response: server takes 2s shows "Saving" for duration', async () => {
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

      // Should be Saving
      expect(createVM(store, 'draft-1').saveStatusText).toBe('Saving...');

      // Still Saving after 1 second
      await advanceTimeAndFlush(1000);
      expect(createVM(store, 'draft-1').saveStatusText).toBe('Saving...');

      // Still Saving after 2 seconds total
      await advanceTimeAndFlush(1000);
      expect(createVM(store, 'draft-1').saveStatusText).toBe('Saving...');

      // Server finally responds
      resolveSave!({
        ...draft,
        prompt: 'Slow save',
        updatedAt: '2025-01-01T00:03:00Z',
      });
      await new Promise(resolve => setImmediate(resolve));

      expect(createVM(store, 'draft-1').saveStatusText).toBe('Saved');
    });

    it('test_display_server_timeout: server never responds keeps showing "Saving"', async () => {
      const services = await createTestRuntime({
        mockApiClient: { updateDraft: hoisted.updateDraftMock },
      });
      const store = new LiveStore(services);
      store.initialize({ drafts: [createTestDraft()] });

      // Server never responds (promise never resolves)
      hoisted.updateDraftMock.mockReturnValue(new Promise(() => {}));

      store.updateDraftLocal('draft-1', { prompt: 'Timeout test' });
      await advanceTimeAndFlush(500);

      // Should show Saving indefinitely
      expect(createVM(store, 'draft-1').saveStatusText).toBe('Saving...');

      // Even after 10 seconds
      await advanceTimeAndFlush(10000);
      expect(createVM(store, 'draft-1').saveStatusText).toBe('Saving...');
    });
  });

  describe('PRD: Concurrent Typing Protection', () => {
    it('test_display_rapid_typing_no_truncation: burst typing preserves all text', async () => {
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

      // During typing, should show Unsaved
      expect(createVM(store, 'draft-1').saveStatusText).toBe('Unsaved');

      // Text should be complete (no truncation)
      expect(store.getDraft('draft-1')?.prompt).toBe(fullText);

      // Wait for debounce and save
      await advanceTimeAndFlush(500);

      expect(createVM(store, 'draft-1').saveStatusText).toBe('Saved');
      expect(store.getDraft('draft-1')?.prompt).toBe(fullText);
    });
  });

  describe('ViewModel Display Helpers', () => {
    it('test_getSaveStatusDisplayInfo_all_states: helper returns correct display info', () => {
      // This tests the pure helper function that maps status → display
      expect(getSaveStatusDisplayInfo('unsaved')).toEqual({
        text: 'Unsaved',
        icon: '\u25CB',
        color: 'text-gray-500',
        bgColor: 'bg-gray-50',
      });

      expect(getSaveStatusDisplayInfo('saving')).toEqual({
        text: 'Saving...',
        icon: '\u27F3',
        color: 'text-orange-600',
        bgColor: 'bg-orange-50',
      });

      expect(getSaveStatusDisplayInfo('saved')).toEqual({
        text: 'Saved',
        icon: '\u2713',
        color: 'text-green-600',
        bgColor: 'bg-green-50',
      });

      expect(getSaveStatusDisplayInfo('error')).toEqual({
        text: 'Save failed',
        icon: '\u2717',
        color: 'text-red-600',
        bgColor: 'bg-red-50',
      });
    });
  });
});
