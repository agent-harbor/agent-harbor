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

/** A post that never answers: the instruction stays sent, not yet accepted. */
const pendingPost = () => new Promise<{ accepted: boolean }>(() => undefined);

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

  it("the stream's status decides once it has spoken: a page opened while queued, a pause, an end", () => {
    const { stream, turn } = setUp({ status: 'queued' });
    expect(turn.agentWorking()).toBe(false);
    stream.emit('s1', { type: 'status', status: 'running' });
    expect(turn.agentWorking()).toBe(true);
    stream.emit('s1', { type: 'status', status: 'paused' });
    expect(turn.agentWorking()).toBe(false);
    stream.emit('s1', { type: 'status', status: 'running' });
    expect(turn.agentWorking()).toBe(true);
    // REST still says running; the stream says the session ended.
    stream.emit('s1', { type: 'status', status: 'completed' });
    expect(turn.agentWorking()).toBe(false);
  });

  it('a new REST value overrides what the stream said last (a missed event, a refetch)', () => {
    // Opened while the session was queued; the stream then saw it run and pause.
    const { stream, turn, setStatus, setRestAwaiting } = setUp({
      status: 'queued',
      awaiting: true,
    });
    stream.emit('s1', { type: 'status', status: 'running' });
    stream.emit('s1', { type: 'tool_use' });
    stream.emit('s1', { type: 'status', status: 'paused' });
    expect(turn.agentWorking()).toBe(false);
    // The stream missed the resume; the page read the session again.
    setStatus('running');
    expect(turn.agentWorking()).toBe(true);

    // The stream says the turn ended; a newer REST read says it did not.
    stream.emit('s1', { type: 'session_awaiting_input' });
    expect(turn.agentWorking()).toBe(false);
    setRestAwaiting(false);
    expect(turn.agentWorking()).toBe(true);
  });

  it("REST's awaiting_input stands until the stream says otherwise", () => {
    const { stream, turn, setRestAwaiting } = setUp({ awaiting: true });
    expect(turn.agentWorking()).toBe(false);
    // An event that says nothing about the turn leaves REST's answer.
    stream.emit('s1', { type: 'thinking' });
    expect(turn.agentWorking()).toBe(false);
    setRestAwaiting(false);
    expect(turn.agentWorking()).toBe(true);
    // The stream has spoken: it decides until REST reads something new.
    stream.emit('s1', { type: 'session_awaiting_input' });
    expect(turn.agentWorking()).toBe(false);
  });

  it('a queued instruction stays pending until the agent takes it', () => {
    const { stream, turn } = setUp();
    const queue = (text: string) => turn.send(text, () => pendingPost());
    void queue('Also update the changelog');
    void queue('Then commit');
    expect(turn.queued().map(item => item.text)).toEqual([
      'Also update the changelog',
      'Then commit',
    ]);
    expect(turn.queued()[0]!.id).not.toBe(turn.queued()[1]!.id);

    // Another participant's message is not ours.
    stream.emit('s1', { type: 'user_input', content: 'A colleague writes' });
    expect(turn.queued()).toHaveLength(2);

    stream.emit('s1', { type: 'user_input', content: 'Also update the changelog' });
    expect(turn.queued().map(item => item.text)).toEqual(['Then commit']);
  });

  it('a send while the agent works is pending from before the post; one taken during the post leaves no row', async () => {
    const { stream, turn } = setUp();
    const response = await turn.send('Also update the changelog', async () => {
      // The row exists while the post is under way.
      expect(turn.queued().map(item => item.text)).toEqual(['Also update the changelog']);
      // The stream reports the agent taking it before the post returns.
      stream.emit('s1', { type: 'user_input', content: 'Also update the changelog' });
      return { accepted: true };
    });
    expect(response).toEqual({ accepted: true });
    expect(turn.queued()).toEqual([]);

    await turn.send('Then commit', async () => ({ accepted: true }));
    expect(turn.queued().map(item => item.text)).toEqual(['Then commit']);
  });

  it('a refused or failed send leaves no row; a send while the agent waits for input queues nothing', async () => {
    const { stream, turn } = setUp();
    await turn.send('Refused', async () => {
      expect(turn.queued().map(item => item.text)).toEqual(['Refused']);
      return { accepted: false };
    });
    expect(turn.queued()).toEqual([]);
    await expect(
      turn.send('Failed', async () => {
        expect(turn.queued().map(item => item.text)).toEqual(['Failed']);
        throw new Error('network');
      }),
    ).rejects.toThrow('network');
    expect(turn.queued()).toEqual([]);

    stream.emit('s1', { type: 'session_awaiting_input' });
    let posted = false;
    await turn.send('Taken at once', async () => {
      posted = true;
      expect(turn.queued()).toEqual([]);
      return { accepted: true };
    });
    expect(posted).toBe(true);
    expect(turn.queued()).toEqual([]);
  });

  it('a signal the subscription reads does not re-subscribe or clear the queue', () => {
    const stream = createStream();
    const [generation, setGeneration] = createSignal(0);
    const turn = createRoot(d => {
      dispose = d;
      return createComposerTurn({
        liveSessionId: () => 's1',
        status: () => 'running',
        restAwaitingInput: () => false,
        // A subscription that reads reactive state (as a connection manager may).
        subscribe: (sessionId, callback) => {
          generation();
          return stream.subscribe(sessionId, callback);
        },
      });
    });
    void turn.send('Kept', () => pendingPost());
    setGeneration(1);
    expect(stream.subscribed).toEqual(['s1']);
    expect(turn.queued().map(item => item.text)).toEqual(['Kept']);
  });

  it('a change of session, or its end, clears the queue and reads the new stream', () => {
    const { stream, turn, setLiveSessionId } = setUp();
    void turn.send('For s1', () => pendingPost());
    stream.emit('s1', { type: 'session_awaiting_input' });
    expect(turn.agentWorking()).toBe(false);

    setLiveSessionId('s2');
    expect(stream.subscribed).toEqual(['s1', 's2']);
    expect(stream.listeners('s1')).toBe(0);
    expect(turn.queued()).toEqual([]);
    // The new session's stream has not spoken: s1's turn end does not carry over.
    expect(turn.agentWorking()).toBe(true);

    void turn.send('For s2', () => pendingPost());
    expect(turn.queued()).toHaveLength(1);
    setLiveSessionId(undefined);
    expect(turn.queued()).toEqual([]);
    expect(turn.agentWorking()).toBe(false);
  });
});
