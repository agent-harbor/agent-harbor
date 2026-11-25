/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * A question's answer the server takes but cannot deliver comes back as
 * `200 { accepted: false, reason, message }` (a native TUI session whose
 * recorder could not take it, specs/Agent-Question-Automation.md § Human
 * Fallback). The client must report it as a failure with the server's reason,
 * never as a delivered answer.
 *
 * Mocks, justified: the client's `fetch` is a recording fake, because this
 * package is covered without a server.
 */

import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';
import { AnswerNotAcceptedError, assertDeliveryAccepted } from '../src/errors.js';

const BASE = 'http://example.test/api/v1';

function clientAnswering(status: number, body: unknown) {
  const fetchMock = vi.fn(
    async () =>
      new Response(body === undefined ? null : JSON.stringify(body), {
        status,
        headers: { 'Content-Type': 'application/json' },
      }),
  );
  return new ApiClient({ baseUrl: BASE, fetch: fetchMock as unknown as typeof fetch });
}

describe('an answer the server did not accept', () => {
  it('answerQuestion throws with the server message and reason on accepted:false', async () => {
    const client = clientAnswering(200, {
      sessionId: 's1',
      accepted: false,
      reason: 'no_recorder',
      message: 'The session has no recorder to take the answer.',
    });
    const error = await client
      .answerQuestion('s1', 'toolu_01', { optionIds: ['a'] })
      .catch((e: unknown) => e);
    expect(error).toBeInstanceOf(AnswerNotAcceptedError);
    expect((error as AnswerNotAcceptedError).message).toBe(
      'The session has no recorder to take the answer.',
    );
    expect((error as AnswerNotAcceptedError).reason).toBe('no_recorder');
  });

  it('falls back to stopReason and a sentence when the server sent no message', async () => {
    const client = clientAnswering(200, {
      accepted: false,
      stopReason: 'structured_prompt_unavailable',
    });
    const error = (await client
      .answerQuestion('s1', 'r1', { text: 'yes' })
      .catch((e: unknown) => e)) as AnswerNotAcceptedError;
    expect(error).toBeInstanceOf(AnswerNotAcceptedError);
    expect(error.reason).toBe('structured_prompt_unavailable');
    expect(error.message).toBe('The answer was not accepted (structured prompt unavailable).');
  });

  it('respondToFeedback throws on accepted:false and returns the body otherwise', async () => {
    await expect(
      clientAnswering(200, {
        id: 'f',
        accepted: false,
        reason: 'question_not_held',
      }).respondToFeedback('t', 'f', { response: 'x' }),
    ).rejects.toBeInstanceOf(AnswerNotAcceptedError);

    const ok = { id: 'f', taskId: 't', status: 'answered', response: 'x' };
    expect(await clientAnswering(200, ok).respondToFeedback('t', 'f', { response: 'x' })).toEqual(
      ok,
    );
  });

  it('treats accepted:true, a body without accepted, and no body as delivered', async () => {
    await expect(
      clientAnswering(200, { accepted: true }).answerQuestion('s', 'r', { confirm: true }),
    ).resolves.toBeUndefined();
    await expect(
      clientAnswering(200, { id: 'r' }).answerQuestion('s', 'r', { confirm: true }),
    ).resolves.toBeUndefined();
    await expect(
      clientAnswering(204, undefined).answerQuestion('s', 'r', { confirm: true }),
    ).resolves.toBeUndefined();
    expect(() => assertDeliveryAccepted(null)).not.toThrow();
  });
});
