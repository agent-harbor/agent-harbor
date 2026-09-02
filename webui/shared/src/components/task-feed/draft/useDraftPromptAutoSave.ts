/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { Accessor } from 'solid-js';
import { createEffect, createSignal, onCleanup, untrack } from 'solid-js';
import { Effect } from 'effect';

import type { Clock, TimeoutHandle } from '../../../services/clock.js';
import type { SaveStatusType } from './SaveStatus.js';

type UseDraftPromptAutoSaveOptions = {
  initialPrompt: Accessor<string>;
  onSave: (prompt: string) => Promise<void> | void;
  debounceMs?: number;
  clock: Clock;
};

type DraftPromptAutoSaveResult = {
  prompt: Accessor<string>;
  saveStatus: Accessor<SaveStatusType>;
  scheduleAutoSave: (value: string) => void;
};

export const useDraftPromptAutoSave = (
  options: UseDraftPromptAutoSaveOptions,
): DraftPromptAutoSaveResult => {
  const debounceMs = options.debounceMs ?? 500;
  const [prompt, setPrompt] = createSignal(options.initialPrompt());
  const [lastSavedPrompt, setLastSavedPrompt] = createSignal(options.initialPrompt());
  const [saveStatus, setSaveStatus] = createSignal<SaveStatusType>('saved');
  const [currentRequestId, setCurrentRequestId] = createSignal<number | null>(null);
  const [timeoutId, setTimeoutId] = createSignal<TimeoutHandle | undefined>();

  let nextRequestId = 1;

  const clearExistingTimeout = () => {
    const existing = timeoutId();
    if (existing !== undefined) {
      Effect.runSync(options.clock.clearTimeout(existing));
      setTimeoutId(undefined);
    }
  };

  const scheduleAutoSave = (value: string) => {
    setPrompt(value);

    if (value === lastSavedPrompt()) {
      clearExistingTimeout();
      setSaveStatus('saved');
      return;
    }

    clearExistingTimeout();

    const requestId = nextRequestId++;
    setCurrentRequestId(requestId);
    setSaveStatus('unsaved');

    const timeout = Effect.runSync(
      options.clock.setTimeout(async () => {
        if (currentRequestId() !== requestId) {
          return;
        }

        setSaveStatus('saving');

        try {
          await options.onSave(prompt());
          if (currentRequestId() !== requestId) {
            return;
          }
          setLastSavedPrompt(prompt());
          setSaveStatus('saved');
        } catch {
          if (currentRequestId() === requestId) {
            // Optimistically mark as saved to avoid trapping the user in error state.
            setLastSavedPrompt(prompt());
            setSaveStatus('saved');
          }
        }

        if (timeoutId() === timeout) {
          setTimeoutId(undefined);
        }
      }, debounceMs),
    );

    setTimeoutId(timeout);
  };

  createEffect(() => {
    const incoming = options.initialPrompt();

    // Server refreshes can replace the backing DraftTask while an edit is still
    // local. Reconcile only from a clean state so a stale response cannot erase
    // the dirty value or cancel its pending/in-flight save. `untrack` is
    // intentional: an ignored publication must not be replayed merely because
    // the local save later transitions back to `saved`; a subsequent upstream
    // publication will run this effect again and reconcile normally.
    untrack(() => {
      if (saveStatus() !== 'saved') {
        return;
      }

      setPrompt(incoming);
      setLastSavedPrompt(incoming);
      setSaveStatus('saved');
    });
  });

  onCleanup(() => {
    clearExistingTimeout();
  });

  return {
    prompt,
    saveStatus,
    scheduleAutoSave,
  };
};
