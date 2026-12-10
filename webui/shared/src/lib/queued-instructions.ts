/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Whether the agent of a live session works, and the instructions the
 * operator sent meanwhile (instruction-card.md CARD-23, CARD-33).
 *
 * While the agent works, the Instructions Card offers Stop beside Go, and an
 * instruction sent then is queued: the agent receives it when its current
 * turn ends. Until the agent takes it, the feed shows it as a pending row at
 * its end. These are the pure rules both the task page and the dashboard's
 * session cards follow; the subscription and the signals are the caller's.
 */

import type { Session } from '../api.js';

import { isActiveStatus } from '../state/types/index.js';

/** The fields of a session event these rules read; any event fits. */
export interface TurnEvent {
  readonly type: string;
  readonly status?: unknown;
  readonly content?: unknown;
}

/**
 * Events that show the agent took up work again, so it no longer waits for
 * input: the session resumed, an instruction reached it, or it used a tool.
 */
const RESUMING_EVENTS: ReadonlySet<string> = new Set([
  'session_resumed',
  'user_input',
  'tool_use',
  'tool_execution',
]);

/**
 * Whether the session waits for input after `event`, given that it did
 * (`current`) before it. `session_awaiting_input` (a native turn-end hook or
 * a labelled estimate) sets it; an event that shows the agent working clears
 * it, and so does a status in which the session can no longer act. Any other
 * event leaves it.
 */
export function awaitingInputAfter(current: boolean, event: TurnEvent): boolean {
  if (event.type === 'session_awaiting_input') return true;
  if (RESUMING_EVENTS.has(event.type)) return false;
  if (event.type === 'status' && !isActiveStatus(event.status as Session['status'])) return false;
  return current;
}

/**
 * Whether the agent works (CARD-33's "Agent working"): the session runs and
 * does not wait for input. A session still being placed, paused or stopping
 * has no turn under way, and an ended one none at all.
 */
export function agentIsWorking(status: string | undefined, awaitingInput: boolean): boolean {
  return status === 'running' && !awaitingInput;
}

/** An instruction sent while the agent worked, not yet taken by it. */
export interface QueuedInstruction {
  /** Unique within the page: the row's key. */
  readonly id: string;
  /** The text as it was sent. */
  readonly text: string;
}

/**
 * The queue after `event`. A `user_input` event whose content is a queued
 * instruction's text (compared without surrounding whitespace) means the
 * agent took it; it and every instruction queued before it leave the queue,
 * since the agent receives queued instructions in the order they were sent.
 * Any other event, or a `user_input` that matches none (another participant's
 * message), leaves the queue as it is; the same array is returned then, so a
 * signal holding it does not notify.
 */
export function queueAfter(
  queue: readonly QueuedInstruction[],
  event: TurnEvent,
): readonly QueuedInstruction[] {
  if (event.type !== 'user_input' || queue.length === 0) return queue;
  const content = typeof event.content === 'string' ? event.content.trim() : undefined;
  if (content === undefined) return queue;
  const taken = queue.findIndex(item => item.text.trim() === content);
  return taken < 0 ? queue : queue.slice(taken + 1);
}
