/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';

const ahrFrames = new Uint8Array([2, 0, 0, 0, 0xaa, 0xbb, 1, 0, 0, 0, 0xcc]);

describe('recordingAppend', () => {
  it('sends binary AHR frames by default', async () => {
    const fetchMock = vi.fn(async () => {
      return new Response(JSON.stringify({ acknowledgedSeq: 7 }), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      });
    });
    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    const response = await client.recordingAppend('session-1', {
      frames: ahrFrames,
      lastEventSeq: 7,
    });

    expect(response).toEqual({ acknowledgedSeq: 7 });
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(fetchMock).toHaveBeenCalledWith(
      'http://localhost:8080/api/v1/sessions/session-1/recording/append',
      expect.objectContaining({
        method: 'POST',
        headers: expect.objectContaining({
          'Content-Type': 'application/vnd.ah.ahr-frames',
          'X-AH-Last-Event-Seq': '7',
          'X-AH-Frame-Count': '2',
        }),
      }),
    );
    const request = fetchMock.mock.calls[0]?.[1] as RequestInit;
    expect(new Uint8Array(request.body as ArrayBuffer)).toEqual(ahrFrames);
  });

  it('falls back to legacy JSON only when binary media type is unsupported', async () => {
    const fetchMock = vi
      .fn()
      .mockResolvedValueOnce(
        new Response(
          JSON.stringify({
            type: 'unsupported',
            title: 'Unsupported Media Type',
            status: 415,
            detail: 'binary upload unsupported',
          }),
          {
            status: 415,
            headers: { 'Content-Type': 'application/json' },
          },
        ),
      )
      .mockResolvedValueOnce(
        new Response(JSON.stringify({ acknowledgedSeq: 7 }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        }),
      );
    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    await expect(
      client.recordingAppend('session-1', {
        frames: ahrFrames,
        lastEventSeq: 7,
      }),
    ).resolves.toEqual({ acknowledgedSeq: 7 });

    expect(fetchMock).toHaveBeenCalledTimes(2);
    expect(fetchMock).toHaveBeenNthCalledWith(
      2,
      'http://localhost:8080/api/v1/sessions/session-1/recording/append',
      expect.objectContaining({
        method: 'POST',
        body: JSON.stringify({
          frames: Array.from(ahrFrames),
          last_event_seq: 7,
        }),
        headers: expect.objectContaining({
          'Content-Type': 'application/json',
        }),
      }),
    );
  });

  it('falls back to legacy JSON when unsupported media type response is plain text', async () => {
    const fetchMock = vi
      .fn()
      .mockResolvedValueOnce(
        new Response('Expected request with `Content-Type: application/json`', {
          status: 415,
          statusText: 'Unsupported Media Type',
          headers: { 'Content-Type': 'text/plain; charset=utf-8' },
        }),
      )
      .mockResolvedValueOnce(
        new Response(JSON.stringify({ acknowledgedSeq: 7 }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        }),
      );
    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    await expect(
      client.recordingAppend('session-1', {
        frames: ahrFrames,
        lastEventSeq: 7,
      }),
    ).resolves.toEqual({ acknowledgedSeq: 7 });

    expect(fetchMock).toHaveBeenCalledTimes(2);
    expect(fetchMock).toHaveBeenNthCalledWith(
      2,
      'http://localhost:8080/api/v1/sessions/session-1/recording/append',
      expect.objectContaining({
        method: 'POST',
        body: JSON.stringify({
          frames: Array.from(ahrFrames),
          last_event_seq: 7,
        }),
        headers: expect.objectContaining({
          'Content-Type': 'application/json',
        }),
      }),
    );
  });
});
