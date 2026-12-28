/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The voice-endpoint routes a trusted device uses (specs/Voice-Apps.md §
 * Pairing and signed requests, step 4 and "Unpairing"; specs/REST-Service/API.md
 * § Voice endpoints): what the client sends, and how it reads each answer,
 * including the refusals the pairing screen shows rather than fails on.
 *
 * `fetch` is a stub: these tests pin the client's side. The hub's answers
 * are pinned from the other side by crates/ah-cli/tests/voice_endpoint_pairing.rs
 * (an endpoint pairing with a real hub), and the WebUI's end-to-end pairing
 * test runs the client against a real hub.
 */

import { describe, expect, it, vi } from 'vitest';

import { ApiClient } from './client.js';
import { ApiClientError } from './errors.js';

interface Answer {
  status: number;
  body?: unknown;
}

function client(...answers: Answer[]) {
  const queue = [...answers];
  const fetchMock = vi.fn(async () => {
    const answer = queue.shift() ?? { status: 200, body: {} };
    const text = answer.body === undefined ? '' : JSON.stringify(answer.body);
    return {
      ok: answer.status >= 200 && answer.status < 300,
      status: answer.status,
      statusText: '',
      headers: new Headers({ 'content-type': 'application/json' }),
      text: async () => text,
    };
  });
  const api = new ApiClient({
    baseUrl: 'http://example.test/api/v1',
    fetch: fetchMock as unknown as typeof fetch,
  });
  const sent = (index: number) => {
    const [url, init] = (fetchMock.mock.calls[index] ?? []) as unknown as [string, RequestInit];
    return {
      url,
      method: init?.method ?? 'GET',
      body: init?.body === undefined ? undefined : JSON.parse(String(init.body)),
    };
  };
  return { api, sent };
}

const BASE = 'http://example.test/api/v1/voice/endpoints';

const kitchen = {
  endpointId: 'ep_1',
  deviceName: 'Kitchen speaker',
  room: 'kitchen',
  surface: { kind: 'endpoint', mic: true, speaker: true, screen: 'none' },
  pairedAt: '2026-12-25T10:00:00Z',
  lastSeenAt: '2026-12-25T10:05:00Z',
};

describe('the pairings waiting on the hub', () => {
  it('lists each with its device name, surface and expiry, and drops malformed ones', async () => {
    const { api, sent } = client({
      status: 200,
      body: {
        pairings: [
          {
            pairingId: 'pair 1',
            deviceName: 'Kitchen speaker',
            surface: { mic: true, speaker: true, screen: 'none', unknown: 'dropped' },
            expiresAt: '2026-12-25T10:05:00Z',
          },
          // No device name: dropped.
          { pairingId: 'pair 2', surface: {}, expiresAt: '2026-12-25T10:05:00Z' },
        ],
      },
    });
    expect(await api.listVoiceEndpointPairings()).toEqual([
      {
        pairingId: 'pair 1',
        deviceName: 'Kitchen speaker',
        surface: { mic: true, speaker: true, screen: 'none' },
        expiresAt: '2026-12-25T10:05:00Z',
      },
    ]);
    expect(sent(0)).toEqual({ url: `${BASE}/pairings`, method: 'GET', body: undefined });
  });

  it('never carries a code, even if a hub sent one', async () => {
    const { api } = client({
      status: 200,
      body: {
        pairings: [
          {
            pairingId: 'p',
            deviceName: 'd',
            surface: {},
            expiresAt: '2026-12-25T10:05:00Z',
            code: '123456',
          },
        ],
      },
    });
    const [pairing] = await api.listVoiceEndpointPairings();
    expect(pairing).toBeDefined();
    expect(Object.keys(pairing ?? {})).not.toContain('code');
  });
});

