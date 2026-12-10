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

import { createEffect, createSignal, on, onCleanup, untrack, type Accessor } from 'solid-js';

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
  /** Its status as the page last read it (REST), until the stream reports one. */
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
   * Sends `text` through `post`. While the agent works the instruction is
   * queued (CARD-33): pending from before the post, since the stream may
   * report the agent taking it before the post returns, and dropped when the
   * server refuses it or the post fails (whose error is passed on).
   */
  send: <R extends { accepted: boolean }>(text: string, post: () => Promise<R>) => Promise<R>;
}

/**
 * Binds the composer's turn to the live session. The stream decides the
 * session's status and whether the agent waits for input once it has said
 * so (a `status` event; a turn-end hook, or the agent working again); until
 * then, and again after REST reads a new value, REST's status and
 * `awaiting_input` do: the newest word wins. A change of session, or its
 * end, clears the queue: the instructions belonged to it.
 */
export function createComposerTurn(deps: ComposerTurnDeps): ComposerTurn {
  // undefined: the stream has not spoken yet, REST's answer stands.
  const [streamAwaiting, setStreamAwaiting] = createSignal<boolean | undefined>(undefined);
  const [streamStatus, setStreamStatus] = createSignal<string | undefined>(undefined);
  const [queued, setQueued] = createSignal<readonly QueuedInstruction[]>([]);
  let nextId = 0;

  createEffect(() => {
    const sessionId = deps.liveSessionId();
    setStreamAwaiting(undefined);
    setStreamStatus(undefined);
    setQueued([]);
    if (!sessionId) return;
    // Only the session id re-subscribes: whatever the subscription reads is
    // not tracked by this effect.
    const unsubscribe = untrack(() =>
      deps.subscribe(sessionId, event =>
        // A stream may deliver inside another computation: nothing read
        // here is tracked by it.
        untrack(() => {
          const before = streamAwaiting() ?? deps.restAwaitingInput() ?? false;
          const after = awaitingInputAfter(before, event);
          if (after !== before || streamAwaiting() !== undefined) setStreamAwaiting(after);
          if (event.type === 'status' && typeof event.status === 'string') {
            setStreamStatus(event.status);
          }
          setQueued(current => queueAfter(current, event));
        }),
      ),
    );
    onCleanup(unsubscribe);
  });
  // A newer REST read (a refetch after a gap the stream may have missed)
  // overrides what the stream said last; the stream decides again from its
  // next word.
  createEffect(on(deps.status, () => setStreamStatus(undefined), { defer: true }));
  createEffect(on(deps.restAwaitingInput, () => setStreamAwaiting(undefined), { defer: true }));

  const agentWorking = () =>
    deps.liveSessionId() !== undefined &&
    agentIsWorking(
      streamStatus() ?? deps.status(),
      streamAwaiting() ?? deps.restAwaitingInput() ?? false,
    );

  const drop = (id: string) => setQueued(current => current.filter(item => item.id !== id));

  return {
    agentWorking,
    queued,
    send: async (text, post) => {
      let id: string | undefined;
      if (agentWorking()) {
        nextId += 1;
        const item: QueuedInstruction = { id: `queued-${nextId}`, text };
        id = item.id;
        setQueued(current => [...current, item]);
      }
      try {
        const response = await post();
        if (!response.accepted && id) drop(id);
        return response;
      } catch (error) {
        if (id) drop(id);
        throw error;
      }
    },
  };
}
