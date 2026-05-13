/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';
import type {
  ListSessionFilesResponse,
  SessionFileDiffResponse,
  SessionFileMetadata,
} from '../src/types.js';

describe('test_rest_client_session_files', () => {
  it('encodes M11 session file browsing endpoints and preserves ranged raw responses', async () => {
    const metadata: SessionFileMetadata = {
      path: 'src/a b.txt',
      status: 'modified',
      linesAdded: 1,
      linesRemoved: 0,
      binary: false,
      sizeBytes: 12,
      contentType: 'text/plain; charset=utf-8',
      sessionId: 'session-client',
      baseSnapshot: { kind: 'snapshot', id: 'snap-base', contentId: 'ah1s:base' },
      snapshot: { kind: 'snapshot', id: 'snap-head', contentId: 'ah1s:head' },
    };
    const listResponse: ListSessionFilesResponse = {
      items: [metadata],
      total: 1,
      page: 1,
      perPage: 2,
      baseSnapshot: metadata.baseSnapshot,
      snapshot: metadata.snapshot,
    };
    const diffResponse: SessionFileDiffResponse = {
      path: 'src/a b.txt',
      status: 'modified',
      diff: 'diff --git a/src/a b.txt b/src/a b.txt\n+head\n',
      linesAdded: 1,
      linesRemoved: 0,
      binary: false,
      contextLines: 5,
      sessionId: 'session-client',
      baseSnapshot: metadata.baseSnapshot,
      snapshot: metadata.snapshot,
    };

    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url.endsWith('/sessions/session-client/files?status=added&page=1&perPage=2')) {
        return new Response(JSON.stringify(listResponse), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (url.endsWith('/sessions/session-client/files/src/a%20b.txt?snapshotId=snap-head')) {
        return new Response(JSON.stringify(metadata), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (url.endsWith('/sessions/session-client/diff/src/a%20b.txt?context=5')) {
        return new Response(JSON.stringify(diffResponse), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (url.endsWith('/sessions/session-client/files/content/blob.bin?snapshotId=snap-head')) {
        expect(init?.headers).toMatchObject({ Range: 'bytes=0-3' });
        return new Response(new Uint8Array([0, 1, 2, 3]), {
          status: 206,
          headers: {
            'Accept-Ranges': 'bytes',
            'Content-Length': '4',
            'Content-Range': 'bytes 0-3/6',
            'Content-Type': 'application/octet-stream',
            'X-AH-Session-Id': 'session-client',
            'X-AH-Snapshot-Id': 'snap-head',
            'X-AH-File-Path': 'blob.bin',
          },
        });
      }

      throw new Error(`unexpected REST client request: ${url}`);
    });
    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    await expect(
      client.listSessionFiles('session-client', { status: 'added', page: 1, perPage: 2 }),
    ).resolves.toEqual(listResponse);
    await expect(
      client.getSessionFileMetadata('session-client', 'src/a b.txt', {
        snapshotId: 'snap-head',
      }),
    ).resolves.toEqual(metadata);
    await expect(
      client.diffSessionFile('session-client', 'src/a b.txt', { context: 5 }),
    ).resolves.toEqual(diffResponse);

    const document = await client.readSessionFile('session-client', 'blob.bin', {
      range: 'bytes=0-3',
      snapshotId: 'snap-head',
    });
    expect(document.status).toBe(206);
    expect(Array.from(new Uint8Array(await document.blob.arrayBuffer()))).toEqual([0, 1, 2, 3]);
    expect(document.acceptRanges).toBe('bytes');
    expect(document.contentLength).toBe(4);
    expect(document.contentRange).toBe('bytes 0-3/6');
    expect(document.contentType).toBe('application/octet-stream');
    expect(document.sessionId).toBe('session-client');
    expect(document.snapshotId).toBe('snap-head');
    expect(document.path).toBe('blob.bin');

    expect(fetchMock).toHaveBeenCalledTimes(4);
  });
});
