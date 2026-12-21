/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The ring routes of the REST client (specs/REST-Service/API.md § Voice
 * Input, TTS, and Calls): the list, the stream's URL and event names, and a
 * response on each kind of ring, including the `409` a lost race returns.
 *
 * `fetch` is a stub: these tests check what the client sends and how it reads
 * the hub's answers, which the hub's own tests
 * (crates/ah-rest-server/tests/voice_rings.rs) pin from the other side.
 */

import { describe, expect, it, vi } from 'vitest';

import { ApiClient } from './client.js';
import { ApiClientError } from './errors.js';
import {
  VOICE_RING_SSE_EVENTS,
  parseVoiceRingEvent,
  readVoiceCallVerdict,
  VoiceCallVerdictRewritten,
  type VoiceRing,
} from './voice-rings.js';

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
  return { api, fetchMock, sent };
}

const surface = { id: 'tab-1', label: 'This browser' };

const urgent: VoiceRing = {
  ringId: 'urgent-1',
  kind: 'urgent_call',
  title: 'Build broke',
  situation: 'The release build failed.',
  reason: 'blocked',
  ringEndsAt: '2026-11-30T10:00:45Z',
  engineReady: true,
  openingReady: false,
};

const request: VoiceRing = { ...urgent, ringId: 'request-1', kind: 'call_request' };

