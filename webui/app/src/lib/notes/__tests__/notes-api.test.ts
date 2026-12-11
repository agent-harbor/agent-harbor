/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests of the notes routes' client (specs/REST-Service/API.md, the
 * voice notes routes; specs/WebUI-PRD.md WNOTES-AREQ1).
 *
 * Mock justification: `fetch` is a recording double that answers as the hub's
 * routes do, so each test sees the exact request the client sends. The routes
 * themselves are tested against a real hub by the phone e2e suite
 * (webui/e2e-tests/phone-pwa).
 */

import { describe, expect, it } from 'vitest';

import { createNotesApi, parseNoteStatus } from '../notes-api';

interface Sent {
  url: string;
  method: string;
  headers: Record<string, string>;
  credentials: RequestCredentials | undefined;
}

function fakeFetch(answer: (sent: Sent) => Response) {
  const sent: Sent[] = [];
  const fetch = async (url: string | URL | Request, init?: RequestInit) => {
    const s: Sent = {
      url: String(url),
      method: init?.method ?? 'GET',
      headers: (init?.headers ?? {}) as Record<string, string>,
      credentials: init?.credentials,
    };
    sent.push(s);
    return answer(s);
  };
  return { fetch: fetch as typeof globalThis.fetch, sent };
}

const NOTE = {
  id: 'n1',
  captured_at: '2026-12-04T09:00:00Z',
  received_at: '2026-12-04T09:00:02Z',
  surface: 'phone-app',
  context: '/tasks/abc',
  transcript: 'buy milk',
  transcription_error: null,
  redactions: 0,
  status: 'unreviewed',
  audio_kept: true,
};

describe('parseNoteStatus', () => {
  it('takes the three statuses the route knows and defaults to unreviewed', () => {
    expect(parseNoteStatus('reviewed')).toBe('reviewed');
    expect(parseNoteStatus('all')).toBe('all');
    expect(parseNoteStatus('unreviewed')).toBe('unreviewed');
    expect(parseNoteStatus(undefined)).toBe('unreviewed');
    expect(parseNoteStatus('ALL')).toBe('unreviewed');
    expect(parseNoteStatus('deleted')).toBe('unreviewed');
  });
});

describe('createNotesApi', () => {
  it('lists the notes of a status from the same origin, as the WebUI', async () => {
    const { fetch, sent } = fakeFetch(() => Response.json({ notes: [NOTE] }));
    const api = createNotesApi({ fetch });
    expect(await api.list('reviewed')).toEqual([NOTE]);
    expect(sent).toHaveLength(1);
    expect(sent[0]!.url).toBe('/api/v1/voice/notes?status=reviewed');
    expect(sent[0]!.method).toBe('GET');
    expect(sent[0]!.credentials).toBe('same-origin');
    expect(sent[0]!.headers['X-AH-Requested-With']).toBe('webui');
  });

  it('prefixes the hub origin when one is given', async () => {
    const { fetch, sent } = fakeFetch(() => Response.json({ notes: [] }));
    await createNotesApi({ fetch, baseUrl: 'https://hub.example' }).list('all');
    expect(sent[0]!.url).toBe('https://hub.example/api/v1/voice/notes?status=all');
  });

  it('throws with the status when the list is refused', async () => {
    const { fetch } = fakeFetch(() => new Response('no', { status: 500 }));
    await expect(createNotesApi({ fetch }).list('unreviewed')).rejects.toThrow('HTTP 500');
  });

  it('throws when the answer has no notes array', async () => {
    const { fetch } = fakeFetch(() => Response.json({ items: [] }));
    await expect(createNotesApi({ fetch }).list('unreviewed')).rejects.toThrow(/notes/);
  });

  it('deletes a note by its encoded id', async () => {
    const { fetch, sent } = fakeFetch(() => new Response(null, { status: 204 }));
    await createNotesApi({ fetch }).remove('a/b');
    expect(sent[0]!.method).toBe('DELETE');
    expect(sent[0]!.url).toBe('/api/v1/voice/notes/a%2Fb');
  });

  it('treats a note already gone (404) as deleted', async () => {
    const { fetch } = fakeFetch(() => new Response(null, { status: 404 }));
    await expect(createNotesApi({ fetch }).remove('n1')).resolves.toBeUndefined();
  });

  it('throws when the delete fails', async () => {
    const { fetch } = fakeFetch(() => new Response(null, { status: 503 }));
    await expect(createNotesApi({ fetch }).remove('n1')).rejects.toThrow('HTTP 503');
  });

  it("names the note's audio route without fetching it", () => {
    const { fetch, sent } = fakeFetch(() => new Response(null));
    expect(createNotesApi({ fetch }).audioUrl('n 1')).toBe('/api/v1/voice/notes/n%201/audio');
    expect(sent).toHaveLength(0);
  });
});
