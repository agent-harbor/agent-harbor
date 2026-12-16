/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import { extractPlainText, parseAhcfChunk } from '../codec/ahcf';
import { ChunkLoader, type FetchLike } from '../data/chunk-loader';
import { ChunkLruCache } from '../data/lru-cache';
import { DecodeWorkerPool, type WorkerLike } from '../data/worker-pool';
import { createSyntheticReplayFixture } from '../fixtures/synthetic';

async function sha256Hex(bytes: Uint8Array): Promise<string> {
  const digest = await crypto.subtle.digest('SHA-256', bytes as Uint8Array<ArrayBuffer>);
  return Array.from(new Uint8Array(digest))
    .map(b => b.toString(16).padStart(2, '0'))
    .join('');
}

async function gzipBytes(bytes: Uint8Array): Promise<Uint8Array> {
  const stream = new Blob([bytes as Uint8Array<ArrayBuffer>])
    .stream()
    .pipeThrough(new CompressionStream('gzip'));
  return new Uint8Array(await new Response(stream).arrayBuffer());
}

describe('ChunkLruCache', () => {
  it('enforces bounded byte cap and evicts least-recently-used entries', () => {
    const evicted: string[] = [];
    const cache = new ChunkLruCache<string>({
      maxBytes: 100,
      onEvict: key => evicted.push(key),
    });

    cache.set('a', 'A', { byteLength: 40 });
    cache.set('b', 'B', { byteLength: 40 });
    // Touch 'a' so 'b' becomes least-recently-used.
    expect(cache.get('a')).toBe('A');
    expect(cache.get('missing')).toBeUndefined();

    cache.set('c', 'C', { byteLength: 40 });
    expect(evicted).toEqual(['b']);
    expect(cache.has('a')).toBe(true);
    expect(cache.has('b')).toBe(false);
    expect(cache.has('c')).toBe(true);

    const stats = cache.getStats();
    expect(stats.currentBytes).toBe(80);
    expect(stats.hits).toBe(1);
    expect(stats.misses).toBe(1);
    expect(stats.evictions).toBe(1);
  });

  it('evicts chunks temporally furthest from playhead first when playheadTsMs is set', () => {
    const evicted: string[] = [];
    const cache = new ChunkLruCache<string>({
      maxBytes: 100,
      onEvict: key => evicted.push(key),
    });

    cache.setPlayheadTsMs(5000);
    cache.set('near', 'N', { byteLength: 40, startMs: 4000, endMs: 6000 });
    cache.set('far', 'F', { byteLength: 40, startMs: 90000, endMs: 95000 });
    // Even if 'far' was accessed more recently than 'near', distance-aware eviction drops 'far'.
    expect(cache.get('far')).toBe('F');

    cache.set('mid', 'M', { byteLength: 40, startMs: 7000, endMs: 9000 });
    expect(evicted).toEqual(['far']);
    expect(cache.has('near')).toBe(true);
    expect(cache.has('mid')).toBe(true);
    expect(cache.has('far')).toBe(false);
  });
});

