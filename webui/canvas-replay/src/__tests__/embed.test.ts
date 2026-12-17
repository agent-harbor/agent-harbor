/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import { ChunkLoader, type FetchLike } from '../data/chunk-loader';
import {
  AhCanvasReplayElement,
  globalTimeToHashT,
  parseReplayHash,
  parseStaticQueryParams,
  registerCanvasReplayElement,
  resolveHashTimeMs,
  serializeReplayHash,
} from '../embed/index';
import { createSyntheticReplayFixture } from '../fixtures/synthetic';

describe('Static Embed URL-Hash Deep-Linking (ICSR-AREQ10)', () => {
  it('round-trips full #t=&session=&layout=&zoom=&x=&y= state accurately', () => {
    const hash = serializeReplayHash({
      t: 142500.4,
      session: 'sess-impl-042',
      layout: 'hierarchy_tree',
      zoom: 1.25,
      x: 420.25,
      y: -180.75,
    });
    expect(hash).toBe(
      '#t=142500&session=sess-impl-042&layout=hierarchy_tree&zoom=1.25&x=420.3&y=-180.8',
    );

    const parsed = parseReplayHash(hash);
    expect(parsed).toEqual({
      t: 142500,
      session: 'sess-impl-042',
      layout: 'hierarchy_tree',
      zoom: 1.25,
      x: 420.3,
      y: -180.8,
    });
  });

  it('ignores malformed parameters and clamps zoom to camera bounds [0.05, 4.0]', () => {
    const parsed = parseReplayHash('#t=-50&layout=invalid_mode&zoom=99&x=NaN&y=10');
    expect(parsed.t).toBeUndefined();
    expect(parsed.layout).toBeUndefined();
    expect(parsed.zoom).toBe(4.0);
    expect(parsed.x).toBeUndefined();
    expect(parsed.y).toBe(10);

    const lowZoom = parseReplayHash('zoom=0.001');
    expect(lowZoom.zoom).toBe(0.05);
    expect(parseReplayHash('')).toEqual({});
    expect(serializeReplayHash({})).toBe('');
  });

  it('resolves both relative elapsed ms and absolute epoch ms against timeRange', () => {
    const range = {
      start_ms: 1_797_300_000_000,
      end_ms: 1_797_300_120_000,
      duration_ms: 120_000,
    };

    expect(resolveHashTimeMs(45_000, range)).toBe(1_797_300_045_000);
    expect(resolveHashTimeMs(1_797_300_090_000, range)).toBe(1_797_300_090_000);
    expect(resolveHashTimeMs(9_999_999_999_999, range)).toBe(range.end_ms);
    expect(globalTimeToHashT(1_797_300_045_000, range)).toBe(45_000);
  });

  it('parses static embed query parameters and auto-detects .ahrc vs directory manifests', () => {
    const ahrcQ = parseStaticQueryParams(
      '?manifest=/bundles/grip-250.ahrc&choreography=/tour.yaml&layout=host_grid&autoplay=1',
    );
    expect(ahrcQ.ahrcUrl).toBe('/bundles/grip-250.ahrc');
    expect(ahrcQ.manifestUrl).toBeUndefined();
    expect(ahrcQ.choreographyUrl).toBe('/tour.yaml');
    expect(ahrcQ.layout).toBe('host_grid');
    expect(ahrcQ.autoplay).toBe(true);

    const dirQ = parseStaticQueryParams(
      '?bundle=/bundles/run/replay-manifest.json&renderer=canvas2d&allowDownloadAhr=0',
    );
    expect(dirQ.manifestUrl).toBe('/bundles/run/replay-manifest.json');
    expect(dirQ.ahrcUrl).toBeUndefined();
    expect(dirQ.renderer).toBe('canvas2d');
    expect(dirQ.allowDownloadAhr).toBe(false);
  });

  it('coalesces .ahrc throughput Range requests at startup for fast first paint', async () => {
    const fixture = await createSyntheticReplayFixture({
      seed: 77,
      sessionCount: 32,
      chunksPerSession: 1,
      buildAhrc: true,
    });
    const ahrcBytes = fixture.ahrcBytes!;
    const ranges: string[] = [];

    const mockFetch: FetchLike = async (_url, init) => {
      const rangeHeader = new Headers(init?.headers).get('Range') ?? '';
      ranges.push(rangeHeader);
      const m = /^bytes=(\d+)-(\d+)$/.exec(rangeHeader);
      expect(m).not.toBeNull();
      const start = Number(m![1]);
      const end = Number(m![2]);
      return new Response(ahrcBytes.slice(start, end + 1), {
        status: 206,
        headers: { 'Content-Range': `bytes ${start}-${end}/${ahrcBytes.byteLength}` },
      });
    };

    const loader = await ChunkLoader.fromUrl('https://cdn.example.com/fleet-32.ahrc', {
      fetchImpl: mockFetch,
      preloadThroughput: true,
    });

    // Header + TOC + manifest + coalesced throughput batch(es) << 32 individual requests
    expect(ranges.length).toBeLessThanOrEqual(6);
    expect(ranges[0]).toBe('bytes=0-23');
    for (const s of loader.manifest.sessions) {
      const mid = Math.floor((s.started_at_ms + s.ended_at_ms) / 2);
      const far = loader.sampleSessionFar(s.session_id, mid);
      expect(far.bytesPerSec).toBeGreaterThan(0);
    }
    loader.dispose();
  });

  it('is SSR-safe when customElements is unavailable and declares observed attributes', () => {
    expect(() => registerCanvasReplayElement()).not.toThrow();
    expect(AhCanvasReplayElement.observedAttributes).toContain('manifest-url');
    expect(AhCanvasReplayElement.observedAttributes).toContain('ahrc-url');
    expect(AhCanvasReplayElement.observedAttributes).toContain('choreography-url');
    expect(AhCanvasReplayElement.observedAttributes).toContain('sync-hash');
  });
});
