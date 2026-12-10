/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The task page's composer turn (instruction-card.md CARD-23, CARD-33): the
 * focused session's agent works while it runs and does not wait for input,
 * and an instruction sent meanwhile stays queued until the agent takes it.
 * Driven through a stand-in event stream, as the page's services deliver it.
 */

import { createRoot, createSignal } from 'solid-js';
import { afterEach, describe, expect, it } from 'vitest';

import type { TurnEvent } from '@agent-harbor/webui-shared/lib/queued-instructions';
import { createComposerTurn } from '../composer-turn';

/** A stand-in session stream: delivers to the current subscriber. */
function createStream() {
  const subscribers = new Map<string, Set<(event: TurnEvent) => void>>();
  const subscribed: string[] = [];
  return {
    subscribed,
    subscribe: (sessionId: string, callback: (event: TurnEvent) => void) => {
      subscribed.push(sessionId);
      const set = subscribers.get(sessionId) ?? new Set();
      set.add(callback);
      subscribers.set(sessionId, set);
      return () => set.delete(callback);
    },
    emit: (sessionId: string, event: TurnEvent) => {
      for (const callback of subscribers.get(sessionId) ?? []) callback(event);
    },
    listeners: (sessionId: string) => subscribers.get(sessionId)?.size ?? 0,
  };
}

let dispose: (() => void) | undefined;
afterEach(() => {
  dispose?.();
  dispose = undefined;
});

function setUp(initial: { status?: string; awaiting?: boolean } = {}) {
  const stream = createStream();
  const [liveSessionId, setLiveSessionId] = createSignal<string | undefined>('s1');
  const [status, setStatus] = createSignal<string | undefined>(initial.status ?? 'running');
  const [restAwaiting, setRestAwaiting] = createSignal<boolean | undefined>(initial.awaiting);
  const turn = createRoot(d => {
    dispose = d;
    return createComposerTurn({
      liveSessionId,
      status,
      restAwaitingInput: restAwaiting,
      subscribe: stream.subscribe,
    });
  });
  return { stream, turn, setLiveSessionId, setStatus, setRestAwaiting };
}

describe('createComposerTurn', () => {
  it('the agent works while the session runs and does not wait for input', () => {
    const { stream, turn, setStatus } = setUp();
    expect(stream.subscribed).toEqual(['s1']);
    expect(turn.agentWorking()).toBe(true);

    stream.emit('s1', { type: 'session_awaiting_input' });
    expect(turn.agentWorking()).toBe(false);
    stream.emit('s1', { type: 'tool_use' });
    expect(turn.agentWorking()).toBe(true);

    setStatus('paused');
    expect(turn.agentWorking()).toBe(false);
  });

  it("REST's awaiting_input stands until the stream says otherwise", () => {
    const { stream, turn, setRestAwaiting } = setUp({ awaiting: true });
    expect(turn.agentWorking()).toBe(false);
    // An event that says nothing about the turn leaves REST's answer.
    stream.emit('s1', { type: 'thinking' });
    expect(turn.agentWorking()).toBe(false);
    setRestAwaiting(false);
    expect(turn.agentWorking()).toBe(true);
    // The stream has spoken: it decides from now on.
    stream.emit('s1', { type: 'session_awaiting_input' });
    setRestAwaiting(false);
    expect(turn.agentWorking()).toBe(false);
  });

  it('a queued instruction stays pending until the agent takes it', () => {
    const { stream, turn } = setUp();
    const first = turn.enqueue('Also update the changelog');
    turn.enqueue('Then commit');
    expect(turn.queued().map(item => item.text)).toEqual([
      'Also update the changelog',
      'Then commit',
    ]);
    expect(first.id).not.toBe(turn.queued()[1]!.id);

    // Another participant's message is not ours.
    stream.emit('s1', { type: 'user_input', content: 'A colleague writes' });
    expect(turn.queued()).toHaveLength(2);

    stream.emit('s1', { type: 'user_input', content: 'Also update the changelog' });
    expect(turn.queued().map(item => item.text)).toEqual(['Then commit']);
  });

  it('an instruction the server refused is dropped', () => {
    const { turn } = setUp();
    const item = turn.enqueue('Refused');
    turn.enqueue('Kept');
    turn.drop(item.id);
    expect(turn.queued().map(entry => entry.text)).toEqual(['Kept']);
  });

  it('a change of session, or its end, clears the queue and reads the new stream', () => {
    const { stream, turn, setLiveSessionId } = setUp();
    turn.enqueue('For s1');
    stream.emit('s1', { type: 'session_awaiting_input' });
    expect(turn.agentWorking()).toBe(false);

    setLiveSessionId('s2');
    expect(stream.subscribed).toEqual(['s1', 's2']);
    expect(stream.listeners('s1')).toBe(0);
    expect(turn.queued()).toEqual([]);
    // The new session's stream has not spoken: s1's turn end does not carry over.
    expect(turn.agentWorking()).toBe(true);

    turn.enqueue('For s2');
    setLiveSessionId(undefined);
    expect(turn.queued()).toEqual([]);
    expect(turn.agentWorking()).toBe(false);
  });
});
