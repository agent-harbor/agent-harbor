/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The inbox card's reply fails unless the session accepted the prompt (G1 f4):
 * a refusal and a delivery not confirmed yet both keep the card's text and
 * say why; an accepted prompt resolves.
 *
 * Mock justification: `promptSession` is a stand-in for the REST call, whose
 * answers are fixed here; the REST call itself is covered by js-libs/rest-client.
 */
import { describe, expect, it } from 'vitest';
import { promptNotConfirmed, sendReply } from '../reply';

describe('the inbox reply', () => {
  it('resolves when the session accepted the prompt', async () => {
    await expect(
      sendReply(async () => ({ accepted: true }), 's1', 'hello'),
    ).resolves.toBeUndefined();
  });

  it('fails with the reason when the session refused it', async () => {
    await expect(
      sendReply(
        async () => ({
          accepted: false,
          stopReason: 'delivery_rejected',
          stopDetail: 'session ended',
        }),
        's1',
        'hello',
      ),
    ).rejects.toThrow('The reply was not delivered: delivery_rejected (session ended)');
  });

  it('fails as not confirmed when the session is still receiving it', async () => {
    const answer = {
      accepted: false,
      stopReason: 'delivery_uncertain',
      stopDetail: 'retry with this operationId for the outcome',
      operationId: 'op-1',
      originQueued: true,
    };
    await expect(sendReply(async () => answer, 's1', 'hello')).rejects.toThrow('Not confirmed yet');
    expect(promptNotConfirmed(answer)).toContain('Check the session before sending it again');
  });
});
