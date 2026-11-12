/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session-event collection shared by every loop-driver strategy.
 */

import {
  collectSessionEvents,
  SessionEventCollectionTimeoutError,
  type SessionEvent,
} from '@agent-harbor/sse-client';

// `finished` (the work ended, resources still held) and `reclaimed` (resources
// released) are terminal too. They are the resource-axis half of the session
// taxonomy added in M3 of
// `milestones/2026-10-01-agentic-ux-improvements.milestones.org`, and they must be
// on every terminal list: a waiter that does not know them keeps waiting on a
// session that will never change again. Mirrors
// `SessionStatus::is_terminal` in `crates/ah-rest-api-contract/src/types.rs`.
const TERMINAL_SESSION_STATUSES = new Set([
  'completed',
  'failed',
  'cancelled',
  'stopped',
  'interrupted',
  'finished',
  'reclaimed',
]);
const ACTIVE_SESSION_STATUSES = new Set([
  'queued',
  'provisioning',
  'running',
  'pausing',
  'paused',
  'resuming',
  'stopping',
]);

/**
 * Schedule a direct-process deadline only when the operator supplied one.
 * Keeping the unbounded branch here prevents individual runners from passing
 * `undefined` to `setTimeout`, which Node interprets as an immediate timer.
 */
export function scheduleSessionDeadline(
  timeoutMs: number | undefined,
  onTimeout: () => void,
): ReturnType<typeof setTimeout> | null {
  if (
    timeoutMs !== undefined &&
    (!Number.isSafeInteger(timeoutMs) || timeoutMs <= 0 || timeoutMs > 2_147_483_647)
  ) {
    throw new RangeError('timeoutMs must be a positive safe integer no greater than 2147483647');
  }
  return timeoutMs === undefined ? null : setTimeout(onTimeout, timeoutMs);
}

/** Timeout/caller-cancellation state for a directly spawned curated child. */
export interface DirectChildSupervision {
  readonly timedOut: boolean;
  readonly aborted: boolean;
  start(): void;
  cleanup(): void;
}

/** Result classification for a curated child after its process closes. */
export interface DirectChildExitOutcome {
  success: boolean;
  finalStatus: string;
  error?: string;
}

/**
 * Classify a direct child without treating an ordinary failure as our timeout,
 * or treating caller cancellation as a resumable iteration cap.
 */
export function classifyDirectChildExit(args: {
  code: number | null;
  timedOut: boolean;
  aborted: boolean;
  stderr: string;
}): DirectChildExitOutcome {
  if (args.aborted) {
    return { success: false, finalStatus: 'cancelled', error: 'Loop cancelled' };
  }
  if (args.code === 0) {
    return { success: true, finalStatus: 'completed' };
  }
  if (args.timedOut && (args.code === 143 || args.code === null)) {
    return { success: true, finalStatus: 'timeout (cap reached, work-in-progress preserved)' };
  }

  const finalStatus = `failed (exit ${args.code})`;
  return { success: false, finalStatus, error: args.stderr || finalStatus };
}

/**
 * Supervise a direct child without conflating its two termination sources.
 *
 * An operator deadline is a resumable curated-loop cap. A loop abort is not:
 * it must stop the child promptly and remain cancellation even if the timeout
 * would otherwise expire before the process emits `close`.
 */
export function createDirectChildSupervision(args: {
  timeoutMs: number | undefined;
  signal?: AbortSignal | undefined;
  terminate: () => void;
  onTimeout: () => void;
}): DirectChildSupervision {
  let timeoutHandle: ReturnType<typeof setTimeout> | null = null;
  let timedOut = false;
  let aborted = false;
  let started = false;
  let cleaned = false;

  const terminate = () => {
    try {
      args.terminate();
    } catch {
      // A child can exit between the lifecycle event and kill(2). Its close or
      // error event still owns the result, so this race needs no second error.
    }
  };
  const onAbort = () => {
    if (timedOut || aborted) return;
    aborted = true;
    if (timeoutHandle !== null) {
      clearTimeout(timeoutHandle);
      timeoutHandle = null;
    }
    terminate();
  };

  return {
    get timedOut() {
      return timedOut;
    },
    get aborted() {
      return aborted;
    },
    start() {
      if (started || cleaned) return;
      started = true;
      if (args.signal?.aborted) {
        onAbort();
        return;
      }
      args.signal?.addEventListener('abort', onAbort, { once: true });
      timeoutHandle = scheduleSessionDeadline(args.timeoutMs, () => {
        if (aborted) return;
        timedOut = true;
        args.onTimeout();
        terminate();
      });
    },
    cleanup() {
      if (cleaned) return;
      cleaned = true;
      if (timeoutHandle !== null) {
        clearTimeout(timeoutHandle);
        timeoutHandle = null;
      }
      args.signal?.removeEventListener('abort', onAbort);
    },
  };
}

