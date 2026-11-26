/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SSE-to-ViewModel Adapter Hook: useModifiedFiles
 *
 * This hook bridges SSE events to the ModifiedFilesVM, maintaining a
 * reactive list of files modified during a session's lifetime.
 *
 * **Architecture Pattern**: Subscribes to SSE events for a session,
 * extracts file_edit events, and accumulates them into a ModifiedFilesVM
 * for the View layer to consume.
 *
 * **Key Responsibilities**:
 * - Subscribe to SSE events for a session
 * - Extract file_edit events and convert to ModifiedFileEntry format
 * - Merge edits to the same file (accumulate line counts)
 * - Provide reactive access to the ModifiedFilesVM
 *
 * **Usage**:
 * ```typescript
 * const { modifiedFiles, updateTrigger } = useModifiedFiles(() => sessionId);
 *
 * // Access the modified files
 * const files = modifiedFiles().filteredFiles;
 * const totalAdded = modifiedFiles().totalLinesAdded;
 * ```
 */

import { createSignal, createEffect, onCleanup, createMemo, type Accessor } from 'solid-js';
import { subscribeToSession } from '~/lib/sse-manager';
import { type SessionEvent, isFileEditEvent, isFileReadEvent } from '~/lib/api';
import {
  ModifiedFilesVM,
  type ModifiedFileEntry,
  type FileStatus,
} from '@agent-harbor/webui-shared/viewmodel/modified-files-vm';

// =============================================================================
// Types
// =============================================================================

/**
 * Return type for the useModifiedFiles hook.
 */
export interface UseModifiedFilesResult {
  /** Accessor to the ModifiedFilesVM instance */
  modifiedFiles: Accessor<ModifiedFilesVM>;

  /** Trigger for reactive updates (incremented on each relevant event) */
  updateTrigger: Accessor<number>;
}

/**
 * Options for the useModifiedFiles hook.
 */
export interface UseModifiedFilesOptions {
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
// Internal State
// =============================================================================

/**
 * Internal tracking of file edits to support merging (same file edited
 * multiple times should accumulate line counts rather than create duplicates).
 */
interface FileEditAccumulator {
  /** Map of file path to accumulated edit data */
  fileEdits: Map<string, { linesAdded: number; linesRemoved: number; editCount: number }>;
  /** Ordered list of file paths (insertion order) for stable ID generation */
  orderedPaths: string[];
}

// =============================================================================
// Conversion Utilities
// =============================================================================

/**
 * Determines the file status from accumulated edit data.
 *
 * Heuristic: if a file has only additions and no removals (and was not
 * previously known), it is likely a new file. If only removals, it is
 * likely a deletion. Otherwise, it is a modification.
 *
 * Since SSE file_edit events do not carry an explicit status field, we
 * infer it from the line counts. This is an approximation -- the
 * precise status would require diffing against the baseline, which is
 * not available via SSE alone.
 */
function inferFileStatus(linesAdded: number, linesRemoved: number): FileStatus {
  if (linesAdded > 0 && linesRemoved === 0) {
    // Could be 'added' or 'modified'. Since we cannot distinguish without
    // baseline knowledge, we default to 'modified'. The server would need
    // to send an explicit status for us to know if the file is new.
    return 'modified';
  }
  if (linesAdded === 0 && linesRemoved > 0) {
    // All lines removed and nothing added could indicate a deletion,
    // but it could also be a refactoring. Default to 'modified'.
    return 'modified';
  }
  return 'modified';
}

/**
 * Generates a stable, deterministic ID for a file entry based on its path.
 *
 * Uses a simple hash to avoid collisions while keeping IDs readable.
 */
function generateFileId(path: string): string {
  return `file-${path.replace(/[^a-zA-Z0-9]/g, '-')}`;
}

/**
 * Converts the internal accumulator state to ModifiedFileEntry array.
 */
function accumulatorToEntries(accumulator: FileEditAccumulator): ModifiedFileEntry[] {
  return accumulator.orderedPaths.map(path => {
    const data = accumulator.fileEdits.get(path)!;
    return {
      id: generateFileId(path),
      path,
      status: inferFileStatus(data.linesAdded, data.linesRemoved),
      linesAdded: data.linesAdded,
      linesRemoved: data.linesRemoved,
    };
  });
}

// =============================================================================
// Hook Implementation
// =============================================================================

/**
 * SolidJS hook that manages SSE-to-ModifiedFilesVM integration.
 *
 * Subscribes to SSE events for a session and maintains a ModifiedFilesVM
 * that tracks all file modifications during the session.
 *
 * @param sessionId - The session ID to subscribe to (or undefined to skip subscription)
 * @param options - Configuration options
 * @returns Object containing modifiedFiles VM and reactive trigger
 */
export function useModifiedFiles(
  sessionId: Accessor<string | undefined>,
  options: UseModifiedFilesOptions = {},
): UseModifiedFilesResult {
  const subscribeToEvents = options.subscribe ?? subscribeToSession;
  const { autoSubscribe = true } = options;

  // Internal accumulator for merging file edits
  const accumulator: FileEditAccumulator = {
    fileEdits: new Map(),
    orderedPaths: [],
  };

  // The ViewModel instance
  const vm = new ModifiedFilesVM({
    files: [],
    initialFilter: '',
    initialStatusFilter: 'all',
    initialSortOrder: 'alphabetical',
  });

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
   * Handle an SSE event by extracting file modifications.
   */
  function handleSSEEvent(event: SessionEvent) {
    if (isFileEditEvent(event)) {
      const path = event.file_path;
      const linesAdded = event.lines_added ?? 0;
      const linesRemoved = event.lines_removed ?? 0;

      const existing = accumulator.fileEdits.get(path);
      if (existing) {
        // Accumulate into existing entry
        existing.linesAdded += linesAdded;
        existing.linesRemoved += linesRemoved;
        existing.editCount += 1;
      } else {
        // New file path
        accumulator.fileEdits.set(path, { linesAdded, linesRemoved, editCount: 1 });
        accumulator.orderedPaths.push(path);
      }

      // Update the VM with the latest accumulated entries
      vm.updateFiles(accumulatorToEntries(accumulator));
      triggerUpdate();
      return;
    }

    // file_read events are informational but don't create "modified" entries
    // They are tracked separately in the timeline. However, we could
    // optionally track "read" files if needed in the future.
    if (isFileReadEvent(event)) {
      // Currently not tracked in modified files panel.
      // Could be added as a 'read' status in the future.
      return;
    }
  }

  /**
   * Subscribe to SSE events for the session.
   */
  function subscribe(sid: string) {
    // Clean up any existing subscription
    if (unsubscribe) {
      unsubscribe();
      unsubscribe = null;
    }

    // Reset accumulator for new session
    accumulator.fileEdits.clear();
    accumulator.orderedPaths = [];
    vm.updateFiles([]);
    triggerUpdate();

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
  const modifiedFiles = createMemo(() => {
    // Access trigger to establish reactive dependency
    updateTrigger();
    return vm;
  });

  return {
    modifiedFiles,
    updateTrigger,
  };
}
