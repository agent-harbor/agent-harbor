// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// instruction-card.md CARD-23, CARD-33: whether the agent works, and the
// instructions queued meanwhile until the agent takes them.

import { describe, expect, it } from 'vitest';

import {
  agentIsWorking,
  awaitingInputAfter,
  queueAfter,
  type QueuedInstruction,
} from './queued-instructions.js';

describe('awaitingInputAfter', () => {
  it('a turn-end hook sets it; the agent working again clears it', () => {
    expect(awaitingInputAfter(false, { type: 'session_awaiting_input' })).toBe(true);
    for (const type of ['session_resumed', 'user_input', 'tool_use', 'tool_execution']) {
      expect(awaitingInputAfter(true, { type }), type).toBe(false);
    }
  });

  it('a status in which the session can no longer act clears it; an active one leaves it', () => {
    expect(awaitingInputAfter(true, { type: 'status', status: 'completed' })).toBe(false);
    expect(awaitingInputAfter(true, { type: 'status', status: 'cancelled' })).toBe(false);
    expect(awaitingInputAfter(true, { type: 'status', status: 'running' })).toBe(true);
  });

  it('any other event leaves it', () => {
    expect(awaitingInputAfter(true, { type: 'thinking' })).toBe(true);
    expect(awaitingInputAfter(false, { type: 'thinking' })).toBe(false);
  });
});

describe('agentIsWorking', () => {
  it('only a running session that does not wait for input works', () => {
    expect(agentIsWorking('running', false)).toBe(true);
    expect(agentIsWorking('running', true)).toBe(false);
    for (const status of ['queued', 'provisioning', 'paused', 'stopping', 'completed']) {
      expect(agentIsWorking(status, false), status).toBe(false);
    }
    expect(agentIsWorking(undefined, false)).toBe(false);
  });
});

describe('queueAfter', () => {
  const queue: readonly QueuedInstruction[] = [
    { id: 'q1', text: 'Also update the changelog' },
    { id: 'q2', text: 'Then run the linter' },
    { id: 'q3', text: 'And commit' },
  ];

  it('the instruction the agent took leaves, with every one queued before it', () => {
    expect(queueAfter(queue, { type: 'user_input', content: 'Then run the linter' })).toEqual([
      { id: 'q3', text: 'And commit' },
    ]);
    expect(
      queueAfter(queue, { type: 'user_input', content: '  Also update the changelog\n' }),
    ).toEqual(queue.slice(1));
  });

  it("an agent's echo that holds queued texts (merged or wrapped) takes the last one it holds and those before it", () => {
    expect(
      queueAfter(queue, {
        type: 'user_input',
        content: 'Also update the changelog\n\nThen run the linter',
      }),
    ).toEqual([{ id: 'q3', text: 'And commit' }]);
    expect(
      queueAfter(queue, {
        type: 'user_input',
        content: '[queued] Also update the changelog (from the operator)',
      }),
    ).toEqual(queue.slice(1));
  });

  it("a short queued text is taken only by an exact echo: another's message that holds it is not ours", () => {
    const short: readonly QueuedInstruction[] = [
      { id: 's1', text: 'Run the tests and commit' },
      { id: 's2', text: 'commit' },
    ];
    expect(queueAfter(short, { type: 'user_input', content: "Don't commit yet" })).toBe(short);
    // An echo of the first, which holds the second's word, takes only the first.
    expect(
      queueAfter(short, { type: 'user_input', content: 'Please: Run the tests and commit' }),
    ).toEqual([{ id: 's2', text: 'commit' }]);
    expect(queueAfter(short, { type: 'user_input', content: ' commit ' })).toEqual([]);
  });

  it('another message, or any other event, leaves the queue (the same array)', () => {
    expect(queueAfter(queue, { type: 'user_input', content: 'A colleague writes' })).toBe(queue);
    expect(queueAfter(queue, { type: 'user_input' })).toBe(queue);
    expect(queueAfter(queue, { type: 'thinking', content: 'And commit' })).toBe(queue);
    const empty: readonly QueuedInstruction[] = [];
    expect(queueAfter(empty, { type: 'user_input', content: 'And commit' })).toBe(empty);
  });
});