/**
 * Collect a session's events, then reconcile a collection failure with the
 * durable REST status.
 *
 * SSE is a notification channel, not the lifecycle authority. A completion or
 * failure can be persisted immediately before the event connection fails or an
 * explicit operator deadline fires. In that race, the durable terminal status
 * wins. If REST still reports a non-terminal session, the original collection
 * error remains authoritative; an explicit timeout is a real deadline and a
 * transport failure must not be mistaken for completion.
 * When an explicit deadline expires and REST still reports an active session,
 * cancellation is attempted before the typed timeout error is preserved.
 *
 * `timeoutMs === undefined` is the unbounded mode. It is passed through as
 * `undefined`, so the SSE client does not schedule a deadline timer.
 */
export async function collectSessionEventsWithStatusFallback(args: {
  eventsUrl: string;
  sessionId: string;
  timeoutMs: number | undefined;
  signal?: AbortSignal | undefined;
  getSession: (id: string) => Promise<{ status: string }>;
  cancelSession: (id: string) => Promise<void>;
  collectEvents?: (
    eventsUrl: string,
    timeoutMs?: number,
    signal?: AbortSignal,
  ) => Promise<SessionEvent[]>;
  log?: (message: string) => void;
}): Promise<{ events: SessionEvent[]; finalStatus: string }> {
  const collectEvents = args.collectEvents ?? collectSessionEvents;

  try {
    const events = await collectEvents(args.eventsUrl, args.timeoutMs, args.signal);
    return {
      events,
      finalStatus: finalStatusFromEvents(events),
    };
  } catch (collectionError) {
    // Caller cancellation is neither a transport failure nor an operator
    // deadline. The loop driver's cancel path owns server-side cancellation;
    // waiting on a REST read here would make an aborted stream slow to stop.
    if (args.signal?.aborted) throw collectionError;

    let status: string;
    try {
      status = (await args.getSession(args.sessionId)).status;
    } catch (statusError) {
      args.log?.(
        `event collection failed for session ${args.sessionId}, and REST status ` +
          `reconciliation also failed: ${errorMessage(statusError)}`,
      );
      throw collectionError;
    }

    if (TERMINAL_SESSION_STATUSES.has(status)) {
      const boundary =
        collectionError instanceof SessionEventCollectionTimeoutError
          ? `the ${collectionError.timeoutMs}ms event deadline expired`
          : `the event stream failed (${errorMessage(collectionError)})`;
      args.log?.(
        `${boundary}, but REST reports session ${args.sessionId} is ${status}; ` +
          'using the durable terminal status',
      );
      return { events: [], finalStatus: status };
    }

    if (
      collectionError instanceof SessionEventCollectionTimeoutError &&
      ACTIVE_SESSION_STATUSES.has(status)
    ) {
      try {
        await args.cancelSession(args.sessionId);
      } catch (cancelError) {
        args.log?.(
          `the event deadline expired for session ${args.sessionId}, but cancelling ` +
            `the active session failed: ${errorMessage(cancelError)}`,
        );
      }
    }

    args.log?.(
      `event collection failed for session ${args.sessionId} while REST reports ` +
        `non-terminal status ${status || 'unknown'}; preserving the collection error`,
    );
    throw collectionError;
  }
}

function finalStatusFromEvents(events: SessionEvent[]): string {
  const statusEvents = events.filter(event => event.type === 'status');
  return statusEvents[statusEvents.length - 1]?.status ?? 'unknown';
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
