/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createRoot, createSignal } from 'solid-js';
import { Effect } from 'effect';
import {
  type Clock,
  TestClockImpl,
  advanceTime,
  resetTestTime,
} from '@agent-harbor/webui-shared/services/clock';
import { useDraftPromptAutoSave } from '@agent-harbor/webui-shared/components/task-feed/draft/useDraftPromptAutoSave';

// TestClockImpl satisfies the Clock interface methods but lacks the Context.Tag
// metadata properties (Id, Type, [TagTypeId]). Cast once here for reuse in tests.
const testClock = TestClockImpl as unknown as Clock;

describe('useDraftPromptAutoSave', () => {
  const rootDisposers: Array<() => void> = [];

  const createAutoSave = (options: Parameters<typeof useDraftPromptAutoSave>[0]) =>
    createRoot(dispose => {
      rootDisposers.push(dispose);
      return useDraftPromptAutoSave(options);
    });

  const disposeRoots = () => {
    for (const dispose of rootDisposers.splice(0)) {
      dispose();
    }
  };

  beforeEach(async () => {
    // Reset test time before each test
    await Effect.runPromise(resetTestTime(0));
  });

  afterEach(() => {
    disposeRoots();
  });

  describe('debounce behavior with TestClock', () => {
    it('should debounce rapid changes and save once after debounce period', async () => {
      const [initialPrompt] = createSignal('initial');
      const onSave = vi.fn().mockResolvedValue(undefined);

      const autoSave = createAutoSave({
        initialPrompt,
        onSave,
        debounceMs: 500,
        clock: testClock,
      });

      // Simulate rapid typing
      autoSave.scheduleAutoSave('a');
      autoSave.scheduleAutoSave('ab');
      autoSave.scheduleAutoSave('abc');

      // Status should be 'unsaved' immediately
      expect(autoSave.saveStatus()).toBe('unsaved');
      expect(onSave).not.toHaveBeenCalled();

      // Advance time by 499ms - should not trigger save yet
      await Effect.runPromise(advanceTime(499));
      expect(onSave).not.toHaveBeenCalled();

      // Advance time by 1ms more (total 500ms) - should trigger save
      await Effect.runPromise(advanceTime(1));

      // Wait for async save to complete
      await new Promise(resolve => setTimeout(resolve, 0));

      // Should have saved exactly once with the final value
      expect(onSave).toHaveBeenCalledTimes(1);
      expect(onSave).toHaveBeenCalledWith('abc');
      expect(autoSave.saveStatus()).toBe('saved');
    });

    it('should reset debounce timer on new input', async () => {
      const [initialPrompt] = createSignal('');
      const onSave = vi.fn().mockResolvedValue(undefined);

      const autoSave = createAutoSave({
        initialPrompt,
        onSave,
        debounceMs: 500,
        clock: testClock,
      });

      // First change
      autoSave.scheduleAutoSave('first');

      // Advance time by 400ms (not enough to trigger)
      await Effect.runPromise(advanceTime(400));
      expect(onSave).not.toHaveBeenCalled();

      // Second change - should reset the timer
      autoSave.scheduleAutoSave('second');

      // Advance time by another 400ms (total 800ms since first change, but only 400ms since second)
      await Effect.runPromise(advanceTime(400));
      expect(onSave).not.toHaveBeenCalled();

      // Advance by 100ms more (500ms since second change)
      await Effect.runPromise(advanceTime(100));

      // Wait for async save to complete
      await new Promise(resolve => setTimeout(resolve, 0));

      // Should only save the second value
      expect(onSave).toHaveBeenCalledTimes(1);
      expect(onSave).toHaveBeenCalledWith('second');
    });

    it('should cancel pending save when new input arrives', async () => {
      const [initialPrompt] = createSignal('');
      const onSave = vi.fn().mockResolvedValue(undefined);

      const autoSave = createAutoSave({
        initialPrompt,
        onSave,
        debounceMs: 500,
        clock: testClock,
      });

      // Schedule first save
      autoSave.scheduleAutoSave('first');

      // Advance time by 300ms
      await Effect.runPromise(advanceTime(300));

      // Schedule second save - this should cancel the first
      autoSave.scheduleAutoSave('second');

      // Advance by 500ms from the second change
      await Effect.runPromise(advanceTime(500));

      // Wait for async save to complete
      await new Promise(resolve => setTimeout(resolve, 0));

      // Should only have called onSave once with 'second'
      expect(onSave).toHaveBeenCalledTimes(1);
      expect(onSave).toHaveBeenCalledWith('second');
    });
  });

  describe('save status transitions', () => {
    it('should transition from unsaved -> saving -> saved', async () => {
      const [initialPrompt] = createSignal('');
      const onSave = vi.fn().mockResolvedValue(undefined);

      const autoSave = createAutoSave({
        initialPrompt,
        onSave,
        debounceMs: 500,
        clock: testClock,
      });

      // Initial state should be saved
      expect(autoSave.saveStatus()).toBe('saved');

      // Make a change
      autoSave.scheduleAutoSave('changed');

      // Should be unsaved immediately
      expect(autoSave.saveStatus()).toBe('unsaved');

      // Advance time to trigger save
      await Effect.runPromise(advanceTime(500));

      // Wait for async save to complete
      await new Promise(resolve => setTimeout(resolve, 0));

      // Should be saved
      expect(autoSave.saveStatus()).toBe('saved');
    });

    it('should handle concurrent save requests correctly', async () => {
      const [initialPrompt] = createSignal('');
      const saveDelay = 0;
      const onSave = vi
        .fn()
        .mockImplementation(() => new Promise(resolve => setTimeout(resolve, saveDelay)));

      const autoSave = createAutoSave({
        initialPrompt,
        onSave,
        debounceMs: 500,
        clock: testClock,
      });

      // First change
      autoSave.scheduleAutoSave('first');

      // Advance to trigger first save
      await Effect.runPromise(advanceTime(500));

      // Immediately make another change while first save is in flight
      autoSave.scheduleAutoSave('second');

      // Wait for first save to complete
      await new Promise(resolve => setTimeout(resolve, 10));

      // Status should be unsaved because there's a pending change
      expect(autoSave.saveStatus()).toBe('unsaved');

      // Advance time to trigger second save
      await Effect.runPromise(advanceTime(500));

      // Wait for second save to complete
      await new Promise(resolve => setTimeout(resolve, 10));

      expect(onSave).toHaveBeenCalledTimes(2);
      expect(onSave).toHaveBeenNthCalledWith(1, 'first');
      expect(onSave).toHaveBeenNthCalledWith(2, 'second');
      expect(autoSave.saveStatus()).toBe('saved');
    });
  });

  describe('server prompt reconciliation', () => {
    it('preserves a dirty local edit through a stale refresh and saves the exact value', async () => {
      const [initialPrompt, setInitialPrompt] = createSignal('server prompt before edit');
      const onSave = vi.fn().mockResolvedValue(undefined);
      const localPrompt = 'local O14 prompt marker';

      const autoSave = createAutoSave({
        initialPrompt,
        onSave,
        debounceMs: 500,
        clock: testClock,
      });

      autoSave.scheduleAutoSave(localPrompt);
      await Effect.runPromise(advanceTime(499));

      // The post-create refresh still carries the server's empty prompt.
      setInitialPrompt('');

      expect(autoSave.prompt()).toBe(localPrompt);
      expect(autoSave.saveStatus()).toBe('unsaved');
      expect(onSave).not.toHaveBeenCalled();

      await Effect.runPromise(advanceTime(1));
      await Promise.resolve();

      expect(onSave).toHaveBeenCalledTimes(1);
      expect(onSave).toHaveBeenCalledWith(localPrompt);
      expect(autoSave.prompt()).toBe(localPrompt);
      expect(autoSave.saveStatus()).toBe('saved');
    });

    it('preserves an in-flight edit and only reconciles a later clean publication', async () => {
      const [initialPrompt, setInitialPrompt] = createSignal('server prompt before edit');
      let resolveSave!: () => void;
      const onSave = vi.fn(
        () =>
          new Promise<void>(resolve => {
            resolveSave = resolve;
          }),
      );
      const localPrompt = 'local prompt still saving';

      const autoSave = createAutoSave({
        initialPrompt,
        onSave,
        debounceMs: 500,
        clock: testClock,
      });

      autoSave.scheduleAutoSave(localPrompt);
      await Effect.runPromise(advanceTime(500));

      expect(onSave).toHaveBeenCalledTimes(1);
      expect(onSave).toHaveBeenCalledWith(localPrompt);
      expect(autoSave.saveStatus()).toBe('saving');

      setInitialPrompt('stale prompt during save');
      expect(autoSave.prompt()).toBe(localPrompt);
      expect(autoSave.saveStatus()).toBe('saving');

      resolveSave();
      await Promise.resolve();
      await Promise.resolve();

      // The ignored stale publication is not replayed by the status change.
      expect(autoSave.prompt()).toBe(localPrompt);
      expect(autoSave.saveStatus()).toBe('saved');

      setInitialPrompt('legitimate external prompt after save');
      expect(autoSave.prompt()).toBe('legitimate external prompt after save');
      expect(autoSave.saveStatus()).toBe('saved');
      expect(onSave).toHaveBeenCalledTimes(1);
    });

    it('reconciles a server prompt immediately while local state is clean', async () => {
      const [initialPrompt, setInitialPrompt] = createSignal('initial');
      const onSave = vi.fn().mockResolvedValue(undefined);

      const autoSave = createAutoSave({
        initialPrompt,
        onSave,
        debounceMs: 500,
        clock: testClock,
      });

      setInitialPrompt('external clean update');

      expect(autoSave.prompt()).toBe('external clean update');
      expect(autoSave.saveStatus()).toBe('saved');
      await Effect.runPromise(advanceTime(500));
      expect(onSave).not.toHaveBeenCalled();
    });

    it('cancels the pending debounce timer when its owner is disposed', async () => {
      const [initialPrompt] = createSignal('initial');
      const onSave = vi.fn().mockResolvedValue(undefined);

      const autoSave = createAutoSave({
        initialPrompt,
        onSave,
        debounceMs: 500,
        clock: testClock,
      });

      autoSave.scheduleAutoSave('discarded with component');
      expect(autoSave.saveStatus()).toBe('unsaved');

      disposeRoots();
      await Effect.runPromise(advanceTime(500));
      await Promise.resolve();

      expect(onSave).not.toHaveBeenCalled();
    });
  });

  describe('error handling', () => {
    it('should mark as saved even when save fails (optimistic)', async () => {
      const [initialPrompt] = createSignal('');
      const onSave = vi.fn().mockRejectedValue(new Error('Network error'));

      const autoSave = createAutoSave({
        initialPrompt,
        onSave,
        debounceMs: 500,
        clock: testClock,
      });

      autoSave.scheduleAutoSave('test');

      // Advance time to trigger save
      await Effect.runPromise(advanceTime(500));

      // Wait for async save to complete
      await new Promise(resolve => setTimeout(resolve, 10));

      // Should optimistically mark as saved despite error
      expect(autoSave.saveStatus()).toBe('saved');
      expect(onSave).toHaveBeenCalledTimes(1);
    });
  });

  describe('no-op scenarios', () => {
    it('should not save if value equals last saved value', async () => {
      const [initialPrompt] = createSignal('initial');
      const onSave = vi.fn().mockResolvedValue(undefined);

      const autoSave = createAutoSave({
        initialPrompt,
        onSave,
        debounceMs: 500,
        clock: testClock,
      });

      // Change to same value as initial
      autoSave.scheduleAutoSave('initial');

      // Should immediately mark as saved without scheduling timeout
      expect(autoSave.saveStatus()).toBe('saved');

      // Advance time
      await Effect.runPromise(advanceTime(500));

      // Wait for any potential async operations
      await new Promise(resolve => setTimeout(resolve, 0));

      // Should never call onSave
      expect(onSave).not.toHaveBeenCalled();
    });

    it('should clear pending timeout when value changes to last saved value', async () => {
      const [initialPrompt] = createSignal('initial');
      const onSave = vi.fn().mockResolvedValue(undefined);

      const autoSave = createAutoSave({
        initialPrompt,
        onSave,
        debounceMs: 500,
        clock: testClock,
      });

      // Make a change
      autoSave.scheduleAutoSave('changed');
      expect(autoSave.saveStatus()).toBe('unsaved');

      // Change back to initial value
      autoSave.scheduleAutoSave('initial');
      expect(autoSave.saveStatus()).toBe('saved');

      // Advance time
      await Effect.runPromise(advanceTime(500));

      // Wait for any potential async operations
      await new Promise(resolve => setTimeout(resolve, 0));

      // Should never call onSave
      expect(onSave).not.toHaveBeenCalled();
    });
  });

  describe('prompt value synchronization', () => {
    it('should expose current prompt value', () => {
      const [initialPrompt] = createSignal('initial');
      const onSave = vi.fn();

      const autoSave = createAutoSave({
        initialPrompt,
        onSave,
        clock: testClock,
      });

      expect(autoSave.prompt()).toBe('initial');

      autoSave.scheduleAutoSave('updated');
      expect(autoSave.prompt()).toBe('updated');
    });
  });

  describe('custom debounce timing', () => {
    it('should respect custom debounce delay', async () => {
      const [initialPrompt] = createSignal('');
      const onSave = vi.fn().mockResolvedValue(undefined);

      const autoSave = createAutoSave({
        initialPrompt,
        onSave,
        debounceMs: 1000, // Custom 1s delay
        clock: testClock,
      });

      autoSave.scheduleAutoSave('test');

      // Advance by 500ms - should not save
      await Effect.runPromise(advanceTime(500));
      expect(onSave).not.toHaveBeenCalled();

      // Advance by another 500ms (total 1000ms) - should save
      await Effect.runPromise(advanceTime(500));

      // Wait for async save to complete
      await new Promise(resolve => setTimeout(resolve, 0));

      expect(onSave).toHaveBeenCalledTimes(1);
    });

    it('should use default 500ms debounce when not specified', async () => {
      const [initialPrompt] = createSignal('');
      const onSave = vi.fn().mockResolvedValue(undefined);

      const autoSave = createAutoSave({
        initialPrompt,
        onSave,
        // debounceMs not specified - should default to 500
        clock: testClock,
      });

      autoSave.scheduleAutoSave('test');

      // Advance by 500ms - should save
      await Effect.runPromise(advanceTime(500));

      // Wait for async save to complete
      await new Promise(resolve => setTimeout(resolve, 0));

      expect(onSave).toHaveBeenCalledTimes(1);
    });
  });
});
