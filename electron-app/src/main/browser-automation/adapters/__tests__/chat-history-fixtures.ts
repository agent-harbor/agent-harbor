/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Shared helpers for the chat-history normalizer tests.
 */

/**
 * Wrap a decoded payload the way Google's `batchexecute` frames it with
 * `rt=c`: the `)]}'` guard, then length-prefixed JSON chunks, the payload
 * as a JSON string inside a `wrb.fr` envelope.
 */
export function batchExecuteBody(rpcId: string, payload: unknown): string {
  const chunk = JSON.stringify([
    ['wrb.fr', rpcId, JSON.stringify(payload), null, null, null, 'generic'],
  ]);
  const trailer = JSON.stringify([
    ['di', 180],
    ['af.httprm', 180, '123', 6],
  ]);
  return `)]}'\n\n${chunk.length}\n${chunk}\n${trailer.length}\n${trailer}\n`;
}