describe('ChunkLoader (directory + .ahrc HTTP Range + DecodeWorkerPool)', () => {
  it('loads single-file .ahrc via exact HTTP Range requests and enforces LRU eviction', async () => {
    const fixture = await createSyntheticReplayFixture({
      seed: 11,
      sessionCount: 4,
      chunksPerSession: 2,
      buildAhrc: true,
    });
    const ahrcBytes = fixture.ahrcBytes!;
    const rangeRequests: string[] = [];

    const mockFetch: FetchLike = async (_url, init) => {
      const headers = new Headers(init?.headers);
      const rangeHeader = headers.get('Range');
      expect(rangeHeader).toBeTruthy();
      rangeRequests.push(rangeHeader!);

      const match = /^bytes=(\d+)-(\d+)$/.exec(rangeHeader!);
      expect(match).not.toBeNull();
      const start = Number(match![1]);
      const endInclusive = Number(match![2]);
      const slice = ahrcBytes.slice(start, endInclusive + 1);
      return new Response(slice, {
        status: 206,
        headers: {
          'Content-Range': `bytes ${start}-${endInclusive}/${ahrcBytes.byteLength}`,
        },
      });
    };

    // Set a tight cache cap so loading all chunks forces bounded eviction.
    const firstChunkBytes = fixture.files.get(
      fixture.manifest.sessions[0]!.frame_chunks[0]!.path!,
    )!;
    const tightCap = Math.floor(firstChunkBytes.byteLength * 2.5);

    const loader = await ChunkLoader.fromAhrcUrl('https://cdn.example.com/replay.ahrc', {
      fetchImpl: mockFetch,
      maxCacheBytes: tightCap,
      preloadThroughput: true,
    });

    // First range request must be exact 24-byte AHCR header: bytes=0-23
    expect(rangeRequests[0]).toBe('bytes=0-23');

    // Seek Close-LOD and Medium-LOD across all 4 sessions
    for (const s of loader.manifest.sessions) {
      const midTs = Math.floor((s.started_at_ms + s.ended_at_ms) / 2);
      const grid = await loader.seekSessionClose(s.session_id, midTs);
      expect(grid).not.toBeNull();
      expect(extractPlainText(grid!)).toContain(s.session_id);

      const raster = await loader.seekSessionMedium(s.session_id, midTs);
      expect(raster).not.toBeNull();
      expect(raster!.rows).toBe(s.initial_rows);

      const far = loader.sampleSessionFar(s.session_id, midTs);
      expect(far.bytesPerSec).toBeGreaterThan(0);
      expect(far.normalizedHeat).toBeGreaterThan(0);
    }

    const stats = loader.getCacheStats();
    expect(stats.currentBytes).toBeLessThanOrEqual(tightCap);
    expect(stats.evictions).toBeGreaterThan(0);

    loader.dispose();
  });

  it('loads gzip-compressed directory chunks, verifies SHA-256, and deduplicates concurrent loads', async () => {
    const fixture = await createSyntheticReplayFixture({
      seed: 19,
      sessionCount: 1,
      chunksPerSession: 1,
      buildAhrc: false,
    });
    const manifest = JSON.parse(JSON.stringify(fixture.manifest)) as typeof fixture.manifest;
    manifest.container.compression = 'gzip';

    const chunkDesc = manifest.sessions[0]!.frame_chunks[0]!;
    const rawChunk = fixture.files.get(chunkDesc.path!)!;
    const gzChunk = await gzipBytes(rawChunk);
    chunkDesc.sha256 = await sha256Hex(gzChunk);

    let chunkFetchCount = 0;
    const mockFetch: FetchLike = async url => {
      if (url.endsWith('replay-manifest.json')) {
        return new Response(JSON.stringify(manifest), { status: 200 });
      }
      if (url.endsWith(chunkDesc.path!)) {
        chunkFetchCount++;
        return new Response(gzChunk as Uint8Array<ArrayBuffer>, { status: 200 });
      }
      const tp = manifest.sessions[0]!.throughput_series!.chunk_ref;
      if (url.endsWith(tp)) {
        return new Response(fixture.files.get(tp)! as Uint8Array<ArrayBuffer>, { status: 200 });
      }
      return new Response('not found', { status: 404 });
    };

    const loader = await ChunkLoader.fromDirectoryUrl(
      'https://static.example.com/run1/replay-manifest.json',
      {
        fetchImpl: mockFetch,
        verifySha256: true,
      },
    );

    const ts = manifest.sessions[0]!.started_at_ms + 500;
    // Fire 3 concurrent seeks for the same chunk; only 1 HTTP GET should occur.
    const [g1, g2, g3] = await Promise.all([
      loader.seekSessionClose(manifest.sessions[0]!.session_id, ts),
      loader.seekSessionClose(manifest.sessions[0]!.session_id, ts),
      loader.seekSessionClose(manifest.sessions[0]!.session_id, ts),
    ]);

    expect(chunkFetchCount).toBe(1);
    expect(g1).not.toBeNull();
    expect(extractPlainText(g1!)).toBe(extractPlainText(g2!));
    expect(extractPlainText(g2!)).toBe(extractPlainText(g3!));
    loader.dispose();
  });

  it('dispatches decode jobs across WebWorker abstraction when workerFactory is supplied', async () => {
    const fixture = await createSyntheticReplayFixture({
      seed: 23,
      sessionCount: 2,
      chunksPerSession: 1,
      buildAhrc: false,
    });
    const chunkA = fixture.files.get(fixture.manifest.sessions[0]!.frame_chunks[0]!.path!)!;
    const chunkB = fixture.files.get(fixture.manifest.sessions[1]!.frame_chunks[0]!.path!)!;

    let terminatedCount = 0;
    let jobsHandledByWorkers = 0;

    const createMockWorker = (): WorkerLike => {
      const worker: WorkerLike = {
        onmessage: null,
        onerror: null,
        postMessage(msg) {
          jobsHandledByWorkers++;
          queueMicrotask(() => {
            // Validate inside mock worker and return buffer
            parseAhcfChunk(new Uint8Array(msg.bytes));
            worker.onmessage?.({
              data: { id: msg.id, ok: true, decompressedBytes: msg.bytes },
            });
          });
        },
        terminate() {
          terminatedCount++;
        },
      };
      return worker;
    };

    const pool = new DecodeWorkerPool({
      concurrency: 2,
      useWebWorkers: true,
      workerFactory: createMockWorker,
    });
    expect(pool.workerCount).toBe(2);

    const [parsedA, parsedB] = await Promise.all([
      pool.decode(chunkA, 'none'),
      pool.decode(chunkB, 'none'),
    ]);
    expect(jobsHandledByWorkers).toBe(2);
    expect(parsedA.header.keyframeCount).toBe(1);
    expect(parsedB.header.keyframeCount).toBe(1);

    pool.dispose();
    expect(terminatedCount).toBe(2);
  });
});
