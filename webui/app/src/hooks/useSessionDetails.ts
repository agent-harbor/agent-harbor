/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * useSessionDetails -- Orchestrating hook for the task details page.
 *
 * This hook composes `useActivityTimeline` and `useModifiedFiles` to provide
 * a single integration point for all SSE-driven state in the task details view.
 *
 * **Architecture Pattern**: Facade hook that orchestrates multiple SSE-to-ViewModel
 * adapters. Each sub-hook manages its own SSE subscription (the SSE manager
 * deduplicates connections per session, so multiple hooks subscribing to the
 * same session share a single EventSource).
 *
 * **Key Responsibilities**:
 * - Provide the ActivityTimelineVM for the timeline panel
 * - Provide the ModifiedFilesVM for the modified files panel
 * - Track session status (running, completed, etc.)
 * - Handle connection errors centrally
 *
 * **Usage**:
 * ```typescript
 * const details = useSessionDetails(() => sessionId);
 *
 * // Activity timeline
 * const cards = details.timeline().cards;
 *
 * // Modified files
 * const files = details.modifiedFiles().filteredFiles;
 *
 * // Connection state
 * const state = details.connectionState();
 * ```
 */

import { createSignal, createMemo, type Accessor } from 'solid-js';
import {
  useActivityTimeline,
  type SSEConnectionState,
  type UseActivityTimelineResult,
} from './useActivityTimeline';
import { useModifiedFiles, type UseModifiedFilesResult } from './useModifiedFiles';
import type { ActivityTimelineVM } from '~/viewmodel/activity-timeline-vm';
import type { ModifiedFilesVM } from '~/viewmodel/modified-files-vm';

// =============================================================================
// Types
// =============================================================================

/**
 * Return type for the useSessionDetails hook.
 */
export interface UseSessionDetailsResult {
  /** Accessor to the ActivityTimelineVM instance */
  timeline: Accessor<ActivityTimelineVM>;

  /** Accessor to the ModifiedFilesVM instance */
  modifiedFiles: Accessor<ModifiedFilesVM>;

  /** Whether the timeline is in initial loading state */
  isLoading: Accessor<boolean>;

  /** Current connection error (null if no error) */
  error: Accessor<Error | null>;

  /** Current SSE connection state */
  connectionState: Accessor<SSEConnectionState>;

  /** Trigger for reactive updates from the timeline */
  timelineUpdateTrigger: Accessor<number>;

  /** Trigger for reactive updates from modified files */
  filesUpdateTrigger: Accessor<number>;

  /** Manually trigger reconnection */
  reconnect: () => void;

  /** Whether the session is in a terminal state (completed, failed, cancelled) */
  isTerminal: Accessor<boolean>;
}

/**
 * Options for the useSessionDetails hook.
 */
export interface UseSessionDetailsOptions {
  /** Whether to auto-subscribe on mount (default: true) */
  autoSubscribe?: boolean;

  /** Callback when connection state changes */
  onConnectionStateChange?: (state: SSEConnectionState) => void;

  /** Callback when an error occurs */
  onError?: (error: Error) => void;
}

// =============================================================================
// Hook Implementation
// =============================================================================

/**
 * Orchestrating hook for the task details page.
 *
 * Composes `useActivityTimeline` and `useModifiedFiles` to provide unified
 * access to all SSE-driven state. The SSE manager ensures that multiple
 * hooks subscribing to the same session share a single EventSource connection.
 *
 * @param sessionId - The session ID to subscribe to (or undefined to skip)
 * @param options - Configuration options
 * @returns Object containing all session detail state and controls
 */
export function useSessionDetails(
  sessionId: Accessor<string | undefined>,
  options: UseSessionDetailsOptions = {},
): UseSessionDetailsResult {
  const { autoSubscribe = true, onConnectionStateChange, onError } = options;

  // Track terminal state based on status events.
  // The setter is prefixed with _ because terminal state detection will be
  // implemented in a future milestone when we handle status_changed SSE events.
  const [isTerminal, _setIsTerminal] = createSignal(false);

  // Use the activity timeline hook for the main activity feed
  const timelineResult: UseActivityTimelineResult = useActivityTimeline(sessionId, {
    autoSubscribe,
    onConnectionStateChange: state => {
      onConnectionStateChange?.(state);
    },
    onError: err => {
      onError?.(err);
    },
  });

  // Use the modified files hook for the file panel
  const filesResult: UseModifiedFilesResult = useModifiedFiles(sessionId, {
    autoSubscribe,
  });

  // Create a memo for isTerminal based on connection state
  // When the session reaches a terminal state, SSE events will stop arriving
  // and the connection may close. We detect this through the connection state.
  const isTerminalMemo = createMemo(() => {
    // Check connection state - if we were connected and are now disconnected,
    // the session may have completed
    return isTerminal();
  });

  return {
    timeline: timelineResult.timeline,
    modifiedFiles: filesResult.modifiedFiles,
    isLoading: timelineResult.isLoading,
    error: timelineResult.error,
    connectionState: timelineResult.connectionState,
    timelineUpdateTrigger: timelineResult.updateTrigger,
    filesUpdateTrigger: filesResult.updateTrigger,
    reconnect: timelineResult.reconnect,
    isTerminal: isTerminalMemo,
  };
}