describe('confirming a pairing with the typed code', () => {
  it('sends the code and the room, and returns the paired endpoint', async () => {
    const { api, sent } = client({ status: 201, body: { endpoint: kitchen } });
    expect(await api.confirmVoiceEndpointPairing('pair 1', '012345', 'kitchen')).toEqual({
      outcome: 'paired',
      endpoint: kitchen,
    });
    expect(sent(0)).toEqual({
      url: `${BASE}/pairings/pair%201/confirm`,
      method: 'POST',
      body: { code: '012345', room: 'kitchen' },
    });
  });

  it('answers a wrong code, and says when the third cancelled the pairing', async () => {
    const { api } = client(
      { status: 422, body: { error: 'wrong code', cancelled: false } },
      { status: 422, body: { error: 'wrong code', cancelled: true } },
    );
    expect(await api.confirmVoiceEndpointPairing('p', '000000', 'kitchen')).toEqual({
      outcome: 'wrong_code',
      cancelled: false,
    });
    expect(await api.confirmVoiceEndpointPairing('p', '000000', 'kitchen')).toEqual({
      outcome: 'wrong_code',
      cancelled: true,
    });
  });

  it('answers a pairing that expired, was cancelled, is unknown or was decided as ended', async () => {
    const { api } = client(
      { status: 410, body: { error: 'the pairing has expired or was cancelled' } },
      { status: 404, body: { error: 'no such pairing' } },
      { status: 409, body: { error: 'this key is already paired' } },
    );
    for (const status of [410, 404, 409]) {
      expect(await api.confirmVoiceEndpointPairing('p', '123456', 'kitchen')).toEqual({
        outcome: 'ended',
        status,
      });
    }
  });

  it('rejects any other refusal, and a success without the endpoint', async () => {
    const { api } = client(
      // A room the hub refuses is a 422 that is not a wrong code.
      { status: 422, body: { error: 'room: must not be empty' } },
      { status: 201, body: { nothing: true } },
    );
    await expect(api.confirmVoiceEndpointPairing('p', '123456', '')).rejects.toBeInstanceOf(
      ApiClientError,
    );
    await expect(api.confirmVoiceEndpointPairing('p', '123456', 'kitchen')).rejects.toBeInstanceOf(
      ApiClientError,
    );
  });
});

describe('cancelling a pairing', () => {
  it('deletes it, and rejects one that already ended', async () => {
    const { api, sent } = client(
      { status: 204 },
      { status: 410, body: { error: 'the pairing has expired or was cancelled' } },
    );
    await expect(api.cancelVoiceEndpointPairing('pair 1')).resolves.toBeUndefined();
    expect(sent(0)).toEqual({
      url: `${BASE}/pairings/pair%201`,
      method: 'DELETE',
      body: undefined,
    });
    await expect(api.cancelVoiceEndpointPairing('pair 1')).rejects.toBeInstanceOf(ApiClientError);
  });
});

describe('the registry of paired endpoints', () => {
  it('lists each endpoint, one never seen since pairing as null, and drops malformed ones', async () => {
    const { api, sent } = client({
      status: 200,
      body: {
        endpoints: [
          kitchen,
          { ...kitchen, endpointId: 'ep_2', deviceName: 'Hall', lastSeenAt: null },
          // No room: dropped.
          { endpointId: 'ep_3', deviceName: 'x', surface: {}, pairedAt: '2026-12-25T10:00:00Z' },
        ],
      },
    });
    expect(await api.listVoiceEndpoints()).toEqual([
      kitchen,
      { ...kitchen, endpointId: 'ep_2', deviceName: 'Hall', lastSeenAt: null },
    ]);
    expect(sent(0)).toEqual({ url: BASE, method: 'GET', body: undefined });
  });

  it("changes an endpoint's room and returns it, and rejects an unknown endpoint", async () => {
    const { api, sent } = client(
      { status: 200, body: { endpoint: { ...kitchen, room: 'hall' } } },
      { status: 404, body: { error: 'no such endpoint' } },
    );
    expect(await api.setVoiceEndpointRoom('ep 1', 'hall')).toEqual({ ...kitchen, room: 'hall' });
    expect(sent(0)).toEqual({ url: `${BASE}/ep%201`, method: 'PATCH', body: { room: 'hall' } });
    await expect(api.setVoiceEndpointRoom('ep 1', 'hall')).rejects.toBeInstanceOf(ApiClientError);
  });

  it('unpairs an endpoint, and rejects an unknown one', async () => {
    const { api, sent } = client(
      { status: 204 },
      { status: 404, body: { error: 'no such endpoint' } },
    );
    await expect(api.unpairVoiceEndpoint('ep 1')).resolves.toBeUndefined();
    expect(sent(0)).toEqual({ url: `${BASE}/ep%201`, method: 'DELETE', body: undefined });
    await expect(api.unpairVoiceEndpoint('ep 1')).rejects.toBeInstanceOf(ApiClientError);
  });
});
