/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The task page's composer turn (instruction-card.md CARD-23, CARD-33):
 * whether the focused session's agent works, which the Instructions Card
 * shows as Stop beside (or in place of) Go, and the instructions the operator
 * sent meanwhile, which the feed shows as pending rows until the agent takes
 * them. The rules are `@agent-harbor/webui-shared/lib/queued-instructions`;
 * this binds them to the session's live event stream.
 */

import { createEffect, createSignal, onCleanup, untrack, type Accessor } from 'solid-js';

import {
  agentIsWorking,
  awaitingInputAfter,
  queueAfter,
  type QueuedInstruction,
  type TurnEvent,
} from '@agent-harbor/webui-shared/lib/queued-instructions';

/** Subscribes to one session's events; returns the unsubscribe. */
export type TurnEventSubscriber = (
  sessionId: string,
  callback: (event: TurnEvent) => void,
) => () => void;

export interface ComposerTurnDeps {
  /** The session whose live stream is read: undefined when none or ended. */
  liveSessionId: Accessor<string | undefined>;
  /** Its status as the page last read it (REST). */
  status: Accessor<string | undefined>;
  /** Whether REST says it waits for input (`Session.awaiting_input`). */
  restAwaitingInput: Accessor<boolean | undefined>;
  /** The page's event subscription (the multiplexed session stream). */
  subscribe: TurnEventSubscriber;
}

export interface ComposerTurn {
  /** The agent works: the session runs and does not wait for input. */
  agentWorking: Accessor<boolean>;
  /** Instructions sent while it worked, oldest first, not yet taken. */
  queued: Accessor<readonly QueuedInstruction[]>;
  /**
   * Records an instruction as queued, before it is sent: the stream may
   * report the agent taking it before the send returns.
   */
  enqueue: (text: string) => QueuedInstruction;
  /** Drops an instruction the server did not accept. */
  drop: (id: string) => void;
}

/**
 * Binds the composer's turn to the live session. The stream decides whether
 * the agent waits for input once it has said so (a turn-end hook, or the
 * agent working again); until then REST's `awaiting_input` does. A change of
 * session, or its end, clears the queue: the instructions belonged to it.
 */
export function createComposerTurn(deps: ComposerTurnDeps): ComposerTurn {
  // undefined: the stream has not spoken yet, REST's answer stands.
  const [streamAwaiting, setStreamAwaiting] = createSignal<boolean | undefined>(undefined);
  const [queued, setQueued] = createSignal<readonly QueuedInstruction[]>([]);
  let nextId = 0;

  createEffect(() => {
    const sessionId = deps.liveSessionId();
    setStreamAwaiting(undefined);
    setQueued([]);
    if (!sessionId) return;
    // Only the session id re-subscribes: whatever the subscription reads is
    // not tracked by this effect.
    const unsubscribe = untrack(() =>
      deps.subscribe(sessionId, event => {
        const before = streamAwaiting() ?? untrack(deps.restAwaitingInput) ?? false;
        const after = awaitingInputAfter(before, event);
        if (after !== before || streamAwaiting() !== undefined) setStreamAwaiting(after);
        setQueued(current => queueAfter(current, event));
      }),
    );
    onCleanup(unsubscribe);
  });

  const agentWorking = () =>
    deps.liveSessionId() !== undefined &&
    agentIsWorking(deps.status(), streamAwaiting() ?? deps.restAwaitingInput() ?? false);

  return {
    agentWorking,
    queued,
    enqueue: text => {
      nextId += 1;
      const item: QueuedInstruction = { id: `queued-${nextId}`, text };
      setQueued(current => [...current, item]);
      return item;
    },
    drop: id => setQueued(current => current.filter(item => item.id !== id)),
  };
}
