/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SSE-to-ViewModel Adapter Hook: useContextFiles
 *
 * Subscribes to SSE events for a session, extracts context_files events,
 * and maintains a ContextFilesVM for the View layer to consume.
 *
 * **Usage**:
 * ```typescript
 * const { contextFiles, updateTrigger } = useContextFiles(() => sessionId);
 *
 * // Access the context files
 * const grouped = contextFiles().grouped;
 * const count = contextFiles().totalCount;
 * ```
 */

import { createSignal, createEffect, onCleanup, createMemo, type Accessor } from 'solid-js';
import { subscribeToSession } from '~/lib/sse-manager';
import { type SessionEvent, type ContextFilesEvent, isContextFilesEvent } from '~/lib/api';
import { ContextFilesVM } from '@agent-harbor/webui-shared/viewmodel/context-files-vm';

// =============================================================================
// Types
// =============================================================================

/**
 * Return type for the useContextFiles hook.
 */
export interface UseContextFilesResult {
  /** Accessor to the ContextFilesVM instance */
  contextFiles: Accessor<ContextFilesVM>;

  /** Trigger for reactive updates (incremented on each relevant event) */
  updateTrigger: Accessor<number>;
}

/**
 * Options for the useContextFiles hook.
 */
export interface UseContextFilesOptions {
  /**
   * The session event subscription. Defaults to the app's SSE manager; the task
   * details page passes its services' subscription (WTA-AREQ4) so a story or a
   * test can supply a fake.
   */
  subscribe?: typeof subscribeToSession;
  /** Whether to auto-subscribe on mount (default: true) */
  autoSubscribe?: boolean;
}

// =============================================================================
// Hook Implementation
// =============================================================================

/**
 * SolidJS hook that manages SSE-to-ContextFilesVM integration.
 *
 * Subscribes to SSE events for a session and maintains a ContextFilesVM
 * that tracks files currently loaded in the agent's context.
 *
 * @param sessionId - The session ID to subscribe to (or undefined to skip subscription)
 * @param options - Configuration options
 * @returns Object containing contextFiles VM and reactive trigger
 */
export function useContextFiles(
  sessionId: Accessor<string | undefined>,
  options: UseContextFilesOptions = {},
): UseContextFilesResult {
  const subscribeToEvents = options.subscribe ?? subscribeToSession;
  const { autoSubscribe = true } = options;

  // The ViewModel instance
  const vm = new ContextFilesVM();

  // Reactive trigger
  const [updateTrigger, setUpdateTrigger] = createSignal(0);

  // Unsubscribe function ref
  let unsubscribe: (() => void) | null = null;

  /**
   * Trigger a reactive update after modifying the VM.
   */
  function triggerUpdate() {
    setUpdateTrigger(n => n + 1);
  }

  /**
   * Handle an SSE event by extracting context file changes.
   */
  function handleSSEEvent(event: SessionEvent) {
    if (isContextFilesEvent(event)) {
      const e = event as ContextFilesEvent;
      vm.applyEvent(
        e.kind,
        e.files.map(f => ({
          path: f.path,
          contentHash: f.contentHash,
          reason: f.reason as 'requested' | 'agents_md' | 'referenced_guide',
        })),
      );
      triggerUpdate();
    }
  }

  /**
   * Subscribe to SSE events for the session.
   */
  function subscribe(sid: string) {
    if (unsubscribe) {
      unsubscribe();
      unsubscribe = null;
    }

    // Subscribe to SSE events using the centralized SSE manager
    unsubscribe = subscribeToEvents(sid, handleSSEEvent);
  }

  /**
   * Clean up resources.
   */
  function cleanup() {
    if (unsubscribe) {
      unsubscribe();
      unsubscribe = null;
    }
  }

  // Effect to manage subscription based on sessionId changes
  createEffect(() => {
    const sid = sessionId();

    if (sid && autoSubscribe) {
      subscribe(sid);
    } else {
      cleanup();
    }
  });

  // Cleanup on unmount
  onCleanup(cleanup);

  // Return a memo that always returns the same VM instance
  // but triggers updates when the trigger signal changes
  const contextFiles = createMemo(() => {
    updateTrigger();
    return vm;
  });

  return {
    contextFiles,
    updateTrigger,
  };
}
