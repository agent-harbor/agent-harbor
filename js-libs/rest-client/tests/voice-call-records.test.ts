/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The call history's client (API.md `GET /api/v1/voice/call-records`,
 * `POST /api/v1/manager/urgent-calls/{callId}/mark`): the records read, a
 * malformed one dropped and a malformed field left out, and the requests the
 * methods send. Mocks: `fetch`, since the unit is the client's request and
 * reading; the hub's side is tested in ah-rest-server's voice_engine_bridge.
 */
import { describe, expect, it, vi } from 'vitest';

import { ApiClient } from '../src/client.js';
import { readVoiceCallRecords } from '../src/voice-call-records.js';

const URGENT = {
  recordId: 'ring-1',
  kind: 'urgent_call',
  title: 'A force-push to dev',
  callId: 'call-1',
  outcome: 'answered',
  answeredOn: 'phone',
  endReason: 'user_requested',
  origin: { conversation: 'conv-1' },
  decisions: [{ option: 'stop' }],
  verdicts: [
    {
      n: 1,
      state: 'confirmed',
      text: '# Verdict\n\nStop it.\n',
      confidence: { level: 'low', turns: [2, 4] },
    },
  ],
  transcript: [
    { role: 'assistant', turn: 0, text: 'This is Harbor.' },
    { role: 'user', turn: 1, text: 'Stop it.' },
    { role: 'user' },
  ],
  brief: '# Call brief\n',
  rangAt: '2026-12-10T08:00:00+00:00',
  answeredAt: '2026-12-10T08:00:10+00:00',
  endedAt: '2026-12-10T08:04:40+00:00',
  situation: 'A session is about to force-push dev.',
  reason: 'irreversible_soon',
  urgency: 'critical',
  whyNow: 'It starts in ten minutes.',
  urgentMark: null,
};

function hub(body: unknown) {
  const fetchMock = vi.fn(async () => new Response(JSON.stringify(body), { status: 200 }));
  const client = new ApiClient({
    baseUrl: 'http://localhost:8080/api/v1',
    fetch: fetchMock as typeof fetch,
  });
  return { client, fetchMock };
}

describe('the call history client (WCALL-AREQ7)', () => {
  it('reads a record whole', () => {
    expect(readVoiceCallRecords({ records: [URGENT] })).toEqual([
      {
        recordId: 'ring-1',
        kind: 'urgent_call',
        title: 'A force-push to dev',
        callId: 'call-1',
        outcome: 'answered',
        answeredOn: 'phone',
        endReason: 'user_requested',
        origin: { conversation: 'conv-1' },
        decisions: [{ option: 'stop' }],
        verdicts: [
          {
            n: 1,
            state: 'confirmed',
            text: '# Verdict\n\nStop it.\n',
            confidence: { level: 'low', turns: [2, 4] },
          },
        ],
        transcript: [
          { role: 'assistant', turn: 0, text: 'This is Harbor.' },
          { role: 'user', turn: 1, text: 'Stop it.' },
        ],
        brief: '# Call brief\n',
        rangAt: '2026-12-10T08:00:00+00:00',
        answeredAt: '2026-12-10T08:00:10+00:00',
        endedAt: '2026-12-10T08:04:40+00:00',
        situation: 'A session is about to force-push dev.',
        reason: 'irreversible_soon',
        urgency: 'critical',
        whyNow: 'It starts in ten minutes.',
      },
    ]);
  });

  it('drops a malformed record and leaves out a malformed field', () => {
    const records = readVoiceCallRecords({
      records: [
        { ...URGENT, kind: 'meeting' },
        { ...URGENT, recordId: 7 },
        {
          ...URGENT,
          recordId: 'ring-2',
          outcome: 'exploded',
          urgentMark: 'maybe',
          verdicts: [{ n: 'one' }],
        },
      ],
    });
    expect(records.map(record => record.recordId)).toEqual(['ring-2']);
    expect(records[0]!.outcome).toBeUndefined();
    expect(records[0]!.urgentMark).toBeUndefined();
    expect(records[0]!.verdicts).toEqual([]);
    expect(readVoiceCallRecords({ nothing: [] })).toEqual([]);
  });

  it('lists the records since a time', async () => {
    const { client, fetchMock } = hub({ records: [URGENT] });
    const records = await client.listVoiceCallRecords('2026-12-01T00:00:00Z');
    expect(records).toHaveLength(1);
    expect(fetchMock.mock.calls[0]![0]).toBe(
      'http://localhost:8080/api/v1/voice/call-records?since=2026-12-01T00%3A00%3A00Z',
    );
  });

  it('marks an urgent call', async () => {
    const { client, fetchMock } = hub({ recordId: 'ring-1', urgentMark: 'no' });
    await client.markUrgentCall('ring-1', 'no');
    const [url, init] = fetchMock.mock.calls[0]! as unknown as [string, RequestInit];
    expect(url).toBe('http://localhost:8080/api/v1/manager/urgent-calls/ring-1/mark');
    expect(init.method).toBe('POST');
    expect(JSON.parse(init.body as string)).toEqual({ mark: 'no' });
  });
});
