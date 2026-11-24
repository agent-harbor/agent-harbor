/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M5: useTokenUsage — SSE-to-ViewModel adapter hook for token accumulation.
 *
 * Subscribes to SSE events for a session, filters for TurnComplete events,
 * feeds them to a TokenUsageVM, and publishes snapshots to the TokenUsageContext
 * so that the Footer (which lives in the persistent layout) can display them.
 *
 * **Architecture Pattern**: This follows the same SSE-to-ViewModel adapter
 * pattern used by `useActivityTimeline` and `useModifiedFiles`. The SSE
 * manager deduplicates connections per session, so this hook shares the
 * same EventSource with other session hooks.
 *
 * **Lifecycle**: This hook should be called from the task details page.
 * On mount, it subscribes to SSE events. On cleanup, it unsubscribes
 * and clears the context (so the Footer hides the token display).
 *
 * **Usage**:
 * ```typescript
 * // In task details page:
 * useTokenUsage(() => sessionId);
 *
 * // The Footer reads from TokenUsageContext automatically
 * ```
 */

import { createEffect, onCleanup, type Accessor } from 'solid-js';
import { subscribeToSession } from '~/lib/sse-manager';
import { type SessionEvent, isTurnCompleteEvent } from '~/lib/api';
import {
  TokenUsageVM,
  DEFAULT_MAX_TOKENS,
} from '@agent-harbor/webui-shared/viewmodel/token-usage-vm';
import { useTokenUsageContext, type TokenUsageSnapshot } from '~/contexts/TokenUsageContext';

// =============================================================================
// Types
// =============================================================================

/**
 * Options for the useTokenUsage hook.
 */
export interface UseTokenUsageOptions {
  /**
   * The session event subscription. Defaults to the app's SSE manager; the task
   * details page passes its services' subscription (WTA-AREQ4) so a story or a
   * test can supply a fake.
   */
  subscribe?: typeof subscribeToSession;
  /**
   * Maximum context window size in tokens.
   *
   * Defaults to DEFAULT_MAX_TOKENS (200,000).
   * Can be overridden based on the model being used.
   */
  maxTokens?: number;

  /**
   * Whether to auto-subscribe on mount (default: true).
   */
  autoSubscribe?: boolean;
}

// =============================================================================
// Hook Implementation
// =============================================================================

/**
 * SSE-to-ViewModel adapter hook for token usage accumulation.
 *
 * Subscribes to SSE events for the given session, accumulates token counts
 * from TurnComplete events into a TokenUsageVM, and publishes reactive
 * snapshots to the TokenUsageContext for the Footer to consume.
 *
 * When the session ID changes, the VM is reset and a new subscription is
 * created. When the component unmounts, the subscription is cleaned up
 * and the context is cleared.
 *
 * @param sessionId - Reactive accessor for the session ID (undefined to skip)
 * @param options - Configuration options
 */
export function useTokenUsage(
  sessionId: Accessor<string | undefined>,
  options: UseTokenUsageOptions = {},
): void {
  const subscribeToEvents = options.subscribe ?? subscribeToSession;
  const { maxTokens = DEFAULT_MAX_TOKENS, autoSubscribe = true } = options;
  const { setTokenUsage } = useTokenUsageContext();

  // Create the ViewModel instance. This is mutable and accumulates state.
  const vm = new TokenUsageVM({ maxTokens });

  // Track the current unsubscribe function for cleanup
  let unsubscribe: (() => void) | null = null;

  /**
   * Extracts a snapshot from the VM and publishes it to the context.
   *
   * Called after each TurnComplete event is processed.
   */
  function publishSnapshot(): void {
    const snapshot: TokenUsageSnapshot = {
      totalInputTokens: vm.totalInputTokens,
      totalOutputTokens: vm.totalOutputTokens,
      totalTokens: vm.totalTokens,
      percentage: vm.percentage,
      usageLevel: vm.usageLevel,
      displayText: vm.displayText,
      tooltipContent: vm.tooltipContent,
    };
    setTokenUsage(snapshot);
  }

  /**
   * Handles incoming SSE events, filtering for TurnComplete.
   */
  function handleEvent(event: SessionEvent): void {
    if (isTurnCompleteEvent(event)) {
      vm.handleTurnComplete({
        input_tokens: event.input_tokens,
        output_tokens: event.output_tokens,
      });
      publishSnapshot();
    }
  }

  /**
   * Tears down the current SSE subscription and clears the context.
   */
  function cleanup(): void {
    if (unsubscribe) {
      unsubscribe();
      unsubscribe = null;
    }
    setTokenUsage(null);
  }

  if (autoSubscribe) {
    // Reactive effect: re-runs when sessionId changes
    createEffect(() => {
      const id = sessionId();

      // Clean up previous subscription
      if (unsubscribe) {
        unsubscribe();
        unsubscribe = null;
      }

      // Reset the VM for the new session
      vm.reset();

      if (!id) {
        // No session selected — clear the context
        setTokenUsage(null);
        return;
      }

      // Subscribe to SSE events for this session.
      // The SSE manager deduplicates connections, so this shares the
      // EventSource with useActivityTimeline and useModifiedFiles.
      unsubscribe = subscribeToEvents(id, handleEvent);
    });
  }

  // Clear the context when the component that owns this hook unmounts.
  // This ensures the Footer hides the token display when navigating away
  // from the task details page.
  onCleanup(cleanup);
}
