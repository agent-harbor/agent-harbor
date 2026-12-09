/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import { createHttpChangesApi } from '../changes-api';

function recorder(answer: unknown) {
  const calls: { url: string; method: string; body: unknown }[] = [];
  const fetchImpl = async (url: string, init?: RequestInit) => {
    calls.push({
      url,
      method: init?.method ?? 'GET',
      body: init?.body ? JSON.parse(String(init.body)) : undefined,
    });
    return new Response(JSON.stringify(answer), { status: 201 });
  };
  return { calls, fetchImpl };
}

describe('sendToManager', () => {
  it("posts an operator turn into the AREQ's conversation", async () => {
    const { calls, fetchImpl } = recorder({ seq: 7, author: 'operator', text: 'x', at: '' });
    const api = createHttpChangesApi({ fetchImpl });
    const result = await api.sendToManager!({ conversationId: 'conv/1', text: 'Comment' });
    expect(calls).toEqual([
      {
        url: '/api/v1/manager/conversations/conv%2F1/turns',
        method: 'POST',
        body: { text: 'Comment' },
      },
    ]);
    expect(result).toEqual({ conversationId: 'conv/1', seq: 7 });
  });

  it('starts a conversation when the AREQ has none', async () => {
    const { calls, fetchImpl } = recorder({ id: 'conv_new', turns: [] });
    const api = createHttpChangesApi({ fetchImpl });
    const result = await api.sendToManager!({ conversationId: null, text: 'Comment' });
    expect(calls).toEqual([
      { url: '/api/v1/manager/conversations', method: 'POST', body: { message: 'Comment' } },
    ]);
    expect(result).toEqual({ conversationId: 'conv_new' });
  });
});

describe('AREQ writes key cards as <repo>:<ID>[@branch]', () => {
  it('URL-encodes the branch form for approve, reject and reword', async () => {
    const key = 'agent-harbor:FM-AREQ50@areq/approve-fm-areq50';
    const enc = 'agent-harbor%3AFM-AREQ50%40areq%2Fapprove-fm-areq50';
    const { calls, fetchImpl } = recorder({ key });
    const api = createHttpChangesApi({ fetchImpl });
    await api.approveAreq(key);
    await api.rejectAreq(key, 'no');
    await api.rewordAreq(key, { text: 'x' });
    expect(calls.map(c => [c.method, c.url])).toEqual([
      ['POST', `/api/v1/areqs/${enc}/approve`],
      ['POST', `/api/v1/areqs/${enc}/reject`],
      ['PATCH', `/api/v1/areqs/${enc}`],
    ]);
  });
});