describe('the ring routes', () => {
  it('lists what rings', async () => {
    const { api, sent } = client({ status: 200, body: { rings: [urgent] } });
    await expect(api.listVoiceRings()).resolves.toEqual([urgent]);
    expect(sent(0)).toMatchObject({ url: 'http://example.test/api/v1/voice/rings', method: 'GET' });
  });

  it('names the ring stream and its events', () => {
    const { api } = client();
    expect(api.voiceRingEventsUrl()).toBe('http://example.test/api/v1/voice/rings/events');
    expect(VOICE_RING_SSE_EVENTS).toEqual({
      started: 'ring_started',
      updated: 'ring_updated',
      ended: 'ring_ended',
      display: 'display',
    });
  });

  it('answers a call request through accept, and returns the call', async () => {
    const { api, sent } = client({ status: 200, body: { outcome: 'answered', callId: 'call-9' } });
    await expect(api.respondToVoiceRing(request, 'answer', surface)).resolves.toEqual({
      won: true,
      outcome: 'answered',
      callId: 'call-9',
    });
    expect(sent(0)).toEqual({
      url: 'http://example.test/api/v1/manager/call-requests/request-1/accept',
      method: 'POST',
      body: { surface },
    });
  });

  it('declines a call request, or defers it with Later until a time', async () => {
    const { api, sent } = client(
      { status: 200, body: { outcome: 'declined' } },
      { status: 200, body: { outcome: 'later' } },
    );
    await api.respondToVoiceRing(request, 'decline', surface);
    await api.respondToVoiceRing(request, 'later', surface, '2026-11-30T11:00:00Z');
    expect(sent(0)).toEqual({
      url: 'http://example.test/api/v1/manager/call-requests/request-1/decline',
      method: 'POST',
      body: { surface },
    });
    expect(sent(1)).toEqual({
      url: 'http://example.test/api/v1/manager/call-requests/request-1/decline',
      method: 'POST',
      body: { surface, later: { until: '2026-11-30T11:00:00Z' } },
    });
  });

  it('responds to an urgent call through respond, Later with its time', async () => {
    const { api, sent } = client(
      { status: 200, body: { outcome: 'text_me' } },
      { status: 200, body: { outcome: 'later' } },
    );
    await expect(api.respondToVoiceRing(urgent, 'text_me', surface)).resolves.toEqual({
      won: true,
      outcome: 'text_me',
    });
    await api.respondToVoiceRing(urgent, 'later', surface, '2026-11-30T11:00:00Z');
    expect(sent(0)).toEqual({
      url: 'http://example.test/api/v1/manager/urgent-calls/urgent-1/respond',
      method: 'POST',
      body: { response: 'text_me', surface },
    });
    expect(sent(1).body).toEqual({
      response: 'later',
      surface,
      laterUntil: '2026-11-30T11:00:00Z',
    });
  });

  it('refuses Later without a time and Text me on a call request, before sending', async () => {
    const { api, fetchMock } = client();
    await expect(api.respondToVoiceRing(request, 'later', surface)).rejects.toThrow(/until/);
    await expect(api.respondToVoiceRing(request, 'text_me', surface)).rejects.toThrow(/text_me/);
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it('reads a lost race (409) as the outcome and who gave it, not an error', async () => {
    const { api } = client(
      { status: 409, body: { outcome: 'answered', by: { id: 'phone-1', label: 'Phone' } } },
      { status: 409, body: { outcome: 'unanswered', by: null } },
    );
    await expect(api.respondToVoiceRing(urgent, 'answer', surface)).resolves.toEqual({
      won: false,
      outcome: 'answered',
      by: { id: 'phone-1', label: 'Phone' },
    });
    await expect(api.respondToVoiceRing(urgent, 'decline', surface)).resolves.toEqual({
      won: false,
      outcome: 'unanswered',
    });
  });

  it('keeps every other refusal an error, a 409 without an outcome included', async () => {
    const { api } = client(
      { status: 404, body: { error: 'no such ring' } },
      { status: 409, body: { error: 'something else' } },
    );
    await expect(api.respondToVoiceRing(urgent, 'answer', surface)).rejects.toBeInstanceOf(
      ApiClientError,
    );
    await expect(api.respondToVoiceRing(urgent, 'answer', surface)).rejects.toBeInstanceOf(
      ApiClientError,
    );
  });
});

describe('the ring stream frames', () => {
  it('reads each event, and drops a frame that is not one', () => {
    expect(parseVoiceRingEvent('ring_started', JSON.stringify({ ring: urgent }))).toEqual({
      event: 'ring_started',
      ring: urgent,
    });
    expect(parseVoiceRingEvent('ring_updated', JSON.stringify({ ring: urgent }))).toEqual({
      event: 'ring_updated',
      ring: urgent,
    });
    expect(
      parseVoiceRingEvent(
        'ring_ended',
        JSON.stringify({ ringId: 'urgent-1', outcome: 'answered', by: surface }),
      ),
    ).toEqual({ event: 'ring_ended', ringId: 'urgent-1', outcome: 'answered', by: surface });
    expect(parseVoiceRingEvent('ring_ended', JSON.stringify({ ringId: 'urgent-1' }))).toBeNull();
    // Show on… (WCALL-AREQ9): the call to show, and the surface to show it on.
    expect(
      parseVoiceRingEvent(
        'display',
        JSON.stringify({ callId: 'call-1', title: 'Build broke', surface: 'tv-1' }),
      ),
    ).toEqual({ event: 'display', callId: 'call-1', title: 'Build broke', surface: 'tv-1' });
    expect(parseVoiceRingEvent('display', JSON.stringify({ callId: 'call-1' }))).toBeNull();
    expect(parseVoiceRingEvent('ring_started', '{not json')).toBeNull();
    expect(parseVoiceRingEvent('ring_started', JSON.stringify({ ring: { ringId: 1 } }))).toBeNull();
    expect(parseVoiceRingEvent('something_else', '{}')).toBeNull();
  });
});

describe('the answered call routes', () => {
  it('names the call event stream and the media socket of a surface', () => {
    const { api } = client();
    expect(api.voiceCallEventsUrl('call 1')).toBe(
      'http://example.test/api/v1/voice/calls/call%201/events',
    );
    expect(api.voiceCallMediaUrl('call-1', 'web-a b')).toBe(
      'http://example.test/api/v1/voice/calls/call-1/media?surface=web-a%20b',
    );
  });

  it('hangs up, and keeps a refusal an error', async () => {
    const { api, sent } = client(
      { status: 202, body: { callId: 'call-1' } },
      { status: 409, body: { error: 'the call has ended' } },
    );
    await expect(api.hangUpVoiceCall('call-1')).resolves.toBeUndefined();
    expect(sent(0)).toEqual({
      url: 'http://example.test/api/v1/voice/calls/call-1/hangup',
      method: 'POST',
      body: undefined,
    });
    await expect(api.hangUpVoiceCall('call-1')).rejects.toBeInstanceOf(ApiClientError);
  });

  it("answers a verdict (confirm, an edited confirm, discard) and reads the hub's verdict back", async () => {
    const { api, sent } = client(
      { status: 200, body: { verdict: { n: 1, state: 'confirmed', text: 'Hold.\n' } } },
      { status: 200, body: { verdict: { n: 2, state: 'confirmed', text: 'Edited.' } } },
      { status: 200, body: { verdict: { n: 1, state: 'discarded', text: 'Hold.\n' } } },
      { status: 409, body: { error: 'the verdict is already decided', state: 'confirmed' } },
    );
    await expect(api.answerVoiceCallVerdict('call 1', 1, 'confirm')).resolves.toEqual({
      n: 1,
      state: 'confirmed',
      text: 'Hold.\n',
    });
    expect(sent(0)).toEqual({
      url: 'http://example.test/api/v1/voice/calls/call%201/verdicts/1',
      method: 'POST',
      body: { action: 'confirm' },
    });
    await api.answerVoiceCallVerdict('call-1', 2, 'confirm', 'Edited.');
    expect(sent(1).body).toEqual({ action: 'confirm', text: 'Edited.' });
    await api.answerVoiceCallVerdict('call-1', 1, 'discard');
    expect(sent(2).body).toEqual({ action: 'discard' });
    await expect(api.answerVoiceCallVerdict('call-1', 1, 'discard')).rejects.toBeInstanceOf(
      ApiClientError,
    );
  });

  it('vcp_1f_a_confirm_names_the_revision_it_was_shown', async () => {
    const { api, sent } = client({
      status: 200,
      body: { verdict: { n: 1, state: 'confirmed', text: 'Hold.\n', revision: 2 } },
    });
    await expect(api.answerVoiceCallVerdict('call-1', 1, 'confirm', undefined, 2)).resolves.toEqual(
      { n: 1, state: 'confirmed', text: 'Hold.\n', revision: 2 },
    );
    expect(sent(0).body).toEqual({ action: 'confirm', revision: 2 });
  });

  it('vcp_1f_a_confirm_of_a_rewritten_verdict_rejects_with_the_verdict_as_it_is_now', async () => {
    const { api } = client({
      status: 409,
      body: {
        error: 'the verdict was rewritten after it was shown; confirm it as it is now',
        verdict: { n: 1, state: 'to_confirm', text: 'Revised.\n', revision: 2 },
      },
    });
    const refusal = await api.answerVoiceCallVerdict('call-1', 1, 'confirm', undefined, 1).then(
      () => undefined,
      (error: unknown) => error,
    );
    expect(refusal).toBeInstanceOf(VoiceCallVerdictRewritten);
    expect((refusal as VoiceCallVerdictRewritten).verdict).toEqual({
      n: 1,
      state: 'to_confirm',
      text: 'Revised.\n',
      revision: 2,
    });
  });
});

describe('Show on…', () => {
  it('lists the surfaces, each online or not, dropping malformed ones', async () => {
    const { api, sent } = client({
      status: 200,
      body: {
        surfaces: [
          {
            id: 'tv-1',
            label: 'Living room TV',
            screen: 'large',
            inputs: ['dpad', 'nose'],
            lastSeenAt: '2026-12-12T10:00:00Z',
            online: true,
          },
          // A hub from before `online` is read as offline.
          { id: 'old', label: 'Old phone', screen: 'huge', lastSeenAt: '2026-12-01T10:00:00Z' },
          { label: 'no id', lastSeenAt: '2026-12-12T10:00:00Z', online: true },
        ],
      },
    });
    expect(await api.listVoiceSurfaces()).toEqual([
      {
        id: 'tv-1',
        label: 'Living room TV',
        screen: 'large',
        inputs: ['dpad'],
        lastSeenAt: '2026-12-12T10:00:00Z',
        online: true,
      },
      { id: 'old', label: 'Old phone', lastSeenAt: '2026-12-01T10:00:00Z', online: false },
    ]);
    expect(sent(0)).toEqual({
      url: 'http://example.test/api/v1/voice/surfaces',
      method: 'GET',
      body: undefined,
    });
  });

  it('sends the call to the surface chosen, and rejects a refusal', async () => {
    const { api, sent } = client(
      { status: 202, body: { callId: 'call 1', surface: 'tv-1' } },
      { status: 422, body: { error: 'that surface has no screen' } },
    );
    await api.showVoiceCallOn('call 1', 'tv-1');
    expect(sent(0)).toEqual({
      url: 'http://example.test/api/v1/voice/calls/call%201/display',
      method: 'POST',
      body: { surface: 'tv-1' },
    });
    await expect(api.showVoiceCallOn('call 1', 'speaker')).rejects.toBeInstanceOf(ApiClientError);
  });
});

describe('readVoiceCallVerdict', () => {
  it('vcp_1f_keeps_the_revision_of_a_verdict_and_of_a_records_verdict', async () => {
    expect(readVoiceCallVerdict({ n: 1, state: 'to_confirm', text: 'T', revision: 3 })).toEqual({
      n: 1,
      state: 'to_confirm',
      text: 'T',
      revision: 3,
    });
    expect(readVoiceCallVerdict({ n: 1, state: 'to_confirm', revision: 'x' })).toEqual({
      n: 1,
      state: 'to_confirm',
    });
    const { api } = client({
      status: 200,
      body: {
        records: [
          {
            recordId: 'r1',
            kind: 'call_request',
            title: 'T',
            rangAt: '2026-12-21T10:00:00Z',
            verdicts: [{ n: 1, state: 'to_confirm', text: 'Hold.', revision: 2 }],
          },
        ],
      },
    });
    const [record] = await api.listVoiceCallRecords();
    expect(record?.verdicts).toEqual([{ n: 1, state: 'to_confirm', text: 'Hold.', revision: 2 }]);
  });

  it("reads the engine's confidence, its level and the turns it cites (WCALL-AREQ5)", () => {
    expect(
      readVoiceCallVerdict({
        n: 1,
        state: 'to_confirm',
        text: 'T',
        confidence: { level: 'low', turns: [2, 4] },
      }),
    ).toEqual({ n: 1, state: 'to_confirm', text: 'T', confidence: 'low', confidenceTurns: [2, 4] });
    expect(
      readVoiceCallVerdict({
        n: 1,
        state: 'to_confirm',
        confidence: { level: 'sure', turns: [1] },
      }),
    ).toEqual({ n: 1, state: 'to_confirm' });
    expect(readVoiceCallVerdict({ n: 1, state: 'delegated', confidence: null })).toEqual({
      n: 1,
      state: 'delegated',
    });
  });

  it('reads a verdict, its error and confidence, and refuses what is not one', () => {
    expect(readVoiceCallVerdict({ n: 1, state: 'failed', error: 'the brain timed out' })).toEqual({
      n: 1,
      state: 'failed',
      error: 'the brain timed out',
    });
    expect(
      readVoiceCallVerdict({ n: null, state: 'to_confirm', text: 'T', confidence: 'low' }),
    ).toEqual({ n: null, state: 'to_confirm', text: 'T', confidence: 'low' });
    expect(readVoiceCallVerdict({ state: 'to_confirm' })).toBeNull();
    expect(readVoiceCallVerdict('nope')).toBeNull();
  });
});

describe('the inbox voice mode (VCP-M1f; API.md § Voice Input, TTS, and Calls)', () => {
  it('turns the mode on for this surface and returns its call', async () => {
    const { api, sent } = client({ status: 201, body: { callId: 'call-7' } });
    await expect(api.startInboxVoiceMode(surface)).resolves.toEqual({ on: true, callId: 'call-7' });
    expect(sent(0)).toEqual({
      url: 'http://example.test/api/v1/voice/inbox-mode',
      method: 'POST',
      body: { surface },
    });
  });

  it('reads a 409 with nothing waiting as a refusal, not an error', async () => {
    const { api } = client({ status: 409, body: { error: 'nothing waits in the inbox' } });
    await expect(api.startInboxVoiceMode(surface)).resolves.toEqual({
      on: false,
      reason: 'nothing_waits',
    });
  });

  it('reads a 409 naming a call as the mode already on, with that call', async () => {
    const { api } = client({
      status: 409,
      body: { error: 'the inbox voice mode is already on', callId: 'call-3' },
    });
    await expect(api.startInboxVoiceMode(surface)).resolves.toEqual({
      on: false,
      reason: 'already_on',
      callId: 'call-3',
    });
  });

  it('throws every other refusal', async () => {
    const { api } = client({ status: 503, body: { error: 'no call engine is configured' } });
    await expect(api.startInboxVoiceMode(surface)).rejects.toBeInstanceOf(ApiClientError);
  });

  it('turns the mode off, and reads a 404 as already off', async () => {
    const { api, sent } = client(
      { status: 202, body: { callId: 'call-7' } },
      { status: 404, body: { error: 'the inbox voice mode is not on' } },
    );
    await expect(api.stopInboxVoiceMode()).resolves.toBe('call-7');
    expect(sent(0)).toEqual({
      url: 'http://example.test/api/v1/voice/inbox-mode',
      method: 'DELETE',
      body: undefined,
    });
    await expect(api.stopInboxVoiceMode()).resolves.toBeUndefined();
  });
});
